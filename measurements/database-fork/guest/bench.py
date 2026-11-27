#!/usr/bin/env python3
"""Guest-side benchmark: ways to fork a PostgreSQL database, measured on one btrfs data disk.

usage: bench.py OUTDIR SUBJECT [--quick] [--no-neon]
  SUBJECT is pgbench:<name>:<scale>, dump:<name>:<path to a custom-format pg_dump file> or
  synthetic:<name>:<rows> (a small dump made in the VM). OUTDIR gets raw.csv, summary.md, checks.txt,
  versions.txt, disk-after-clean.txt, clock-steps.csv and, for a dump, leakcheck.txt. Exit 0 only when the run finished and
  every check passed. Methods (README.md has the table): dump, wal_log, file_copy, file_clone, snap, cpreflink, neon.
"""
import argparse
import glob
import os
import re
import secrets
import shutil
import signal
import statistics
import subprocess
import sys
import threading
import time
import traceback

import psycopg

import check
import common as C
import sysguard
from common import Fatal, Server, Target, log, mono_ns, ms, run, sudo

# run.sh starts this script from an asynchronous subshell, which bash starts with SIGINT ignored, and Python keeps an
# ignored SIGINT ignored: run.sh's interrupt would then do nothing. With Python's own handler it raises
# KeyboardInterrupt, so main's cleanup runs (servers stopped, Neon's stack taken down); servers and clients started
# after this no longer inherit the ignored signal either.
signal.signal(signal.SIGINT, signal.default_int_handler)

DB_METHODS = ("dump", "wal_log", "file_copy", "file_clone")
CLUSTER_METHODS = ("snap", "cpreflink")
COPYING = ("dump", "wal_log", "file_copy")       # a fork costs a full copy of the data
IDLE_METHODS = ["dump", "wal_log", "file_copy", "file_clone", "snap"]
LOADED_METHODS = ["dump", "wal_log", "file_clone", "snap", "cpreflink"]
SERIES = [("dump", "fan"), ("dump", "chain"), ("wal_log", "fan"), ("wal_log", "chain"),
          ("file_copy", "fan"), ("file_copy", "chain"), ("file_clone", "fan"), ("file_clone", "chain"),
          ("snap", "fan_running"), ("snap", "fan_stopped"), ("snap", "chain")]
VERIFY_AT = (1, 2, 10)                          # and the last fork of a series
DISK_AT = (1, 10, 100)                          # and the last fork of a series
DISK_RESERVE = 3_000_000_000                    # bytes kept free for metadata, WAL and the source's own growth
COPY_FACTOR = 1.3                               # a copy may be larger than pg_database_size of the source
REF_MIN_S = 6                                   # seconds of load before the fork, beyond the ramp, at least
MEM_FLOOR = 700_000_000                         # MemAvailable below this plus the verify reserve stops a series of
                                                # running forks (Bench.mem_stop)
MEM_SAMPLE_S = 0.1                              # MemAvailable is sampled this often while verifying fork 1 (OomGuard)
OOM_WAIT_S = 10                                 # seconds the kernel log is read again for an oom-kill (it may lag)
ROOT_RESERVE = 1_000_000_000                    # bytes kept free on the root disk (logs, Neon images) beyond a load's log
LOG_RATE_MAX = 2_000_000                        # bytes/s of per-transaction log: 20,000 transactions/s of 100 bytes,
                                                # four times the highest load rate the quick runs saw

FULL = dict(reps=5, write_s=60, dirty_s=10, ramp_s=10, series_max=100, harness_reps=20, min_n=5)
QUICK = dict(reps=2, write_s=10, dirty_s=3, ramp_s=3, series_max=11, harness_reps=5, min_n=2)


def root_free(path):
    return shutil.disk_usage(path).free


def verify_ks(n):
    """The forks the verify pass of a series of n forks scans: VERIFY_AT and the last."""
    return sorted({*VERIFY_AT, n} & set(range(1, n + 1)))


class Fork:
    def __init__(self, method, target, files, datadir=None, proc=None, logfile=None):
        self.method, self.target, self.files, self.datadir, self.proc, self.logfile = \
            method, target, files, datadir, proc, logfile

    @property
    def running(self):
        return self.proc is not None and self.proc.poll() is None


class OomGuard:
    """The verify reads of a series with every fork's server running (fan_running, snap's and Neon's), made from
    fork 1 on: its measure of the memory they take, and the safety net behind the memory limit (Bench.mem_stop).

    measure(f) runs the verify's reads of fork 1 and its source (row-count hash, object counts) right after fork 1 is
    made, with MemAvailable sampled before, every MEM_SAMPLE_S during and after each read; drop is the largest fall
    from the value before. run(fn, what, k, n) runs such a read and then reads the kernel log; sweep(what, k, n) reads
    it alone. Any oom-kill in it since the series began (`since`) stops the series: every kill is recorded under the
    series (oom_kill, at fork k, with `what` it was found at), and the source must still be the server it was, with
    its data (a connection held since the guard was made still answers, and its row-count hash equals the one
    measure read), or the run stops (Stop). The series then makes no further verify or disk figure, with `stop` as
    its note. A read that loses its server (psycopg.OperationalError) waits up to OOM_WAIT_S for a kill in the log;
    with none the error is raised again."""

    def __init__(self, b, src, method, exp, rep, since):
        self.b, self.src, self.where, self.since = b, src, (method, exp, rep), since
        self.held = src.server.conn()
        self.drop = self.want = self.stop = None

    def measure(self, f):
        low, done = [C.mem_available()], threading.Event()
        def sample():
            while not done.wait(MEM_SAMPLE_S):
                low.append(C.mem_available())
        th = threading.Thread(target=sample, daemon=True)
        th.start()
        try:
            C.rowcount_hash(f.target)
            low.append(C.mem_available())
            self.want = C.rowcount_hash(self.src)     # kept at once: a later read may lose its server
            low.append(C.mem_available())
            for t in (f.target, self.src):
                C.structure(t)
                low.append(C.mem_available())
        finally:
            done.set()
            th.join()
        self.drop = max(low[0] - min(low), 0)
        self.b.rec(*self.where, "verify_mem_drop_bytes", self.drop, "bytes",
                   f"largest fall of MemAvailable while verifying fork 1 ({len(low)} samples, every {MEM_SAMPLE_S} s and "
                   f"after each read)", k=1)

    def run(self, fn, what, k, n):
        """fn(), then the kernel log: True when fn's read was made, even if the log then stops the series (self.stop).
        A read that lost its server was not made."""
        if self.stop is not None:
            return False
        try:
            fn()
        except psycopg.OperationalError as e:
            end = mono_ns() + OOM_WAIT_S * 10**9
            kills = C.oom_kills(self.since)
            while not kills and mono_ns() < end:
                time.sleep(1)
                kills = C.oom_kills(self.since)
            if not kills:
                raise
            self.stop = self.oom_stop(kills, f"{what} (a read there lost its server)", k)
            return False
        self.sweep(what, k, n)
        return True

    def sweep(self, what, k, n):
        """The kernel log alone: self.stop is set when it holds an oom-kill since the series began."""
        if self.stop is not None:
            return
        kills = C.oom_kills(self.since)
        if kills:
            self.stop = self.oom_stop(kills, what, k)

    def oom_stop(self, kills, what, k):
        for t, pid, comm in kills:
            self.b.rec(*self.where, "oom_kill", pid, "pid", f"{t} {comm}: killed by the kernel (oom-kill), found at {what}", k=k)
        method, exp, rep = self.where
        hit = f"the source was hit by the oom-kill found at {what} of {method} {exp} rep {rep}: "
        try:
            self.held.execute("SELECT 1")
        except psycopg.Error:
            raise C.Stop(hit + "a connection held to it since the series began was lost (the server restarted)")
        try:
            h = C.rowcount_hash(self.src)
        except psycopg.Error:
            raise C.Stop(hit + "it did not answer its row-count hash")
        if self.want is not None and h != self.want:
            raise C.Stop(hit + "its row-count hash differs from the one read while verifying fork 1")
        answered = ("answered with its row-count hash unchanged" if self.want is not None else
                    "answered its row-count hash (none was read before it to compare)")
        return (f"limit: memory: the kernel killed {len(kills)} process(es) (oom-kill), found at {what}; the source "
                f"{answered}; no further verify or disk figure was made in this series")

    def after(self, n):
        self.b.rec(*self.where, "mem_available_after_verify_bytes", C.mem_available(), "bytes",
                   "MemAvailable after the last verify of the series (/proc/meminfo)", k=n)

    def close(self):
        try:
            self.held.close()
        except Exception:
            pass


