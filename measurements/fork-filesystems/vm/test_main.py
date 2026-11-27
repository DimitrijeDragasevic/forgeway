"""Offline test of vm/bench.py's main end to end, as it runs in the VM: the real Bench and every step of a run (the
golden copy, each source's preparation, the harness, the forks with their servers started and stopped, the
readings, the write tests, the drops, kill_all), the real filesystem classes of vm/fs.py, the settings and
filesystems.verify. Only the operating system is stood in for: the commands (subprocess.run, a small interpreter
over a temporary directory), the fork's server process (subprocess.Popen), PostgreSQL (psycopg.connect, answering
the bench's queries from a state kept in each data directory, so that a copy carries it), statvfs, sync, sleep, the
clock, the socket directory and the mount points. vm/test_bench.py holds each check against its bad case.

    python3 -I vm/test_main.py
"""
import contextlib
import io
import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import types
import unittest
from unittest import mock

sys.dont_write_bytecode = True
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))


class PgError(Exception):
    """psycopg.Error: its own class, so that a failed assertion in a stand-in is not taken for a refused connection."""


# The host has no psycopg; connect is the World's during a run.
sys.modules["psycopg"] = types.SimpleNamespace(Error=PgError, connect=None)
import bench as B  # noqa: E402
import check  # noqa: E402
import test_figures as TF  # noqa: E402
import test_filesystems as TFS  # noqa: E402

C, FS, fs = B.C, B.FS, B.fs
MIB = 1048576
BLOCKS = 6291456
BASE = 1100 * MIB      # what a source's copy of the golden cluster allocates
WAL_PER_WRITE_TEST = 90 * MIB


def ok(out="", rc=0, err=""):
    return types.SimpleNamespace(returncode=rc, stdout=out, stderr=err)


def conf_values(text):
    """postgresql.conf's settings, the last line of each winning, as PostgreSQL reads it."""
    out = {}
    for ln in text.splitlines():
        k, sep, v = ln.partition("=")
        if sep and not ln.lstrip().startswith("#"):
            out[k.strip()] = v.strip()
    return out


def size_bytes(v):
    """pg_size_bytes for the units a postgresql.conf here uses."""
    for unit, n in (("GB", 1024**3), ("MB", MIB), ("kB", 1024)):
        if v.endswith(unit):
            return int(v[:-len(unit)]) * n
    return int(v)


