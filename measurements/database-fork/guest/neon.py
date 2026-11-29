"""Method 5: Neon, run locally from its published arm64 images (compose setup adapted from upstream, in ./neon/).

Storage (pageserver layers, the local directory standing in for remote storage, three safekeepers) lives on
the btrfs data disk under /mnt/data/neon. Every unit branches a source from the golden timeline and starts a
compute on it, so a Neon unit starts from the same kind of state as a btrfs unit: a source made from the golden
copy, scanned once. Images are pinned by digest in neon/docker-compose.yml and neon/compute_wrapper/Dockerfile.
"""
import json
import os
import secrets
import subprocess
import time
import urllib.error
import urllib.request

import psycopg

import common as C
import sysguard
from common import Fatal, Server, Target, log, mono_ns, ms, run, sudo

HERE = os.path.dirname(os.path.abspath(__file__))
COMPOSE_DIR = f"{HERE}/neon"
ROOT = f"{C.MNT}/neon"
PS = "http://127.0.0.1:9898"
SK_PORTS = (7671, 7672, 7673)
PROJECT = "mfneon"
RESTART_WAIT_S = 120     # how long a service whose restart a series' oom-kill excused may take to run again
ANSWER_WAIT_S = 120      # and then how long it may take to answer a request
_sleep, _clock = time.sleep, time.monotonic     # the waits' clock, replaced in test-host/guest_units.py
MAIN_PORT = 55433
FORK_PORTS = (55500, 57999)     # host ports of fork computes; a full run uses about 1520
# Host ports the stack and the computes publish that lie in Linux's ephemeral range (32768-60999): reserved, or an
# outgoing connection can hold one when docker binds it ("address already in use").
RESERVED_PORTS = f"50051,{MAIN_PORT},55440,{FORK_PORTS[0]}-{FORK_PORTS[1]}"
DB = C.DB
PG_VERSION = "17"          # no compute-node-v18 image is published (see README for the command)


class HTTPFail(Fatal):
    """A storage API call answered with an error status; the message carries the response body."""
    harness_check = False     # the pageserver's or a safekeeper's answer, not a check of the harness
    def __init__(self, code, msg):
        super().__init__(msg)
        self.code = code


def http(method, url, body=None, timeout=600):
    data = json.dumps(body).encode() if body is not None else None
    req = urllib.request.Request(url, data=data, method=method, headers={"Content-Type": "application/json"})
    try:
        with urllib.request.urlopen(req, timeout=timeout) as r:
            txt = r.read().decode()
            return r.status, (json.loads(txt) if txt.strip().startswith(("{", "[")) else txt)
    except urllib.error.HTTPError as e:
        raise HTTPFail(e.code, f"{method} {url.split('/v1/', 1)[-1]}: HTTP {e.code}: {e.read().decode(errors='replace')[:300]}") from None


def lsn_int(s):
    hi, lo = s.split("/")
    return (int(hi, 16) << 32) | int(lo, 16)


class NFork:
    """A branch with a compute container (the Neon equivalent of a fork; a source is one too)."""
    def __init__(self, timeline, name, port):
        self.method, self.timeline, self.name = "neon", timeline, name
        self.container = f"mfneon_c_{name}"
        self.target = Target(Server(port, host="127.0.0.1", user="cloud_admin", password="cloud_admin"), DB, name,
                             timeline=timeline, container=self.container)
        self.running = False


