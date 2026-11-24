#!/usr/bin/env python3
"""Runs inside the VM: every method, every build, every client count.

    python3 bench.py --out DIR [--quick]

Writes into DIR: versions.txt, runs.jsonl (one line per run), probes/,
nondeterminism.json, canaries.json, examples/, summary.json, summary.md.

Two kinds of run, kept apart:
- timing: a warm-up of TIMING_WARMUP requests that is not timed, then
  TIMING_N timed requests; every method in every repetition, the order of
  methods rotated from one repetition to the next, each block started by an
  untimed run, and the controls' diagnostic trace off;
- identity: the fixed 1,000 requests, recorded REPS times and replayed
  REPLAYS times, replay i against recording i % REPS, with the trace on.

Exits non-zero if a check that gives the numbers their meaning fails: the
subject is not non-deterministic without controls, a replay reached the real
downstream service, a canary's field was not new in every create (or was so
in an ordinary replay too, so the canary could not tell), a control replay
read a real clock or real random bytes, a load had an error, or the database
did not end with one row per create request.
"""

import argparse
import base64
import collections
import hashlib
import io
import json
import os
import random
import shutil
import signal
import statistics
import struct
import subprocess
import sys
import time

import psycopg2

HOME = os.path.expanduser("~")
BIN = f"{HOME}/rr/bin"
WORK = f"{HOME}/rr/work"
RUNSC = f"{BIN}/gvisor/runsc"
RUNSC_ROOT = "/run/rr-runsc"
DSN = "host=127.0.0.1 port=5432 dbname=bench user=bench"
P_SERVICE, P_INBOUND, P_DOWN_PROXY, P_PRICING, P_PG_PROXY = 8081, 8080, 9100, 9000, 5433

BUILDS = ["py", "go"]
STAT_NAMES = ["wall_reads", "wall_replayed", "wall_real", "wall_exhausted", "random_calls", "random_replayed",
              "random_real", "random_exhausted", "other_clock_reads", "random_dev_opens", "at_random",
              "vdso_removed", "traps", "signals"]
# Fields the service generates from its own clock and random sources: what a
# noise filter in the style of Keploy would mask. Reported separately; the
# identical rate never excludes them.
MASK_FIELDS = {"created_at", "order_id", "warehouse"}
SOURCES = {
    "created_at": "service wall clock",
    "order_id": "service random bytes (identifier)",
    "warehouse": "service random generator (choice)",
    "quote_id": "downstream answer",
    "unit_cents": "downstream answer",
    "quoted_at": "downstream answer",
    "total_cents": "downstream answer",
    "seq": "database sequence (insert order)",
}

TIMING_WARMUP, TIMING_N = 300, 2000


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
    """The downstream stand-in. Running for baseline and record runs, stopped for replays."""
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
            raise RuntimeError("pricing port open during replay")


# ---------------------------------------------------------------- database

def db_exec(sql):
    with psycopg2.connect(DSN) as c, c.cursor() as cur:
        cur.execute(sql)


def reset_db():
    db_exec("TRUNCATE orders RESTART IDENTITY")


def db_state():
    """Hash of the whole table in sequence order, every column, plus the sequence position."""
    out = {}
    with psycopg2.connect(DSN) as c, c.cursor() as cur:
        for name, cols in (("full", "*"), ("masked", "seq, customer, item, qty, quote_id, unit_cents, "
                                                     "total_cents, quoted_at")):
            buf = io.BytesIO()
            cur.copy_expert(f"COPY (SELECT {cols} FROM orders ORDER BY seq) TO STDOUT", buf)
            out[name] = hashlib.sha256(buf.getvalue()).hexdigest()
        cur.execute("SELECT last_value, is_called FROM orders_seq_seq")
        out["sequence"] = list(cur.fetchone())
        cur.execute("SELECT count(*) FROM orders")
        out["rows"] = cur.fetchone()[0]
    out["full"] = hashlib.sha256((out["full"] + json.dumps(out["sequence"])).encode()).hexdigest()
    return out


# ---------------------------------------------------------------- the subject

def requests_file(path, n, seed=20261124):
    """The fixed request mix: 70% create, 20% read recent orders, 10% read totals."""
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


def creates_in(path):
    return sum(1 for l in open(path) if json.loads(l)["method"] == "POST")


def service_cmd(build, method, mode, out, rec, canary, proxied, trace):
    env = {"PATH": os.environ["PATH"], "HOME": HOME, "LANG": "C.UTF-8", "PYTHONDONTWRITEBYTECODE": "1",
           "LISTEN": f"127.0.0.1:{P_SERVICE}",
           "DATABASE_URL": f"postgres://bench@127.0.0.1:{P_PG_PROXY if proxied else 5432}/bench?sslmode=disable",
           "DOWNSTREAM_URL": f"http://127.0.0.1:{P_DOWN_PROXY if proxied and canary != 'downstream' else P_PRICING}"}
    cmd = [f"{BIN}/service-go"] if build == "go" else ["python3", f"{BIN}/service.py"]
    if method.startswith("control"):
        env.update(CTL_MODE=mode, CTL_LOG=f"{rec if mode == 'replay' else out}/ctl.log", CTL_STATS=f"{out}/ctl.stats")
        if trace:  # the diagnostic trace costs a write per controlled read, so timing runs go without it
            env["CTL_TRACE"] = f"{out}/ctl.trace"
        if canary == "clock":
            env["CTL_CLOCK"] = "pass"
        if canary == "random":
            env["CTL_RANDOM"] = "pass"
        if canary == "atrandom":
            env["CTL_ATRANDOM"] = "pass"
        if build == "py":
            env["LD_PRELOAD"] = f"{BIN}/libctl.so"
        else:
            cmd = [f"{BIN}/tracer"] + (["--keep-vdso"] if canary == "vdso" else []) + ["--"] + cmd
    return cmd, env


def runsc_wrap(cmd, env, out):
    bundle = f"{out}/bundle"
    os.makedirs(bundle)
    spec = {
        "ociVersion": "1.0.0",
        "process": {"terminal": False, "user": {"uid": os.getuid(), "gid": os.getgid()}, "args": cmd,
                    "env": [f"{k}={v}" for k, v in env.items()], "cwd": "/tmp",
                    "capabilities": {k: [] for k in ("bounding", "effective", "inheritable", "permitted")},
                    "rlimits": [{"type": "RLIMIT_NOFILE", "hard": 65536, "soft": 65536}]},
        "root": {"path": "/", "readonly": True},
        "hostname": "runsc",
        "mounts": [{"destination": "/proc", "type": "proc", "source": "proc"},
                   {"destination": "/dev", "type": "tmpfs", "source": "tmpfs", "options": ["nosuid", "mode=755"]},
                   {"destination": "/sys", "type": "sysfs", "source": "sysfs", "options": ["ro", "nosuid", "noexec"]},
                   {"destination": "/tmp", "type": "tmpfs", "source": "tmpfs"}],
        "linux": {"namespaces": [{"type": t} for t in ("pid", "ipc", "uts", "mount")]},
    }
    with open(f"{bundle}/config.json", "w") as f:
        json.dump(spec, f)
    cid = f"rr-{os.getpid()}-{time.monotonic_ns()}"
    return ["sudo", RUNSC, f"--root={RUNSC_ROOT}"] + RUNSC_FLAGS + ["run", "-bundle", bundle, cid], cid


