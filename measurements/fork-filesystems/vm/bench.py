#!/usr/bin/env python3
"""Guest-side benchmark: database-fork's block-sharing fork of a PostgreSQL cluster, measured on XFS with reflink, on
ZFS and on Btrfs, for its disk cost after the same writes.

usage: bench.py OUTDIR [--quick]
  OUTDIR gets raw.csv, summary.md, checks.txt, versions.txt, settings.txt and, last, summary.json. Exit 0 only when the
  run finished and every check passed (check.py). README.md has the method and the figures.

Configurations (CONFIGS): xfs, a copy by cp -a --reflink=always on an XFS filesystem with reflink=1; zfs8k and
zfs128k, a snapshot of the source's dataset and a clone of it, the datasets' recordsize 8 KiB (PostgreSQL's page) or
128 KiB (ZFS's default); btrfs_snap, a snapshot of the source's subvolume, and btrfs_reflink, a copy by
cp -a --reflink=always, on Btrfs (database-fork's two cluster methods). Each configuration has its fork unit
({cfg}_fork) and its baseline ({cfg}_source: the source never forked, the same writes).
"""
import argparse
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import time
import traceback

# Run with python3 -I: the slice's own modules are found here only.
HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import check  # noqa: E402
import common as C  # noqa: E402
import figures as F  # noqa: E402
import filesystems as FS  # noqa: E402
import fs  # noqa: E402
from common import Fatal, Server, Target, log, mono_ns, ms, run, sudo  # noqa: E402

# database-fork's FULL and QUICK, cut to the units this slice runs. The write test is a fixed amount of work, the same
# for every unit: xacts transactions for each of CLIENTS clients (pgbench -t), about the size of database-fork's 60 s
# (full) or 10 s (quick) write test. It is stopped, and the unit failed, at write_timeout_s, three times database-fork's
# length, so that every unit at its limit still fits run.sh's LIMIT_S (test_bench.py Budget).
CLIENTS = 4
FULL = {"reps": 5, "xacts": 30000, "write_timeout_s": 180, "harness_reps": 20, "min_n": 5}
QUICK = {"reps": 2, "xacts": 9000, "write_timeout_s": 30, "harness_reps": 5, "min_n": 2}
SUBJECTS = {False: ("pgbench-1gb", 68), True: ("pgbench-q1", 5)}     # database-fork's names and pgbench scales
# name: (filesystem, fork method, ZFS recordsize)
CONFIGS = {"xfs": ("xfs", "reflink", None), "zfs8k": ("zfs", "clone", 8192), "zfs128k": ("zfs", "clone", 131072),
           "btrfs_snap": ("btrfs", "snapshot", None), "btrfs_reflink": ("btrfs", "reflink", None)}
UNITS = [f"{c}_{who}" for c in CONFIGS for who in ("source", "fork")]
WORK = os.path.expanduser("~/ff-work")     # on the root disk: the golden copy and the logs are in no reading
SRC_WAL, FORK_WAL = f"{FS.WAL_MNT}/src", f"{FS.WAL_MNT}/fork"
FORK_PORT = C.SRC_PORT + 1
BTRFS_SUBVOL_INO = 256     # the inode number of every Btrfs subvolume's root directory


def remove_dir(d, ino=lambda p: os.lstat(p).st_ino):
    """Remove d if it is there: a Btrfs subvolume (its root directory is inode 256) is deleted as one, as only
    btrfs subvolume delete can; any other directory is removed as a tree."""
    if not os.path.lexists(d):
        return
    if ino(d) == BTRFS_SUBVOL_INO:
        sudo("btrfs", "subvolume", "delete", d)
    else:
        shutil.rmtree(d)


def delta_rows(rec, method, exp, rep, name, a, b, note=""):
    """One row per quantity of two readings: {quantity}_{name}_bytes = b - a."""
    for k, v in F.deltas(a, b).items():
        rec(method, exp, rep, f"{k}_{name}_bytes", v, "bytes", note)


