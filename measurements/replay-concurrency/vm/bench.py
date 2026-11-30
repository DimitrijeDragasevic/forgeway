#!/usr/bin/env python3
"""Runs inside the VM: both jobs, every arm.

    python3 bench.py --out DIR [--quick]

Job 1 (startup), Go build under the tracer: the service starts, opens its 16
database connections and is stopped once it listens; no request is sent.
Recorded STARTUP_RECS times and replayed STARTUP_REPLAYS times per recording,
in three arms: plain (the record-replay slice's control), observed (the
tracer also samples, per database connection, the goroutine, its M and the
M's generator state before the dial and at the startup message) and locked
(observed, with the service holding its connection loop on one thread).

Job 2 (load), Python build under the preload: LOAD_N requests, recorded
LOAD_RECS times and replayed LOAD_REPLAYS times per recording, in the arms of
LOAD_ARMS.

Writes into DIR: versions.txt, runs.jsonl (one line per run, written as the
run ends; compressed to runs.jsonl.gz with `gzip -n` once every run is
evaluated, so the same lines give the same bytes), recordings.tar.gz (every
recording), failures.json and, last, summary.json. Exits 0 when every check of vm/analysis.py passed, 1 when one
failed, and 7, with no summary.json, when the bench itself failed (an
exception, a tool that failed) before it could evaluate the runs. The guest
is guarded as well: the bench does not start beside an apt or dpkg process,
and fails (7, the reason last on the console) when the guest rebooted,
PostgreSQL restarted or the guest's packages changed between the first run
and the last (analysis.package_jobs, analysis.guest_changes).
"""

import argparse
import base64
import hashlib
import json
import os
import random
import shutil
import signal
import struct
import subprocess
import sys
import tarfile
import time
import traceback

import psycopg2

import analysis

HOME = os.path.expanduser("~")
BIN = f"{HOME}/rc/bin"
WORK = f"{HOME}/rc/work"
DSN = "host=127.0.0.1 port=5432 dbname=bench user=bench"
P_SERVICE, P_DOWN_PROXY, P_PRICING, P_PG_PROXY = 8081, 9100, 9000, 5433

STAT_NAMES = ["wall_reads", "wall_replayed", "wall_real", "wall_exhausted", "random_calls", "random_replayed",
              "random_real", "random_exhausted", "other_clock_reads", "random_dev_opens", "at_random",
              "vdso_removed", "traps", "signals", "keyed_reads", "startup_seen", "keys_seen"]  # src/ctl/ctl.h
STARTUP_ARMS = ["plain", "observed", "locked"]
LOAD_ARMS = {
    "keyed-c1": {"key": "client", "clients": 1, "warehouse": "random"},
    "global-c16": {"key": "global", "clients": 16, "warehouse": "random"},
    "keyed-c16": {"key": "client", "clients": 16, "warehouse": "random"},
    "keyed-c16-system": {"key": "client", "clients": 16, "warehouse": "system"},
}
FULL = {"startup_recs": 40, "startup_replays": 25, "load_recs": 2, "load_replays": 25, "load_n": 1000}
# A quick run makes fewer runs, each as long as a full run's: with 100 requests a load run gave the service too few
# chances to have all 16 requests in its handlers at once, and the in-flight check failed (README, In flight).
QUICK = {"startup_recs": 2, "startup_replays": 3, "load_recs": 1, "load_replays": 2, "load_n": 1000}


def log(*a):
    print(time.strftime("%H:%M:%S ") + " ".join(str(x) for x in a), flush=True)


# ---------------------------------------------------------------- processes

def listening(port):
    want = f":{port:04X}"
    for path in ("/proc/net/tcp", "/proc/net/tcp6"):
        with open(path) as f:
            for line in f.readlines()[1:]:
                parts = line.split()
                if parts[1].endswith(want) and parts[3] == "0A":
                    return True
    return False


def wait_listen(port, proc=None, timeout=30):
    t0 = time.time()
    while not listening(port):
        if proc is not None and proc.poll() is not None:
            raise RuntimeError(f"process exited ({proc.returncode}) before listening on {port}: {proc.args}")
        if time.time() - t0 > timeout:
            raise RuntimeError(f"nothing listening on {port} after {timeout}s")
        time.sleep(0.01)


def wait_closed(port, timeout=15):
    t0 = time.time()
    while listening(port):
        if time.time() - t0 > timeout:
            raise RuntimeError(f"port {port} still open")
        time.sleep(0.02)