RUNSC_FLAGS = ["--platform=systrap", "--network=host", "--ignore-cgroups"]

# Each canary lets one real source through; the response fields that source produces.
CANARY_FIELDS = {"clock": ["created_at"], "random": ["order_id"], "vdso": ["created_at", "order_id"],
                 "downstream": ["quote_id"]}


def load_requests_from_recording(rec, path, order):
    entries = [json.loads(l) for l in open(f"{rec}/inbound.jsonl")]
    entries.sort(key=lambda e: e["n"] if order == "arrival" else int(e["idx"]))
    with open(path, "w") as f:
        for e in entries:
            f.write(json.dumps({"idx": int(e["idx"]), "method": e["method"], "path": e["path"],
                                "body": e["req"] or ""}) + "\n")


def read_stats(path):
    if not os.path.exists(path):
        return None
    with open(path, "rb") as f:
        vals = struct.unpack("<16Q", f.read(128))
    return dict(zip(STAT_NAMES, vals))


def one_run(build, method, mode, clients, out, reqfile=None, rec=None, order="idx", canary=None, warmup=0,
            direct=False, trace=True):
    """One service lifetime: reset the database, start everything, send the load, stop, hash."""
    os.makedirs(out, exist_ok=True)
    t_start = time.time()
    reset_db()
    proxied = method in ("boundary", "control", "control-serial")
    Pricing.ensure(mode != "replay" or canary == "downstream")
    procs = []
    try:
        if proxied:
            if mode == "record":
                bcmd = [f"{BIN}/boundary", "record", "-dir", out] + (["-serialize"] if method == "control-serial" else [])
            else:
                bcmd = [f"{BIN}/boundary", "replay", "-rec", rec, "-out", out]
            b = start(bcmd, {"PATH": os.environ["PATH"]}, f"{out}/boundary.log")
            procs.append(("boundary", b))
            for p in ((P_INBOUND,) if mode == "record" else ()) + (P_DOWN_PROXY, P_PG_PROXY):
                wait_listen(p, b)
        cmd, env = service_cmd(build, method, mode, out, rec, canary, proxied, trace)
        cid = None
        if method == "runsc":
            cmd, cid = runsc_wrap(cmd, env, out)
            env = {"PATH": os.environ["PATH"]}
        s = start(cmd, env, f"{out}/service.log")
        procs.insert(0, ("service", s))
        wait_listen(P_SERVICE, s, timeout=60)
        if mode == "replay":
            load_requests_from_recording(rec, f"{out}/requests.jsonl", order)
            reqfile = f"{out}/requests.jsonl"
        # direct: send the load straight to the service even when recording (terminate probe only)
        target = P_INBOUND if proxied and mode == "record" and not direct else P_SERVICE
        r = subprocess.run([f"{BIN}/boundary", "load", "-requests", reqfile, "-target", f"http://127.0.0.1:{target}",
                            "-clients", str(clients), "-warmup", str(warmup), "-out", f"{out}/responses.jsonl"],
                           capture_output=True, text=True, check=True)
        load = json.loads(r.stdout)
        expected_rows = creates_in(reqfile)
        real_downstream_listening = listening(P_PRICING)
    finally:
        for name, p in procs:
            if name == "service" and cid:
                subprocess.run(["sudo", RUNSC, f"--root={RUNSC_ROOT}", "kill", cid, "TERM"], capture_output=True)
                try:
                    p.wait(20)
                except subprocess.TimeoutExpired:
                    p.kill()
                subprocess.run(["sudo", RUNSC, f"--root={RUNSC_ROOT}", "delete", "-force", cid], capture_output=True)
            else:
                stop(p)
        wait_closed(P_SERVICE)
    if mode == "replay" and canary != "downstream" and (real_downstream_listening or listening(P_PRICING)):
        raise RuntimeError("the real downstream service was listening during a replay")
    return {"build": build, "method": method, "mode": mode, "clients": clients, "order": order, "canary": canary,
            "t_start": t_start, "t_end": time.time(), "trace_on": trace and method.startswith("control"),
            "load": load, "db": db_state(), "expected_rows": expected_rows,
            "ctl": read_stats(f"{out}/ctl.stats"), "real_downstream_listening": real_downstream_listening}


# ---------------------------------------------------------------- comparison

def responses(path):
    out = {}
    for l in open(path):
        e = json.loads(l)
        out[int(e["idx"])] = (e["status"], base64.b64decode(e.get("body") or e.get("resp") or ""))
    return out


def recorded_responses(rec):
    out = {}
    for l in open(f"{rec}/inbound.jsonl"):
        e = json.loads(l)
        out[int(e["idx"])] = (e["status"], base64.b64decode(e["resp"] or ""))
    return out


def field_values(ref):
    vals = collections.defaultdict(set)
    for status, body in ref.values():
        try:
            j = json.loads(body)
        except ValueError:
            continue
        if isinstance(j, dict) and "order_id" in j:
            for k, v in j.items():
                vals[k].add(json.dumps(v))
    return vals


def kind(recorded_values, v):
    # A field with few distinct values (warehouse has 5) would always look
    # 'reordered', so it is only reported as changed.
    if len(recorded_values) < 50:
        return "changed"
    return "reordered" if json.dumps(v) in recorded_values else "new"


def diff_classes(a, b, ref_vals):
    """Which fields differ between two bodies, each tagged 'reordered' when the replayed
    value occurs somewhere in the recording and 'new' when it does not."""
    try:
        ja, jb = json.loads(a), json.loads(b)
    except ValueError:
        return {"body:unparseable"}
    if isinstance(ja, dict) and isinstance(jb, dict):
        keys = {k for k in set(ja) | set(jb) if ja.get(k) != jb.get(k)}
        if "order_id" in ja:
            return {f"{k}:{kind(ref_vals[k], jb.get(k))}" for k in keys}
        return {f"stats.{k}" for k in keys}
    if isinstance(ja, list) and isinstance(jb, list):
        keys = set()
        if len(ja) != len(jb):
            keys.add("recent.length")
        for x, y in zip(ja, jb):
            keys |= {f"recent.{k}" for k in set(x) | set(y) if x.get(k) != y.get(k)}
        return keys
    return {"body:shape"}