class World:
    """The VM: a filesystem per mount point under a temporary directory, the clusters' servers and the ZFS datasets.
    events records, in order, each server's start and stop, each fork server's signal and each statement run."""

    def __init__(self, root):
        self.mnt = {k: f"{root}/mnt/{k}" for k in ("xfs", "zfs", "btrfs", "wal")}
        for m in self.mnt.values():
            os.makedirs(m)
        self.up = {}            # port -> data directory
        self.stopping = None    # the fork's server between its signal and the wait for its exit
        self.datasets = {}      # zfs name -> recordsize (None for a snapshot)
        self.host = TFS.Host()
        self.host.root["mountpoint"] = self.mnt["zfs"]
        self.verifying = False
        self.events = []

    # ---- database state lives in the data directory, so that a copy carries it
    def state(self, d):
        with open(f"{d}/state.json") as f:
            return json.load(f)

    def save(self, d, s):
        with open(f"{d}/state.json", "w") as f:
            json.dump(s, f)

    def kind_of(self, path):
        for k, m in self.mnt.items():
            if path == m or path.startswith(m + "/"):
                return k
        raise AssertionError(f"path on no filesystem: {path}")

    def alloc(self, kind):
        if kind == "wal":
            return 200 * MIB
        m, total = self.mnt[kind], 0
        if os.path.exists(f"{m}/src/state.json"):
            total += BASE + self.state(f"{m}/src")["written"]
        if os.path.exists(f"{m}/fork/state.json"):
            s = self.state(f"{m}/fork")
            total += 8192 + s["written"] - s["written_at_copy"]
        return total

    def not_stopping(self, what):
        assert self.stopping is None, f"{what} while the server of {self.stopping.d} may still be shutting down"

    def started(self, d, how):
        with open(f"{d}/postgresql.conf") as f:
            self.events.append((how, d, conf_values(f.read())))

    # ---- commands
    def run(self, a, **k):
        self.not_stopping(a)
        if a[:2] == ["sudo", "-n"]:
            return self.cmd(a[2:], True, **k)
        return self.cmd(a, False, **k)

    def cp(self, a):
        src, dst = a[-2], a[-1]
        assert a[1] == "-a" and a[2].startswith("--reflink="), a
        if src.endswith("/."):
            shutil.copytree(src[:-2], dst.rstrip("/"), symlinks=True, dirs_exist_ok=True)
        elif dst.endswith("/"):
            t = os.path.join(dst, os.path.basename(src))
            if os.path.isdir(src) and not os.path.islink(src):
                shutil.copytree(src, t, symlinks=True)
            else:
                shutil.copy2(src, t, follow_symlinks=False)
        else:
            assert not os.path.lexists(dst), dst
            shutil.copytree(src, dst, symlinks=True)
        d = dst.rstrip("/")
        if os.path.exists(f"{d}/state.json") and a[2] == "--reflink=always":
            s = self.state(d)
            s["written_at_copy"] = s["written"]
            self.save(d, s)
        return ok()

    def cmd(self, a, root, **k):
        name = os.path.basename(a[0])
        if self.verifying:
            return self.host.run(a)
        if name == "cp" and a[1:] == ["--version"]:
            return ok("cp (GNU coreutils) 9.4\n")
        if name == "cp":
            return self.cp(a)
        if name in ("uname", "free", "mkfs.xfs", "mkfs.btrfs", "python3", "findmnt", "chown", "chmod", "pkill") or (
                name in ("postgres", "pgbench") and a[1:] == ["--version"]) or a[:2] == ["zfs", "version"]:
            if name == "pkill" and a[-1] == "postgres":
                self.up.clear()
            return ok(f"{name}\n")
        if name in ("sh", "find"):
            return ok()
        if name == "initdb":
            d = a[a.index("-D") + 1]
            os.makedirs(f"{d}/base/1")
            os.makedirs(f"{d}/pg_wal")
            for f in ("PG_VERSION", "base/1/1259", "base/1/16384", "pg_wal/000000010000000000000001"):
                with open(f"{d}/{f}", "w") as fh:
                    fh.write("x\n")
            with open(f"{d}/postgresql.conf", "w") as fh:     # initdb's own settings, which the golden copy's follow
                fh.write("max_wal_size = 1GB\nshared_buffers = 128MB\n")
            self.save(d, {"lsn": 1000, "markers": [], "written": 0, "written_at_copy": 0})
            return ok()
        if name == "pg_ctl":
            d = a[a.index("-D") + 1]
            if a[-1] == "start":
                with open(f"{d}/postgresql.conf") as f:
                    port = int(conf_values(f.read())["port"])
                assert port not in self.up, f"port {port} already in use by {self.up[port]}"
                with open(f"{d}/postmaster.pid", "w") as f:
                    f.write("1\n")
                self.up[port] = d
                self.started(d, "start")
            else:
                os.remove(f"{d}/postmaster.pid")
                for p in [p for p, x in self.up.items() if x == d]:
                    del self.up[p]
                self.events.append(("stop", d, None))
            return ok()
        if name == "pgbench":
            if "-i" in a:
                return ok()
            assert k.get("timeout") in (B.QUICK["write_timeout_s"], B.FULL["write_timeout_s"]), k
            port = int(a[a.index("-p") + 1])
            n = int(a[a.index("-t") + 1]) * int(a[a.index("-c") + 1])
            d = self.up[port]
            s = self.state(d)
            s["lsn"] += WAL_PER_WRITE_TEST
            s["written"] += (300 if d.endswith("/fork") else 250) * MIB
            self.save(d, s)
            return ok(f"number of transactions actually processed: {n}/{n}\ntps = 900.5 (without initial connection time)\n")
        if name == "mountpoint":
            return ok(rc=0 if f"{FS.POOL}/{os.path.basename(a[-1])}" in self.datasets else 32)
        if name == "rmdir":
            os.rmdir(a[-1])
            return ok()
        if name == "xfs_info":
            return ok(TF.XFS_INFO)
        if name == "xfs_spaceman":
            if a[2] == "freesp -s":
                return ok(TF.freesp(BLOCKS - self.alloc(self.kind_of(a[-1])) // 4096))
            assert a[2] == "prealloc -s", a
            return ok()
        if name == "filefrag":
            assert a[1] == "-v" and not root
            return ok(TF.filefrag(*[(p, 4096, [(2, 0, "last,eof"), (100, 0, "shared")]) for p in a[2:]]))
        if name == "zpool":
            if a[1] == "sync":
                return ok()
            assert a[1:5] == ["get", "-Hp", "-o", "property,value"] and a[-1] == FS.POOL, a
            return ok(f"allocated\t{self.alloc('zfs')}\n" if a[5] == "allocated" else "freeing\t0\n")
        if name == "zfs":
            return self.zfs(a)
        if name == "btrfs":
            return self.btrfs(a, root)
        raise AssertionError(f"a command the stand-in does not know: {a}")

    def zfs(self, a):
        m = self.mnt["zfs"]
        if a[1] == "list" and a[2:] == ["-Hp", "-o", "name,used", "-d", "1", "-t", "filesystem", FS.POOL]:
            kids = [n for n in self.datasets if "@" not in n]
            return ok(f"{FS.POOL}\t{self.alloc('zfs') - 3 * MIB}\n" + "".join(f"{n}\t8192\n" for n in kids))
        if a[1] == "list":
            names = [FS.POOL] + list(self.datasets)
            if "-t" not in a:
                names = [n for n in names if "@" not in n]
            return ok("".join(f"{n}\n" for n in names))
        if a[1] == "create":
            assert a[2] == "-o" and a[-1] == f"{FS.POOL}/src", a
            self.datasets[a[-1]] = int(a[3].split("=")[1])
            os.makedirs(f"{m}/src", exist_ok=True)
            return ok()
        if a[1] == "snapshot":
            assert a[-1] == f"{FS.POOL}/src@fork" and f"{FS.POOL}/src" in self.datasets
            self.datasets[a[-1]] = None
            return ok()
        if a[1] == "clone":
            assert a[-2:] == [f"{FS.POOL}/src@fork", f"{FS.POOL}/fork"] and a[-2] in self.datasets, a
            self.datasets[a[-1]] = int(a[3].split("=")[1]) if a[2] == "-o" else 131072
            shutil.copytree(f"{m}/src", f"{m}/fork", symlinks=True, dirs_exist_ok=True)
            s = self.state(f"{m}/fork")
            s["written_at_copy"] = s["written"]
            self.save(f"{m}/fork", s)
            return ok()
        if a[1] == "destroy":
            name = a[-1]
            gone = [n for n in self.datasets if n in (name, f"{name}@fork", f"{FS.POOL}/fork")] if "-R" in a else [name]
            assert all(g in self.datasets for g in gone), (a, self.datasets)
            if "-R" not in a and "-r" not in a and name == f"{FS.POOL}/src@fork":
                assert f"{FS.POOL}/fork" not in self.datasets, "snapshot destroyed before its clone"
            for g in gone:
                del self.datasets[g]
                if "@" not in g:      # the mount point is left behind, empty
                    d = f"{m}/{g.split('/')[1]}"
                    shutil.rmtree(d)
                    os.mkdir(d)
            return ok()
        if a[1] == "get":
            assert a[2:5] == ["-Hp", "-o", "property,value"], a
            props, ds = a[5].split(","), a[6]
            assert ds in self.datasets, (ds, self.datasets)
            vals = {"recordsize": self.datasets[ds], "used": 0 if "@" in ds else 8192, "written": 8192}
            return ok("".join(f"{p}\t{vals[p]}\n" for p in props))
        raise AssertionError(a)

    def btrfs(self, a, root):
        m = self.mnt["btrfs"]
        if a[1:3] == ["subvolume", "create"]:
            assert root
            os.mkdir(a[3])
            return ok()
        if a[1:3] == ["subvolume", "snapshot"]:
            assert not root, "snapshot taken as root"
            shutil.copytree(a[3], a[4], symlinks=True)
            s = self.state(a[4])
            s["written_at_copy"] = s["written"]
            self.save(a[4], s)
            return ok()
        if a[1:3] == ["subvolume", "delete"]:
            assert root
            shutil.rmtree(a[3])
            return ok()
        if a[1:3] in (["subvolume", "sync"], ["filesystem", "sync"]):
            assert a[3] == m
            return ok()
        if a[1:4] == ["filesystem", "df", "-b"]:
            al = self.alloc("btrfs")
            return ok(TF.btrfs_df(max(al - 3 * MIB, 0), 3 * MIB - 16384))
        if a[1:5] == ["filesystem", "du", "-s", "--raw"]:
            return ok(TF.btrfs_du(*([4096] * len(a[5:]))))
        raise AssertionError(a)

    # ---- servers
    def connect(self, host=None, port=None, dbname=None, user=None, autocommit=None, connect_timeout=None):
        self.not_stopping(f"a connection to {port}")
        if port not in self.up:
            raise PgError(f"no server on {port}")
        return Conn(self, self.up[port])

    def popen(self, a, **k):
        self.not_stopping(a)
        assert os.path.basename(a[0]) == "postgres", a
        d, port = a[a.index("-D") + 1], int(a[a.index("-p") + 1])
        assert not os.path.exists(f"{d}/postmaster.pid"), "the parent's postmaster.pid still in the fork"
        assert os.readlink(f"{d}/pg_wal") == B.FORK_WAL
        assert port not in self.up
        self.up[port] = d
        self.started(d, "popen")
        return Proc(self, port, d)


class Proc:
    """The fork's postgres: running while its port is up. A signal starts its shutdown, which has ended once wait
    returns; until then any command, connection or server start fails, as dropping the fork under a server that is
    still shutting down would."""

    def __init__(self, w, port, d):
        self.w, self.port, self.d, self.rc, self.signalled = w, port, d, None, False

    def poll(self):
        if self.port not in self.w.up:
            self.rc = 0
        return self.rc

    def send_signal(self, sig):
        assert self.port in self.w.up and not self.signalled, "a signal to a server that is stopping or has stopped"
        self.w.events.append(("signal", self.d, sig))
        self.signalled = True
        self.w.stopping = self

    def wait(self, t=None):
        assert self.signalled, "waited for a server that was not stopped"
        self.w.up.pop(self.port, None)
        self.w.stopping = None
        self.rc = 0
        return self.rc

    def kill(self):
        raise AssertionError("a fork's server killed: its fast shutdown did not end it")


class Cur:
    def __init__(self, row):
        self.description = None if row is None else ("c",)
        self.row = row

    def fetchone(self):
        return self.row


class Conn:
    def __init__(self, w, d):
        self.w, self.d = w, d

    def __enter__(self):
        return self

    def __exit__(self, *a):
        return False

    def execute(self, sql, params=None):
        s = " ".join(sql.split())
        self.w.events.append(("sql", self.d, s))
        st = self.w.state(self.d)
        with open(f"{self.d}/postgresql.conf") as f:
            conf = conf_values(f.read())
        if s.startswith(("CREATE DATABASE", "CREATE TABLE", "VACUUM")) or s == "CHECKPOINT":
            return Cur(None)
        if s == "SHOW autovacuum":
            return Cur((conf.get("autovacuum", "on"),))
        if s == "SHOW data_checksums":
            return Cur(("on",))
        if s == "SHOW server_version_num":
            return Cur(("180001",))
        if s == "SELECT pg_size_bytes(current_setting('max_wal_size'))":
            return Cur((size_bytes(conf.get("max_wal_size", "1GB")),))
        if s == "SHOW checkpoint_completion_target":
            return Cur((conf.get("checkpoint_completion_target", "0.9"),))
        if s == "SELECT pg_size_bytes(current_setting('wal_segment_size'))":
            return Cur((16 * MIB,))
        if s.startswith("SELECT pg_database_size"):
            return Cur((1000 * MIB,))
        if s.startswith("SELECT count(*) FROM pg_class c JOIN"):
            return Cur((5,))
        if s.startswith("SELECT pg_wal_lsn_diff"):
            return Cur((st["lsn"],))
        if s == C.FIRST_ANSWER_SQL:
            return Cur((1,))
        if s == " ".join(C.ROWCOUNT_SQL.split()):
            return Cur((4, "abc"))
        if s.startswith("INSERT INTO fork_marker VALUES"):
            st["markers"].append(params[0] if params else "baseline")
            st["lsn"] += 100
            self.w.save(self.d, st)
            return Cur((1,))
        if s.startswith("SELECT count(*) FROM fork_marker WHERE tag ="):
            return Cur((st["markers"].count(params[0]),))
        if s.startswith("SELECT count(*) FROM pg_stat_"):
            return Cur((0,))
        raise AssertionError(f"SQL the stand-in does not know: {s}")


RUNS = {}


def run_main(quick):
    """bench.main() on the World, once per mode. Returns (exit status, rows, summary.json, files in the output
    directory, checks.txt, the World's events, the World's mount points)."""
    if quick in RUNS:
        return RUNS[quick]
    with tempfile.TemporaryDirectory() as d:
        w = World(d)
        RealXfs, RealZfs, RealBtrfs, real_verify = fs.Xfs, fs.Zfs, fs.Btrfs, FS.verify

        def statvfs(m):
            return TF.statvfs(BLOCKS, BLOCKS - w.alloc(w.kind_of(m)) // 4096 + 16)

        def verify(run):
            w.verifying = True
            try:
                return real_verify(run=run, read=w.host.read)
            finally:
                w.verifying = False

        clock = [0]

        def mono_ns():     # 1 ms a call: a poll that never answers reaches its deadline within the test
            clock[0] += 10**6
            return clock[0]

        out = f"{d}/out"
        argv = ["bench.py", out] + (["--quick"] if quick else [])
        code = None
        patches = [(B, "WORK", f"{d}/work"), (C, "SOCK", f"{d}/sock"),
                   (FS, "XFS_MNT", w.mnt["xfs"]), (FS, "ZFS_MNT", w.mnt["zfs"]), (FS, "BTRFS_MNT", w.mnt["btrfs"]),
                   (FS, "WAL_MNT", w.mnt["wal"]), (B, "SRC_WAL", f"{w.mnt['wal']}/src"),
                   (B, "FORK_WAL", f"{w.mnt['wal']}/fork"),
                   (fs, "Xfs", lambda m: RealXfs(m, statvfs=statvfs, sync=lambda: None)),
                   (fs, "Zfs", lambda p: RealZfs(p, sleep=lambda s: None)),
                   (fs, "Btrfs", lambda m: RealBtrfs(m, sync=lambda: None)),
                   (FS, "verify", verify), (C.psycopg, "connect", w.connect),
                   (B, "mono_ns", mono_ns), (C, "mono_ns", mono_ns),
                   (subprocess, "run", w.run), (subprocess, "Popen", w.popen),
                   (os, "sync", lambda: None), (time, "sleep", lambda s: None), (sys, "argv", argv)]
        with contextlib.ExitStack() as stack:
            for obj, name, new in patches:
                stack.enter_context(mock.patch.object(obj, name, new))
            stack.enter_context(contextlib.redirect_stderr(io.StringIO()))
            try:
                B.main()
            except SystemExit as e:
                code = e.code
            assert os.path.isdir(f"{d}/sock")
        rows = check.read(f"{out}/raw.csv")
        with open(f"{out}/summary.json") as f:
            js = json.load(f)
        with open(f"{out}/checks.txt") as f:
            checks = f.read()
        left = sorted(os.path.relpath(os.path.join(m, x), d) for m in w.mnt.values() for x in os.listdir(m))
        RUNS[quick] = (code, rows, js, sorted(os.listdir(out)), checks, w.events, left)
    return RUNS[quick]


MODES = ((True, B.QUICK, "pgbench-q1"), (False, B.FULL, "pgbench-1gb"))


class Main(unittest.TestCase):
    def test_a_run_finishes_with_every_unit_recorded_and_every_check_passed(self):
        for quick, p, subject in MODES:
            with self.subTest(quick=quick):
                code, rows, js, files, checks, _, left = run_main(quick)
                self.assertEqual(checks, "all checks passed\n")
                self.assertEqual(code, 0)
                self.assertEqual(files, ["checks.txt", "raw.csv", "settings.txt", "summary.json", "summary.md",
                                         "versions.txt"])
                self.assertEqual((js["subject"], js["finished"], js["checks_failed"]), (subject, True, 0))
                units = {(u, str(r)) for u in B.UNITS for r in range(1, p["reps"] + 1)}
                for k in ("alloc_after_writes_bytes", "write_tps", "wal_writes_bytes"):
                    self.assertEqual({(r["method"], r["rep"]) for r in rows if r["metric"] == k}, units, k)
                forks = {(m, rep) for m, rep in units if m.endswith("_fork")}
                self.assertEqual({(r["method"], r["rep"]) for r in rows
                                  if r["metric"] == "fork_files_left" and r["value"] == "0"}, forks)
                self.assertFalse([r for r in rows if r["rep"] == "0"], "the warm-up is recorded")
                harness = [r for r in rows if r["method"] == "harness" and r["metric"] == "time_to_answer_ms"]
                self.assertEqual([r["rep"] for r in harness], [str(r) for r in range(1, p["harness_reps"] + 1)])
                setup = {r["metric"]: r["value"] for r in rows if r["experiment"] == "setup"}
                self.assertEqual((setup["write_xacts_per_client"], setup["write_xacts_total"]),
                                 (str(p["xacts"]), str(4 * p["xacts"])))
                self.assertEqual(left, [], "left on the filesystems after the run")

    def test_every_cluster_runs_with_the_golden_copys_settings_that_the_write_test_relies_on(self):
        """No mid-test checkpoint (README.md "Method"): max_wal_size and checkpoint_timeout as the golden copy sets
        them, in the golden copy, every source and every fork; and no autovacuum in any."""
        for quick, p, _ in MODES:
            with self.subTest(quick=quick):
                *_, events, _ = run_main(quick)
                starts = [(how, d, conf) for how, d, conf in events if how in ("start", "popen")]
                n_forks = len(B.CONFIGS) * (1 + p["reps"])
                self.assertEqual(len([s for s in starts if s[0] == "popen"]), n_forks)
                self.assertEqual(len(starts), 1 + len(B.CONFIGS) + 1 + p["reps"] * len(B.UNITS) + n_forks)
                for how, d, conf in starts:
                    self.assertEqual({k: conf.get(k) for k in ("max_wal_size", "checkpoint_timeout", "autovacuum")},
                                     {"max_wal_size": "2GB", "checkpoint_timeout": "1h", "autovacuum": "off"}, d)

    def test_the_checkpoint_trigger_is_the_golden_copys(self):
        _, rows, *_ = run_main(True)
        setup = {r["metric"]: r["value"] for r in rows if r["experiment"] == "setup"}
        self.assertEqual((setup["max_wal_size_bytes"], setup["checkpoint_completion_target"],
                          setup["wal_segment_size_bytes"]), (str(2 * 1024**3), "0.9", str(16 * MIB)))
        self.assertEqual(check.checkpoint_trigger(rows), 1040 * MIB)

    def test_the_golden_copy_and_every_source_are_checkpointed_before_their_use(self):
        """The golden copy after its load and VACUUM; each source after its row-count pass, before any reading."""
        *_, events, _ = run_main(True)
        golden = [e[2] for e in events if e[0] == "sql" and e[1].endswith("/golden")]
        self.assertEqual(golden[golden.index("VACUUM (FREEZE, ANALYZE)") + 1], "CHECKPOINT")
        rowcount = " ".join(C.ROWCOUNT_SQL.split())
        for i, (how, d, _) in enumerate(events):
            if how == "start" and d.endswith("/src"):
                sql = [e[2] for e in events[i + 1:] if e[0] == "sql" and e[1] == d][:2]
                self.assertEqual(sql, [rowcount, "CHECKPOINT"], d)

    def test_every_fork_server_is_stopped_by_a_fast_shutdown_while_it_runs(self):
        """Proc asserts that the signal reaches a running server and that the wait follows it; each fork's server
        gets SIGINT once, before its directory is dropped."""
        for quick, p, _ in MODES:
            with self.subTest(quick=quick):
                *_, events, _ = run_main(quick)
                forks = [d for how, d, _ in events if how == "popen"]
                self.assertEqual([(d, sig) for how, d, sig in events if how == "signal"],
                                 [(d, signal.SIGINT) for d in forks])


if __name__ == "__main__":
    unittest.main()