class NeonEnv:
    def __init__(self, out, p):
        self.out, self.p = out, p
        self.tenant = self.golden = None
        self.next_port = FORK_PORTS[0]
        self.live = []        # timelines branched and not yet deleted, oldest first

    # ------------------------------------------------------------ stack
    def compose(self, *args, check=True):
        env = dict(os.environ, PG_VERSION=PG_VERSION)
        return run(["docker", "compose", "-p", PROJECT, *args], check=check, env=env, timeout=3600)

    def remove_computes(self):
        """Remove every source and fork compute container (the stack's own services stay)."""
        ids = run(["docker", "ps", "-aq", "--filter", "name=mfneon_c_"], check=False).stdout.split()
        if ids:
            run(["docker", "rm", "-f", *ids], check=False)

    def down(self):
        self.remove_computes()
        if os.path.exists(f"{COMPOSE_DIR}/docker-compose.yml"):
            subprocess.run(["docker", "compose", "-p", PROJECT, "down", "-v"], cwd=COMPOSE_DIR, check=False,
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        sudo("rm", "-rf", ROOT)

    def up(self, b):
        self.down()
        for d in ("pageserver", "sk1", "sk2", "sk3"):
            os.makedirs(f"{ROOT}/{d}", exist_ok=True)
        for f in ("pageserver.toml", "identity.toml"):
            run(["cp", f"{COMPOSE_DIR}/pageserver_config/{f}", f"{ROOT}/pageserver/{f}"])
        run(["chmod", "-R", "a+rwX", ROOT])    # the services run as an unprivileged user in their containers
        sudo("sysctl", "-q", "-w", f"net.ipv4.ip_local_reserved_ports={RESERVED_PORTS}")
        os.chdir(COMPOSE_DIR)
        r = self.compose("build", "-q", "compute1", check=False)
        if r.returncode:
            raise Fatal("neon compute image build failed: " + r.stderr[-300:])
        r = self.compose("up", "-d", check=False)
        if r.returncode:
            raise Fatal("neon compose up failed: " + r.stderr[-300:])
        main = Target(Server(MAIN_PORT, host="127.0.0.1", user="cloud_admin", password="cloud_admin"), "postgres")
        if C.first_answer(main, mono_ns() + 300 * 10**9, sql="SELECT 1") is None:
            raise Fatal("neon main compute never answered")
        self.tenant = http("GET", f"{PS}/v1/tenant")[1][0]["id"]
        self.golden = http("GET", f"{PS}/v1/tenant/{self.tenant}/timeline")[1][0]["timeline_id"]
        with open(f"{self.out}/versions.txt", "a") as f:
            f.write(run(["docker", "--version"]).stdout)
            f.write(run(["docker", "image", "ls", "--digests", "--format", "{{.Repository}}:{{.Tag}} {{.Digest}}"]).stdout)
        return main.server

    def load_golden(self, b, ms_):
        """The golden copy is the main timeline after loading the subject, checkpointed and ingested."""
        ms_.q("postgres", f"CREATE DATABASE {DB}")
        env = ms_.env()
        if b.kind == "pgbench":
            run([C.pgbin("pgbench"), "-i", "-s", b.arg, "-q", DB], env=env)
        else:
            r = run([C.pgbin("pg_restore"), "-d", DB, "--no-owner", "--no-privileges", b.arg], check=False, env=env)
            with open(f"{b.errdir}/neon_pg_restore.txt", "w") as f:
                f.write(r.stderr)
            b.rec("neon", "setup", "-", "restore_errors", sum(1 for l in r.stderr.splitlines() if "error:" in l), "count",
                  "pg_restore error lines into the PostgreSQL 17 compute; their text stays in the VM")
            run([C.pgbin("pgbench"), "-i", "-s", str(C.PGBENCH_SCALE_IN_DUMP), "-q", DB], env=env)
        ms_.q(DB, "CREATE TABLE fork_marker(tag text)")
        ms_.q(DB, "VACUUM (FREEZE, ANALYZE)")     # settled as the golden copy of the other methods
        ms_.checkpoint()
        b.rec("neon", "setup", "-", "autovacuum", ms_.q("postgres", "SHOW autovacuum"), "setting",
              "in every compute (the compute's config.json)")
        b.rec("neon", "setup", "-", "db_bytes", ms_.q("postgres", f"SELECT pg_database_size('{DB}')"), "bytes",
              "PostgreSQL 17 compute")
        self.settle([(ms_, self.golden)])
        self.compose("stop", "compute1")

    # ------------------------------------------------------------ branches and computes
    def timeline(self, tl):
        return http("GET", f"{PS}/v1/tenant/{self.tenant}/timeline/{tl}")[1]

    def branch(self, parent_tl, lsn=None):
        tl = secrets.token_hex(16)
        body = {"new_timeline_id": tl, "ancestor_timeline_id": parent_tl, "pg_version": int(PG_VERSION)}
        if lsn:
            body["ancestor_start_lsn"] = lsn
        http("POST", f"{PS}/v1/tenant/{self.tenant}/timeline/", body)
        self.live.append(tl)
        return tl

    def start_compute(self, f):
        r = run(["docker", "run", "-d", "--name", f.container, "--network", f"{PROJECT}_default",
                 "-e", f"PG_VERSION={PG_VERSION}", "-e", f"TENANT_ID={self.tenant}", "-e", f"TIMELINE_ID={f.timeline}",
                 "-v", f"{COMPOSE_DIR}/compute_wrapper/var/db/postgres/configs/:/var/db/postgres/configs/",
                 "-v", f"{COMPOSE_DIR}/compute_wrapper/shell/:/shell/", "-p", f"{f.target.server.port}:55433",
                 "--entrypoint", "/shell/compute.sh", "built-compute"], check=False)
        f.running = r.returncode == 0
        return r

    def alive(self, f):
        r = run(["docker", "inspect", "-f", "{{.State.Running}}", f.container], check=False)
        return r.stdout.strip() == "true"

    def stop_compute(self, f):
        if f.running:
            run(["docker", "rm", "-f", f.container], check=False)
            f.running = False

    def new_source(self, b):
        """A source made from the golden copy: a branch of the golden timeline with a compute, scanned once."""
        f = NFork(self.branch(self.golden), "src", 55440)
        self.start_compute(f)
        if C.first_answer(f.target, mono_ns() + 300 * 10**9, alive=lambda: self.alive(f)) is None:
            raise Fatal("neon source compute never answered")
        if f.target.server.q("postgres", "SHOW autovacuum") != "off":
            raise Fatal("a neon compute runs with autovacuum on; config.json sets it off (README.md, Background maintenance)")
        C.rowcount_hash(f.target)
        f.target.server.checkpoint()
        return f

    def fork(self, parent, name, deadline_s=600):
        """Timed: read the parent's flush LSN on a held connection, create the branch, start its compute,
        first answer."""
        if self.next_port > FORK_PORTS[1]:
            raise Fatal(f"more Neon forks than reserved host ports ({FORK_PORTS[0]}-{FORK_PORTS[1]})")
        f = NFork(None, name, self.next_port)
        self.next_port += 1
        drv = parent.driver
        t0 = mono_ns()
        try:
            lsn = drv.execute("SELECT pg_current_wal_flush_lsn()::text").fetchone()[0]
            f.timeline = f.target.timeline = self.branch(parent.timeline, lsn)
        except (HTTPFail, urllib.error.URLError, psycopg.Error) as e:
            return None, None, str(e)
        r = self.start_compute(f)
        if r.returncode:
            return f, None, r.stderr
        t1 = C.first_answer(f.target, t0 + deadline_s * 10**9, alive=lambda: self.alive(f))
        if t1 is None:
            return f, None, "compute did not answer: " + run(["docker", "logs", "--tail", "3", f.container], check=False).stderr[-300:]
        return f, t1 - t0, None

    def clean_attempt(self):
        """Before a unit is repeated after an exception: remove the compute containers and every branch the
        attempt left, newest first (a fork before the source it was branched from), so that no timeline of the
        failed attempt is left for the pageserver's background work while a later unit takes its readings."""
        self.remove_computes()
        for tl in reversed(self.live[:]):
            self.delete_timeline(tl)

    def drop(self, f):
        self.stop_compute(f)
        if f.timeline is not None:
            self.delete_timeline(f.timeline)

    def delete_timeline(self, tl):
        try:
            http("DELETE", f"{PS}/v1/tenant/{self.tenant}/timeline/{tl}")
        except HTTPFail as e:
            if e.code != 404:
                raise
        deadline = time.monotonic() + 600
        while True:
            try:
                self.timeline(tl)
            except HTTPFail as e:
                if e.code == 404:
                    break
            if time.monotonic() > deadline:
                raise Fatal("pageserver did not delete a timeline")
            time.sleep(0.2)
        for port in SK_PORTS:     # the safekeepers keep a timeline's WAL until told to delete it
            try:
                http("DELETE", f"http://127.0.0.1:{port}/v1/tenant/{self.tenant}/timeline/{tl}")
            except HTTPFail as e:
                if e.code != 404:
                    raise
        if tl in self.live:
            self.live.remove(tl)

    def connect(self, f):
        f.driver = f.target.server.conn("postgres")

    # ------------------------------------------------------------ disk
    def settle(self, pairs):
        """Wait until each timeline is flushed to a local layer and uploaded up to its own end: the flush LSN of
        its compute when one runs (after a CHECKPOINT there), else the last record the pageserver received.
        The published pageserver has no checkpoint API (it is built without testing APIs), so the flush comes
        from checkpoint_timeout in pageserver.toml."""
        want = {}
        for server, tl in pairs:
            if server is not None:
                server.checkpoint()
                want[tl] = lsn_int(server.q("postgres", "SELECT pg_current_wal_flush_lsn()::text"))
            else:
                want[tl] = lsn_int(self.timeline(tl)["last_record_lsn"])
        for tl, w in want.items():
            deadline = time.monotonic() + 600
            while True:
                i = self.timeline(tl)
                if min(lsn_int(i[k]) for k in ("last_record_lsn", "disk_consistent_lsn", "remote_consistent_lsn")) >= w:
                    break
                if time.monotonic() > deadline:
                    raise Fatal(f"neon timeline not flushed and uploaded within 600 s (want {w}, "
                                f"disk {i['disk_consistent_lsn']}, remote {i['remote_consistent_lsn']})")
                time.sleep(0.5)
        C.fs_sync()

    def du(self, paths):
        paths = [p for p in paths if p]
        if not paths:
            return 0
        out = sudo("du", "-sB1", "--total", *paths, check=False).stdout.splitlines()
        return int(out[-1].split()[0]) if out else 0

    def find(self, root, name):
        return sudo("find", root, "-type", "d", "-name", f"{name}*", check=False).stdout.split()

    def components(self, tl):
        """Allocated bytes of one timeline's own files: pageserver local layers, the local directory standing
        in for remote storage, and the three safekeepers. Reported separately, never summed."""
        ps = [p for p in self.find(f"{ROOT}/pageserver/tenants", tl)]
        rs = [p for p in self.find(f"{ROOT}/pageserver/remote_storage", tl)]
        sk = [p for d in ("sk1", "sk2", "sk3") for p in self.find(f"{ROOT}/{d}", tl)]
        return {"local": self.du(ps), "remote": self.du(rs), "safekeeper": self.du(sk)}

    def totals(self):
        return {"local": self.du([f"{ROOT}/pageserver/tenants"]), "remote": self.du([f"{ROOT}/pageserver/remote_storage"]),
                "safekeeper": self.du([f"{ROOT}/sk1", f"{ROOT}/sk2", f"{ROOT}/sk3"])}

    def rec_comp(self, b, exp, rep, metric, a, z, note="", k=""):
        for c in ("local", "remote", "safekeeper"):
            b.rec("neon", exp, rep, f"neon_{c}_{metric}_bytes", z[c] - a[c], "bytes", note, k=k)

    # ------------------------------------------------------------ experiments
    def unit(self, b, rep, cond):
        exp = f"idle_{cond}"
        src = self.new_source(b)
        self.connect(src)
        if cond == "dirty":
            C.pgbench(src.target, ["-n", "-c", "4", "-j", "4", "-T", str(self.p["dirty_s"])], f"{b.logs}/neon-dirty.txt")
        lsn0 = src.target.server.lsn()
        t0 = mono_ns()
        f, el, err = self.fork(src, f"{cond}_{rep}")
        b.span = (t0, mono_ns())     # a clock step repeats an idle unit only when it fell inside the timed fork
        if el is None:
            b.rec("neon", exp, rep, "failed", 1, "flag", b.rec.err_note(err))
        else:
            b.rec("neon", exp, rep, "time_to_answer_ms", ms(el), "ms", "branch API call + compute container start + first query")
            b.rec("neon", exp, rep, "wal_at_fork_bytes", f.target.server.lsn() - lsn0 + src.target.server.lsn() - lsn0, "bytes", "")
            if cond == "ckpt":
                self.settle([(src.target.server, src.timeline), (f.target.server, f.timeline)])
                c0 = self.components(f.timeline)
                c0b = self.components(f.timeline)
                self.rec_comp(b, "control", rep, "control", c0, c0b, "two readings with nothing in between")
                self.rec_comp(b, exp, rep, "at_fork", {"local": 0, "remote": 0, "safekeeper": 0}, c0, "the branch's own files")
            b.verify(f, src.target, exp, rep)
            if cond == "ckpt":
                b.write_test(f.target, "neon", exp, rep)
                self.settle([(f.target.server, f.timeline)])
                c1 = self.components(f.timeline)
                self.rec_comp(b, exp, rep, "after_writes", {"local": 0, "remote": 0, "safekeeper": 0}, c1, "")
                src.driver.close()
                self.stop_compute(src)
                t0 = self.totals()
                self.drop(f)
                f = None
                C.fs_sync()
                self.rec_comp(b, exp, rep, "freed_on_drop", self.totals(), t0, "all Neon storage before minus after deleting the branch")
        if f is not None:
            self.drop(f)
        if not src.driver.closed:
            src.driver.close()
        self.drop(src)

    def baseline(self, b, rep):
        src = self.new_source(b)
        C.rowcount_hash(src.target)
        src.target.server.q(DB, "INSERT INTO fork_marker VALUES ('baseline') RETURNING 1")
        b.write_test(src.target, "neon_source", "idle_ckpt", rep)
        self.drop(src)

    def loaded(self, b, rep, med_s):
        """As bench.py's loaded unit, with the same window placement: the fork after b.load_wait of load."""
        exp = "loaded"
        src = self.new_source(b)
        self.connect(src)
        wait = b.load_wait(med_s)
        total = int(wait + max(5 * med_s, 10) + 10)
        prefix = f"{b.logs}/npgl"
        pb, shift0, start = b.start_load(total, src.target.server.env(), prefix)
        time.sleep(wait)
        lsn0 = src.target.server.lsn()
        t0 = mono_ns()
        f, el, err = self.fork(src, f"loaded_{rep}")
        t1 = mono_ns()
        end = t0 + (el if el is not None else t1 - t0)
        b.span = (start, end)
        pb.wait()
        ended_first = el is not None and end > start + total * 10**9
        if el is None:
            b.rec("neon", exp, rep, "failed", 1, "flag", b.rec.err_note(err))
        else:
            b.rec("neon", exp, rep, "time_to_answer_ms", ms(el), "ms",
                  "load ended before the fork answered" if ended_first else "source running pgbench -c4 -j4 during the fork")
            b.rec("neon", exp, rep, "wal_fork_start_to_load_end_bytes", f.target.server.lsn() - lsn0 + src.target.server.lsn() - lsn0,
                  "bytes", "LSN advance from just before the fork to the end of the load, the load's own WAL included")
            inv = C.invariant(f.target)
            b.rec("neon", exp, rep, "consistent", int(inv == "ok"), "flag", "" if inv == "ok" else inv)
        b.last_L["neon"] = b.window("neon", exp, rep, prefix, (t0 + shift0) // 1000, (end + shift0) // 1000,
                                    (start + shift0) // 1000 + self.p["ramp_s"] * 10**6)
        if f is not None:
            self.drop(f)
        src.driver.close()
        self.drop(src)

    def loaded_nofork(self, b, rep, med_s):
        """The loaded unit without its fork, with the same held connection to the source."""
        src = self.new_source(b)
        self.connect(src)
        b.nofork_windows({"neon": b.load_wait(med_s)}, "loaded_nofork", rep, src.target.server.env(), f"{b.logs}/npgl")
        src.driver.close()
        self.drop(src)

    def series(self, b, mode, rep):
        """bench.py's series rules (Bench.limit, OomGuard, Bench.series_note), with Neon's branches and computes.
        Returns the OomGuard's stop (an oom-kill found: "limit: memory: ..."), or None."""
        exp = f"series_{mode}"
        src = self.new_source(b)
        self.connect(src)
        forks, parent, stop, verified, since = [], src, None, 0, time.time()
        guard = b.oom_guard(src.target, "neon", exp, rep, since) if mode == "fan_running" else None
        try:
            for k in range(1, self.p["series_max"] + 1):
                stop = b.limit("neon", mode, k, guard.drop if guard else None)
                if stop:
                    break
                f, el, err = self.fork(parent, f"s{mode}_{rep}_{k}")
                if el is None:
                    b.rec("neon", exp, rep, "failed", 1, "flag", b.rec.err_note(err), k=k)
                    stop = f"error: fork {k} failed"
                    if f is not None:
                        self.drop(f)
                    break
                b.rec("neon", exp, rep, "time_to_answer_ms", ms(el), "ms", "", k=k)
                forks.append(f)
                if guard and k == 1:
                    guard.run(lambda: guard.measure(f), "fork 1's verify reads, right after it was made", 1, 1)
                    if guard.stop:
                        break
                if mode == "fan_stopped":
                    self.stop_compute(f)
                if mode == "chain":
                    self.connect(f)
                    if parent is not src:
                        parent.driver.close()
                        self.stop_compute(parent)
                    parent = f
            n = len(forks)
            if guard:
                guard.sweep(f"the end of the forking, with {n} forks running", n, n)
            for k in b.verify_ks(n):
                if guard and guard.stop:
                    break
                f = forks[k - 1]
                p = forks[k - 2] if mode == "chain" and k > 1 else src
                for x in (f, p):
                    if not x.running:
                        self.start_compute(x)
                        if C.first_answer(x.target, mono_ns() + 300 * 10**9, alive=lambda: self.alive(x)) is None:
                            raise Fatal("a stopped Neon compute did not restart")
                check = lambda: b.verify(f, p.target, exp, rep, k=k)
                if guard is None:
                    check()
                    verified += 1
                else:
                    verified += guard.run(check, f"the verify of fork {k} with {n} forks running", k, n)
                    if guard.stop:
                        break
            if guard and guard.stop is None and guard.drop is not None:
                guard.after(n)
            b.rec("neon", exp, rep, "forks_made", n, "forks", b.series_note(stop, n, guard, verified), k=n)
        finally:
            if guard:
                guard.close()
        if not (guard and guard.stop):
            self.settle([(x.target.server if x.running else None, x.timeline) for x in [src] + forks])
            for k in sorted({1, 10, 100, n} & set(range(1, n + 1))):
                tot = {"local": 0, "remote": 0, "safekeeper": 0}
                for x in forks[:k]:
                    c = self.components(x.timeline)
                    tot = {key: tot[key] + c[key] for key in tot}
                self.rec_comp(b, exp, rep, "total", {"local": 0, "remote": 0, "safekeeper": 0}, tot, f"own files of branches 1..{k}", k=k)
        for x in reversed(forks):
            self.drop(x)
        src.driver.close()
        self.drop(src)
        return guard.stop if guard else None

    def stack(self):
        """Start time of each of the stack's own running containers (pageserver, safekeepers, storage broker; the
        computes the run makes and removes are named mfneon_c_*). Its services restart on their own (restart: always),
        so a service that crashed and came back is seen only here: run_subject compares it (check_stack) with its
        value after the golden copy was made, before the series and after each one."""
        got = sysguard.containers()
        if got is None:
            raise C.Stop("neon: docker could not list the stack's containers")
        return {n: t for n, t in got.items() if n.startswith(PROJECT + "-")}

    def check_stack(self, b, stack, where, mode=None, rep=None, oom=None, since=None):
        """The stack now, after comparing it with `stack`. A service that restarted in the series just run, while its
        memory limit found an oom-kill (oom: its OomGuard's "limit: memory: ..." stop) and an oom-kill since the
        series started (`since`) named that service's own container (its task_memcg), was killed by that limit: the
        restart is recorded on the series (stack_restarts) and the run goes on, from the stack once those services
        run again (back), if no service restarted more often than oom-kills named its container (beyond), once each
        of them answers a request (answered). Any other restart (one whose container no oom-kill named, or whose
        container id could not be read), and a service gone, stops the run (README.md "Guest system"). Called only
        between series, outside every timed window."""
        now = self.stack()
        changed = sysguard.compare_containers(stack, now)
        if not changed:
            return now
        restarted = sorted(n for n in stack if n in now and now[n] != stack[n])
        untied = restarted
        if oom is not None and since is not None and len(restarted) == len(changed):
            ids, killed = sysguard.container_ids(), C.oom_container_ids(since)
            untied = [n for n in restarted if ids is None or ids.get(n) not in killed]
            if untied:
                changed.append(f"no oom-kill of this series named the container of {', '.join(untied)}")
        if untied or len(restarted) != len(changed):
            raise C.Stop(f"neon stack, {where}: " + "; ".join(changed))
        now, killed = self.back(stack, restarted, where, since)
        more = beyond(stack, now, restarted, ids, killed)
        if more:
            raise C.Stop(f"neon stack, {where}: " + "; ".join(more))
        self.answered(restarted, where)
        services = ", ".join(service(n) for n in restarted)
        b.rec("neon", f"series_{mode}", rep, "stack_restarts", len(restarted), "count",
              f"services {services}: " + "; ".join(changed)
              + "; part of this series' memory limit (an oom-kill of the series named the container)")
        return now

    def back(self, stack, restarted, where, since):
        """(the stack once each of the `restarted` services runs again, the oom-kills since `since` read just before
        that stack). docker shows a service between its crash and its restart as restarting, with no process: a
        baseline taken then would make the next check see the restart just excused. So wait, up to RESTART_WAIT_S,
        until none of them is restarting; a service still restarting then, or gone, and any other service that changed
        from `stack` meanwhile, stops the run. The kills are read before the stack whose restart counts they must
        explain (beyond): a crash and its kill logged between the two reads then shows as one restart too many and
        stops the run, rather than a kill logged after the stack read pairing with a crash it did not cause."""
        end = _clock() + RESTART_WAIT_S
        while True:
            killed = C.oom_container_ids(since)
            now = self.stack()
            others = sysguard.compare_containers({n: v for n, v in stack.items() if n not in restarted}, now)
            gone = [n for n in restarted if n not in now]
            if others or gone:
                raise C.Stop(f"neon stack, {where}, waiting for {', '.join(restarted)} to run again: "
                             + "; ".join(others + [f"container {n} is gone" for n in gone]))
            waiting = [n for n in restarted if now[n].startswith("restarting")]
            if not waiting:
                return now, killed
            if _clock() >= end:
                raise C.Stop(f"neon stack, {where}: {', '.join(waiting)} did not run again within {RESTART_WAIT_S} s "
                             "of its restart excused by the series' oom-kill")
            _sleep(2)

    def probe(self, container):
        """The URL of the lightest request that shows a stack service answering on its own port, or None: the
        pageserver's answer for the golden timeline (what the series ask it for), a safekeeper's status, the storage
        broker's status (served, without auth, on the gRPC port). The paths are those of neon commit 77e22e4bf09d,
        the source the pinned image was built from (its build provenance, BUILD_TAG 8464)."""
        s = service(container)
        if s == "pageserver":
            return f"{PS}/v1/tenant/{self.tenant}/timeline/{self.golden}"
        if s.startswith("safekeeper") and s[len("safekeeper"):] in ("1", "2", "3"):
            return f"http://127.0.0.1:{SK_PORTS[int(s[len('safekeeper'):]) - 1]}/v1/status"
        if s == "storage_broker":
            return "http://127.0.0.1:50051/status"
        return None

    def answered(self, restarted, where):
        """Wait, up to ANSWER_WAIT_S, until each of the `restarted` services answers its probe: docker shows a
        service as running once its process runs, before it serves. One that does not answer in time, or has no
        probe, stops the run, named; the error is named by its kind only."""
        end = _clock() + ANSWER_WAIT_S
        for n in restarted:
            url = self.probe(n)
            if url is None:
                raise C.Stop(f"neon stack, {where}: no request is known that shows {n} answering")
            while True:
                try:
                    _get(url)
                    break
                except Exception as e:
                    if _clock() >= end:
                        why = f"HTTP {e.code}" if isinstance(e, HTTPFail) else type(e).__name__
                        raise C.Stop(f"neon stack, {where}: {n} runs again but did not answer within "
                                     f"{ANSWER_WAIT_S} s ({why})") from None
                    _sleep(2)

    def run_subject(self, b):
        try:
            ms_ = self.up(b)
            log(f"{b.subject}: neon golden")
            self.load_golden(b, ms_)
            stack = self.stack()
            R = self.p["reps"]
            for r in range(1, R + 1):
                for u in (["neon_source", "neon"] if r % 2 else ["neon", "neon_source"]):
                    log(f"{b.subject}: neon idle_ckpt {u} {r}/{R}")
                    if u == "neon_source":
                        self.baseline(b, r)
                    else:   # a Neon fork has deadlines on the wall clock (HTTP and container timeouts)
                        b.clocked("neon", "idle_ckpt", r, lambda: self.unit(b, r, "ckpt"), only_on_failure=True,
                                  cleanup=self.clean_attempt)
            for r in range(1, R + 1):
                log(f"{b.subject}: neon idle_dirty {r}/{R}")
                b.clocked("neon", "idle_dirty", r, lambda: self.unit(b, r, "dirty"), only_on_failure=True,
                          cleanup=self.clean_attempt)
            times = [float(row["value"]) for row in _rows(b) if row["method"] == "neon" and row["experiment"] == "idle_ckpt"
                     and row["metric"] == "time_to_answer_ms"]
            med = (sorted(times)[len(times) // 2] / 1000) if times else 5
            for r in range(1, R + 1):
                b.last_L = {}
                log(f"{b.subject}: neon loaded {r}/{R}")
                b.clocked("neon", "loaded", r, lambda: self.loaded(b, r, med), cleanup=self.clean_attempt)
                log(f"{b.subject}: neon loaded without a fork {r}/{R}")
                b.clocked("neon", "loaded_nofork", r, lambda: self.loaded_nofork(b, r, med), cleanup=self.clean_attempt)
            stack = self.check_stack(b, stack, "before the series")
            for r in range(1, R + 1):
                for mode in ("fan_running", "fan_stopped", "chain")[r % 3:] + ("fan_running", "fan_stopped", "chain")[:r % 3]:
                    log(f"{b.subject}: neon series {mode} {r}/{R}")
                    since = time.time()
                    oom = self.series(b, mode, r)
                    stack = self.check_stack(b, stack, f"after series {mode} rep {r}", mode, r, oom, since)
        finally:
            self.down()


def _get(url):
    """One request of a probe (replaced in test-host/guest_units.py)."""
    return http("GET", url, timeout=10)


def restarts(state):
    """docker's restart count in a stack state ("pid 812 started 4711, restarts 1", "restarting, restarts 1"), or
    None when it holds none."""
    _, sep, n = state.rpartition(", restarts ")
    return int(n) if sep and n.isdigit() else None


def beyond(stack, now, restarted, ids, killed):
    """A line for each restarted container whose restart count rose from `stack` to `now` by more than the oom-kills
    that named its id (`killed`, a Counter), fell, or could not be read. Each crash the restart policy answers adds
    one to the count, whether docker adds it when the restart begins or when it ends, so a service that crashed again
    with no kill to answer for it (during the series or during the wait in back) is caught by its count."""
    out = []
    for n in restarted:
        a, z, k = restarts(stack[n]), restarts(now[n]), killed.get(ids[n], 0)
        if a is None or z is None:
            out.append(f"the restart count of {n} could not be read ({stack[n]}, then {now[n]})")
        elif z < a:
            out.append(f"the restart count of {n} fell (restarts {a}, then {z})")
        elif z - a > k:
            out.append(f"{n} restarted {z - a} time(s) (restarts {a}, then {z}), but {k} oom-kill(s) named its "
                       "container")
    return out


def service(container):
    """The compose service of a stack container (mfneon-pageserver-1: pageserver)."""
    return container[len(PROJECT) + 1:].rsplit("-", 1)[0]


def _rows(b):
    import csv
    with open(b.rec.path) as f:
        return list(csv.DictReader(f))