def masked(body):
    try:
        j = json.loads(body)
    except ValueError:
        return body
    strip = lambda d: {k: v for k, v in d.items() if k not in MASK_FIELDS}
    if isinstance(j, dict):
        j = strip(j)
    elif isinstance(j, list):
        j = [strip(x) for x in j]
    return json.dumps(j, sort_keys=True).encode()


def warehouse(body):
    try:
        j = json.loads(body)
    except ValueError:
        return None
    return j.get("warehouse") if isinstance(j, dict) and "order_id" in j else None


def compare(ref, ref_db, got, got_db, ref_vals):
    classes = collections.Counter()
    ndiff = nmasked = 0
    examples = []
    # creates whose warehouse is the recorded one; chance is 1 in 5
    wh_same = sum(1 for idx, (st, body) in ref.items()
                  if warehouse(body) is not None and warehouse(body) == warehouse(got.get(idx, (None, b""))[1]))
    for idx, (st, body) in ref.items():
        gst, gbody = got.get(idx, (None, b""))
        if (st, body) == (gst, gbody):
            continue
        ndiff += 1
        if st != gst:
            cl = {f"status:{st}->{gst}"}
        else:
            cl = diff_classes(body, gbody, ref_vals)
        classes.update(cl)
        if (st, masked(body)) != (gst, masked(gbody)):
            nmasked += 1
        if len(examples) < 3:
            examples.append({"idx": idx, "recorded": body.decode(errors="replace"),
                             "replayed": gbody.decode(errors="replace"), "classes": sorted(cl)})
    db_same = ref_db["full"] == got_db["full"]
    if not db_same:
        classes["database content"] += 1
    db_masked_same = ref_db["masked"] == got_db["masked"]
    return {"differing_requests": ndiff, "identical": ndiff == 0 and db_same,
            "identical_masked": nmasked == 0 and db_masked_same, "db_identical": db_same,
            "warehouse_same": wh_same, "classes": dict(classes), "examples": examples}


def pg_messages(path, direction):
    c = collections.Counter()
    for l in open(path):
        e = json.loads(l)
        if e["dir"] == direction:
            c[(e["type"], e["payload"])] += 1
    return c


def sym_diff_by_type(a, b):
    """Messages in one multiset and not the other, both ways, counted by message type."""
    out = collections.Counter()
    for (t, _), n in ((a - b) + (b - a)).items():
        out[t] += n
    return out


TEARDOWN = {"X"}  # Terminate, sent when a connection is closed


def outbound(rec, out):
    """What the replayed service sent outward, against the recording. Database
    traffic is split into the query traffic (everything the client sends but
    Terminate) and the teardown (Terminate); both comparisons are symmetric, so
    a replay that sends fewer messages does not count as identical."""
    match = collections.Counter(json.loads(l)["match"] for l in open(f"{out}/downstream.jsonl"))
    rc, oc = pg_messages(f"{rec}/pg.jsonl", "C"), pg_messages(f"{out}/pg.jsonl", "C")
    rs, os_ = pg_messages(f"{rec}/pg.jsonl", "S"), pg_messages(f"{out}/pg.jsonl", "S")
    client = sym_diff_by_type(oc, rc)
    server = sym_diff_by_type(os_, rs)
    count = lambda c, types: sum(n for (t, _), n in c.items() if t in types)
    return {"downstream": dict(match),
            "db_client_differing_by_type": dict(client),
            "db_query_traffic_identical": sum(n for t, n in client.items() if t not in TEARDOWN) == 0,
            # the startup packets: go sends the same five parameters in a varying order
            "db_startup_identical": client.get("startup", 0) == 0,
            "db_teardown_identical": sum(n for t, n in client.items() if t in TEARDOWN) == 0,
            "db_teardown_messages": {"recording": count(rc, TEARDOWN), "replay": count(oc, TEARDOWN)},
            "db_server_differing_by_type": dict(server)}


def trace_lines(path):
    if not os.path.exists(path):
        return None
    out = []
    for l in open(path):
        kind, ordinal, tid, call, n = l.split()
        out.append((kind, int(ordinal), call, int(n)))
    return out


def compare_trace(rec_trace, got_trace):
    """Position by position within each kind of read (W: wall clock, R: random
    bytes), since each kind is answered from its own stream in log order: was
    the read at the same position made by the same thread? Threads are numbered
    by their first controlled read, so one early change in that order renumbers
    every later read, and a thread serves a connection, not one request: a
    count below the number of reads shows that the interleaving differs, not
    which request got which value. The call names are not compared: the
    controls write one name per kind of read, so they match by construction."""
    if rec_trace is None or got_trace is None:
        return None
    res = {}
    for kind in ("W", "R"):
        a = [x for x in rec_trace if x[0] == kind]
        b = [x for x in got_trace if x[0] == kind]
        n = min(len(a), len(b))
        res[kind] = {"recorded": len(a), "replayed": len(b),
                     "same_thread": sum(a[i][1] == b[i][1] for i in range(n)),
                     "threads": len({x[1] for x in b}),
                     "calls": dict(collections.Counter(f"{x[2]}/{x[3]}" for x in b))}
    return res


# ---------------------------------------------------------------- phases

def stats3(xs):
    return {"median": statistics.median(xs), "min": min(xs), "max": max(xs), "n": len(xs)} if xs else None