class Config:
    def __init__(self, name):
        self.name = name
        self.kind, self.method, self.recordsize = CONFIGS[name]
        if self.kind == "xfs":
            self.mnt, self.fsobj = FS.XFS_MNT, fs.Xfs(FS.XFS_MNT)
        elif self.kind == "btrfs":
            self.mnt, self.fsobj = FS.BTRFS_MNT, fs.Btrfs(FS.BTRFS_MNT)
        else:
            self.mnt, self.fsobj = FS.ZFS_MNT, fs.Zfs(FS.POOL)
        self.src, self.fork = f"{self.mnt}/src", f"{self.mnt}/fork"


class Fork:
    def __init__(self, cfg, proc, logfile):
        self.cfg, self.proc, self.logfile = cfg, proc, logfile
        self.target = Target(Server(FORK_PORT, role="fork"), C.DB, "fork")
        self.files = []

    @property
    def running(self):
        return self.proc is not None and self.proc.poll() is None


class Bench:
    def __init__(self, out, subject, scale, p):
        self.out, self.subject, self.scale, self.p = out, subject, scale, p
        self.golden, self.logs = f"{WORK}/golden", f"{WORK}/logs"
        shutil.rmtree(self.logs, ignore_errors=True)
        os.makedirs(self.logs)
        self.rec = C.Rec(f"{out}/raw.csv", subject)
        self.src = Server(C.SRC_PORT, role="source")
        self.srcT = Target(self.src, C.DB, "source")
        self.wal = fs.Xfs(FS.WAL_MNT)
        self.forkobj = None

    # ------------------------------------------------------------ clusters
    def start_cluster(self, datadir, logfile):
        r = run([C.pgbin("pg_ctl"), "-D", datadir, "-l", logfile, "-w", "-t", "600", "-s", "start"], check=False)
        if r.returncode != 0:
            raise Fatal(f"server in {datadir} did not start")

    def stop_cluster(self, datadir):
        if os.path.exists(f"{datadir}/postmaster.pid"):
            run([C.pgbin("pg_ctl"), "-D", datadir, "-m", "fast", "-w", "-t", "600", "-s", "stop"], check=False)

    def stop_fork(self):
        f = self.forkobj
        if f is not None and f.proc is not None:
            if f.proc.poll() is None:
                f.proc.send_signal(signal.SIGINT)     # fast shutdown
                try:
                    f.proc.wait(600)
                except subprocess.TimeoutExpired:
                    f.proc.kill()
                    f.proc.wait()
            f.proc = None

    def servers(self):
        return [self.src] + ([self.forkobj.target.server] if self.forkobj and self.forkobj.running else [])

    def kill_all(self):
        """No server and no cluster left: every cluster, snapshot, clone and subvolume, and every WAL directory,
        removed."""
        self.stop_fork()
        self.forkobj = None
        run(["pkill", "-u", str(os.getuid()), "-x", "pgbench"], check=False)
        btrfs = (f"{FS.BTRFS_MNT}/fork", f"{FS.BTRFS_MNT}/src")
        for d in (f"{FS.XFS_MNT}/src", f"{FS.XFS_MNT}/fork", f"{FS.ZFS_MNT}/src", f"{FS.ZFS_MNT}/fork", *btrfs,
                  self.golden):
            self.stop_cluster(d)
        run(["pkill", "-u", str(os.getuid()), "-x", "postgres"], check=False)
        time.sleep(0.5)
        names = sudo("zfs", "list", "-H", "-o", "name", "-t", "filesystem,snapshot", "-r", FS.POOL).stdout.split()
        if f"{FS.POOL}/src" in names:
            sudo("zfs", "destroy", "-R", f"{FS.POOL}/src")     # its snapshot and the clone made of it with it
        if f"{FS.POOL}/fork" in sudo("zfs", "list", "-H", "-o", "name", "-r", FS.POOL).stdout.split():
            sudo("zfs", "destroy", "-r", f"{FS.POOL}/fork")
        for d in btrfs:
            remove_dir(d)
        for d in (f"{FS.XFS_MNT}/src", f"{FS.XFS_MNT}/fork", SRC_WAL, FORK_WAL):
            if os.path.lexists(d):
                shutil.rmtree(d)
        for d in (f"{FS.ZFS_MNT}/src", f"{FS.ZFS_MNT}/fork"):     # a destroyed dataset's empty mount point
            if os.path.lexists(d) and run(["mountpoint", "-q", d], check=False).returncode != 0:
                sudo("rmdir", d)

    # ------------------------------------------------------------ golden copy and source (database-fork's)
    def build_golden(self):
        t0 = mono_ns()
        shutil.rmtree(self.golden, ignore_errors=True)
        os.makedirs(self.golden, 0o700)
        run([C.pgbin("initdb"), "-D", self.golden, "-U", "postgres", "--auth=trust"])
        with open(f"{self.golden}/postgresql.conf", "a") as f:
            f.write(f"port = {C.SRC_PORT}\nlisten_addresses = ''\nunix_socket_directories = '{C.SOCK}'\n"
                    "shared_buffers = 512MB\nmax_wal_size = 2GB\nmax_connections = 50\n"
                    "checkpoint_timeout = 1h\n"
                    # no background maintenance in any cluster made from the golden copy: its writes would move a
                    # disk reading and are no part of a fork's cost
                    "autovacuum = off\n")
        self.start_cluster(self.golden, f"{self.logs}/golden.log")
        g = Server(C.SRC_PORT)
        g.q("postgres", f"CREATE DATABASE {C.DB}")
        run([C.pgbin("pgbench"), "-i", "-s", str(self.scale), "-q", C.DB], env=g.env())
        g.q(C.DB, "CREATE TABLE fork_marker(tag text)")
        g.q(C.DB, "VACUUM (FREEZE, ANALYZE)")     # settled: nothing left for maintenance in the copies made of it
        g.checkpoint()
        self.rec("-", "setup", "-", "autovacuum", g.q("postgres", "SHOW autovacuum"), "setting",
                 "in the golden copy and every cluster made from it")
        self.rec("-", "setup", "-", "db_bytes", g.q("postgres", f"SELECT pg_database_size('{C.DB}')"), "bytes", "")
        self.rec("-", "setup", "-", "tables", g.q(C.DB, "SELECT count(*) FROM pg_class c JOIN pg_namespace n ON n.oid ="
                 " c.relnamespace WHERE c.relkind IN ('r','p') AND n.nspname NOT IN ('pg_catalog','information_schema')"),
                 "count", "user tables including pgbench_* and fork_marker")
        self.rec("-", "setup", "-", "data_checksums", g.q("postgres", "SHOW data_checksums"), "setting", "")
        self.rec("-", "setup", "-", "server_version", g.q("postgres", "SHOW server_version_num"), "version", "")
        for k, sql, unit in (("max_wal_size_bytes", "SELECT pg_size_bytes(current_setting('max_wal_size'))", "bytes"),
                             ("checkpoint_completion_target", "SHOW checkpoint_completion_target", "setting"),
                             ("wal_segment_size_bytes", "SELECT pg_size_bytes(current_setting('wal_segment_size'))",
                              "bytes")):
            self.rec("-", "setup", "-", k, g.q("postgres", sql), unit, "the checkpoint trigger's (check.py)")
        self.stop_cluster(self.golden)
        self.rec("-", "setup", "-", "golden_build_s", f"{(mono_ns() - t0) / 1e9:.1f}", "s", "")

    def fresh_source(self, cfg):
        """The starting state of every unit: a real copy (no shared blocks) of the golden cluster on the
        configuration's filesystem (on Btrfs in a subvolume, for both methods, as database-fork's source), its WAL on
        the WAL filesystem, page cache dropped, server started."""
        self.kill_all()
        if cfg.kind == "xfs":
            os.mkdir(cfg.src, 0o700)
        else:
            if cfg.kind == "btrfs":
                sudo("btrfs", "subvolume", "create", cfg.src)
            else:
                sudo("zfs", "create", "-o", f"recordsize={cfg.recordsize}", f"{FS.POOL}/src")
            sudo("chown", f"{os.getuid()}:{os.getgid()}", cfg.src)
            sudo("chmod", "0700", cfg.src)
        for e in sorted(os.listdir(self.golden)):
            if e != "pg_wal":
                run(["cp", "-a", "--reflink=never", f"{self.golden}/{e}", f"{cfg.src}/"])
        run(["cp", "-a", "--reflink=never", f"{self.golden}/pg_wal", SRC_WAL])
        os.symlink(SRC_WAL, f"{cfg.src}/pg_wal")
        os.sync()
        # the page cache only: the ZFS ARC keeps what it holds (README.md "What this does not cover")
        sudo("sh", "-c", "echo 3 > /proc/sys/vm/drop_caches")
        self.start_cluster(cfg.src, f"{self.logs}/src.log")

    def prep(self, cfg):
        self.fresh_source(cfg)
        C.rowcount_hash(self.srcT)
        self.src.checkpoint()

    # ------------------------------------------------------------ readings
    def reading(self, cfg, at):
        """An accepted reading of the configuration's filesystem and the WAL filesystem (fs.stable_reading), after a
        CHECKPOINT on every live server. Returns (reading, bytes the settle freed)."""
        servers = self.servers()
        for s in servers:
            s.checkpoint()

        def before(i):
            C.check_maintenance(servers, f"before reading {at}, try {i}")
            # The measured filesystem only. The WAL filesystem is not waited for: PostgreSQL's background writer keeps
            # open the removed segment it last wrote to until it writes into another one, which an idle server may
            # never do (database-fork saw it), so a wait would stop the run (check.py NEGATIVE_OK says what that
            # waives).
            C.wait_released(cfg.mnt)
        try:
            return fs.stable_reading(cfg.fsobj, self.wal, before, log=log)
        except fs.Unsettled as e:
            raise C.Stop(f"{cfg.name} reading {at}: {e}")

    def exclusive(self, cfg, f):
        """The fork's own blocks: XFS, its files' extents not shared (filefrag); Btrfs, its files' exclusive bytes
        (btrfs filesystem du); ZFS, the clone's used, with its written and the snapshot's used."""
        try:
            if cfg.kind in ("xfs", "btrfs"):
                return {"excl": cfg.fsobj.exclusive(f.files)["exclusive"]}
            c = cfg.fsobj.props(f"{FS.POOL}/fork", ["used", "written"])
            s = cfg.fsobj.props(f"{FS.POOL}/src@fork", ["used"])
            return {"excl": c["used"], "clone_written": c["written"], "snap_used": s["used"]}
        except fs.Unsettled as e:
            raise C.Stop(f"{cfg.name} exclusive bytes: {e}")

    EXCL_NOTES = {"xfs": "filefrag -v: the fork's data files' extents without the shared flag, WAL excluded",
                  "btrfs": "btrfs filesystem du: the fork's data files' exclusive bytes, WAL excluded",
                  "zfs": "the clone's used: blocks only the clone references"}

    def rec_excl(self, cfg, method, exp, rep, at, ex):
        notes = {"excl": self.EXCL_NOTES[cfg.kind],
                 "clone_written": "the clone's written: bytes written to it since its origin snapshot",
                 "snap_used": "the origin snapshot's used: the source's blocks only the snapshot still references"}
        for k, v in ex.items():
            self.rec(method, exp, rep, f"{k}_{at}_bytes", v, "bytes", notes[k])

    # ------------------------------------------------------------ the fork itself
    def fork(self, cfg):
        """The block-sharing fork of the source cluster, timed from just before its first action to the first answer
        of a new connection to the fork: the data directory shared (xfs and btrfs_reflink: cp -a --reflink=always;
        btrfs_snap: a snapshot of the source's subvolume, taken as the user, as database-fork took it; ZFS: snapshot
        and clone), its WAL shared on the WAL filesystem (cp -a --reflink=always), postmaster.pid removed, its server
        started. Returns (Fork or None, elapsed ns or None, error text or None)."""
        logfile = f"{self.logs}/fork.log"
        t0 = mono_ns()
        if cfg.method == "reflink":
            os.mkdir(cfg.fork, 0o700)
            r = run(["cp", "-a", "--reflink=always", f"{cfg.src}/.", f"{cfg.fork}/"], check=False)
        elif cfg.method == "snapshot":
            r = run(["btrfs", "subvolume", "snapshot", cfg.src, cfg.fork], check=False)
        else:
            r = run(["sudo", "-n", "zfs", "snapshot", f"{FS.POOL}/src@fork"], check=False)
            if r.returncode == 0:
                r = run(["sudo", "-n", "zfs", "clone", "-o", f"recordsize={cfg.recordsize}", f"{FS.POOL}/src@fork",
                         f"{FS.POOL}/fork"], check=False)
        if r.returncode == 0:
            r = run(["cp", "-a", "--reflink=always", SRC_WAL, FORK_WAL], check=False)
        if r.returncode != 0:
            return None, None, r.stderr
        for name in ("postmaster.pid", "pg_wal"):     # the parent's server's, and the link to the parent's WAL
            try:
                os.remove(f"{cfg.fork}/{name}")
            except FileNotFoundError:
                pass
        os.symlink(FORK_WAL, f"{cfg.fork}/pg_wal")
        with open(logfile, "w") as out:     # the server keeps its own copy of the descriptor
            f = Fork(cfg, subprocess.Popen([C.pgbin("postgres"), "-D", cfg.fork, "-p", str(FORK_PORT)],
                                           stdout=out, stderr=subprocess.STDOUT, start_new_session=True), logfile)
        self.forkobj = f
        t1 = C.first_answer(f.target, t0 + 1800 * 10**9, alive=lambda: f.proc.poll() is None)
        f.files = [os.path.join(cfg.fork, e) for e in os.listdir(cfg.fork) if e != "pg_wal"]
        if t1 is None:
            lines = [ln for ln in open(logfile, errors="replace").read().splitlines() if "FATAL" in ln or "PANIC" in ln]
            return f, None, "server did not answer: " + (lines[-1] if lines else "no FATAL or PANIC line in its log")
        return f, t1 - t0, None

    def drop(self, cfg):
        self.stop_fork()
        self.forkobj = None
        if cfg.method == "reflink":
            shutil.rmtree(cfg.fork)
        elif cfg.method == "snapshot":
            sudo("btrfs", "subvolume", "delete", cfg.fork)
        else:
            sudo("zfs", "destroy", f"{FS.POOL}/fork")
            sudo("zfs", "destroy", f"{FS.POOL}/src@fork")
        shutil.rmtree(FORK_WAL)

    def left_after_drop(self, cfg, f):
        """What of the fork is still there after its drop: its files, its WAL directory and its data directory (XFS,
        Btrfs) or its clone and snapshot (ZFS)."""
        left = sum(os.path.lexists(x) for x in f.files) + os.path.lexists(FORK_WAL)
        if cfg.kind != "zfs":
            left += os.path.lexists(cfg.fork)
        else:
            names = sudo("zfs", "list", "-H", "-o", "name", "-t", "filesystem,snapshot", "-r", FS.POOL).stdout.split()
            left += sum(n in names for n in (f"{FS.POOL}/fork", f"{FS.POOL}/src@fork"))
        return left

    def check_recordsize(self, cfg):
        """The clone has the configuration's recordsize (a clone takes its properties from its parent dataset, the
        pool's root, not from its origin, so it is set on the clone) and so has the source."""
        for ds in (f"{FS.POOL}/src", f"{FS.POOL}/fork"):
            got = F.int_values(sudo("zfs", "get", "-Hp", "-o", "property,value", "recordsize", ds).stdout,
                               ["recordsize"])["recordsize"]
            if got != cfg.recordsize:
                raise C.Stop(f"{ds} has recordsize {got}, not {cfg.recordsize}")

    # ------------------------------------------------------------ verification and writes (database-fork's)
    def verify(self, f, method, exp, rep):
        ok = C.rowcount_hash(f.target) == C.rowcount_hash(self.srcT)
        self.rec(method, exp, rep, "complete", int(ok), "flag",
                 "row count of every table equals the parent's" if ok else "row counts differ from the parent's")
        ind = C.independent(f.target, self.srcT, f"{exp}-{rep}-{method}")
        self.rec(method, exp, rep, "independent", int(ind == "ok"), "flag", self.rec.err_note(ind) if ind != "ok" else "")

    def write_test(self, t, method, exp, rep):
        """The same work for every unit: pgbench -t, CLIENTS clients of xacts transactions each, stopped at
        write_timeout_s. Records its transactions, its elapsed time and its tps; a unit whose write test did not
        finish, failed or did another number of transactions is failed."""
        n, limit = self.p["xacts"], self.p["write_timeout_s"]
        args = ["-n", "-c", str(CLIENTS), "-j", str(CLIENTS), "-t", str(n)]
        what = f"pgbench {' '.join(args)}"
        w0 = t.server.lsn()
        t0 = mono_ns()
        try:
            tps, out = C.pgbench(t, args, f"{self.logs}/pgbench.txt", timeout=limit)
        except subprocess.TimeoutExpired:
            self.rec(method, exp, rep, "failed", 1, "flag", f"write test: {what} did not finish within {limit} s")
            return
        elapsed = (mono_ns() - t0) / 1e9
        if tps is None:
            self.rec(method, exp, rep, "failed", 1, "flag", "write test: " + self.rec.err_note(out[-300:]))
            return
        done = re.findall(r"number of transactions actually processed: (\d+)", out)
        if not done or int(done[-1]) != CLIENTS * n:
            self.rec(method, exp, rep, "failed", 1, "flag", f"write test: {what} processed "
                     f"{done[-1] if done else 'an unknown number of'} transactions, not {CLIENTS * n}")
            return
        self.rec(method, exp, rep, "write_tps", tps, "tps", what)
        self.rec(method, exp, rep, "write_elapsed_s", f"{elapsed:.1f}", "s", f"{what}, wall clock")
        self.rec(method, exp, rep, "write_xacts", done[-1], "count", "transactions of the write test, all clients")
        self.rec(method, exp, rep, "wal_writes_bytes", t.server.lsn() - w0, "bytes", "LSN advance during the write test")

    # ------------------------------------------------------------ units
    def harness(self):
        """Fixed cost of the timing path itself: the same first-answer poll against the source, no fork."""
        self.prep(Config("xfs"))
        for r in range(1, self.p["harness_reps"] + 1):
            t0 = mono_ns()
            t1 = C.first_answer(self.srcT, t0 + 60 * 10**9)
            self.rec("harness", "harness", r, "time_to_answer_ms", ms(t1 - t0), "ms", "first-answer poll against the source")

    def readings(self, cfg, method, exp, rep, at, R):
        u, freed = self.reading(cfg, at)
        R(method, exp, rep, f"settle_freed_{at}_bytes", freed, "bytes",
          "freed by the first settle of the accepted try (XFS: everything freed while prealloc -s ran, the dropped "
          "preallocations and deferred inode frees; ZFS, Btrfs: 0)")
        return u

    def baseline(self, cfg, rep):
        """The source never forked, with the same preparation and steps as a fork unit."""
        method, exp, R = f"{cfg.name}_source", "idle_ckpt", self.rec
        self.prep(cfg)
        u0 = self.readings(cfg, method, exp, rep, "u0", R)
        u0b = self.readings(cfg, method, exp, rep, "u0b", R)
        delta_rows(R, method, "control", rep, "control", u0, u0b, "two readings with nothing in between")
        C.rowcount_hash(self.srcT)
        self.src.q(C.DB, "INSERT INTO fork_marker VALUES ('baseline') RETURNING 1")
        self.write_test(self.srcT, method, exp, rep)
        u1 = self.readings(cfg, method, exp, rep, "u1", R)
        delta_rows(R, method, exp, rep, "after_writes", u0, u1, "growth of a database that was never forked")

    def idle_unit(self, cfg, rep, rec=True):
        method, exp = f"{cfg.name}_fork", "idle_ckpt"
        R = self.rec if rec else (lambda *a, **k: None)
        self.prep(cfg)
        u0 = self.readings(cfg, method, exp, rep, "u0", R)
        u0b = self.readings(cfg, method, exp, rep, "u0b", R)
        delta_rows(R, method, "control", rep, "control", u0, u0b, "two readings with nothing in between")
        lsn0 = self.src.lsn()
        f, el, err = self.fork(cfg)
        if el is None:
            R(method, exp, rep, "failed", 1, "flag", self.rec.err_note(err))
            if f is not None:
                self.drop(cfg)
            return
        src_wal = self.src.lsn() - lsn0
        R(method, exp, rep, "time_to_answer_ms", ms(el), "ms", "")
        R(method, exp, rep, "wal_at_fork_bytes", src_wal + f.target.server.lsn() - lsn0, "bytes",
          "LSN advance on both servers")
        # the data directory and the WAL are copied in two steps: the copy is the source's state only when the source
        # wrote no WAL from before the first to after the fork's first answer
        R(method, exp, rep, "consistent", int(src_wal == 0), "flag",
          "" if src_wal == 0 else f"the source wrote {src_wal} bytes of WAL during the fork")
        if cfg.kind == "zfs":
            self.check_recordsize(cfg)
        uf = self.readings(cfg, method, exp, rep, "at_fork", R)
        delta_rows(R, method, exp, rep, "at_fork", u0, uf)
        ex = self.exclusive(cfg, f)
        if rec:
            self.rec_excl(cfg, method, exp, rep, "at_fork", ex)
        cfg.fsobj.settle()
        R(method, "control", rep, "control_excl_bytes", self.exclusive(cfg, f)["excl"] - ex["excl"], "bytes",
          "the fork's exclusive bytes read twice with a settle in between")
        if rec:     # the warm-up, as database-fork's, neither verifies nor writes
            self.verify(f, method, exp, rep)
            self.write_test(f.target, method, exp, rep)
        u1 = self.readings(cfg, method, exp, rep, "u1", R)
        if rec:
            self.rec_excl(cfg, method, exp, rep, "after_writes", self.exclusive(cfg, f))
        delta_rows(R, method, exp, rep, "after_writes", u0, u1, "growth from before the fork to after the write test")
        self.drop(cfg)
        u2 = self.readings(cfg, method, exp, rep, "u2", R)
        delta_rows(R, method, exp, rep, "freed_on_drop", u2, u1, "allocation released by dropping the fork")
        R(method, exp, rep, "left_after_drop_bytes", u2["alloc"] - u0["alloc"], "bytes",
          "allocated after the drop less before the fork: what the source's own writes (checkpoints) left")
        if "ds" in u0:
            R(method, exp, rep, "ds_left_after_drop_bytes", u2["ds"] - u0["ds"], "bytes",
              "the datasets' used after the drop less before the fork, the pool's own metadata left out")
        R(method, exp, rep, "fork_files_left", self.left_after_drop(cfg, f), "count",
          "the fork's files, data directory or clone and snapshot, and WAL directory still present after the drop")

    def run_all(self):
        self.kill_all()
        self.build_golden()
        n = self.p["xacts"]
        self.rec("-", "setup", "-", "write_xacts_per_client", n, "count", f"pgbench -t {n}, {CLIENTS} clients")
        self.rec("-", "setup", "-", "write_xacts_total", CLIENTS * n, "count", "transactions of every write test")
        for c in CONFIGS:     # one unrecorded unit per configuration, so that no recorded unit is a filesystem's first
            log(f"{self.subject}: warm-up {c}")
            self.idle_unit(Config(c), 0, rec=False)
        log(f"{self.subject}: harness overhead")
        self.harness()
        reps = self.p["reps"]
        for r in range(1, reps + 1):
            for i in range(len(UNITS)):
                u = UNITS[(i + r - 1) % len(UNITS)]
                name, who = u.rsplit("_", 1)
                log(f"{self.subject}: idle_ckpt {u} {r}/{reps}")
                self.baseline(Config(name), r) if who == "source" else self.idle_unit(Config(name), r)
        self.kill_all()