def start(cmd, env, logpath):
    fh = open(logpath, "ab")
    return subprocess.Popen(cmd, env=env, stdout=fh, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL)


def stop(proc, timeout=20):
    if proc.poll() is None:
        proc.send_signal(signal.SIGTERM)
        try:
            proc.wait(timeout)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()
    return proc.returncode


class Pricing:
    """The downstream stand-in: running while the load job records, stopped otherwise."""
    proc = None

    @classmethod
    def ensure(cls, running):
        if running and cls.proc is None:
            cls.proc = start([f"{BIN}/pricing"], {"PATH": os.environ["PATH"]}, f"{WORK}/pricing.log")
            wait_listen(P_PRICING, cls.proc)
        elif not running and cls.proc is not None:
            stop(cls.proc)
            cls.proc = None
            wait_closed(P_PRICING)
        if not running and listening(P_PRICING):
            raise RuntimeError("pricing port open while it should be stopped")


def db_query(sql):
    c = psycopg2.connect(DSN)
    try:
        with c, c.cursor() as cur:
            cur.execute(sql)
            return cur.fetchall() if cur.description else None
    finally:
        c.close()


def guest_state():
    """What main compares before the first run and after the last (analysis.guest_changes): the boot id,
    PostgreSQL's start time (None when it does not answer) and the SHA-256 of dpkg's package database."""
    with open("/proc/sys/kernel/random/boot_id") as f:
        boot_id = f.read().strip()
    with open("/var/lib/dpkg/status", "rb") as f:
        dpkg = hashlib.sha256(f.read()).hexdigest()
    try:
        postmaster = str(db_query("SELECT pg_postmaster_start_time()")[0][0])
    except psycopg2.Error:
        postmaster = None
    return {"boot_id": boot_id, "postmaster_start": postmaster, "dpkg_status_sha": dpkg}


def db_rows():
    """Every row of the orders table, in sequence order, as JSON objects."""
    return [json.loads(r[0]) for r in db_query("SELECT row_to_json(o)::text FROM orders o ORDER BY seq")]


def read_stats(path):
    if not os.path.exists(path):
        return None
    n = len(STAT_NAMES)
    with open(path, "rb") as f:
        vals = struct.unpack(f"<{n}Q", f.read(8 * n))
    return dict(zip(STAT_NAMES, vals))


def unread(rec_dir, stats):
    """What a replay left unread of its recording's control log."""
    with open(f"{rec_dir}/ctl.log") as f:
        return analysis.unread(analysis.log_values(f.read()), stats or {})


def requests_file(path, n, seed=20261124):
    """The record-replay slice's request mix: 70% create, 20% read recent orders, 10% read totals."""
    rnd = random.Random(seed)
    with open(path, "w") as f:
        for i in range(n):
            r = rnd.random()
            if r < 0.7:
                body = json.dumps({"customer": f"c{rnd.randrange(50):02d}", "item": f"widget-{rnd.randrange(20)}",
                                   "qty": rnd.randrange(1, 6)}).encode()
                q = {"idx": i, "method": "POST", "path": "/orders", "body": base64.b64encode(body).decode()}
            elif r < 0.9:
                q = {"idx": i, "method": "GET", "path": "/orders/recent?limit=5", "body": ""}
            else:
                q = {"idx": i, "method": "GET", "path": "/stats", "body": ""}
            f.write(json.dumps(q) + "\n")


def fresh(path):
    shutil.rmtree(path, ignore_errors=True)
    os.makedirs(path)
    return path


# ---------------------------------------------------------------- the runs