class Bench:
    def __init__(self, out, quick):
        self.out, self.quick = out, quick
        self.n_req = 1000
        self.reps = 1 if quick else 5
        self.replays = 3 if quick else 100
        self.canary_reps = 1 if quick else 3
        self.atrandom_reps = 1 if quick else 5  # per recording
        self.t_warmup, self.t_n = (100, 400) if quick else (TIMING_WARMUP, TIMING_N)
        self.runs = open(f"{out}/runs.jsonl", "w")
        self.reqfile = f"{WORK}/requests.jsonl"
        requests_file(self.reqfile, self.n_req)
        self.treqfile = f"{WORK}/requests-timing.jsonl"
        requests_file(self.treqfile, self.t_warmup + self.t_n, seed=20261125)
        self.failures = []
        self.cell_rows = {}

    def check(self, row, where):
        """Checks every run must pass, whatever it is for."""
        load, ctl, canary = row["load"], row["ctl"], row.get("canary")
        if load["errors"]:
            self.failures.append(f"{where}: {load['errors']} load errors")
        if row["db"]["rows"] != row["expected_rows"]:
            self.failures.append(f"{where}: {row['db']['rows']} rows, expected {row['expected_rows']}")
        if ctl:
            if ctl["random_dev_opens"]:
                self.failures.append(f"{where}: /dev/(u)random opened {ctl['random_dev_opens']} times")
            if row["mode"] == "replay":
                if ctl["wall_real"] and canary != "clock":
                    self.failures.append(f"{where}: {ctl['wall_real']} real wall-clock reads in a control replay")
                if ctl["random_real"] and canary != "random":
                    self.failures.append(f"{where}: {ctl['random_real']} real random bytes in a control replay")

    def record_run(self, row, where):
        self.check(row, where)
        self.runs.write(json.dumps(row) + "\n")
        self.runs.flush()

    def warm_vm(self):
        """Untimed runs of both builds after provisioning, before anything is measured."""
        for build in BUILDS:
            d = f"{WORK}/warmup/{build}"
            shutil.rmtree(d, ignore_errors=True)
            row = one_run(build, "baseline", "plain", 16, d, self.treqfile)
            row.update(phase="warmup")
            self.record_run(row, f"warmup {build}")
        log("warm-up done")

    def timing(self):
        """Every method, each repetition in a rotated order. Record and replay of
        one method run back to back, the replay against the recording just made.
        Each block of one build and client count starts with an untimed plain
        run (phase 'block-start'), so no timed run is ever the first of its
        block. The diagnostic trace of the controls is off in every timing run."""
        combos = [(b, c) for b in BUILDS for c in (1, 16)]
        for rep in range(self.reps):
            for k in range(len(combos)):
                build, c = combos[(k + rep) % len(combos)]
                units = ["baseline", "runsc", "boundary", "control"] + (["control-serial"] if c == 16 else [])
                units = units[rep % len(units):] + units[:rep % len(units)]
                pad = f"{WORK}/timing/block-start"
                shutil.rmtree(pad, ignore_errors=True)
                row = one_run(build, "baseline", "plain", c, pad, self.treqfile, warmup=self.t_warmup)
                row.update(phase="block-start", rep=rep)
                self.record_run(row, f"timing {build}-c{c} rep{rep} block start")
                done = []
                for method in units:
                    base = f"{WORK}/timing/{build}-{method}-c{c}/rep{rep}"
                    shutil.rmtree(base, ignore_errors=True)
                    if method in ("baseline", "runsc"):
                        row = one_run(build, method, "plain", c, f"{base}/plain", self.treqfile, warmup=self.t_warmup)
                        row.update(phase="timing", rep=rep)
                        self.record_run(row, f"timing {build}-{method}-c{c} rep{rep}")
                        done.append(f"{method} {row['load']['rps']:.0f}")
                        continue
                    row = one_run(build, method, "record", c, f"{base}/rec", self.treqfile, warmup=self.t_warmup,
                                  trace=False)
                    row.update(phase="timing", rep=rep)
                    self.record_run(row, f"timing {build}-{method}-c{c} rep{rep} record")
                    rc, order = (1, "arrival") if method == "control-serial" else (c, "idx")
                    row2 = one_run(build, method, "replay", rc, f"{base}/replay", rec=f"{base}/rec", order=order,
                                   warmup=self.t_warmup, trace=False)
                    row2.update(phase="timing", rep=rep)
                    self.record_run(row2, f"timing {build}-{method}-c{c} rep{rep} replay")
                    done.append(f"{method} {row['load']['rps']:.0f}/{row2['load']['rps']:.0f}")
                    shutil.rmtree(base, ignore_errors=True)
                shutil.rmtree(f"{WORK}/timing/{build}-baseline-c{c}/rep{rep}", ignore_errors=True)
                shutil.rmtree(pad, ignore_errors=True)
                log(f"timing rep{rep} {build} c{c} rps:", ", ".join(done))

    def baseline(self):
        """Plain runs of the 1,000 requests, for the non-determinism check."""
        for build in BUILDS:
            for c in (1, 16):
                for rep in range(max(self.reps, 2)):
                    d = f"{WORK}/baseline/{build}/c{c}/rep{rep}"
                    shutil.rmtree(d, ignore_errors=True)
                    row = one_run(build, "baseline", "plain", c, d, self.reqfile)
                    row.update(phase="identity", rep=rep)
                    self.record_run(row, f"baseline {build} c{c} rep{rep}")
        log("baseline plain runs done")

    def nondeterminism(self):
        """Two plain runs of the same requests must differ in every generated field."""
        out = {}
        for build in BUILDS:
            a = responses(f"{WORK}/baseline/{build}/c1/rep0/responses.jsonl")
            b = responses(f"{WORK}/baseline/{build}/c1/rep1/responses.jsonl")
            fields = collections.Counter()
            ndiff = 0
            for idx in a:
                if a[idx] != b[idx]:
                    ndiff += 1
                    fields.update(k.split(":")[0] for k in diff_classes(a[idx][1], b[idx][1], collections.defaultdict(set)))
            out[build] = {"requests": len(a), "create_requests": creates_in(self.reqfile), "differing_requests": ndiff,
                          "differing_by_field": dict(fields)}
            for f in ("created_at", "order_id", "warehouse", "quote_id", "quoted_at", "unit_cents"):
                if fields[f] == 0:
                    self.failures.append(f"nondeterminism: {build} field {f} identical in two plain runs")
        with open(f"{self.out}/nondeterminism.json", "w") as f:
            json.dump(out, f, indent=1)
        log("nondeterminism", json.dumps(out))

    def cell(self, build, method, rec_clients, replay_clients, order):
        """Record self.reps times; replay i replays recording i % self.reps."""
        name = f"{build}-{method}-c{rec_clients}"
        refs = []
        for rep in range(self.reps):
            d = f"{WORK}/rec/{name}/rep{rep}"
            shutil.rmtree(d, ignore_errors=True)
            row = one_run(build, method, "record", rec_clients, d, self.reqfile)
            row.update(phase="identity", rep=rep, cell=name)
            # The proxy must hand the client exactly what it recorded.
            if responses(f"{d}/responses.jsonl") != recorded_responses(d):
                self.failures.append(f"{name} rep{rep}: inbound proxy changed a response")
            self.record_run(row, f"{name} record rep{rep}")
            with open(f"{d}/db.json", "w") as f:
                json.dump(row["db"], f)
            ref = recorded_responses(d)
            refs.append((d, ref, row["db"], field_values(ref), trace_lines(f"{d}/ctl.trace")))
        rows = []
        first_examples = None
        for i in range(self.replays):
            rec, ref, ref_db, ref_vals, ref_trace = refs[i % self.reps]
            d = f"{WORK}/replay/{name}/r{i:03d}"
            shutil.rmtree(d, ignore_errors=True)
            row = one_run(build, method, "replay", replay_clients, d, rec=rec, order=order)
            row.update(phase="identity", rep=i, cell=name, rec_clients=rec_clients, recording=i % self.reps)
            cmp_ = compare(ref, ref_db, responses(f"{d}/responses.jsonl"), row["db"], ref_vals)
            row["compare"] = {k: v for k, v in cmp_.items() if k != "examples"}
            row["outbound"] = outbound(rec, d)
            row["trace"] = compare_trace(ref_trace, trace_lines(f"{d}/ctl.trace"))
            if cmp_["examples"] and first_examples is None:
                first_examples = cmp_["examples"]
            self.record_run(row, f"{name} replay {i}")
            rows.append(row)
            if i >= 2:  # keep the first replays for inspection; the rest are summarised in runs.jsonl
                shutil.rmtree(d, ignore_errors=True)
        self.cell_rows[name] = rows
        ident = sum(r["compare"]["identical"] for r in rows)
        log(f"{name}: identical {ident}/{len(rows)} over {self.reps} recordings")
        os.makedirs(f"{self.out}/examples", exist_ok=True)
        with open(f"{self.out}/examples/{name}.json", "w") as f:
            json.dump({"cell": name, "first_differing_replay_examples": first_examples}, f, indent=1)

    def control_replay(self, build, kind, i, canary, recording=0):
        """One control replay of a 1-client control recording, compared with it."""
        rec = f"{WORK}/rec/{build}-control-c1/rep{recording}"
        ref, ref_db = recorded_responses(rec), json.loads(open(f"{rec}/db.json").read())
        d = f"{WORK}/{kind}/{build}-{canary}/rec{recording}-r{i}"
        shutil.rmtree(d, ignore_errors=True)
        row = one_run(build, "control", "replay", 1, d, rec=rec, canary=canary)
        cmp_ = compare(ref, ref_db, responses(f"{d}/responses.jsonl"), row["db"], field_values(ref))
        row.update(phase=kind, rep=i, cell=f"{build}-{kind}-{canary}", recording=recording,
                   compare={k: v for k, v in cmp_.items() if k != "examples"}, outbound=outbound(rec, d))
        return row, cmp_

    def canaries(self):
        """Negative controls: each one lets one real source through on purpose. A
        canary is caught when the field that source produces is new (absent from the
        recording) in every create request. An ordinary control replay differs for go
        anyway, so 'not identical' would prove nothing; the check is per field, and it
        only counts if no ordinary replay of the same cell has that field new in every
        create, which is checked too."""
        creates = creates_in(self.reqfile)
        res = []
        for build, canary in [(b, c) for c in CANARY_FIELDS for b in BUILDS if c != "vdso" or b == "go"]:
            fields = CANARY_FIELDS[canary]
            ordinary = self.cell_rows.get(f"{build}-control-c1", [])
            for f in fields:
                worst = max((r["compare"]["classes"].get(f"{f}:new", 0) for r in ordinary), default=None)
                if worst is None or worst >= creates:
                    self.failures.append(f"canary {build}/{canary}: an ordinary replay already has {f} new in "
                                         f"{worst} of {creates} creates, so the canary cannot tell")
            mine = []
            for i in range(self.canary_reps):
                row, cmp_ = self.control_replay(build, "canary", i, canary)
                new = {f: cmp_["classes"].get(f"{f}:new", 0) for f in fields}
                caught = all(n == creates for n in new.values())
                row["caught"] = caught
                self.record_run(row, f"canary {build}/{canary} {i}")
                mine.append({"build": build, "canary": canary, "rep": i, "caught": caught,
                             "fields_new_in_creates": new, "creates": creates, "classes": cmp_["classes"],
                             "ctl": row["ctl"]})
                if not caught:
                    self.failures.append(f"canary {build}/{canary} replay {i}: {new} of {creates} creates new; "
                                         "the real source did not show")
            res += mine
            log(f"canary {build}/{canary}: caught {sum(r['caught'] for r in mine)}/{len(mine)}, fields new in creates: "
                f"{[r['fields_new_in_creates'] for r in mine]}")
        with open(f"{self.out}/canaries.json", "w") as f:
            json.dump(res, f, indent=1)

    def atrandom(self):
        """Experiment, not a canary: go control replays with only the 16 AT_RANDOM
        bytes left real, atrandom_reps of every 1-client control recording. Whether
        the startup packets match is decided per recording, so each recording's
        result is set beside the ordinary replays of that same recording
        (summary.json, atrandom_experiment). Also reported: how many warehouse
        choices still match the recording."""
        for rec in range(self.reps):
            for i in range(self.atrandom_reps):
                row, cmp_ = self.control_replay("go", "experiment", i, "atrandom", recording=rec)
                self.record_run(row, f"experiment go/atrandom rec{rec} {i}")
                log(f"experiment go/atrandom rec{rec} {i}: warehouse same as recorded {cmp_['warehouse_same']}, "
                    f"startup packets same {row['outbound']['db_startup_identical']}")

    def run(self):
        t0 = time.time()
        self.warm_vm()
        self.timing()
        self.baseline()
        self.nondeterminism()
        cells = []
        for method in ("boundary", "control"):
            for build in BUILDS:
                for c in (1, 16):
                    cells.append((build, method, c, c, "idx"))
        for build in BUILDS:
            cells.append((build, "control-serial", 16, 1, "arrival"))
        for build, method, rc, pc, order in cells:
            self.cell(build, method, rc, pc, order)
        self.canaries()
        self.atrandom()
        # The first control recording per build at 1 client, for inspection,
        # owned by 0:0 with no names, so the archive carries no account names.
        subprocess.run(["tar", "-C", f"{WORK}/rec", "-czf", f"{self.out}/examples/recordings-control-c1.tar.gz",
                        "--owner=0", "--group=0", "--numeric-owner",
                        "--exclude=bundle", "py-control-c1/rep0", "go-control-c1/rep0"], check=True)
        log(f"all phases done in {time.time() - t0:.0f}s")