def versions(out):
    with open(f"{out}/versions.txt", "w") as f:
        for cmd in (["uname", "-srm"], ["sh", "-c", "lscpu | grep -E 'Model name|^CPU\\(s\\)'"], ["sh", "-c", "free -b | sed -n 2p"],
                    [C.pgbin("postgres"), "--version"], [C.pgbin("pgbench"), "--version"], ["mkfs.xfs", "-V"],
                    ["zfs", "version"], ["mkfs.btrfs", "--version"], ["cp", "--version"], ["python3", "--version"],
                    ["findmnt", "-no", "SOURCE,FSTYPE,OPTIONS", FS.XFS_MNT], ["findmnt", "-no", "SOURCE,FSTYPE,OPTIONS", FS.WAL_MNT],
                    ["findmnt", "-no", "SOURCE,FSTYPE,OPTIONS", FS.ZFS_MNT],
                    ["findmnt", "-no", "SOURCE,FSTYPE,OPTIONS", FS.BTRFS_MNT]):
            r = run(cmd, check=False)
            f.write(f"$ {' '.join(cmd)}\n{r.stdout}{r.stderr}")


CONFIG_TEXT = {"xfs": "XFS, block size 4096, a copy by cp -a --reflink=always",
               "zfs8k": "ZFS, recordsize 8192 on the source's dataset and on the clone",
               "zfs128k": "ZFS, recordsize 131072 on the source's dataset and on the clone",
               "btrfs_snap": "Btrfs, a snapshot of the source's subvolume",
               "btrfs_reflink": "Btrfs, a copy by cp -a --reflink=always of the source's subvolume"}