class Bench:
    def __init__(self, out, quick):
        self.out = out
        self.p = QUICK if quick else FULL
        self.rec_sha = {}
        self.port_n = 0
        with open(f"{BIN}/service-go.goff") as f:
            self.goff = f.read().strip()
        self.runs_fh = open(f"{out}/runs.jsonl", "w")
        self.runs = []
        self.reqfile = f"{WORK}/requests.jsonl"
        requests_file(self.reqfile, self.p["load_n"])
        with open(self.reqfile) as f:
            self.kinds = analysis.request_kinds(f)
        self.cache = {}

    def keep(self, run):
        self.runs.append(run)
        self.runs_fh.write(json.dumps(run) + "\n")
        self.runs_fh.flush()

    def boundary(self, mode, out, rec_dir):
        cmd = [f"{BIN}/boundary", "record", "-dir", out] if mode == "record" else \
              [f"{BIN}/boundary", "replay", "-rec", rec_dir, "-out", out]
        b = start(cmd, {"PATH": os.environ["PATH"]}, f"{out}/boundary.log")
        for p in (P_DOWN_PROXY, P_PG_PROXY):
            wait_listen(p, b)
        return b

    def ctl_env(self, mode, out, rec_dir):
        return {"CTL_MODE": mode, "CTL_LOG": f"{rec_dir if mode == 'replay' else out}/ctl.log",
                "CTL_STATS": f"{out}/ctl.stats"}

    def finish(self, run, out, rec_dir):
        """Hashes: a recording when it is made, its recording before and after a replay."""
        if run["mode"] == "record":
            run["rec_sha"] = self.rec_sha[run["rec"]] = analysis.dir_sha(out)
        else:
            run["rec_sha"] = self.rec_sha.get(run["rec"])
            run["rec_sha_after"] = analysis.dir_sha(rec_dir)
        self.keep(run)

    def startup_run(self, arm, mode, rec, name):
        out = fresh(f"{WORK}/{name}")
        rec_dir = f"{WORK}/{rec}"
        sha_before = analysis.dir_sha(rec_dir) if mode == "replay" else None
        Pricing.ensure(False)
        b = self.boundary(mode, out, rec_dir)
        # An empty home, so lib/pq finds no .pgpass (analysis.check_startup_options);
        # the environment is built from nothing, so it holds no PG* variable.
        # No garbage collection, and a trace line if a cycle runs all the same
        # (analysis.check_startup_gc).
        home = fresh(f"{WORK}/startup-home")
        env = {"PATH": os.environ["PATH"], "HOME": home, "LISTEN": f"127.0.0.1:{P_SERVICE}",
               "DATABASE_URL": f"postgres://bench@127.0.0.1:{P_PG_PROXY}/bench?sslmode=disable",
               "DOWNSTREAM_URL": f"http://127.0.0.1:{P_DOWN_PROXY}", **analysis.STARTUP_GO_ENV,
               **self.ctl_env(mode, out, rec_dir)}
        if arm != "plain":
            env.update(CTL_STARTUP=f"{out}/startup.log", CTL_GOFF=self.goff)
        if arm == "locked":
            env["RC_LOCK_STARTUP"] = "1"
        s = start([f"{BIN}/tracer", "--", f"{BIN}/service-go"], env, f"{out}/service.log")
        try:
            wait_listen(P_SERVICE, s, timeout=60)  # the service listens once its 16 connections are open
        finally:
            stop(s)
            stop(b)
            wait_closed(P_SERVICE)
        with open(f"{out}/pg.jsonl") as f:
            payloads = analysis.proxy_startups(f)
        obs = None
        if arm != "plain":
            with open(f"{out}/startup.log") as f:
                obs = analysis.parse_startup_log(f.read())
        with open(f"{out}/service.log", errors="replace") as f:
            gc = analysis.gc_cycles(f.read())
        run = {"job": "startup", "build": "go", "arm": arm, "mode": mode, "rec": rec, "name": name,
               "payloads": payloads, "obs": obs, "ctl": read_stats(f"{out}/ctl.stats"), "rec_sha_before": sha_before,
               "env_keys": sorted(env), "home_files": sorted(os.listdir(home)),
               "go_env": {k: v for k, v in env.items() if k.startswith("GO")}, "gc_cycles": gc}
        if mode == "replay":
            run["unread"] = unread(rec_dir, run["ctl"])
        self.finish(run, out, rec_dir)

    def recorded(self, rec):
        if rec not in self.cache:
            d = f"{WORK}/{rec}"
            with open(f"{d}/responses.jsonl") as f, open(f"{d}/rows.json") as g:
                self.cache[rec] = (analysis.load_responses(f), json.load(g))
        return self.cache[rec]

    def load_run(self, arm, mode, rec, name):
        cfg = LOAD_ARMS[arm]
        out = fresh(f"{WORK}/{name}")
        rec_dir = f"{WORK}/{rec}"
        sha_before = analysis.dir_sha(rec_dir) if mode == "replay" else None
        # Client c connects from port_base + c. The base moves on by 36 with every
        # load run and is never reused, so no run binds a port an earlier run's
        # connection may still hold in TIME_WAIT; the ports stay below Linux's
        # ephemeral range (32768 up), which leaves room for 632 load runs (a
        # full bench makes 4 arms x 52).
        port_base = 10000 + self.port_n * 36
        if port_base + 36 > 32768:
            raise RuntimeError(f"load run {self.port_n}: no client ports left below 32768")
        self.port_n += 1
        db_query("TRUNCATE orders RESTART IDENTITY")
        Pricing.ensure(mode == "record")
        b = self.boundary(mode, out, rec_dir)
        env = {"PATH": os.environ["PATH"], "HOME": HOME, "LANG": "C.UTF-8", "PYTHONDONTWRITEBYTECODE": "1",
               "LISTEN": f"127.0.0.1:{P_SERVICE}",
               "DATABASE_URL": "postgresql://bench@127.0.0.1:5432/bench?sslmode=disable",
               "DOWNSTREAM_URL": f"http://127.0.0.1:{P_DOWN_PROXY}", "LD_PRELOAD": f"{BIN}/libctl.so",
               "CTL_KEY": cfg["key"], "CTL_CLIENT_BASE": str(port_base), "CTL_CLIENT_N": str(cfg["clients"]),
               **self.ctl_env(mode, out, rec_dir)}
        if cfg["warehouse"] == "system":
            env["RC_WAREHOUSE"] = "system"
        env["RC_INFLIGHT_OUT"] = f"{out}/service-inflight.txt"
        s = start(["python3", f"{BIN}/service.py"], env, f"{out}/service.log")
        try:
            wait_listen(P_SERVICE, s, timeout=60)
            r = subprocess.run([f"{BIN}/boundary", "load", "-requests", self.reqfile,
                                "-target", f"http://127.0.0.1:{P_SERVICE}", "-clients", str(cfg["clients"]),
                                "-port-base", str(port_base), "-out", f"{out}/responses.jsonl"],
                               capture_output=True, text=True, check=True)
            load = json.loads(r.stdout)
            real_downstream_listening = listening(P_PRICING)
        finally:
            stop(s)
            stop(b)
            wait_closed(P_SERVICE)
        rows = db_rows()
        with open(f"{out}/rows.json", "w") as f:
            json.dump(rows, f)
        with open(f"{out}/responses.jsonl") as f:
            resps = analysis.load_responses(f)
        service_in_flight = None
        if os.path.exists(env["RC_INFLIGHT_OUT"]):
            with open(env["RC_INFLIGHT_OUT"]) as f:
                service_in_flight = int(f.read())
        run = {"job": "load", "build": "py", "arm": arm, "mode": mode, "rec": rec, "name": name,
               "key": cfg["key"], "clients": cfg["clients"], "warehouse": cfg["warehouse"], "port_base": port_base,
               "load": load, "in_flight": analysis.max_in_flight([(v[3], v[4]) for v in resps.values()]),
               "service_in_flight": service_in_flight, **analysis.answered(self.kinds, resps),
               "rows": len(rows), "expected_rows": sum(1 for k in self.kinds.values() if k == "create"),
               "ctl": read_stats(f"{out}/ctl.stats"), "real_downstream_listening": real_downstream_listening,
               "rec_sha_before": sha_before}
        if mode == "replay":
            run["unread"] = unread(rec_dir, run["ctl"])
            rec_resps, rec_rows = self.recorded(rec)
            run["comparison"] = analysis.compare_replay(self.kinds, rec_resps, resps, rec_rows, rows)
        self.finish(run, out, rec_dir)

    def startup(self, nrec, nrep):
        """Job 1, the arms interleaved (analysis.startup_schedule)."""
        sched = analysis.startup_schedule(STARTUP_ARMS, nrec, nrep)
        per_round = len(sched) // nrec
        for n, (arm, mode, rec, name) in enumerate(sched, 1):
            self.startup_run(arm, mode, rec, name)
            if n % per_round == 0:
                log(f"startup round {n // per_round} of {nrec}: {len(STARTUP_ARMS)} recordings, "
                    f"{len(STARTUP_ARMS) * nrep} replays")

    def series(self, job, arms, nrec, nrep, fn):
        for arm in arms:
            recs = [f"{job}-{arm}-rec{i}" for i in range(nrec)]
            for rec in recs:
                fn(arm, "record", rec, rec)
            for i in range(nrec * nrep):
                fn(arm, "replay", recs[i % nrec], f"{job}-{arm}-rep{i}")
            log(f"{job} {arm}: {nrec} recordings, {nrec * nrep} replays")

    def run(self):
        p = self.p
        self.startup(p["startup_recs"], p["startup_replays"])
        self.series("load", list(LOAD_ARMS), p["load_recs"], p["load_replays"], self.load_run)
        Pricing.ensure(False)
        with tarfile.open(f"{self.out}/recordings.tar.gz", "w:gz") as t:
            for r in self.runs:
                if r["mode"] == "record":
                    t.add(f"{WORK}/{r['rec']}", arcname=r["rec"], filter=anonymous)