# ---------------------------------------------------------------- probes and versions

def sh(cmd):
    """Run a command; the home directory is written as ~ in what is kept."""
    r = subprocess.run(cmd, shell=True, capture_output=True, text=True)
    return f"$ {cmd}\n{r.stdout}{r.stderr}[exit {r.returncode}]\n".replace(HOME, "~")


def versions(out):
    cmds = ["uname -a", "grep PRETTY_NAME /etc/os-release", "nproc", "free -m | head -2",
            "grep -m1 -E 'CPU implementer' /proc/cpuinfo; grep -m1 'CPU part' /proc/cpuinfo",
            "go version", "python3 --version", "python3 -c 'import psycopg2; print(\"psycopg2\", psycopg2.__version__)'",
            "psql --version", "psql -h 127.0.0.1 -U bench bench -tAc 'SELECT version()'",
            "ldd --version | head -1", "gcc --version | head -1", f"{RUNSC} --version", "rr --version",
            f"cd {BIN} && file service-go"]
    with open(f"{out}/versions.txt", "w") as f:
        for c in cmds:
            f.write(sh(c))
        f.write(f"runsc flags used for every runsc run: {' '.join(RUNSC_FLAGS)}\n")


def terminate_probe(out, reps):
    """Why py recordings hold no Terminate (X) messages while py replays do: record
    py as usual, through the inbound proxy, which keeps its connections to the
    service open, and with the load sent straight to the service, which the load
    tool closes before the service is stopped. Count X in each, reps times per arm,
    the arms alternating."""
    d = f"{WORK}/probe-terminate"
    shutil.rmtree(d, ignore_errors=True)
    os.makedirs(d)
    reqs = f"{d}/requests.jsonl"
    requests_file(reqs, 50)
    res = {"what": f"py recorded {reps} times through the inbound proxy and {reps} times with the load sent "
                   "straight to the service, alternating; one entry per run"}
    for i in range(reps):
        for name, direct in (("through_inbound_proxy", False), ("load_straight_to_service", True)):
            r = f"{d}/{name}-{i}"
            one_run("py", "boundary", "record", 1, r, reqs, direct=direct)
            c = pg_messages(f"{r}/pg.jsonl", "C")
            res.setdefault(name, []).append({"connections": len({json.loads(l)["conn"] for l in open(f"{r}/pg.jsonl")}),
                                             "terminate_messages": sum(n for (t, _), n in c.items() if t == "X")})
    with open(f"{out}/probes/terminate.json", "w") as f:
        json.dump(res, f, indent=1)
    log("terminate probe", json.dumps(res))