def pg_error_text(e):
    d = e.diag if isinstance(e, psycopg.Error) else None
    if d is not None and d.message_primary:
        return d.message_primary + (f" ({d.message_detail})" if d.message_detail else "")
    return str(e)


class Bench:
    def __init__(self, out, subject, kind, arg, p):
        self.out, self.subject, self.kind, self.arg, self.p = out, subject, kind, arg, p
        self.base = f"{C.MNT}/mf/{subject}"
        self.golden, self.src_dir = f"{self.base}/golden", f"{self.base}/src"
        self.forks_dir = f"{self.base}/forks"
        # server and pgbench logs live on the root disk: on the data disk they would be counted in its allocation
        self.logs = os.path.expanduser(f"~/mf-work/{subject}/logs")
        self.errdir = f"{C.MNT}/mf/guest-only/{subject}"   # never copied out of the VM
        os.makedirs(out, exist_ok=True)
        os.makedirs(self.base, exist_ok=True)     # the parent btrfs needs for the golden subvolume and the forks
        shutil.rmtree(self.logs, ignore_errors=True)
        os.makedirs(self.logs)
        self.rec = C.Rec(f"{out}/raw.csv", subject, kind in ("dump", "synthetic"), self.errdir)
        self.src = Server(C.SRC_PORT, datadir=self.src_dir, logfile=f"{self.logs}/src.log", role="source")
        self.srcT = Target(self.src, C.DB, "source")
        self.forks = []           # cluster forks that exist on disk (for WAL accounting and cleanup)
        self.driver = None
        self.next_port = C.SRC_PORT + 1
        self.db_bytes = 0
        self.idle_median = {}
        self.clock = None         # C.ClockWatch, set by main
        self.span = None          # monotonic span of the current unit that a clock step would disturb
        self.last_L = {}          # fork window (us) of each loaded method in the current repetition

    # ------------------------------------------------------------ clusters
    def start_cluster(self, datadir, logfile):
        r = run([C.pgbin("pg_ctl"), "-D", datadir, "-l", logfile, "-w", "-t", "600", "-s", "start"], check=False)
        if r.returncode != 0:
            raise Fatal(f"server in {datadir} did not start")

    def stop_cluster(self, datadir):
        if os.path.exists(f"{datadir}/postmaster.pid"):
            run([C.pgbin("pg_ctl"), "-D", datadir, "-m", "fast", "-w", "-t", "600", "-s", "stop"], check=False)

    def stop_fork(self, f):
        if f.proc is not None:
            if f.proc.poll() is None:
                f.proc.send_signal(signal.SIGINT)     # fast shutdown
                try:
                    f.proc.wait(600)
                except subprocess.TimeoutExpired:
                    f.proc.kill()
                    f.proc.wait()
            f.proc = None

    def start_fork(self, f):
        """Restart a stopped cluster fork (verification of a series)."""
        if f.running:
            return
        f.proc = subprocess.Popen([C.pgbin("postgres"), "-D", f.datadir, "-p", str(f.target.server.port)],
                                  stdout=open(f.logfile, "a"), stderr=subprocess.STDOUT, start_new_session=True)
        if C.first_answer(f.target, mono_ns() + 600 * 10**9, alive=lambda: f.proc.poll() is None) is None:
            raise Fatal(f"fork {f.target.name} did not restart")

    def drop(self, f):
        if f.method in DB_METHODS:
            self.wait_idle(self.src, f.target.db)
            self.src.q("postgres", f'DROP DATABASE "{f.target.db}"')
        else:
            self.stop_fork(f)
            if f.method == "snap":
                sudo("btrfs", "subvolume", "delete", f.datadir)
            else:
                shutil.rmtree(f.datadir)
            self.forks.remove(f)

    def servers(self):
        return [self.src] + [f.target.server for f in self.forks if f.running]

    def datadirs(self):
        return [self.src_dir] + [f.datadir for f in self.forks]

    def reading(self, method, exp, rep, at, full=False, k=""):
        """An allocation reading (C.alloc_reading); full adds the accounting by file. Every reading records, under
        the unit it belongs to (method, exp, rep; k in a series), the removed WAL segments still open it found
        (held_wal_segments, and their extents, shared ones included: held_wal_extents), the bytes of them it counted as
        WAL (held_wal_bytes; 0 when all their extents are shared) and how far its metadata can be from the metadata
        after their close (held_wal_meta_bound_bytes); all 0 when none is held. The warm-up's and the unrecorded idle
        readings' included."""
        # The driver's backend keeps open the WAL segment it last wrote to, also after a checkpoint has removed it,
        # and btrfs keeps the segment's extents allocated while it is open (seen with FILE_COPY, whose few WAL records
        # leave the driver on an old segment). It is closed while reading, so that it holds none; a segment another
        # process holds is counted as WAL by the reading.
        had = self.driver is not None
        self.close_driver()
        r = C.alloc_reading(self.servers(), self.datadirs(), self.src_dir if full else None)
        self.rec(method, exp, rep, "held_wal_segments", r["held_segments"], "count",
                 f"reading {at}: removed WAL segments still open", k=k)
        self.rec(method, exp, rep, "held_wal_extents", r["held_extents"], "count",
                 f"reading {at}: their extents, shared ones included", k=k)
        self.rec(method, exp, rep, "held_wal_bytes", r["held_wal"], "bytes",
                 f"reading {at}: removed WAL segments still open, counted as WAL", k=k)
        self.rec(method, exp, rep, "held_wal_meta_bound_bytes", r["held_meta_bound"], "bytes",
                 f"reading {at}: its metadata is within +- this of the metadata after their close", k=k)
        if had:
            self.driver = self.src.conn("postgres")
        return r

    def kill_all(self):
        for f in list(self.forks):
            self.stop_fork(f)
        run(["pkill", "-u", str(os.getuid()), "-x", "pgbench"], check=False)
        self.close_driver()
        for d in glob.glob(f"{self.forks_dir}/*") + [self.src_dir]:
            self.stop_cluster(d)
        run(["pkill", "-u", str(os.getuid()), "-x", "postgres"], check=False)
        time.sleep(0.5)
        for d in glob.glob(f"{self.forks_dir}/*"):
            if sudo("btrfs", "subvolume", "show", d, check=False).returncode == 0:
                sudo("btrfs", "subvolume", "delete", d)
            else:
                shutil.rmtree(d)
        self.forks = []
        self.next_port = C.SRC_PORT + 1

    def close_driver(self):
        if self.driver is not None:
            try:
                self.driver.close()
            except Exception:
                pass
            self.driver = None

    def new_subvol(self, path):
        sudo("btrfs", "subvolume", "create", path)
        sudo("chown", f"{os.getuid()}:{os.getgid()}", path)
        os.chmod(path, 0o700)

    # ------------------------------------------------------------ golden copy and source
    def build_golden(self):
        t0 = mono_ns()
        self.new_subvol(self.golden)
        run([C.pgbin("initdb"), "-D", self.golden, "-U", "postgres", "--auth=trust"])
        with open(f"{self.golden}/postgresql.conf", "a") as f:
            f.write(f"port = {C.SRC_PORT}\nlisten_addresses = ''\nunix_socket_directories = '{C.SOCK}'\n"
                    "shared_buffers = 512MB\nmax_wal_size = 2GB\nmax_connections = 50\n"
                    "checkpoint_timeout = 1h\n"
                    # no background maintenance in any cluster made from the golden copy (README.md, Background
                    # maintenance): its writes move a disk reading and are no part of a fork's cost
                    "autovacuum = off\n")
        glog = f"{self.logs}/golden.log"
        self.start_cluster(self.golden, glog)
        g = Server(C.SRC_PORT)
        g.q("postgres", f"CREATE DATABASE {C.DB}")
        env = g.env()
        if self.kind == "pgbench":
            scale = int(self.arg)
            run([C.pgbin("pgbench"), "-i", "-s", str(scale), "-q", C.DB], env=env)
        else:
            if self.kind == "synthetic":
                self.arg = self.make_synthetic(g, int(self.arg))
            r = run([C.pgbin("pg_restore"), "-d", C.DB, "--no-owner", "--no-privileges", self.arg], check=False, env=env)
            os.makedirs(self.errdir, exist_ok=True)
            with open(f"{self.errdir}/pg_restore.txt", "w") as f:
                f.write(r.stderr)
            n_err = sum(1 for line in r.stderr.splitlines() if "error:" in line)
            self.rec("-", "setup", "-", "restore_errors", n_err, "count",
                     "pg_restore error lines; their text stays in the VM")
            self.write_names(g)
            self.check_restore(g)
            if g.q(C.DB, "SELECT count(*) FROM pg_class WHERE relname LIKE 'pgbench\\_%'") != 0:
                raise Fatal("the dump already has relations named pgbench_*")
            run([C.pgbin("pgbench"), "-i", "-s", str(C.PGBENCH_SCALE_IN_DUMP), "-q", C.DB], env=env)
            self.rec("-", "setup", "-", "pgbench_scale_added", C.PGBENCH_SCALE_IN_DUMP, "scale",
                     "pgbench tables added to the restored database for the write and load tests")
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
        self.stop_cluster(self.golden)
        self.rec("-", "setup", "-", "golden_build_s", f"{(mono_ns() - t0) / 1e9:.1f}", "s", "")

    def make_synthetic(self, g, rows):
        """A custom-format dump with the features of an application database (an extension, foreign keys, a
        trigger, an enum, a GIN index on an operator class the extension owns), made in a scratch database of the golden cluster and dropped again.
        Used by the quick run so that the dump path is exercised without a real application dump."""
        g.q("postgres", "CREATE DATABASE synth_src")
        # names get a random prefix so that they occur nowhere in this source code (see leakcheck.py)
        sql = """
            CREATE EXTENSION btree_gin;
            CREATE TYPE @P@state AS ENUM ('@P@open', '@P@closed');
            CREATE TABLE @P@client (@P@client_id bigint PRIMARY KEY, @P@label text NOT NULL, @P@mail text);
            CREATE TABLE @P@booking (@P@booking_id bigint PRIMARY KEY, @P@client_ref bigint REFERENCES @P@client,
                                     @P@status @P@state, @P@memo text, @P@touched timestamptz);
            CREATE FUNCTION @P@touch() RETURNS trigger LANGUAGE plpgsql AS
                $$ BEGIN NEW.@P@touched := now(); RETURN NEW; END $$;
            CREATE TRIGGER @P@booking_touch BEFORE UPDATE ON @P@booking FOR EACH ROW EXECUTE FUNCTION @P@touch();
            INSERT INTO @P@client SELECT i, md5(i::text), md5(i::text) || '@example.org' FROM generate_series(1, @ROWS@) i;
            INSERT INTO @P@booking SELECT i, 1 + i % @ROWS@, '@P@open', repeat(md5(i::text), 2), now()
                FROM generate_series(1, 2 * @ROWS@) i;
            CREATE INDEX @P@client_label_gin ON @P@client USING gin (@P@label text_ops);
            CREATE INDEX @P@booking_client ON @P@booking (@P@client_ref);"""
        g.q("synth_src", sql.replace("@P@", "q" + secrets.token_hex(4)).replace("@ROWS@", str(rows)))
        path = f"{self.errdir}/synthetic.dump"
        os.makedirs(self.errdir, exist_ok=True)
        run([C.pgbin("pg_dump"), "-Fc", "-f", path, "synth_src"], env=g.env())
        g.q("postgres", "DROP DATABASE synth_src")
        self.rec("-", "setup", "-", "synthetic_dump_bytes", os.path.getsize(path), "bytes",
                 f"made in the VM: 2 tables of {rows} and {2 * rows} rows, foreign key, trigger, enum, btree_gin index")
        return path

    def write_names(self, g):
        """Object names of the restored database and the dump's table of contents (database name, owners),
        for leakcheck.py. Written only inside the VM."""
        sql = """
            SELECT nspname FROM pg_namespace WHERE nspname !~ '^pg_' AND nspname <> 'information_schema'
            UNION SELECT c.relname FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
                  WHERE n.nspname !~ '^pg_' AND n.nspname <> 'information_schema'
            UNION SELECT a.attname FROM pg_attribute a JOIN pg_class c ON c.oid = a.attrelid
                  JOIN pg_namespace n ON n.oid = c.relnamespace
                  WHERE a.attnum > 0 AND NOT a.attisdropped AND n.nspname !~ '^pg_' AND n.nspname <> 'information_schema'
            UNION SELECT conname FROM pg_constraint co JOIN pg_namespace n ON n.oid = co.connamespace
                  WHERE n.nspname !~ '^pg_' AND n.nspname <> 'information_schema'
            UNION SELECT p.proname FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace
                  WHERE n.nspname !~ '^pg_' AND n.nspname <> 'information_schema' AND NOT EXISTS
                  (SELECT 1 FROM pg_depend d WHERE d.classid = 'pg_proc'::regclass AND d.objid = p.oid AND d.deptype = 'e')
            UNION SELECT t.typname FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace
                  WHERE n.nspname !~ '^pg_' AND n.nspname <> 'information_schema' AND NOT EXISTS
                  (SELECT 1 FROM pg_depend d WHERE d.classid = 'pg_type'::regclass AND d.objid = t.oid AND d.deptype = 'e')
            UNION SELECT tgname FROM pg_trigger WHERE NOT tgisinternal
            UNION SELECT enumlabel FROM pg_enum
            UNION SELECT polname FROM pg_policy"""
        with g.conn(C.DB) as c:
            names = {r[0] for r in c.execute(sql).fetchall()}
        toc = run([C.pgbin("pg_restore"), "-l", self.arg]).stdout
        for line in toc.splitlines():
            m = re.match(r";\s+Dbname:\s+(\S+)", line)
            if m:
                names.add(m.group(1))
            elif line and not line.startswith(";"):
                names.update(line.split()[-1:])      # the owner role ends every entry
        with open(f"{self.errdir}/names.txt", "w") as f:
            f.write("\n".join(sorted(names)) + "\n")
        self.rec("-", "setup", "-", "catalog_names", len(names), "count", "object names kept in the VM for the leak check")

    def check_restore(self, g):
        """The restore is complete when the restored catalog has, for every object type, as many objects as the
        dump's table of contents lists (comment entries excluded). Nothing is hard-coded: the dump is the reference.
        Read before the pgbench tables are added; every fork is then compared with its parent (verify)."""
        expect = C.toc_counts(run([C.pgbin("pg_restore"), "-l", self.arg]).stdout)
        got = C.structure(Target(g, C.DB))
        for k in C.STRUCTURE_TYPES:
            key = k.lower().replace(" ", "_")
            self.rec("-", "setup", "-", f"toc_{key}", expect[k], "count", "entries in the dump's table of contents, comments excluded")
            self.rec("-", "setup", "-", f"restored_{key}", got.get(k, 0), "count", "the same type counted in the restored catalog")
        same = all(expect[k] == got.get(k, 0) for k in C.STRUCTURE_TYPES)
        self.rec("-", "setup", "-", "complete", int(same), "flag",
                 "restored catalog counts equal the table of contents" if same else "restored catalog counts differ from the table of contents")

    def fresh_source(self):
        """The starting state of every unit: a real copy (no shared blocks) of the golden cluster, page cache
        dropped, server started, every table scanned once."""
        self.kill_all()
        if os.path.exists(self.src_dir):
            sudo("btrfs", "subvolume", "delete", self.src_dir)
            sudo("btrfs", "subvolume", "sync", C.MNT)
        self.new_subvol(self.src_dir)
        run(["cp", "-a", "--reflink=never", f"{self.golden}/.", f"{self.src_dir}/"])
        os.makedirs(self.forks_dir, exist_ok=True)
        C.fs_sync()
        sudo("sh", "-c", "echo 3 > /proc/sys/vm/drop_caches")
        self.start_cluster(self.src_dir, self.src.logfile)
        self.driver = self.src.conn("postgres")

    def prep(self, scan=True, ckpt=True):
        self.fresh_source()
        if scan:
            C.rowcount_hash(self.srcT)
        if ckpt:
            self.src.checkpoint()

    def wait_idle(self, server, db, timeout=120):
        """No backend may be connected to the database a template fork copies (CREATE DATABASE would wait
        up to 5 s for it, and the wait would be counted as the method's). Outside the clock."""
        deadline = time.monotonic() + timeout
        while server.q("postgres", "SELECT count(*) FROM pg_stat_activity WHERE datname = %s AND pid <> pg_backend_pid()", (db,)):
            if time.monotonic() > deadline:
                raise Fatal(f"sessions stayed connected to {db}")
            time.sleep(0.05)

    # ------------------------------------------------------------ the fork itself
    def fork(self, method, parent, name, deadline_s=1800, parent_fork=None):
        """Fork `parent` by `method`. Timed from just before the method's first action to the first answer of
        a new connection to the fork; the driver holds its connection to the `postgres` database already.
        Returns (Fork or None, elapsed ns or None, error text or None)."""
        if method in DB_METHODS:
            drv = self.driver
            if method in ("file_copy", "file_clone"):
                drv.execute(f"SET file_copy_method = {'clone' if method == 'file_clone' else 'copy'}")
            t = Target(self.src, name, name)
            t0 = mono_ns()
            try:
                if method == "dump":
                    drv.execute(f'CREATE DATABASE "{name}"')
                    env = self.src.env()
                    errf = f"{self.logs}/dump-err.txt"
                    with open(errf, "w") as ef:
                        p1 = subprocess.Popen([C.pgbin("pg_dump"), "-Fc", parent.db], stdout=subprocess.PIPE, stderr=ef, env=env)
                        p2 = subprocess.Popen([C.pgbin("pg_restore"), "-d", name, "--no-owner", "--no-privileges"],
                                              stdin=p1.stdout, stderr=ef, env=env)
                        p1.stdout.close()
                        rc2, rc1 = p2.wait(), p1.wait()
                    if rc1 or rc2:
                        return Fork(method, t, []), None, f"pg_dump exit {rc1}, pg_restore exit {rc2}: " + open(errf).read()
                else:
                    drv.execute(f'CREATE DATABASE "{name}" TEMPLATE "{parent.db}" STRATEGY '
                                f'{"WAL_LOG" if method == "wal_log" else "FILE_COPY"}')
            except psycopg.Error as e:
                return None, None, pg_error_text(e)
            t1 = C.first_answer(t, t0 + deadline_s * 10**9)
            oid = self.src.q("postgres", "SELECT oid FROM pg_database WHERE datname = %s", (name,))
            f = Fork(method, t, [f"{self.src_dir}/base/{oid}"])
            return f, (t1 - t0 if t1 else None), (None if t1 else "no answer before the deadline")
        # cluster methods: a second server on a copy of the parent's data directory
        pdir = parent_fork.datadir if parent_fork else self.src_dir
        d, port = f"{self.forks_dir}/{name}", self.next_port
        self.next_port += 1
        logfile = f"{self.logs}/{name}.log"
        t = Target(Server(port, datadir=d, logfile=logfile, role="fork"), C.DB, name, datadir=d)
        t0 = mono_ns()
        if method == "snap":
            r = run(["btrfs", "subvolume", "snapshot", pdir, d], check=False)
        else:
            os.mkdir(d, 0o700)
            r = run(["cp", "-a", "--reflink=always", f"{pdir}/.", f"{d}/"], check=False)
        if r.returncode != 0:
            return None, None, r.stderr
        f = Fork(method, t, [], datadir=d, logfile=logfile)
        self.forks.append(f)
        try:
            os.remove(f"{d}/postmaster.pid")     # names the parent's server; the copy refuses to start with it
        except FileNotFoundError:
            pass
        f.proc = subprocess.Popen([C.pgbin("postgres"), "-D", d, "-p", str(port)], stdout=open(logfile, "w"),
                                  stderr=subprocess.STDOUT, start_new_session=True)
        t1 = C.first_answer(t, t0 + deadline_s * 10**9, alive=lambda: f.proc.poll() is None)
        f.files = [os.path.join(d, e) for e in os.listdir(d) if e != "pg_wal"]
        if t1 is None:
            return f, None, self.server_log_reason(logfile)
        return f, t1 - t0, None

    def server_log_reason(self, logfile):
        lines = [l for l in open(logfile, errors="replace").read().splitlines() if any(w in l for w in ("FATAL", "PANIC"))]
        return "server did not answer: " + (lines[-1] if lines else "no FATAL or PANIC line in its log")

    def wal_since(self, f, lsn0):
        """WAL written by all servers involved since lsn0 (the parent's position before the fork)."""
        total = self.src.lsn() - lsn0
        if f.method in CLUSTER_METHODS and f.running:
            total += f.target.server.lsn() - lsn0
        return total

    # ------------------------------------------------------------ verification
    def verify(self, f, parent, exp, rep, k=""):
        ok_rows = C.rowcount_hash(f.target) == C.rowcount_hash(parent)
        ok_obj = C.structure(f.target) == C.structure(parent)
        why = [w for w, ok in (("row counts differ from the parent's", ok_rows), ("object counts differ from the parent's", ok_obj)) if not ok]
        self.rec(f.method, exp, rep, "complete", int(ok_rows and ok_obj), "flag",
                 "; ".join(why) or "row count of every table and object count of every type equal the parent's", k=k)
        ind = C.independent(f.target, parent, f"{exp}-{rep}-{k}-{f.target.name}")
        self.rec(f.method, exp, rep, "independent", int(ind == "ok"), "flag", self.rec.err_note(ind) if ind != "ok" else "", k=k)

    def write_test(self, t, method, exp, rep):
        w0 = t.server.lsn()
        tps, out = C.pgbench(t, ["-n", "-c", "4", "-j", "4", "-T", str(self.p["write_s"])], f"{self.logs}/pgbench.txt")
        if tps is None:
            self.rec(method, exp, rep, "failed", 1, "flag", "write test: " + self.rec.err_note(out[-300:]))
            return
        self.rec(method, exp, rep, "write_tps", tps, "tps", f"pgbench -n -c4 -j4 -T{self.p['write_s']}")
        n = re.findall(r"number of transactions actually processed: (\d+)", out)
        if n:
            self.rec(method, exp, rep, "write_xacts", n[-1], "count", "transactions of the write test")
        self.rec(method, exp, rep, "wal_writes_bytes", t.server.lsn() - w0, "bytes", "LSN advance during the write test")

    def rec_alloc(self, method, exp, rep, metric, a, b, note="", k=""):
        """The data and metadata differences of two readings, and the metadata figure's bound: the sum of the two
        readings' (C.held_meta_bound), 0 when neither held a removed WAL segment. Recorded with every figure, so that
        every unit has the same rows (check.py counts each metric's values)."""
        self.rec(method, exp, rep, f"alloc_data_{metric}_bytes", b["data"] - a["data"], "bytes", note, k=k)
        self.rec(method, exp, rep, f"alloc_meta_{metric}_bytes", b["meta"] - a["meta"], "bytes", note, k=k)
        self.rec(method, exp, rep, f"held_wal_meta_bound_{metric}_bytes", a["held_meta_bound"] + b["held_meta_bound"],
                 "bytes", f"alloc_meta_{metric}_bytes is within +- this of its value after the removed WAL segments "
                 "still open were closed: the sum of its two readings' bounds", k=k)

    def rec_unacc(self, method, exp, rep, metric, a, b):
        self.rec(method, exp, rep, f"unacc_change_{metric}_bytes", b["unacc"] - a["unacc"], "bytes",
                 "change of the data allocated that no file on the data disk references")

    def rec_left(self, method, exp, rep, a, b):
        """What the unit left on the data disk, by where it is (C.alloc_reading)."""
        for part, note in (("src_xact", "the source cluster's transaction status (pg_xact, pg_subtrans, pg_multixact)"),
                           ("src_other", "the rest of the source cluster, WAL excluded"),
                           ("elsewhere", "the data disk outside the source cluster, WAL excluded")):
            self.rec(method, exp, rep, f"left_{part}_bytes", b[part] - a[part], "bytes", note)

    def clocked(self, method, exp, rep, fn, only_on_failure=False, cleanup=None):
        """Run the unit fn (method, experiment and repetition name it); run it again once when the guest clock
        stepped inside the span fn set in self.span (else the whole unit), and with only_on_failure only when the
        unit also recorded a failure. A unit that raised an exception is run again once when the clock stepped
        anywhere inside it, after cleanup(); with no step, in the second attempt, or when the exception is the
        harness's own check (C.Fatal with harness_check: a reading that kept moving, a removed file held open, a
        root disk without room, ...), which a clock step cannot cause, the exception stops the run.
        The first attempt's rows are kept under `<experiment>_repeated` with the step (clock_step_us), and an
        exception as a `stopped` row. A step in the second attempt of a unit that is repeated on any step fails the
        unit; a failure with no step stays a failure (check.py says which rules still apply to a first attempt)."""
        label = f"{exp} {method} {rep}"
        for attempt in (1, 2):
            self.clock.unit, self.span = label, None
            m0 = mono_ns()
            self.rec.hold()
            exc = None
            try:
                fn()
            except Exception as e:
                exc = e
            except BaseException:
                self.rec.release()
                raise
            if exc is not None and isinstance(exc, C.Fatal) and exc.harness_check:
                self.rec.release()
                raise exc
            self.clock.sample()     # a step just before the unit ended is recorded before it is looked for
            a, b = (m0, mono_ns()) if exc is not None or self.span is None else self.span
            steps = self.clock.between(a, b)
            if exc is not None and (not steps or attempt == 2):
                self.rec.release()
                raise exc
            failed = any(r[5] == "failed" for r in self.rec.held)
            if exc is None and (not steps or (only_on_failure and not failed)):
                self.rec.release()
                return
            step_us = sum(st[2] for st in steps) // 1000
            if attempt == 2:
                self.rec.release()
                if not only_on_failure:
                    self.rec("-", "clock", "-", "failed", 1, "flag",
                             f"{label}: the guest clock stepped in both attempts ({step_us} us in the second)")
                return
            if exc is not None:     # the type is a class name; its message goes through err_note
                self.rec(method, exp, rep, "stopped", 1, "flag", f"{type(exc).__name__}: {self.rec.err_note(exc)}")
            for m, e, rp in sorted({(r[1], r[2], r[3]) for r in self.rec.held}, key=str):
                self.rec(m, e, rp, "clock_step_us", step_us, "us", f"{label}: the guest clock stepped inside the unit; repeated")
            self.rec.release("_repeated")
            log(f"{self.subject}: {label}: the guest clock stepped by {step_us} us"
                + (f" in a unit that raised {type(exc).__name__}" if exc is not None else "") + "; repeating the unit")
            if exc is not None and cleanup is not None:
                cleanup()

    def load_wait(self, med_s):
        """Seconds from the start of the load to the fork: the ramp, then room for a reference window as long as
        a refusal's 5 s wait, or 1.5 idle medians when that is longer."""
        return self.p["ramp_s"] + max(1.5 * med_s, REF_MIN_S)

    def start_load(self, total, env, prefix):
        """pgbench -c4 -j4 for `total` seconds with a per-transaction log; returns (process, wall-clock offset
        read just before the start, monotonic start). Stops the run first when the root disk, which holds the logs,
        has less room than the log could take (root_room)."""
        for old in glob.glob(prefix + ".*"):
            os.remove(old)
        self.root_room(total)
        shift0 = time.time_ns() - time.monotonic_ns()
        start = mono_ns()
        pb = subprocess.Popen([C.pgbin("pgbench"), "-n", "-c", "4", "-j", "4", "-T", str(total), "-l", f"--log-prefix={prefix}", C.DB],
                              env=env, stdout=subprocess.DEVNULL, stderr=open(f"{prefix}-stderr.txt", "w"), cwd=self.logs)
        return pb, shift0, start

    def root_room(self, seconds):
        """The per-transaction log of a load of `seconds` must fit on the root disk with ROOT_RESERVE to spare; a log
        cut short would make the window figures wrong. Stops the run with the shortfall."""
        need = ROOT_RESERVE + seconds * LOG_RATE_MAX
        free = root_free(self.logs)
        if free < need:
            why = (f"the root disk has {free} bytes free for the logs of a {seconds} s load, below the {need} needed"
                   f" ({ROOT_RESERVE} reserve + {seconds} s x {LOG_RATE_MAX} bytes/s of per-transaction log)")
            raise C.Stop(why)

    def nofork_windows(self, method_waits, exp, rep, env, prefix):
        """The loaded unit without a fork: the same load from a fresh source, and for each method the fork and
        reference windows its loaded unit in this repetition had (as long after the load's start, as long)."""
        place = {m: (w, self.last_L[m]) for m, w in method_waits.items() if m in self.last_L}
        if not place:
            return
        total = int(max(w + L / 1e6 for w, L in place.values())) + 10
        pb, shift0, start = self.start_load(total, env, prefix)
        pb.wait()
        self.span = (start, mono_ns())
        epoch0 = (start + shift0) // 1000
        for m, (w, L) in place.items():
            a = epoch0 + int(w * 1e6)
            self.window(m, exp, rep, prefix, a, a + L, epoch0 + self.p["ramp_s"] * 10**6)

    # ------------------------------------------------------------ experiments
    def harness(self):
        """Fixed cost of the timing path itself: the same first-answer poll against the source, no fork."""
        self.prep()
        for r in range(1, self.p["harness_reps"] + 1):
            t0 = mono_ns()
            t1 = C.first_answer(self.srcT, t0 + 60 * 10**9)
            self.rec("harness", "harness", r, "time_to_answer_ms", ms(t1 - t0), "ms", "first-answer poll against the source")

    def baseline(self, rep):
        """The source never forked, with the same preparation and steps as a fork unit."""
        exp = "idle_ckpt"
        self.prep()
        u0 = self.reading("source", exp, rep, "u0", full=True)
        u0b = self.reading("source", exp, rep, "u0b", full=True)
        self.rec_alloc("source", "control", rep, "control", u0, u0b, "two readings with nothing in between")
        self.rec_unacc("source", "control", rep, "control", u0, u0b)
        C.rowcount_hash(self.srcT)
        self.src.q(C.DB, "INSERT INTO fork_marker VALUES ('baseline') RETURNING 1")
        self.write_test(self.srcT, "source", exp, rep)
        u1 = self.reading("source", exp, rep, "u1", full=True)
        self.rec_alloc("source", exp, rep, "after_writes", u0, u1, "growth of a database that was never forked")
        self.rec_unacc("source", exp, rep, "after_writes", u0, u1)
        self.rec_left("source", exp, rep, u0, u1)

    def idle_unit(self, method, rep, cond, rec=True):
        exp = f"idle_{cond}"
        R = self.rec if rec else (lambda *a, **k: None)
        disk = cond == "ckpt"
        self.prep(scan=cond != "pristine")
        # every idle condition takes the same two readings, so that every idle fork starts after the same walks of
        # the disk (they read the extent records of every file); only idle_ckpt records them
        u0 = self.reading(method, exp, rep, "u0", full=True)
        u0b = self.reading(method, exp, rep, "u0b", full=True)
        if disk and rec:
            self.rec_alloc(method, "control", rep, "control", u0, u0b, "two readings with nothing in between")
            self.rec_unacc(method, "control", rep, "control", u0, u0b)
        if cond == "dirty":
            C.pgbench(self.srcT, ["-n", "-c", "4", "-j", "4", "-T", str(self.p["dirty_s"])], f"{self.logs}/dirty.txt")
        self.wait_idle(self.src, C.DB)
        lsn0 = self.src.lsn()
        f, el, err = self.fork(method, self.srcT, f"f_{method}_{cond}_{rep}")
        if el is None:
            R(method, exp, rep, "failed", 1, "flag", self.rec.err_note(err))
            if f is not None:
                self.drop(f)
            return
        R(method, exp, rep, "time_to_answer_ms", ms(el), "ms", "")
        R(method, exp, rep, "wal_at_fork_bytes", self.wal_since(f, lsn0), "bytes", "LSN advance on every server involved")
        if disk and rec:
            uf = self.reading(method, exp, rep, "at_fork", full=True)
            ex = C.exclusive_bytes(f.files)
            self.rec_alloc(method, exp, rep, "at_fork", u0, uf)
            self.rec_unacc(method, exp, rep, "at_fork", u0, uf)
            self.rec(method, exp, rep, "excl_at_fork_bytes", ex, "bytes", "btrfs filesystem du exclusive, fork data files, WAL excluded")
            C.fs_sync()
            self.rec(method, "control", rep, "control_excl_bytes", C.exclusive_bytes(f.files) - ex, "bytes",
                     "exclusive bytes read twice with nothing in between")
        if rec:
            self.verify(f, self.srcT, exp, rep)
        if disk and rec:
            self.write_test(f.target, method, exp, rep)
            u1 = self.reading(method, exp, rep, "u1", full=True)
            self.rec(method, exp, rep, "excl_after_writes_bytes", C.exclusive_bytes(f.files), "bytes", "")
            self.rec_alloc(method, exp, rep, "after_writes", u0, u1, "growth from before the fork to after the write test")
            self.rec_unacc(method, exp, rep, "after_writes", u0, u1)
        self.drop(f)
        if disk and rec:
            u2 = self.reading(method, exp, rep, "u2", full=True)
            self.rec_alloc(method, exp, rep, "freed_on_drop", u2, u1, "allocation released by dropping the fork")
            self.rec_unacc(method, exp, rep, "after_drop", u0, u2)
            self.rec_left(method, exp, rep, u0, u2)
            left = sum(os.path.lexists(x) for x in f.files + ([f.datadir] if f.datadir else []))
            self.rec(method, exp, rep, "fork_files_left", left, "count", "the fork's directories still present after the drop")
        if cond == "ckpt" and rec:
            self.idle_median.setdefault(method, []).append(el)

    def loaded_unit(self, method, rep):
        exp = "loaded"
        self.prep()
        u0 = self.reading(method, exp, rep, "u0", full=True)
        med = statistics.median(self.idle_median.get(method, [10**9])) / 1e9
        wait = self.load_wait(med)
        total = int(wait + max(5 * med, 10) + 10)
        prefix = f"{self.logs}/pgl"
        pb, shift0, start_mono = self.start_load(total, self.src.env(), prefix)
        time.sleep(wait)
        lsn0 = self.src.lsn()
        t0 = mono_ns()
        f, el, err = self.fork(method, self.srcT, f"f_{method}_loaded_{rep}")
        t1 = mono_ns()
        end = t0 + (el if el is not None else t1 - t0)
        self.span = (start_mono, end)
        pb.wait()
        ended_first = el is not None and end > start_mono + total * 10**9
        outcome = check.loaded_outcome(el is not None, f is not None, err)
        if outcome != "answered":
            self.rec(method, exp, rep, outcome, 1, "flag", self.rec.err_note(err))
        else:
            self.rec(method, exp, rep, "time_to_answer_ms", ms(el), "ms",
                     "load ended before the fork answered" if ended_first else "source running pgbench -c4 -j4 during the fork")
            self.rec(method, exp, rep, "wal_fork_start_to_load_end_bytes", self.wal_since(f, lsn0), "bytes",
                     "LSN advance from just before the fork to the end of the load, the load's own WAL included")
            inv = C.invariant(f.target)
            self.rec(method, exp, rep, "consistent", int(inv == "ok"), "flag", "" if inv == "ok" else inv)
        if f is not None:
            u1 = self.reading(method, exp, rep, "u1", full=True)
            self.drop(f)
            u2 = self.reading(method, exp, rep, "u2", full=True)
            self.rec_alloc(method, exp, rep, "after_load", u0, u1, "growth from before the load to after it, fork still present")
            self.rec_alloc(method, exp, rep, "freed_on_drop", u2, u1, "")
            self.rec_alloc(method, exp, rep, "left_on_source", u0, u2, "allocation remaining after the fork is gone")
            self.rec_unacc(method, exp, rep, "after_drop", u0, u2)
            self.rec_left(method, exp, rep, u0, u2)
        self.last_L[method] = self.window(method, exp, rep, prefix, (t0 + shift0) // 1000, (end + shift0) // 1000,
                                          (start_mono + shift0) // 1000 + self.p["ramp_s"] * 10**6)

    def loaded_nofork(self, rep):
        """The loaded unit without its fork: the same preparation, the same full reading before the load (with the
        held connection closed and reopened), the same load; one load serves every method of the repetition."""
        self.prep()
        self.reading("-", "loaded_nofork", rep, "u0", full=True)
        waits = {m: self.load_wait(statistics.median(self.idle_median.get(m, [10**9])) / 1e9) for m in LOADED_METHODS}
        self.nofork_windows(waits, "loaded_nofork", rep, self.src.env(), f"{self.logs}/pgl")

    def window(self, method, exp, rep, prefix, a, b, ramp_end):
        """The source's transactions during the fork [a, b) against an equal window just before it (epoch us),
        cut at the end of the ramp. Returns the window's length (us)."""
        tx, bad = [], 0
        for path in glob.glob(prefix + ".*"):
            for line in open(path):
                f = line.split()
                try:
                    lat, end = int(f[2]), int(f[4]) * 10**6 + int(f[5])
                except (ValueError, IndexError):
                    bad += 1
                    continue
                tx.append((end - lat, end, lat))
        L = max(b - a, 1)
        ra, rb = max(a - L, ramp_end), a
        def stats(x, y):
            done = sum(1 for s, e, l in tx if x <= e < y)
            worst = max((l for s, e, l in tx if s < y and e > x), default=0)
            return done, worst
        n_w, max_w = stats(a, b)
        n_r, max_r = stats(ra, rb)
        self.rec(method, exp, rep, "src_window_ms", f"{L / 1000:.3f}", "ms", "fork window")
        self.rec(method, exp, rep, "src_ref_window_ms", f"{(rb - ra) / 1000:.3f}", "ms", "reference window just before the fork, after the ramp")
        self.rec(method, exp, rep, "src_tps_window", f"{n_w / (L / 1e6):.1f}", "tps", "source transactions completed in the fork window")
        self.rec(method, exp, rep, "src_tps_ref", f"{n_r / max((rb - ra) / 1e6, 1e-6):.1f}", "tps", "")
        self.rec(method, exp, rep, "src_max_latency_window_ms", f"{max_w / 1000:.3f}", "ms", "slowest source transaction overlapping the fork window")
        self.rec(method, exp, rep, "src_max_latency_ref_ms", f"{max_r / 1000:.3f}", "ms", "")
        if bad:
            self.rec(method, exp, rep, "src_unparsed_log_lines", bad, "count", "failed or skipped transactions")
        return L

    def limit(self, method, mode, k=1, drop=None):
        """A physical limit that stops a series before fork k, or None; drop is the series' OomGuard.drop."""
        free = C.fs_free()
        need = int(COPY_FACTOR * self.db_bytes) + DISK_RESERVE if method in COPYING else DISK_RESERVE
        if free < need:
            return (f"limit: disk: {free} bytes free (btrfs filesystem usage -b, Free (estimated)) < {need} needed"
                    f" ({'%.1f x %d database bytes + ' % (COPY_FACTOR, self.db_bytes) if method in COPYING else ''}{DISK_RESERVE} reserve)")
        if method in CLUSTER_METHODS + ("neon",) and mode == "fan_running":
            return self.mem_stop(k, drop)
        return None

    def mem_stop(self, k, drop):
        """Before fork k of a series with every fork's server running: stop when MemAvailable is below the floor plus
        the verify reserve, the forks the verify pass will scan with k forks made times drop, the largest fall of
        MemAvailable measured while verifying fork 1 (OomGuard.measure). The scanned forks' memory stays resident
        until the series ends, so the pass needs up to that many drops. Before fork 1 nothing is measured: floor alone."""
        mem, v = C.mem_available(), len(verify_ks(k))
        reserve = v * (drop or 0)
        if mem >= MEM_FLOOR + reserve:
            return None
        return (f"limit: memory: MemAvailable {mem} bytes (/proc/meminfo) < {MEM_FLOOR} floor + {reserve} verify reserve ("
                + (f"{v} forks to verify with fork {k} x {drop} bytes, the largest fall of MemAvailable while verifying fork 1)"
                   if drop is not None else "none before fork 1)"))

    def series_note(self, stop, n, guard, verified):
        """The note of a series' forks_made row: what stopped it (an oom-kill first, then what ended the forking), and,
        with every fork's server running, the verify pass it was sized for: the forks verified of those planned, and
        the reserve, the planned count times the drop measured at fork 1."""
        notes = [x for x in (guard.stop if guard else None, stop) if x]
        note = "; forking had stopped on: ".join(notes) or f"planned: all {self.p['series_max']} forks made"
        if guard and guard.drop is not None:
            v = len(verify_ks(n))
            note += (f"; verify pass: {verified} of {v} forks verified, reserve {v * guard.drop} bytes ({v} x "
                     f"{guard.drop} bytes, the largest fall of MemAvailable while verifying fork 1)")
        return note

    verify_ks = staticmethod(verify_ks)     # for neon.py, which shares these series rules

    def oom_guard(self, src, method, exp, rep, since):
        return OomGuard(self, src, method, exp, rep, since)

    def series(self, method, mode, rep):
        exp = f"series_{mode}"
        self.prep()
        forks, parent, parent_fork, stop, verified, since = [], self.srcT, None, None, 0, time.time()
        guard = self.oom_guard(self.srcT, method, exp, rep, since) if mode == "fan_running" else None
        try:
            for k in range(1, self.p["series_max"] + 1):
                stop = self.limit(method, mode, k, guard.drop if guard else None)
                if stop:
                    break
                if method in DB_METHODS:
                    self.wait_idle(self.src, parent.db)
                f, el, err = self.fork(method, parent, f"s_{method}_{mode}_{rep}_{k}", parent_fork=parent_fork)
                if el is None:
                    self.rec(method, exp, rep, "failed", 1, "flag", self.rec.err_note(err), k=k)
                    stop = f"error: fork {k} failed"
                    if f is not None:
                        self.drop(f)
                    break
                self.rec(method, exp, rep, "time_to_answer_ms", ms(el), "ms", "", k=k)
                forks.append(f)
                if guard and k == 1:
                    guard.run(lambda: guard.measure(f), "fork 1's verify reads, right after it was made", 1, 1)
                    if guard.stop:
                        break
                if mode == "fan_stopped":
                    self.stop_fork(f)
                if mode == "chain":
                    if parent_fork is not None and method in CLUSTER_METHODS:
                        self.stop_fork(parent_fork)
                    parent, parent_fork = f.target, f
            n = len(forks)
            if guard:
                guard.sweep(f"the end of the forking, with {n} forks running", n, n)
            # second pass: verification, then disk, then reverse drop
            for k in verify_ks(n):
                if guard and guard.stop:
                    break
                f = forks[k - 1]
                p = forks[k - 2] if mode == "chain" and k > 1 else None
                for x in (f, p):
                    if x is not None and x.method in CLUSTER_METHODS:
                        self.start_fork(x)
                check = lambda: self.verify(f, p.target if p else self.srcT, exp, rep, k=k)
                if guard is None:
                    check()
                    verified += 1
                else:
                    verified += guard.run(check, f"the verify of fork {k} with {n} forks running", k, n)
                    if guard.stop:
                        break
                if mode != "fan_running":
                    for x in (f, p):
                        if x is not None and x.method in CLUSTER_METHODS and not (mode == "chain" and x is forks[-1]):
                            self.stop_fork(x)
            if guard and guard.stop is None and guard.drop is not None:
                guard.after(n)
            self.rec(method, exp, rep, "forks_made", n, "forks", self.series_note(stop, n, guard, verified), k=n)
        finally:
            if guard:
                guard.close()
        if guard and guard.stop:
            for f in reversed(forks):
                self.drop(f)
            return
        marks = sorted({*DISK_AT, n} & set(range(1, n + 1)))
        C.settle_disk(self.servers())
        for k in marks:
            self.rec(method, exp, rep, "excl_total_bytes", C.exclusive_bytes([p for f in forks[:k] for p in f.files]), "bytes",
                     f"sum of btrfs exclusive bytes of forks 1..{k} (a lower bound for a chain)", k=k)
        readings = {n: self.reading(method, exp, rep, f"with {n} forks", k=n)}
        for i in range(n - 1, -1, -1):
            self.drop(forks[i])
            if i in marks or i == 0:
                readings[i] = self.reading(method, exp, rep, f"with {i} forks", k=i)
        for k in marks:
            self.rec_alloc(method, exp, rep, "remaining", readings[0], readings[k], f"allocation with forks 1..{k} present, against none", k=k)

    # ------------------------------------------------------------ driver
    def run_all(self, neon_env):
        self.kill_all()
        self.build_golden()
        self.prep()
        self.db_bytes = self.src.q("postgres", f"SELECT pg_database_size('{C.DB}')")
        log(f"{self.subject}: warm-up")
        self.idle_unit("dump", 0, "ckpt", rec=False)
        log(f"{self.subject}: harness overhead")
        self.harness()
        R = self.p["reps"]
        units = ["source"] + IDLE_METHODS
        for r in range(1, R + 1):
            for i in range(len(units)):
                u = units[(i + r - 1) % len(units)]
                log(f"{self.subject}: idle_ckpt {u} {r}/{R}")
                self.baseline(r) if u == "source" else self.idle_unit(u, r, "ckpt")
        for r in range(1, R + 1):
            for i in range(len(IDLE_METHODS)):
                u = IDLE_METHODS[(i + r - 1) % len(IDLE_METHODS)]
                log(f"{self.subject}: idle_dirty {u} {r}/{R}")
                self.idle_unit(u, r, "dirty")
        for m in IDLE_METHODS:
            log(f"{self.subject}: pristine control {m}")
            self.idle_unit(m, 1, "pristine")
        for r in range(1, R + 1):
            self.last_L = {}
            for i in range(len(LOADED_METHODS)):
                u = LOADED_METHODS[(i + r - 1) % len(LOADED_METHODS)]
                log(f"{self.subject}: loaded {u} {r}/{R}")
                self.clocked(u, "loaded", r, lambda: self.loaded_unit(u, r), cleanup=self.kill_all)
            log(f"{self.subject}: loaded without a fork {r}/{R}")
            self.clocked("-", "loaded_nofork", r, lambda: self.loaded_nofork(r), cleanup=self.kill_all)
        for r in range(1, R + 1):
            for i in range(len(SERIES)):
                m, mode = SERIES[(i + r - 1) % len(SERIES)]
                log(f"{self.subject}: series {m} {mode} {r}/{R}")
                self.series(m, mode, r)
        self.kill_all()
        if neon_env is not None:
            neon_env.run_subject(self)
        self.kill_all()


def mount_data_disk():
    """Mounted with max_inline=0: btrfs then keeps no file's data inline in its metadata, so that every data byte
    is in an extent that compsize counts (C.alloc_reading). clean_data_disk then removes every older file."""
    opts = "noatime,max_inline=0"
    if run(["mountpoint", "-q", C.MNT], check=False).returncode == 0:
        sudo("mount", "-o", f"remount,{opts}", C.MNT)
    else:
        out = run(["lsblk", "-b", "-dn", "-o", "NAME,SIZE,TYPE"]).stdout.split("\n")
        dev = next((f"/dev/{l.split()[0]}" for l in out if l.split() and l.split()[2] == "disk" and int(l.split()[1]) > 50e9), None)
        if not dev:
            raise Fatal("no data disk larger than 50 GB found")
        if "btrfs" not in sudo("blkid", dev, check=False).stdout:
            sudo("mkfs.btrfs", "-q", "-f", "-L", "mfdata", "-m", "single", "-d", "single", dev)
        sudo("mkdir", "-p", C.MNT)
        sudo("mount", "-o", opts, dev, C.MNT)
    if "max_inline=0" not in run(["findmnt", "-no", "OPTIONS", C.MNT]).stdout:
        raise Fatal("the data disk is not mounted with max_inline=0")
    sudo("chown", f"{os.getuid()}:{os.getgid()}", C.MNT)
    os.makedirs(C.SOCK, exist_ok=True)


def clean_data_disk(out):
    """Everything on the data disk belongs to this benchmark: stop its servers and containers, delete every
    subvolume and file, and record the state after cleaning."""
    left = sysguard.clean()      # the same clean run.sh makes before it records the guest system
    if left:
        raise Fatal(f"still running after the clean: {'; '.join(left)}")
    subs = sudo("btrfs", "subvolume", "list", "-o", C.MNT).stdout.splitlines()
    paths = sorted((f"{C.MNT}/{l.split(' path ')[1]}" for l in subs), key=len, reverse=True)
    for p in paths:
        sudo("btrfs", "subvolume", "delete", p, check=False)
    for e in os.listdir(C.MNT):
        sudo("rm", "-rf", f"{C.MNT}/{e}")
    sudo("btrfs", "subvolume", "sync", C.MNT)
    C.fs_sync()
    with open(f"{out}/disk-after-clean.txt", "w") as f:
        f.write(f"subvolumes: {len(sudo('btrfs', 'subvolume', 'list', C.MNT).stdout.splitlines())}\n")
        f.write(f"entries: {len(os.listdir(C.MNT))}\n")
        f.write(sudo("btrfs", "filesystem", "usage", "-b", C.MNT).stdout)
    sudo("chown", f"{os.getuid()}:{os.getgid()}", C.MNT)


def versions(out):
    with open(f"{out}/versions.txt", "w") as f:
        for cmd in (["uname", "-srm"], ["sh", "-c", "lscpu | grep -E 'Model name|^CPU\\(s\\)'"], ["sh", "-c", "free -b | sed -n 2p"],
                    [C.pgbin("postgres"), "--version"], [C.pgbin("pgbench"), "--version"], ["btrfs", "--version"],
                    ["python3", "--version"], ["findmnt", "-no", "SOURCE,FSTYPE,OPTIONS", C.MNT]):
            r = run(cmd, check=False)
            f.write(f"$ {' '.join(cmd)}\n{r.stdout}{r.stderr}")


def record_oom_kills(b, since):
    """Every oom-kill in the kernel log since the run began, one oom_kill row each (pid, with its time and process
    name), and their count (oom_kills): a run condition, whether or not a series' OomGuard handled it. A kernel log
    that cannot be read fails the run."""
    try:
        kills = C.oom_kills(since)
    except Exception as e:
        b.rec("-", "run", "-", "failed", 1, "flag", f"Stop: {e}" if isinstance(e, C.Stop) else b.rec.err_note(f"{type(e).__name__}: {e}"))
        return
    for t, pid, comm in kills:
        b.rec("-", "run", "-", "oom_kill", pid, "pid", f"{t} {comm}")
    b.rec("-", "run", "-", "oom_kills", len(kills), "count", "kernel oom-kills in the guest during the run (journalctl -k)")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("out", help="output directory of this subject")
    ap.add_argument("subject", help="pgbench:NAME:SCALE, dump:NAME:PATH or synthetic:NAME:ROWS")
    ap.add_argument("--quick", action="store_true")
    ap.add_argument("--no-neon", action="store_true")
    ap.add_argument("--test-fail", action="store_true", help="test use: record the arguments and exit 1 without measuring")
    a = ap.parse_args()
    if a.test_fail:
        os.makedirs(a.out, exist_ok=True)
        with open(f"{a.out}/argv.txt", "w") as f:
            f.write("\n".join(sys.argv[1:]) + "\n")
        sys.exit(1)
    p = QUICK if a.quick else FULL
    kind, name, arg = a.subject.split(":", 2)
    if kind not in ("pgbench", "dump", "synthetic"):
        raise SystemExit(f"unknown subject kind {kind}")
    out = a.out
    started = time.time()       # oom-kills are counted from here (record_oom_kills)
    os.makedirs(out, exist_ok=True)
    mount_data_disk()
    clean_data_disk(out)
    versions(out)
    here = os.path.dirname(os.path.abspath(__file__))
    b = Bench(out, name, kind, arg, p)
    b.clock = C.ClockWatch(f"{out}/clock-steps.csv")
    status = 1
    try:
        neon_env = None
        if not a.no_neon:
            import neon
            neon_env = neon.NeonEnv(out, p)
        b.run_all(neon_env)
        status = 0
    except Exception as e:
        where = " <- ".join(f"{os.path.basename(fr.filename)}:{fr.lineno} {fr.name}"   # code locations only, no message text
                            for fr in reversed(traceback.extract_tb(e.__traceback__)) if fr.filename.startswith(here))
        safe = isinstance(e, C.Stop)     # the harness's own text: kept verbatim for every subject
        log(f"{name}: run stopped: {type(e).__name__} at {where}" + (f": {e}" if safe else ""))
        b.rec("-", "run", "-", "failed", 1, "flag", f"Stop: {e}" if safe else b.rec.err_note(f"{type(e).__name__}: {e}"))
    finally:
        try:
            b.kill_all()
        except Exception:
            pass
        b.clock.close()
    record_oom_kills(b, started)
    with open(f"{out}/summary.md", "w") as f:
        run([sys.executable, f"{here}/summarize.py", out], stdout=f, check=False)
    chk = run([sys.executable, f"{here}/check.py", out, "--min-n", str(p["min_n"])] + (["--no-neon"] if a.no_neon else []), check=False)
    with open(f"{out}/checks.txt", "w") as f:
        f.write(chk.stdout)
    log(f"{name}: checks exit {chk.returncode}")
    status = status or chk.returncode
    if kind in ("dump", "synthetic"):
        lk = run([sys.executable, f"{here}/leakcheck.py", f"{b.errdir}/names.txt", "--", out], check=False)
        with open(f"{out}/leakcheck.txt", "w") as f:
            f.write(lk.stdout)
        log(f"{name}: leak check exit {lk.returncode}")
        status = status or lk.returncode
    sys.exit(status)


if __name__ == "__main__":
    main()
