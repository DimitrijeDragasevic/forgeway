#!/usr/bin/env python3
"""Runs inside the VM: every method, every build, every client count.

    python3 bench.py --out DIR [--quick]

Writes into DIR: versions.txt, runs.jsonl (one line per run), probes/,
nondeterminism.json, canaries.json, examples/, summary.json, summary.md.
Exits non-zero if a check that gives the numbers their meaning fails: the
subject is not non-deterministic without controls, a replay reached the real
downstream service, or a negative control did not show up as a difference.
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

log_fh = None


def log(*a):
    msg = time.strftime("%H:%M:%S ") + " ".join(str(x) for x in a)
    print(msg, flush=True)
    if log_fh:
        log_fh.write(msg + "\n")
        log_fh.flush()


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

def requests_file(path, n):
    """The fixed request mix: 70% create, 20% read recent orders, 10% read totals."""
    rnd = random.Random(20261124)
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


def service_cmd(build, method, mode, out, rec, canary, proxied):
    env = {"PATH": os.environ["PATH"], "HOME": HOME, "LANG": "C.UTF-8", "PYTHONDONTWRITEBYTECODE": "1",
           "LISTEN": f"127.0.0.1:{P_SERVICE}",
           "DATABASE_URL": f"postgres://bench@127.0.0.1:{P_PG_PROXY if proxied else 5432}/bench?sslmode=disable",
           "DOWNSTREAM_URL": f"http://127.0.0.1:{P_DOWN_PROXY if proxied and canary != 'downstream' else P_PRICING}"}
    cmd = [f"{BIN}/service-go"] if build == "go" else ["python3", f"{BIN}/service.py"]
    if method.startswith("control"):
        env.update(CTL_MODE=mode, CTL_LOG=f"{rec if mode == 'replay' else out}/ctl.log", CTL_STATS=f"{out}/ctl.stats")
        if canary == "clock":
            env["CTL_CLOCK"] = "pass"
        if canary == "random":
            env["CTL_RANDOM"] = "pass"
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
    return ["sudo", RUNSC, f"--root={RUNSC_ROOT}", "--network=host", "--ignore-cgroups", "run",
            "-bundle", bundle, cid], cid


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


def one_run(build, method, mode, clients, out, reqfile=None, rec=None, order="idx", canary=None):
    """One service lifetime: reset the database, start everything, send the load, stop, hash."""
    os.makedirs(out, exist_ok=True)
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
        cmd, env = service_cmd(build, method, mode, out, rec, canary, proxied)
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
        target = P_INBOUND if proxied and mode == "record" else P_SERVICE
        r = subprocess.run([f"{BIN}/boundary", "load", "-requests", reqfile, "-target", f"http://127.0.0.1:{target}",
                            "-clients", str(clients), "-out", f"{out}/responses.jsonl"],
                           capture_output=True, text=True, check=True)
        load = json.loads(r.stdout)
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
            "load": load, "db": db_state(), "ctl": read_stats(f"{out}/ctl.stats"),
            "real_downstream_listening": real_downstream_listening}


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


def compare(ref, ref_db, got, got_db, ref_vals):
    classes = collections.Counter()
    ndiff = nmasked = 0
    examples = []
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
            "classes": dict(classes), "examples": examples}


def pg_messages(path, direction):
    c = collections.Counter()
    for l in open(path):
        e = json.loads(l)
        if e["dir"] == direction:
            c[(e["type"], e["payload"])] += 1
    return c


def outbound(rec, out):
    """What the replayed service sent outward, against the recording."""
    match = collections.Counter(json.loads(l)["match"] for l in open(f"{out}/downstream.jsonl"))
    rc, oc = pg_messages(f"{rec}/pg.jsonl", "C"), pg_messages(f"{out}/pg.jsonl", "C")
    rs, os_ = pg_messages(f"{rec}/pg.jsonl", "S"), pg_messages(f"{out}/pg.jsonl", "S")
    server_types, client_types = collections.Counter(), collections.Counter()
    for (t, _), n in (os_ - rs).items():
        server_types[t] += n
    for (t, _), n in ((oc - rc) + (rc - oc)).items():
        client_types[t] += n
    return {"downstream": dict(match), "db_client_messages_not_in_recording": sum((oc - rc).values()),
            "db_client_messages_differing_by_type": dict(client_types),
            "db_client_messages_total": sum(oc.values()),
            "db_server_messages_not_in_recording_by_type": dict(server_types)}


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
        self.runs = open(f"{out}/runs.jsonl", "w")
        self.reqfile = f"{WORK}/requests.jsonl"
        requests_file(self.reqfile, self.n_req)
        self.failures = []

    def record_run(self, row):
        self.runs.write(json.dumps(row) + "\n")
        self.runs.flush()

    def baseline(self):
        res = {}
        for build in BUILDS:
            for c in (1, 16):
                rows = []
                for rep in range(max(self.reps, 2)):
                    d = f"{WORK}/baseline/{build}/c{c}/rep{rep}"
                    shutil.rmtree(d, ignore_errors=True)
                    row = one_run(build, "baseline", "plain", c, d, self.reqfile)
                    row["rep"] = rep
                    rows.append(row)
                    self.record_run(row)
                res[(build, c)] = rows
                log(f"baseline {build} c{c}: rps", [round(r["load"]["rps"]) for r in rows])
        return res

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
            posts = sum(1 for l in open(self.reqfile) if json.loads(l)["method"] == "POST")
            out[build] = {"requests": len(a), "create_requests": posts, "differing_requests": ndiff,
                          "differing_by_field": dict(fields)}
            for f in ("created_at", "order_id", "warehouse", "quote_id", "quoted_at", "unit_cents"):
                if fields[f] == 0:
                    self.failures.append(f"nondeterminism: {build} field {f} identical in two plain runs")
        with open(f"{self.out}/nondeterminism.json", "w") as f:
            json.dump(out, f, indent=1)
        log("nondeterminism", json.dumps(out))

    def runsc(self):
        for build in BUILDS:
            for c in (1, 16):
                for rep in range(self.reps):
                    d = f"{WORK}/runsc/{build}/c{c}/rep{rep}"
                    shutil.rmtree(d, ignore_errors=True)
                    row = one_run(build, "runsc", "plain", c, d, self.reqfile)
                    row["rep"] = rep
                    self.record_run(row)
                log(f"runsc {build} c{c}: rps {row['load']['rps']:.0f}")

    def cell(self, build, method, rec_clients, replay_clients, order):
        """Record self.reps times; replay the first recording self.replays times."""
        name = f"{build}-{method}-c{rec_clients}"
        recs = []
        for rep in range(self.reps):
            d = f"{WORK}/rec/{name}/rep{rep}"
            shutil.rmtree(d, ignore_errors=True)
            row = one_run(build, method, "record", rec_clients, d, self.reqfile)
            row["rep"] = rep
            row["cell"] = name
            # The proxy must hand the client exactly what it recorded.
            if responses(f"{d}/responses.jsonl") != recorded_responses(d):
                self.failures.append(f"{name} rep{rep}: inbound proxy changed a response")
            recs.append(row)
            self.record_run(row)
        rec = f"{WORK}/rec/{name}/rep0"
        ref, ref_db = recorded_responses(rec), recs[0]["db"]
        ref_vals = field_values(ref)
        rows = []
        first_examples = None
        for i in range(self.replays):
            d = f"{WORK}/replay/{name}/r{i:03d}"
            shutil.rmtree(d, ignore_errors=True)
            row = one_run(build, method, "replay", replay_clients, d, rec=rec, order=order)
            row.update(rep=i, cell=name, rec_clients=rec_clients)
            cmp_ = compare(ref, ref_db, responses(f"{d}/responses.jsonl"), row["db"], ref_vals)
            row["compare"] = {k: v for k, v in cmp_.items() if k != "examples"}
            row["outbound"] = outbound(rec, d)
            if cmp_["examples"] and first_examples is None:
                first_examples = cmp_["examples"]
            self.record_run(row)
            rows.append(row)
            if i >= 2:  # keep the first replays for inspection; the rest are summarised in runs.jsonl
                shutil.rmtree(d, ignore_errors=True)
        ident = sum(r["compare"]["identical"] for r in rows)
        log(f"{name}: record rps {statistics.median(r['load']['rps'] for r in recs):.0f}, "
            f"replay rps {statistics.median(r['load']['rps'] for r in rows):.0f}, identical {ident}/{len(rows)}")
        os.makedirs(f"{self.out}/examples", exist_ok=True)
        with open(f"{self.out}/examples/{name}.json", "w") as f:
            json.dump({"cell": name, "first_differing_replay_examples": first_examples}, f, indent=1)
        return recs, rows

    def canaries(self):
        """Negative controls: each one lets a real source through on purpose and must be caught."""
        res = []
        plan = [(b, "clock") for b in BUILDS] + [(b, "random") for b in BUILDS] + [("go", "vdso")] + \
               [(b, "downstream") for b in BUILDS]
        for build, canary in plan:
            rec = f"{WORK}/rec/{build}-control-c1/rep0"
            ref, ref_db = recorded_responses(rec), json.loads(open(f"{rec}/db.json").read())
            for i in range(self.canary_reps):
                d = f"{WORK}/canary/{build}-{canary}/r{i}"
                shutil.rmtree(d, ignore_errors=True)
                row = one_run(build, "control", "replay", 1, d, rec=rec, canary=canary)
                cmp_ = compare(ref, ref_db, responses(f"{d}/responses.jsonl"), row["db"], field_values(ref))
                row.update(rep=i, cell=f"{build}-canary-{canary}", compare={k: v for k, v in cmp_.items() if k != "examples"})
                self.record_run(row)
                res.append({"build": build, "canary": canary, "rep": i, "caught": not cmp_["identical"],
                            "classes": cmp_["classes"], "ctl": row["ctl"]})
                if cmp_["identical"]:
                    self.failures.append(f"canary {build}/{canary} replay {i} was identical: the check does not see it")
            log(f"canary {build}/{canary}: caught {sum(r['caught'] for r in res if r['build'] == build and r['canary'] == canary)}"
                f"/{self.canary_reps}")
        with open(f"{self.out}/canaries.json", "w") as f:
            json.dump(res, f, indent=1)

    def run(self):
        t0 = time.time()
        base = self.baseline()
        self.nondeterminism()
        self.runsc()
        cells = []
        for method in ("boundary", "control"):
            for build in BUILDS:
                for c in (1, 16):
                    cells.append((build, method, c, c, "idx"))
        for build in BUILDS:
            cells.append((build, "control-serial", 16, 1, "arrival"))
        results = {}
        for build, method, rc, pc, order in cells:
            recs, rows = self.cell(build, method, rc, pc, order)
            with open(f"{WORK}/rec/{build}-{method}-c{rc}/rep0/db.json", "w") as f:
                json.dump(recs[0]["db"], f)
            results[(build, method, rc)] = (recs, rows)
        self.canaries()
        # One recording per build as it was replayed, for inspection.
        subprocess.run(["tar", "-C", f"{WORK}/rec", "-czf", f"{self.out}/examples/recordings-control-c1.tar.gz",
                        "--exclude=bundle", "py-control-c1/rep0", "go-control-c1/rep0"], check=True)
        log(f"all phases done in {time.time() - t0:.0f}s")
        return base, results


# ---------------------------------------------------------------- probes and versions

def sh(cmd):
    r = subprocess.run(cmd, shell=True, capture_output=True, text=True)
    return f"$ {cmd}\n{r.stdout}{r.stderr}[exit {r.returncode}]\n"


def versions(out):
    cmds = ["uname -a", "grep PRETTY_NAME /etc/os-release", "nproc", "free -m | head -2",
            "grep -m1 -E 'CPU implementer' /proc/cpuinfo; grep -m1 'CPU part' /proc/cpuinfo",
            "go version", "python3 --version", "python3 -c 'import psycopg2; print(\"psycopg2\", psycopg2.__version__)'",
            "psql --version", "psql -h 127.0.0.1 -U bench bench -tAc 'SELECT version()'",
            "ldd --version | head -1", "gcc --version | head -1", f"{RUNSC} --version", "rr --version",
            f"file {BIN}/service-go"]
    with open(f"{out}/versions.txt", "w") as f:
        for c in cmds:
            f.write(sh(c))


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
    S = {"quick": quick, "timing": {}, "replay": {}, "sources": {}}

    def key(r):
        return f"{r['build']}|{r['method']}|c{r['clients']}|{r['mode']}"

    groups = collections.defaultdict(list)
    for r in rows:
        if r.get("canary"):
            continue
        groups[key(r)].append(r)
    for k, rs in sorted(groups.items()):
        S["timing"][k] = {"rps": stats3([r["load"]["rps"] for r in rs]),
                          "p99_ms": stats3([r["load"]["p99_ms"] for r in rs]),
                          "errors": sum(r["load"]["errors"] for r in rs)}
    cells = collections.defaultdict(list)
    for r in rows:
        if r["mode"] == "replay" and not r.get("canary"):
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
        S["replay"][cell] = {
            "replays": len(rs), "replay_clients": rs[0]["clients"], "order": rs[0]["order"],
            "identical": sum(r["compare"]["identical"] for r in rs),
            "identical_masked": sum(r["compare"]["identical_masked"] for r in rs),
            "db_identical": sum(r["compare"]["db_identical"] for r in rs),
            "differing_requests": stats3([r["compare"]["differing_requests"] for r in rs]),
            "sources": {k: {"replays": v[0], "requests": v[1]} for k, v in sorted(src.items())},
            "downstream_matches": dict(down),
            "db_client_messages_not_in_recording": stats3([r["outbound"]["db_client_messages_not_in_recording"] for r in rs]),
            "replays_with_db_traffic_identical": sum(r["outbound"]["db_client_messages_not_in_recording"] == 0 for r in rs),
            "db_server_message_types_differing": sorted({t for r in rs for t in r["outbound"]["db_server_messages_not_in_recording_by_type"]}),
            "ctl": ctl,
        }
    # baseline: how often a plain re-run matches the first plain run
    for build in BUILDS:
        for c in (1, 16):
            rs = [r for r in rows if r["method"] == "baseline" and r["build"] == build and r["clients"] == c]
            ref = responses(f"{WORK}/baseline/{build}/c{c}/rep0/responses.jsonl")
            same = 0
            for r in rs[1:]:
                got = responses(f"{WORK}/baseline/{build}/c{c}/rep{r['rep']}/responses.jsonl")
                same += got == ref and r["db"]["full"] == rs[0]["db"]["full"]
            S["replay"][f"{build}-baseline-c{c}"] = {"replays": len(rs) - 1, "identical": same,
                                                     "note": "plain re-runs compared with the first plain run"}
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
    lines = ["# Results", "", "Requests per second and 99th-percentile latency in ms: median (min-max) over the runs; "
             "identical: replays whose 1,000 response bodies and database content are byte-identical to the recording.", ""]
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
                rep = T.get(f"{build}|{method}|c{rpc}|replay", {}) if method != "control-serial" else \
                    T.get(f"{build}|{method}|c1|replay", {})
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
            lines.append(f"- {k}: {v['replays']} replays, {v['requests']} requests")
        lines.append(f"- downstream requests matched: {r['downstream_matches']}")
        lines.append(f"- replays whose database traffic from the service matched the recording message for message: "
                     f"{r['replays_with_db_traffic_identical']}/{r['replays']}")
        lines.append(f"- server-side database message types that differed: {r['db_server_message_types_differing']}")
        if r["ctl"]:
            c = r["ctl"]
            lines.append(f"- control counters (min-max per replay): wall reads replayed {c['wall_replayed']['min']}-{c['wall_replayed']['max']}, "
                         f"wall reads real {c['wall_real']['min']}-{c['wall_real']['max']}, wall exhausted {c['wall_exhausted']['max']}, "
                         f"random bytes replayed {c['random_replayed']['min']}-{c['random_replayed']['max']}, random bytes real {c['random_real']['max']}, "
                         f"random exhausted {c['random_exhausted']['max']}, /dev/urandom opens {c['random_dev_opens']['max']}, "
                         f"other clock reads (real, preload only) {c['other_clock_reads']['min']}-{c['other_clock_reads']['max']}")
        lines.append("")
    return "\n".join(lines) + "\n"


def main():
    global log_fh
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
    log_fh = open(f"{a.out}/bench.log", "w")
    subprocess.run(["sudo", "mkdir", "-p", RUNSC_ROOT], check=True)
    versions(a.out)
    b = Bench(a.out, a.quick)
    try:
        probes(a.out)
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