def probes(out):
    """Whole-process recorders and the vDSO: what this machine allows, with the commands that showed it."""
    os.makedirs(f"{out}/probes", exist_ok=True)
    with open(f"{out}/probes/rr.txt", "w") as f:
        f.write(sh("cat /proc/sys/kernel/perf_event_paranoid"))
        f.write(sh("ls /sys/bus/event_source/devices/"))
        f.write(sh("cd /tmp && rr record /bin/true"))
        f.write(sh("cd /tmp && rr record --microarch 'Apple M2' /bin/true"))
        f.write(sh("sudo sysctl -q kernel.perf_event_paranoid=1 && cd /tmp && rr record --microarch 'Apple M2' /bin/true;"
                   " r=$?; sudo sysctl -q kernel.perf_event_paranoid=4; exit $r"))
    # vDSO: run the Go build under the tracer in record mode, with and without the vDSO,
    # counting every clock read the filter sees.
    res = {}
    for keep in (False, True):
        d = f"{WORK}/probe-vdso-{'kept' if keep else 'removed'}"
        shutil.rmtree(d, ignore_errors=True)
        os.makedirs(d)
        reset_db()
        Pricing.ensure(True)
        env = {"PATH": os.environ["PATH"], "LISTEN": f"127.0.0.1:{P_SERVICE}", "CTL_MODE": "record",
               "CTL_LOG": f"{d}/ctl.log", "CTL_STATS": f"{d}/ctl.stats"}
        cmd = [f"{BIN}/tracer", "--count-mono"] + (["--keep-vdso"] if keep else []) + ["--", f"{BIN}/service-go"]
        s = start(cmd, env, f"{d}/service.log")
        wait_listen(P_SERVICE, s)
        reqs = f"{d}/requests.jsonl"
        with open(reqs, "w") as f:
            for l in list(open(f"{WORK}/requests.jsonl"))[:100]:
                f.write(l)
        r = subprocess.run([f"{BIN}/boundary", "load", "-requests", reqs, "-target", f"http://127.0.0.1:{P_SERVICE}",
                            "-clients", "1", "-out", f"{d}/responses.jsonl"], capture_output=True, text=True, check=True)
        stop(s)
        wait_closed(P_SERVICE)
        res["vdso_kept" if keep else "vdso_removed"] = {"requests": 100, "ctl": read_stats(f"{d}/ctl.stats"),
                                                        "load": json.loads(r.stdout)}
    res["kernel_vdso_symbols"] = sh("python3 - <<'EOF'\n" + VDSO_SYMS + "EOF")
    with open(f"{out}/probes/vdso.json", "w") as f:
        json.dump(res, f, indent=1)
    # AT_RANDOM: does replaying the 16 bytes reproduce math/rand/v2 draws on one goroutine?
    d = f"{WORK}/probe-atrandom"
    shutil.rmtree(d, ignore_errors=True)
    os.makedirs(d)

    def draws(mode, extra=None):
        env = {"PATH": os.environ["PATH"], "CTL_MODE": mode, "CTL_LOG": f"{d}/ctl.log", **(extra or {})}
        return subprocess.run([f"{BIN}/tracer", "--", f"{BIN}/randprobe"], env=env, capture_output=True,
                              text=True, check=True).stdout.strip()
    ar = {"what": "32 draws of rand.IntN(5) on the main goroutine of a Go program under the tracer",
          "plain": [subprocess.run([f"{BIN}/randprobe"], capture_output=True, text=True, check=True).stdout.strip()
                    for _ in range(2)],
          "recorded": draws("record")}
    ar["replayed_with_at_random"] = [draws("replay") for _ in range(3)]
    ar["replayed_with_real_at_random"] = [draws("replay", {"CTL_ATRANDOM": "pass"}) for _ in range(3)]
    with open(f"{out}/probes/atrandom.json", "w") as f:
        json.dump(ar, f, indent=1)


VDSO_SYMS = r'''
import ctypes, re
# Read this process's vDSO image and list the symbols it exports.
maps = open("/proc/self/maps").read()
m = re.search(r"^([0-9a-f]+)-([0-9a-f]+) .*\[vdso\]$", maps, re.M)
lo, hi = int(m.group(1), 16), int(m.group(2), 16)
img = ctypes.string_at(lo, hi - lo)
print(sorted(set(re.findall(rb"__kernel_[a-z_]+", img))))
'''


# ---------------------------------------------------------------- summary