def settings(out, p):
    """The filesystems' checks again (filesystems.verify), the settings each configuration uses, and the write test."""
    lines = FS.verify(run=lambda a: FS.default_run(["sudo", "-n", *a]))
    lines += [f"configuration {c}: {CONFIG_TEXT[c]}" for c in CONFIGS]
    lines.append(f"write test: pgbench -n -c {CLIENTS} -j {CLIENTS} -t {p['xacts']} ({p['xacts']} transactions per "
                 f"client, {CLIENTS * p['xacts']} in all), the same in every unit; stopped and the unit failed at "
                 f"{p['write_timeout_s']} s")
    with open(f"{out}/settings.txt", "w") as f:
        f.write("\n".join(lines) + "\n")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("out")
    ap.add_argument("--quick", action="store_true")
    a = ap.parse_args()
    p = QUICK if a.quick else FULL
    subject, scale = SUBJECTS[a.quick]
    os.makedirs(a.out, exist_ok=True)
    os.makedirs(C.SOCK, exist_ok=True)
    versions(a.out)
    b = Bench(a.out, subject, scale, p)
    status = 1
    try:
        try:
            settings(a.out, p)
        except FS.Refuse as e:
            raise C.Stop(f"a check of the filesystems failed: {e}")
        b.run_all()
        status = 0
    except Exception as e:
        where = " <- ".join(f"{os.path.basename(fr.filename)}:{fr.lineno} {fr.name}"   # code locations only, no message text
                            for fr in reversed(traceback.extract_tb(e.__traceback__)) if fr.filename.startswith(HERE))
        safe = isinstance(e, C.Stop)     # the harness's own text: kept verbatim
        log(f"{subject}: run stopped: {type(e).__name__} at {where}" + (f": {e}" if safe else ""))
        b.rec("-", "run", "-", "failed", 1, "flag", f"Stop: {e}" if safe else b.rec.err_note(f"{type(e).__name__}: {e}"))
    finally:
        try:
            b.kill_all()
        except Exception:
            pass
    rows = check.read(f"{a.out}/raw.csv")
    bad = check.check(rows, p["min_n"])
    with open(f"{a.out}/summary.md", "w") as f:
        f.write(check.summary(rows, bad))
    with open(f"{a.out}/checks.txt", "w") as f:
        f.write("\n".join(f"CHECK FAILED: {x}" for x in bad) + "\n" if bad else "all checks passed\n")
    log(f"{subject}: {len(bad)} checks failed")
    # last: run.sh takes a run without summary.json as one that did not finish
    with open(f"{a.out}/summary.json", "w") as f:
        json.dump({"subject": subject, "quick": a.quick, "finished": status == 0, "checks_failed": len(bad),
                   "medians": check.medians(rows)}, f, indent=1, sort_keys=True)
    sys.exit(status or (1 if bad else 0))


if __name__ == "__main__":
    main()