def anonymous(info):
    """A tar member with no owner: the VM's user is named after the host's."""
    info.uid = info.gid = 0
    info.uname = info.gname = ""
    return info


# ---------------------------------------------------------------- versions

def sh(cmd):
    """Run a command; the home directory is written as ~ in what is kept."""
    r = subprocess.run(cmd, shell=True, capture_output=True, text=True)
    return f"$ {cmd}\n{r.stdout}{r.stderr}[exit {r.returncode}]\n".replace(HOME, "~")


def versions(out):
    cmds = ["uname -a", "date +%z", "grep PRETTY_NAME /etc/os-release", "nproc", "free -m | head -2",
            "go version", "python3 --version", "python3 -c 'import psycopg2; print(\"psycopg2\", psycopg2.__version__)'",
            "psql --version", "psql -h 127.0.0.1 -U bench bench -tAc 'SELECT version()'",
            "ldd --version | head -1", "gcc --version | head -1", f"cd {BIN} && file service-go",
            f"cat {BIN}/service-go.goff"]
    with open(f"{out}/versions.txt", "w") as f:
        for c in cmds:
            f.write(sh(c))
        # The guest's own upgrades: masked by vm/provision.sh, which also
        # finishes one left unconfigured and notes it in ~/rc/provision-notes.txt.
        f.write(sh("systemctl is-enabled " + " ".join(analysis.UPGRADE_UNITS)))
        f.write(sh("cat ~/rc/provision-notes.txt 2>/dev/null || echo 'no notes'"))
        logs = [subprocess.run(["sudo", "-n", "cat", p], capture_output=True, text=True).stdout
                for p in ("/var/log/unattended-upgrades/unattended-upgrades.log", "/var/log/apt/history.log")]
        f.write("unattended upgrades in this guest (UTC start, packages planned, of them installed;"
                " fewer installed is an upgrade cut short):\n")
        for start, planned, installed in analysis.unattended_upgrades(*logs):
            f.write(f"{start} {planned} {installed}\n")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", required=True)
    ap.add_argument("--quick", action="store_true")
    a = ap.parse_args()
    os.makedirs(a.out, exist_ok=True)
    zones = analysis.zone_problems(os.path.realpath("/etc/localtime"), db_query("SHOW timezone")[0][0])
    if zones:
        raise RuntimeError("; ".join(zones) + " (vm/provision.sh sets both)")
    pg = subprocess.run(["pgrep", "-l", analysis.PACKAGE_JOB_PATTERN], capture_output=True, text=True)
    jobs = analysis.package_jobs(pg.returncode, pg.stdout, pg.stderr)
    if jobs:
        raise RuntimeError("; ".join(jobs) + " (vm/provision.sh masks the guest's upgrade units)")
    fresh(WORK)
    versions(a.out)
    b = Bench(a.out, a.quick)
    before = guest_state()
    log("guest at start:", json.dumps(before))
    try:
        b.run()
    except Exception as e:
        changed = analysis.guest_changes(before, guest_state())
        if changed:
            raise RuntimeError("; ".join(changed)) from e
        raise
    finally:
        Pricing.ensure(False)
    after = guest_state()
    log("guest at end:", json.dumps(after))
    changed = analysis.guest_changes(before, after)
    if changed:
        raise RuntimeError("; ".join(changed))
    summary, failures = analysis.evaluate(b.runs)
    summary["parameters"] = b.p
    with open(f"{a.out}/failures.json", "w") as f:
        json.dump(failures, f, indent=1)
    b.runs_fh.close()
    subprocess.run(analysis.GZIP_RUNS + [f"{a.out}/runs.jsonl"], check=True)
    # Written last: run.sh takes its presence as the sign the bench finished.
    with open(f"{a.out}/summary.json", "w") as f:
        json.dump(summary, f, indent=1)
    if failures:
        log(f"CHECKS FAILED ({len(failures)}):", *failures[:20])
        sys.exit(1)
    log("all checks passed")


if __name__ == "__main__":
    try:
        main()
    except Exception:
        traceback.print_exc()
        log("BENCH FAILED: no summary.json")
        sys.exit(7)