def summarize(out, quick):
    rows = [json.loads(l) for l in open(f"{out}/runs.jsonl")]
    S = {"quick": quick, "timing": {}, "replay": {}, "atrandom_experiment": None}

    def key(r):
        return f"{r['build']}|{r['method']}|c{r['clients']}|{r['mode']}"

    groups = collections.defaultdict(list)
    for r in rows:
        if r.get("phase") == "timing":
            groups[key(r)].append(r)
    for k, rs in sorted(groups.items()):
        S["timing"][k] = {"rps": stats3([r["load"]["rps"] for r in rs]),
                          "p99_ms": stats3([r["load"]["p99_ms"] for r in rs]),
                          "max_ms": stats3([r["load"]["max_ms"] for r in rs]),
                          "timed_requests": rs[0]["load"]["requests"], "warmup": rs[0]["load"]["warmup"],
                          "errors": sum(r["load"]["errors"] for r in rs)}
    cells = collections.defaultdict(list)
    for r in rows:
        if r.get("phase") == "identity" and r["mode"] == "replay":
            cells[r["cell"]].append(r)
    for cell, rs in cells.items():
        src = collections.defaultdict(lambda: [0, 0])
        for r in rs:
            for cl, n in r["compare"]["classes"].items():
                src[cl][0] += 1
                src[cl][1] += n
        down = collections.Counter()
        for r in rs:
            down.update(r["outbound"]["downstream"])
        ctl = {}
        if rs[0]["ctl"]:
            for f in STAT_NAMES:
                ctl[f] = {"min": min(r["ctl"][f] for r in rs), "max": max(r["ctl"][f] for r in rs)}
        trace = None
        if rs[0].get("trace"):
            trace = {}
            for kind in ("W", "R"):
                t = [r["trace"][kind] for r in rs]
                trace[kind] = {f: stats3([x[f] for x in t]) for f in ("recorded", "replayed", "same_thread", "threads")}
                trace[kind]["calls_in_first_replay"] = t[0]["calls"]
        by_rec = collections.Counter(r["recording"] for r in rs)
        ident_by_rec = collections.Counter(r["recording"] for r in rs if r["compare"]["identical"])
        S["replay"][cell] = {
            "replays": len(rs), "replay_clients": rs[0]["clients"], "order": rs[0]["order"],
            "recordings": {str(k): {"replays": by_rec[k], "identical": ident_by_rec[k]} for k in sorted(by_rec)},
            "identical": sum(r["compare"]["identical"] for r in rs),
            "identical_masked": sum(r["compare"]["identical_masked"] for r in rs),
            "db_identical": sum(r["compare"]["db_identical"] for r in rs),
            "differing_requests": stats3([r["compare"]["differing_requests"] for r in rs]),
            "warehouse_same": stats3([r["compare"]["warehouse_same"] for r in rs]),
            # requests affected per replay: the mean alone hides a skewed spread
            "sources": {k: {"replays": v[0], "requests": v[1],
                            "per_replay": stats3([r["compare"]["classes"].get(k, 0) for r in rs])}
                        for k, v in sorted(src.items())},
            "downstream_matches": dict(down),
            "replays_with_db_query_traffic_identical": sum(r["outbound"]["db_query_traffic_identical"] for r in rs),
            "replays_with_db_teardown_identical": sum(r["outbound"]["db_teardown_identical"] for r in rs),
            "replays_with_db_startup_identical": sum(r["outbound"]["db_startup_identical"] for r in rs),
            "db_teardown_messages_recording": collections.Counter(r["outbound"]["db_teardown_messages"]["recording"] for r in rs),
            "db_teardown_messages_replay": collections.Counter(r["outbound"]["db_teardown_messages"]["replay"] for r in rs),
            "db_client_message_types_differing": dict(collections.Counter(
                t for r in rs for t in r["outbound"]["db_client_differing_by_type"])),
            "db_server_message_types_differing": dict(collections.Counter(
                t for r in rs for t in r["outbound"]["db_server_differing_by_type"])),
            "ctl": ctl, "trace": trace,
        }
    # baseline: how often a plain re-run matches the first plain run
    for build in BUILDS:
        for c in (1, 16):
            rs = [r for r in rows if r.get("phase") == "identity" and r["method"] == "baseline"
                  and r["build"] == build and r["clients"] == c]
            ref = responses(f"{WORK}/baseline/{build}/c{c}/rep0/responses.jsonl")
            same = 0
            for r in rs[1:]:
                got = responses(f"{WORK}/baseline/{build}/c{c}/rep{r['rep']}/responses.jsonl")
                same += got == ref and r["db"]["full"] == rs[0]["db"]["full"]
            S["replay"][f"{build}-baseline-c{c}"] = {"replays": len(rs) - 1, "identical": same,
                                                     "note": "plain re-runs compared with the first plain run"}
    ar = [r for r in rows if r.get("cell") == "go-experiment-atrandom"]
    if ar:
        # Whether the startup packets match is decided per recording, so each
        # recording's experiment replays are set beside its ordinary replays. If
        # AT_RANDOM made no difference, all n experiment replays would mismatch with
        # probability (1 - p)^n, p the ordinary match rate of that recording; when
        # that is 0.05 or more, the recording cannot tell the two cases apart.
        ordinary = [r for r in rows if r.get("phase") == "identity" and r["mode"] == "replay"
                    and r.get("cell") == "go-control-c1"]
        per_rec = {}
        for rec in sorted({r["recording"] for r in ar}):
            e = [r for r in ar if r["recording"] == rec]
            o = [r for r in ordinary if r["recording"] == rec]
            o_same = sum(r["outbound"]["db_startup_identical"] for r in o)
            p_all_miss = (1 - o_same / len(o)) ** len(e) if o else None
            per_rec[str(rec)] = {
                "ordinary": {"replays": len(o), "startup_identical": o_same},
                "experiment": {"replays": len(e),
                               "startup_identical": sum(r["outbound"]["db_startup_identical"] for r in e)},
                "chance_all_mismatch_if_no_effect": p_all_miss,
                "can_tell": p_all_miss is not None and p_all_miss < 0.05,
                "warehouse_same": stats3([r["compare"]["warehouse_same"] for r in e])}
        S["atrandom_experiment"] = {
            "replays": len(ar), "warehouse_same": stats3([r["compare"]["warehouse_same"] for r in ar]),
            "replays_with_db_startup_identical": sum(r["outbound"]["db_startup_identical"] for r in ar),
            "per_recording": per_rec,
            "compare_with": "replay.go-control-c1: warehouse_same, replays_with_db_startup_identical"}
    can = collections.defaultdict(list)
    for r in rows:
        if r.get("phase") == "canary":
            can[f"{r['build']}/{r['canary']}"].append(r)
    S["canaries"] = {k: {"replays": len(rs), "caught": sum(r["caught"] for r in rs),
                         "fields": CANARY_FIELDS[rs[0]["canary"]]} for k, rs in can.items()}
    S["checks"] = {"runs": len(rows), "load_errors": sum(r["load"]["errors"] for r in rows),
                   "runs_with_unexpected_rows": sum(r["db"]["rows"] != r["expected_rows"] for r in rows),
                   "control_replays_with_real_wall_reads": sum(1 for r in rows if r["ctl"] and r["mode"] == "replay"
                                                               and r.get("canary") != "clock" and r["ctl"]["wall_real"]),
                   "control_replays_with_real_random_bytes": sum(1 for r in rows if r["ctl"] and r["mode"] == "replay"
                                                                 and r.get("canary") != "random" and r["ctl"]["random_real"])}
    with open(f"{out}/summary.json", "w") as f:
        json.dump(S, f, indent=1)
    with open(f"{out}/summary.md", "w") as f:
        f.write(render_md(S))


def fmt(s, digits=0):
    if not s:
        return "-"
    return f"{s['median']:.{digits}f} ({s['min']:.{digits}f}-{s['max']:.{digits}f})"


def render_md(S):
    T = S["timing"]
    t0 = next(iter(T.values()), {})
    lines = ["# Results", "",
             f"Timing: requests per second and 99th-percentile latency in ms, median (min-max) over the repetitions; "
             f"each run sends {t0.get('warmup')} untimed warm-up requests, then {t0.get('timed_requests')} timed ones. "
             "Identical: replays whose 1,000 response bodies and database content are byte-identical to the "
             "recording; replay i replays recording i mod the number of recordings.", ""]
    lines.append("| build | method | clients | rps | p99 ms | record rps | record p99 ms | replay rps | replay p99 ms | identical | identical if service-generated fields were masked |")
    lines.append("|---|---|---|---|---|---|---|---|---|---|---|")
    for build in BUILDS:
        for method in ("baseline", "runsc", "boundary", "control", "control-serial"):
            for c in (1, 16):
                if method == "control-serial" and c == 1:
                    continue
                plain = T.get(f"{build}|{method}|c{c}|plain", {})
                rec = T.get(f"{build}|{method}|c{c}|record", {})
                cellname = f"{build}-{method}-c{c}"
                rp = S["replay"].get(cellname, {})
                rpc = rp.get("replay_clients", c)
                rep = T.get(f"{build}|{method}|c{rpc}|replay", {})
                ident = f"{rp['identical']}/{rp['replays']}" if rp else "n/a"
                identm = f"{rp['identical_masked']}/{rp['replays']}" if rp.get("identical_masked") is not None else "n/a"
                lines.append(f"| {build} | {method} | {c} | {fmt(plain.get('rps'))} | {fmt(plain.get('p99_ms'), 2)} | "
                             f"{fmt(rec.get('rps'))} | {fmt(rec.get('p99_ms'), 2)} | {fmt(rep.get('rps'))} | "
                             f"{fmt(rep.get('p99_ms'), 2)} | {ident} | {identm} |")
    lines += ["", "## Sources of difference per replay cell", "",
              "Each entry: field:kind - replays in which it occurred / requests affected over all replays. "
              "'reordered' = the replayed value occurs in the recording but went to another request; "
              "'new' = the value does not occur in the recording at all.", ""]
    for cell, r in sorted(S["replay"].items()):
        if "sources" not in r:
            continue
        lines.append(f"### {cell} (replayed with {r['replay_clients']} client(s), order {r['order']}): identical {r['identical']}/{r['replays']}")
        lines.append("")
        for k, v in r["sources"].items():
            lines.append(f"- {k}: {v['replays']} replays, {v['requests']} requests; per replay {fmt(v['per_replay'])}")
        lines.append(f"- recordings replayed (recording: replays, identical): "
                     + ", ".join(f"{k}: {v['replays']}, {v['identical']}" for k, v in r["recordings"].items()))
        lines.append(f"- creates whose warehouse equals the recorded one, per replay: {fmt(r['warehouse_same'])}")
        lines.append(f"- downstream requests matched: {r['downstream_matches']}")
        lines.append(f"- replays whose database query traffic (all client messages but Terminate) matched the "
                     f"recording message for message, both ways: {r['replays_with_db_query_traffic_identical']}/{r['replays']}")
        lines.append(f"- replays whose connection teardown (Terminate messages) matched: "
                     f"{r['replays_with_db_teardown_identical']}/{r['replays']}; Terminate messages per recording "
                     f"{dict(r['db_teardown_messages_recording'])}, per replay {dict(r['db_teardown_messages_replay'])} "
                     "(count: replays)")
        lines.append(f"- replays whose database startup packets matched: {r['replays_with_db_startup_identical']}/{r['replays']}")
        lines.append(f"- database client message types that differed (type: replays): {r['db_client_message_types_differing']}")
        lines.append(f"- database server message types that differed (type: replays): {r['db_server_message_types_differing']}")
        if r.get("trace"):
            for kind, label in (("W", "wall-clock reads"), ("R", "random reads")):
                t = r["trace"][kind]
                lines.append(f"- {label}, position by position against the recording: recorded {fmt(t['recorded'])}, "
                             f"replayed {fmt(t['replayed'])}, same thread (numbered by first read) "
                             f"{fmt(t['same_thread'])}, threads {fmt(t['threads'])}; call/bytes in the first replay "
                             f"{t['calls_in_first_replay']}")
        if r["ctl"]:
            c = r["ctl"]
            lines.append(f"- control counters (min-max per replay): wall reads replayed {c['wall_replayed']['min']}-{c['wall_replayed']['max']}, "
                         f"wall reads real {c['wall_real']['min']}-{c['wall_real']['max']}, wall exhausted {c['wall_exhausted']['max']}, "
                         f"random bytes replayed {c['random_replayed']['min']}-{c['random_replayed']['max']}, random bytes real {c['random_real']['max']}, "
                         f"random exhausted {c['random_exhausted']['max']}, /dev/urandom opens {c['random_dev_opens']['max']}, "
                         f"other clock reads (real, preload only) {c['other_clock_reads']['min']}-{c['other_clock_reads']['max']}")
        lines.append("")
    A = S.get("atrandom_experiment")
    if A:
        lines += ["## Experiment: go control replays with the AT_RANDOM bytes left real", "",
                  f"{A['replays']} replays; warehouse equal to the recorded one per replay {fmt(A['warehouse_same'])}; "
                  f"startup packets matched in {A['replays_with_db_startup_identical']}/{A['replays']}.", "",
                  "| recording | ordinary replays, startup matched | experiment replays, startup matched | "
                  "chance all experiment replays mismatch if AT_RANDOM made no difference | can tell |",
                  "|---|---|---|---|---|"]
        for rec, v in A["per_recording"].items():
            p = v["chance_all_mismatch_if_no_effect"]
            lines.append(f"| {rec} | {v['ordinary']['startup_identical']}/{v['ordinary']['replays']} | "
                         f"{v['experiment']['startup_identical']}/{v['experiment']['replays']} | "
                         f"{'-' if p is None else f'{p:.3f}'} | {'yes' if v['can_tell'] else 'no'} |")
        lines.append("")
    return "\n".join(lines) + "\n"


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", required=True)
    ap.add_argument("--quick", action="store_true")
    ap.add_argument("--summarize-only", action="store_true")
    a = ap.parse_args()
    os.makedirs(a.out, exist_ok=True)
    os.makedirs(WORK, exist_ok=True)
    if a.summarize_only:
        summarize(a.out, a.quick)
        return
    subprocess.run(["sudo", "mkdir", "-p", RUNSC_ROOT], check=True)
    versions(a.out)
    b = Bench(a.out, a.quick)
    try:
        probes(a.out)
        terminate_probe(a.out, 1 if a.quick else 5)
        b.run()
    finally:
        Pricing.ensure(False)
    summarize(a.out, a.quick)
    with open(f"{a.out}/failures.json", "w") as f:
        json.dump(b.failures, f, indent=1)
    if b.failures:
        log("CHECKS FAILED:", *b.failures)
        sys.exit(1)
    log("all checks passed")


if __name__ == "__main__":
    main()
