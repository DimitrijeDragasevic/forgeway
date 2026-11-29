"""Shared pieces of the guest-side benchmark: clock, result records, PostgreSQL access, disk accounting
and fork verification. Runs inside the VM. Standard library plus psycopg."""
import collections
import csv
import datetime
import hashlib
import os
import re
import subprocess
import sys
import threading
import time
from dataclasses import dataclass, field

import psycopg

from check import REFUSAL_RE      # one definition, in check.py, which runs without psycopg

PGBIN = "/usr/lib/postgresql/18/bin"
MNT = "/mnt/data"
SOCK = "/tmp/mf-pg"
SRC_PORT = 5440
DB = "bench"                      # the forked database is called this in every subject
PGBENCH_SCALE_IN_DUMP = 10        # pgbench tables added to a restored dump for the write and load tests
FIRST_ANSWER_SQL = "SELECT aid FROM pgbench_accounts WHERE aid = 1"


def mono_ns():
    """Every interval is taken from CLOCK_MONOTONIC, which a wall-clock step does not move."""
    return time.monotonic_ns()


def ms(ns):
    return f"{ns / 1e6:.3f}"


class ClockWatch:
    """Records every step of the wall clock against CLOCK_MONOTONIC, from any cause: the offset between the two
    is sampled every 0.2 s and a change of more than 1 ms is a step. Nothing should step the guest's clock (run.sh
    makes the VM in Lima's plain mode, which runs no guest agent, and turns NTP off); a recorded step is what
    makes a unit whose windows it could move be repeated (bench.py). Steps go to OUT/clock-steps.csv."""
    STEP_NS, PERIOD_S = 1_000_000, 0.2

    def __init__(self, path):
        self.path, self.steps, self.unit = path, [], "-"
        self.last = None      # (offset, monotonic) of the latest sample
        self.lock, self.stop = threading.Lock(), threading.Event()
        with open(path, "w") as f:
            f.write("detected_at,step_us,unit\n")
        self.thread = threading.Thread(target=self._run, daemon=True)
        self.thread.start()

    @staticmethod
    def offset():
        """(wall - monotonic, monotonic) in ns, from a reading not interrupted between its clock reads."""
        for _ in range(20):
            w0, m, w1 = time.time_ns(), time.monotonic_ns(), time.time_ns()
            if w1 - w0 < 100_000:
                return (w0 + w1) // 2 - m, m
        return None, None

    def sample(self):
        """Take one sample now and record a step since the previous one. The watcher calls it every PERIOD_S;
        bench.py's clocked calls it before judging a unit, so that a step just before the unit's end (one that
        cut a wall-clock deadline short and raised the exception that ended it) is recorded before it is looked
        for. The offset is read under the lock, so that two samples are compared in the order they were taken."""
        with self.lock:
            off, m = self.offset()
            if off is None:
                return
            if self.last is not None and abs(off - self.last[0]) > self.STEP_NS:
                self.steps.append((self.last[1], m, off - self.last[0]))
                with open(self.path, "a") as f:
                    f.write(f"{time.strftime('%Y-%m-%dT%H:%M:%S')},{(off - self.last[0]) // 1000},{self.unit}\n")
            self.last = (off, m)

    def _run(self):
        while not self.stop.wait(self.PERIOD_S):
            self.sample()

    def between(self, a_ns, b_ns):
        """Steps that may have happened in [a_ns, b_ns] (monotonic): each is known to lie between two samples."""
        with self.lock:
            return [s for s in self.steps if s[1] >= a_ns and s[0] <= b_ns]

    def close(self):
        self.stop.set()
        self.thread.join(2)


def log(msg):
    print(f"[{time.strftime('%H:%M:%S')}] {msg}", file=sys.stderr, flush=True)


def run(args, check=True, env=None, stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=None, text=True):
    return subprocess.run(args, check=check, env=env, stdout=stdout, stderr=stderr, timeout=timeout, text=text)


def sudo(*args, check=True, timeout=None):
    return run(["sudo", "-n", *args], check=check, timeout=timeout)


def pgbin(name):
    return os.path.join(PGBIN, name)


class Fatal(Exception):
    """A failure that ends the subject's run (recorded first, then the run stops). Raised by the harness's own
    checks, whose deadlines are on the monotonic clock, so a guest clock step cannot cause one: bench.py's clocked
    never repeats a unit for it. A subclass reporting another program's answer sets harness_check = False."""
    harness_check = True


class Stop(Fatal):
    """A stop whose message is the harness's own text (figures, counts and paths the harness made, nothing from the
    subject's data), so it is recorded and logged verbatim for every subject, a dump subject included."""


# ---------------------------------------------------------------- records
class Rec:
    """Appends result rows to raw.csv. For a dump subject, nothing that could show the dump's content
    (error output of pg_restore, psql, ...) is written: such output is kept in a guest-only file."""
    FIELDS = ["subject", "method", "experiment", "rep", "k", "metric", "value", "unit", "note"]

    def __init__(self, path, subject, dump_subject, errdir):
        self.path, self.subject, self.dump_subject, self.errdir = path, subject, dump_subject, errdir
        self.n_err = 0
        self.held = None
        os.makedirs(errdir, exist_ok=True)
        with open(path, "w", newline="") as f:
            csv.writer(f).writerow(self.FIELDS)

    def __call__(self, method, experiment, rep, metric, value, unit, note="", k=""):
        row = [self.subject, method, experiment, rep, k, metric, value, unit, " ".join(str(note).split())]
        if self.held is not None:
            self.held.append(row)
            return
        with open(self.path, "a", newline="") as f:
            csv.writer(f).writerow(row)

    def hold(self):
        """Keep the rows recorded from now on until release(), which writes them, so that a unit's rows can be
        written under another experiment once the unit is known to be repeated."""
        self.held = []

    def release(self, suffix=""):
        """Write the held rows, each experiment name extended by suffix; returns them."""
        rows, self.held = self.held or [], None
        for r in rows:
            self(*([r[1], r[2] + suffix] + r[3:4] + r[5:9] + r[4:5]))
        return rows

    def err_note(self, text):
        """A note describing an error. Verbatim (first 300 characters) for a pgbench subject; for a dump
        subject only PostgreSQL's template refusal is kept, anything else goes to a guest-only file."""
        text = " ".join(str(text).split())
        home, user = os.path.expanduser("~"), os.environ.get("USER") or os.path.basename(os.path.expanduser("~"))
        text = text.replace(home, "~").replace(user, "<user>") if user else text.replace(home, "~")
        if not self.dump_subject:
            return text[:300]
        if REFUSAL_RE.match(text):
            return text
        self.n_err += 1
        path = os.path.join(self.errdir, f"err-{self.n_err}.txt")
        with open(path, "w") as f:
            f.write(text)
        digest = hashlib.sha256(text.encode()).hexdigest()[:12]
        return f"error output withheld for a dump subject ({len(text)} bytes; sha256 {digest}; guest file {path})"


# ---------------------------------------------------------------- servers and targets
@dataclass
class Server:
    port: int
    host: str = SOCK
    user: str = "postgres"
    password: str = None
    datadir: str = None          # set for a server whose data directory we own
    logfile: str = None
    role: str = "cluster"        # what the cluster is to the harness ("source", "fork"); the only name a stop prints

    def conn(self, db="postgres", timeout=30):
        return psycopg.connect(host=self.host, port=self.port, dbname=db, user=self.user, password=self.password,
                               autocommit=True, connect_timeout=timeout)

    def q(self, db, sql, params=None):
        with self.conn(db) as c:
            cur = c.execute(sql, params)
            if cur.description is None:      # a command without a result (CHECKPOINT, CREATE ...)
                return None
            r = cur.fetchone()
            return r[0] if r else None

    def lsn(self):
        return int(self.q("postgres", "SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), '0/0')::bigint"))

    def checkpoint(self):
        self.q("postgres", "CHECKPOINT")

    def env(self):
        e = dict(os.environ, PGHOST=self.host, PGPORT=str(self.port), PGUSER=self.user)
        if self.password:
            e["PGPASSWORD"] = self.password
        return e


@dataclass
class Target:
    """A database that can be forked or is a fork: a server, a database, and what the method needs to
    find its files again."""
    server: Server
    db: str = DB
    name: str = ""
    datadir: str = None          # snapshot methods: the cluster directory
    timeline: str = None         # Neon: the timeline id
    container: str = None        # Neon: the compute container
    extra: dict = field(default_factory=dict)


# ---------------------------------------------------------------- first answer
def first_answer(t, deadline_ns, alive=None, sql=FIRST_ANSWER_SQL):
    """Poll until a fresh connection to the fork reads the row. Identical for every method.
    Returns the monotonic time of the answer, or None at the deadline or when the fork's server died."""
    while True:
        try:
            with psycopg.connect(host=t.server.host, port=t.server.port, dbname=t.db, user=t.server.user,
                                 password=t.server.password, autocommit=True, connect_timeout=10) as c:
                r = c.execute(sql).fetchone()
                if r and r[0] == 1:
                    return mono_ns()
        except psycopg.Error:
            pass
        if alive is not None and not alive():
            return None
        if mono_ns() > deadline_ns:
            return None
        time.sleep(0.002)


# ---------------------------------------------------------------- verification
# Exact row count of every table, as one hash: a fork is complete when its hash equals its parent's.
# fork_marker is excluded because the independence check writes different markers on each side.
ROWCOUNT_SQL = """
SELECT count(*), md5(coalesce(string_agg(n || '=' || c, ',' ORDER BY n), ''))
FROM (SELECT format('%I.%I', s.nspname, r.relname) AS n,
             (xpath('/row/c/text()', query_to_xml(format('SELECT count(*) AS c FROM %I.%I', s.nspname, r.relname),
                                                  false, true, '')))[1]::text AS c
      FROM pg_class r JOIN pg_namespace s ON s.oid = r.relnamespace
      WHERE r.relkind IN ('r', 'p') AND s.nspname NOT IN ('pg_catalog', 'information_schema')
        AND s.nspname NOT LIKE 'pg_toast%' AND s.nspname NOT LIKE 'pg_temp%' AND r.relname <> 'fork_marker') t
"""


def rowcount_hash(t):
    with t.server.conn(t.db) as c:
        n, h = c.execute(ROWCOUNT_SQL).fetchone()
        return f"{n}:{h}"


# Object counts by pg_dump table-of-contents entry type, read from the catalog. The restored golden copy is
# compared with the dump's table of contents (bench.py), and every fork must have its parent's counts.
USER_NS = "n.nspname !~ '^pg_' AND n.nspname <> 'information_schema'"
NOT_EXT = "NOT EXISTS (SELECT 1 FROM pg_depend d WHERE d.classid = '{}'::regclass AND d.objid = {} AND d.deptype = 'e')"
STRUCTURE_SQL = f"""
SELECT 'TABLE', count(*) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
  WHERE c.relkind IN ('r', 'p') AND {USER_NS} AND {NOT_EXT.format('pg_class', 'c.oid')}
UNION ALL SELECT 'VIEW', count(*) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
  WHERE c.relkind = 'v' AND {USER_NS} AND {NOT_EXT.format('pg_class', 'c.oid')}
UNION ALL SELECT 'MATERIALIZED VIEW', count(*) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
  WHERE c.relkind = 'm' AND {USER_NS}
UNION ALL SELECT 'SEQUENCE', count(*) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
  WHERE c.relkind = 'S' AND {USER_NS} AND {NOT_EXT.format('pg_class', 'c.oid')}
UNION ALL SELECT 'INDEX', count(*) FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid
  JOIN pg_namespace n ON n.oid = c.relnamespace
  WHERE {USER_NS} AND NOT EXISTS (SELECT 1 FROM pg_constraint k WHERE k.conindid = i.indexrelid AND k.contype IN ('p', 'u', 'x'))
UNION ALL SELECT 'CONSTRAINT', count(*) FROM pg_constraint k JOIN pg_namespace n ON n.oid = k.connamespace
  WHERE k.contype IN ('p', 'u', 'x') AND {USER_NS}
UNION ALL SELECT 'FK CONSTRAINT', count(*) FROM pg_constraint k JOIN pg_namespace n ON n.oid = k.connamespace
  WHERE k.contype = 'f' AND {USER_NS}
UNION ALL SELECT 'TRIGGER', count(*) FROM pg_trigger t WHERE NOT t.tgisinternal
UNION ALL SELECT 'FUNCTION', count(*) FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace
  WHERE p.prokind = 'f' AND {USER_NS} AND {NOT_EXT.format('pg_proc', 'p.oid')}
UNION ALL SELECT 'EXTENSION', count(*) FROM pg_extension WHERE extname <> 'plpgsql'
"""
STRUCTURE_TYPES = ("TABLE", "VIEW", "MATERIALIZED VIEW", "SEQUENCE", "INDEX", "CONSTRAINT", "FK CONSTRAINT",
                   "TRIGGER", "FUNCTION", "EXTENSION")


# entry types of pg_dump that begin with one of STRUCTURE_TYPES but are other objects
TOC_LONGER = ("TABLE DATA", "TABLE ATTACH", "SEQUENCE SET", "SEQUENCE OWNED BY", "INDEX ATTACH", "MATERIALIZED VIEW DATA",
              "CONSTRAINT TRIGGER")


def structure(t):
    with t.server.conn(t.db) as c:
        return {k: int(v) for k, v in c.execute(STRUCTURE_SQL).fetchall()}


def toc_counts(toc):
    """Entries of a `pg_restore -l` listing by type, for the types of STRUCTURE_SQL. A COMMENT entry (on an
    index, a constraint, ...) is its own type and is not counted."""
    n = {k: 0 for k in STRUCTURE_TYPES}
    for line in toc.splitlines():
        m = re.match(r"\d+;\s+\d+\s+\d+\s+(.*)$", line)
        if not m:
            continue
        rest = m.group(1)
        if rest.startswith("EXTENSION - plpgsql "):    # installed in every database; not counted on either side
            continue
        for k in sorted(STRUCTURE_TYPES + TOC_LONGER, key=len, reverse=True):   # longest entry type first
            if rest.startswith(k + " "):
                if k in n:
                    n[k] += 1
                break
    return n


def independent(fork, parent, tag):
    """A marker written on each side is invisible on the other. Returns 'ok' or a reason."""
    try:
        fork.server.q(fork.db, "INSERT INTO fork_marker VALUES (%s) RETURNING 1", (f"fork-{tag}",))
        parent.server.q(parent.db, "INSERT INTO fork_marker VALUES (%s) RETURNING 1", (f"parent-{tag}",))
        cnt = lambda t, s: t.server.q(t.db, "SELECT count(*) FROM fork_marker WHERE tag = %s", (s,))
        pattern = f"{cnt(parent, f'fork-{tag}')}{cnt(fork, f'parent-{tag}')}{cnt(fork, f'fork-{tag}')}{cnt(parent, f'parent-{tag}')}"
    except psycopg.OperationalError as e:
        if getattr(e, "sqlstate", None) is None or e.sqlstate.startswith("57P"):
            raise       # a lost or restarted server is the caller's to judge (OomGuard: an oom-kill), not a failed marker
        return f"query failed: {e.diag.message_primary}"
    except psycopg.Error as e:
        return f"query failed: {e.diag.message_primary}"
    return "ok" if pattern == "0011" else f"marker pattern {pattern}, expected 0011"


INVARIANT_SQL = ("SELECT (SELECT coalesce(sum(abalance), 0) FROM pgbench_accounts), (SELECT coalesce(sum(tbalance), 0) FROM pgbench_tellers),"
                 " (SELECT coalesce(sum(bbalance), 0) FROM pgbench_branches), (SELECT coalesce(sum(delta), 0) FROM pgbench_history)")


def invariant(t):
    """TPC-B: the four sums are equal in every consistent state. Returns 'ok' or the sums."""
    with t.server.conn(t.db) as c:
        s = c.execute(INVARIANT_SQL).fetchone()
    return "ok" if len(set(s)) == 1 else "sums " + " ".join(str(x) for x in s)


# ---------------------------------------------------------------- disk
def fs_sync():
    os.sync()
    sudo("btrfs", "filesystem", "sync", MNT)


def exclusive_bytes(paths):
    """Bytes of these paths that no other file references (btrfs's own extent-sharing accounting)."""
    paths = [p for p in paths if os.path.exists(p)]
    if not paths:
        return 0
    out = sudo("btrfs", "filesystem", "du", "-s", "--raw", *paths).stdout.splitlines()
    total = 0
    for line in out[1:]:
        f = line.split()
        if len(f) >= 4:
            total += int(f[1])
    return total


def compsize_bytes(paths):
    """Disk usage of these paths as compsize counts it: every extent counted whole and once, however many of the
    files (or snapshots, which it walks into) share it. Inline extents would be counted too, though btrfs keeps
    them in metadata; the data disk is mounted with max_inline=0, so there are none."""
    paths = [p for p in paths if os.path.lexists(p)]
    if not paths:
        return 0
    r = sudo("compsize", "-b", *paths, check=False)
    out = r.stdout + r.stderr
    m = re.search(r"^TOTAL\s+\d+%\s+(\d+)\s", out, re.M)
    if m:
        return int(m.group(1))
    if "No files" in out:
        return 0
    raise RuntimeError(f"compsize gave no total for {paths}: {out!r}")


def wal_bytes(datadirs):
    """Bytes the extents behind the pg_wal directories of these clusters occupy on disk, each extent counted
    once and whole (compsize's disk usage). Whole extents, because btrfs keeps an extent allocated until no
    byte of it is referenced: a recycled WAL segment overwritten in 8 KiB writes pins the rest of its old
    extents, which the referenced ranges alone would miss. Counted once, because a snapshot shares its
    source's WAL extents. Subtracted from the filesystem's allocation so that every disk figure excludes WAL,
    which is reported as LSN bytes. A segment a checkpoint removed while a process still holds it open has no path
    here; alloc_reading counts it as WAL too (held_wal_bytes)."""
    return compsize_bytes([os.path.join(d, "pg_wal") for d in datadirs if os.path.isdir(os.path.join(d, "pg_wal"))])


def btrfs_alloc():
    """Allocated bytes of the data disk by type: (data, metadata incl. system), from btrfs filesystem df."""
    out = sudo("btrfs", "filesystem", "df", "-b", MNT).stdout
    used = {}
    for line in out.splitlines():
        m = re.match(r"(\w+), \w+: total=\d+, used=(\d+)", line.strip())
        if m:
            used[m.group(1)] = used.get(m.group(1), 0) + int(m.group(2))
    return used.get("Data", 0), used.get("Metadata", 0) + used.get("System", 0)


def settle_disk(servers):
    """CHECKPOINT on every live server, then make btrfs commit and finish deleting dropped subvolumes,
    so that the allocation counters describe everything written so far."""
    for s in servers:
        s.checkpoint()
    fs_sync()
    sudo("btrfs", "subvolume", "sync", MNT, check=False)
    fs_sync()


XACT_DIRS = ("pg_xact", "pg_subtrans", "pg_multixact")   # transaction status: grows with every transaction
READ_TRIES, READ_PAUSE_S = 5, 5     # tries of one reading, and the pause before each further try
HELD_LIMIT_S, HELD_POLL_S = 60, 0.5
HELD_COUNT_LIMIT_S = 120            # the longest a count of removed WAL segments still open may take (heldwal.py)
AUX_TITLES = ("checkpointer", "background writer", "walwriter", "autovacuum launcher", "autovacuum worker",
              "logical replication launcher", "io worker", "walsummarizer", "startup")


def proc_title(pid):
    """A process's title (PostgreSQL sets it in its command line: "postgres: walwriter"), or "" when it is gone."""
    try:
        with open(f"/proc/{pid}/cmdline", "rb") as f:
            return f.read().replace(b"\0", b" ").decode(errors="replace").strip()
    except OSError:
        return ""


def held_deleted():
    """Files on the data disk that were removed while a process still holds them open: btrfs keeps their extents
    allocated, and no path references them, so they would count as data no file accounts for. Returns sorted
    [(holder, path relative to MNT, fd path /proc/PID/fd/N)], one entry per open fd; the holder is a PostgreSQL
    auxiliary process's name, "backend" for any other PostgreSQL process, else the program name. Only harness-made
    names appear: data directories, WAL segment and relation file numbers. A process in a container sees the disk
    under its own mount point, so a file it holds does not match; that is harmless while no reading is taken with the
    Neon stack up (it starts after every bench unit, and its own figures are du sizes, not readings), and would be a
    gap if one ever were.
    find exits 1 when a process ends while it walks /proc ("No such file or directory" under /proc/PID); any other
    error raises HeldFailed, since an empty answer would read as nothing held."""
    r = sudo("find", "/proc", "-mindepth", "3", "-maxdepth", "3", "-path", "/proc/[0-9]*/fd/*",
             "-lname", f"{MNT}/* (deleted)", "-printf", "%h/%f\t%l\n", check=False)
    if r.returncode != 0:
        errors = [e for e in r.stderr.splitlines() if not PROC_GONE_RE.fullmatch(e)]
        if r.returncode != 1 or errors or not r.stderr.strip():
            raise HeldFailed(f"listing them failed: exit {r.returncode}, {len(errors)} error lines other than a "
                             "process that ended")
    held = set()
    for line in r.stdout.splitlines():
        fd_path, _, target = line.partition("\t")
        pid = fd_path.split("/")[2]
        title = proc_title(pid)
        if title.startswith("postgres"):
            holder = next((a for a in AUX_TITLES if a in title), "backend")
        else:
            holder = os.path.basename(title.split(" ")[0]) or "a process that has ended"
        held.add((holder, os.path.relpath(target[:-len(" (deleted)")], MNT), fd_path))
    return sorted(held)


class HeldFailed(Exception):
    """Removed files still open could not be listed (held_deleted) or counted (heldwal.py); harness text only."""


PROC_GONE_RE = re.compile(r"find: .?/proc/[0-9]+(/[^ ]*)?.?: No such file or directory")
WAL_SEGMENT_RE = re.compile(r"[0-9A-F]{24}")


def is_wal(path, datadirs):
    """Whether a path relative to MNT is a WAL segment of one of these clusters (DATADIR/pg_wal/<24 hex digits>)."""
    full = os.path.join(MNT, path)
    return (WAL_SEGMENT_RE.fullmatch(os.path.basename(full)) is not None
            and os.path.dirname(full) in {os.path.join(d, "pg_wal") for d in datadirs})


def describe_held(held):
    files = sorted({(h, p) for h, p, *_ in held})
    return "; ".join(f"{p} held by {h}" for h, p in files[:5]) + (f"; and {len(files) - 5} more" if len(files) > 5 else "")


def wait_released(datadirs):
    """Wait until no removed file on the data disk other than a WAL segment of these clusters is held open, up to
    HELD_LIMIT_S; a process that keeps one open longer stops the run with what it held. A removed WAL segment is not
    waited for: PostgreSQL's background writer keeps the segment it last wrote WAL to open until it writes WAL into
    another, which an idle source may never do, so alloc_reading counts such a segment as WAL instead. Returns (the
    other files held at the start, seconds waited, the WAL segments held at the end). A failed listing raises
    HeldFailed."""
    t0 = time.monotonic()
    held = held_deleted()
    first = other = [e for e in held if not is_wal(e[1], datadirs)]
    while other:
        if time.monotonic() - t0 > HELD_LIMIT_S:
            raise Stop(f"a disk reading waited {HELD_LIMIT_S} s for removed files on the data disk that are still open, "
                       f"whose extents stay allocated: {describe_held(other)}")
        time.sleep(HELD_POLL_S)
        held = held_deleted()
        other = [e for e in held if not is_wal(e[1], datadirs)]
    return first, time.monotonic() - t0, [e for e in held if is_wal(e[1], datadirs)]


HELDWAL = os.path.join(os.path.dirname(os.path.abspath(__file__)), "heldwal.py")


def held_wal_bytes(fd_paths):
    """What closing these removed files would free (heldwal.py): (bytes, the number of extents they are, the number
    of extents of the files, shared ones included, the number of files), (0, 0, 0, 0) for none. Raises HeldFailed
    with the helper's one-line error (harness text only), and when the count takes longer than HELD_COUNT_LIMIT_S
    (timeout(1) as root ends the helper)."""
    if not fd_paths:
        return 0, 0, 0, 0
    try:
        r = sudo("timeout", str(HELD_COUNT_LIMIT_S), "python3", HELDWAL, *fd_paths, check=False,
                 timeout=HELD_COUNT_LIMIT_S + 30)
    except subprocess.TimeoutExpired:
        r = None
    if r is None or r.returncode == 124:
        raise HeldFailed(f"counting them took longer than {HELD_COUNT_LIMIT_S} s")
    out = r.stdout.split()
    if r.returncode != 0 or len(out) != 4 or not all(x.isdigit() for x in out):
        why = (r.stderr.strip().splitlines() or [f"exit {r.returncode}"])[-1][:120]
        raise HeldFailed(f"counting them failed ({why})")
    return tuple(int(x) for x in out)


# Closing a removed file also frees metadata: for every extent of the file its file extent item and its reference in
# the extent's item (about 80 and 30 to 50 bytes with their headers), shared extents included; for an extent it frees
# (counted) also the extent item and the data checksums (4 bytes per 4 KiB block); and the file's inode and orphan
# items. btrfs filesystem df shows metadata in whole tree nodes, and a reading's own writes can split or merge one, so
# the metadata of a reading that holds WAL segments is not adjusted; it is within +- this bound of what it would be
# after their close. 320 bytes per extent is twice the items' size, as leaves that are half full would hold them; it
# rests on one observation: a segment written under pgbench (1,601 extents) freed 344,064 bytes, about 200 bytes per
# extent beyond its checksums, which 160 did not cover (test.sh).
META_NODE, META_PER_EXTENT = 16384, 320


def held_meta_bound(held, extents, files):
    """How far the metadata of a reading that holds files (removed WAL segments still open) with that many extents,
    shared ones included, and held bytes counted can be from the metadata after their close: the nodes their items and
    the counted bytes' checksums fill, plus one node of tree churn (at least one node whenever a file is held); 0 when
    none is held. A metadata figure is the difference of two readings: it is within the sum of their bounds."""
    if not files:
        return 0
    items = extents * META_PER_EXTENT + held // 1024
    return META_NODE * (1 + -(-items // META_NODE))


def maintenance_state(server):
    """What could write to a live cluster's files while a reading runs, as counts: whether autovacuum is on, and the
    autovacuum workers and the VACUUM and ANALYZE commands running (the views cover every database of the cluster)."""
    with server.conn("postgres") as c:
        q = lambda sql: c.execute(sql).fetchone()[0]
        return {"autovacuum_on": q("SHOW autovacuum") == "on",
                "workers": q("SELECT count(*) FROM pg_stat_activity WHERE backend_type = 'autovacuum worker'"),
                "vacuums": q("SELECT count(*) FROM pg_stat_progress_vacuum"),
                "analyzes": q("SELECT count(*) FROM pg_stat_progress_analyze")}


def maintenance_problems(states):
    """states: [(role, maintenance_state)]. Returns one text per role whose clusters have autovacuum on (it would start
    workers at any time) or maintenance running, with counts only; empty when a reading may run."""
    by_role = {}
    for role, s in states:
        t = by_role.setdefault(role, {"clusters": 0, "autovacuum_on": 0, "workers": 0, "vacuums": 0, "analyzes": 0})
        t["clusters"] += 1
        t["autovacuum_on"] += int(s["autovacuum_on"])
        for k in ("workers", "vacuums", "analyzes"):
            t[k] += s[k]
    out = []
    for role, t in by_role.items():
        parts = [f"{n} {what}" for n, what in ((t["autovacuum_on"], "with autovacuum on"),
                                                (t["workers"], "autovacuum workers"),
                                                (t["vacuums"], "VACUUM running"),
                                                (t["analyzes"], "ANALYZE running")) if n]
        if parts:
            out.append(f"{role} ({t['clusters']} cluster{'s' if t['clusters'] > 1 else ''}): {', '.join(parts)}")
    return out


def check_maintenance(servers, when):
    """Stop the run when background maintenance could write to a live cluster during a reading (README.md, Background
    maintenance): such writes move the allocation and are no part of what a fork costs."""
    problems = maintenance_problems([(s.role, maintenance_state(s)) for s in servers])
    if problems:
        raise Stop(f"a disk reading found background maintenance {when}: {'; '.join(problems)}")


def read_try(datadirs, src_dir):
    """One try of alloc_reading: (the reading, None) when it is accepted, (None, why) when it is not. Raises
    HeldFailed when the removed files still open could not be listed or counted."""
    waited_for, waited, wal_before = wait_released(datadirs)
    if waited_for:
        log(f"disk reading: waited {waited:.1f} s until removed files still open on the data disk were closed: "
            f"{describe_held(waited_for)}")
        fs_sync()
    data, meta = btrfs_alloc()
    wal = wal_bytes(datadirs)
    r = {"data": data - wal, "meta": meta}
    if src_dir is not None:
        files = compsize_bytes([MNT])
        xact = compsize_bytes([os.path.join(src_dir, x) for x in XACT_DIRS])
        other = compsize_bytes([os.path.join(src_dir, e) for e in os.listdir(src_dir) if e not in XACT_DIRS + ("pg_wal",)])
        r.update(unacc=data - files, src_xact=xact, src_other=other, elsewhere=files - wal - xact - other)
    fs_sync()
    after = btrfs_alloc()
    if after != (data, meta):
        return None, f"the allocation moved: data {after[0] - data:+d}, metadata {after[1] - meta:+d} bytes"
    held_wal = [e for e in held_deleted() if is_wal(e[1], datadirs)]
    if held_wal != wal_before:
        return None, "the removed WAL segments still open changed"
    held, counted, extents, segments = held_wal_bytes([e[2] for e in held_wal])
    if held_wal:
        # the count opened the fds anew: what it counted holds only if the same fds still hold the same segments
        # and nothing was written meanwhile (a write that ends another file's share of an extent moves the allocation)
        fs_sync()
        after = btrfs_alloc()
        if after != (data, meta):
            return None, (f"the allocation moved while the removed WAL segments still open were counted: "
                          f"data {after[0] - data:+d}, metadata {after[1] - meta:+d} bytes")
        if [e for e in held_deleted() if is_wal(e[1], datadirs)] != held_wal:
            return None, "the removed WAL segments still open changed while they were counted"
    r["data"] -= held
    if src_dir is not None:
        r["unacc"] -= held
    r.update(held_wal=held, held_segments=segments, held_extents=extents,
             held_meta_bound=held_meta_bound(held, extents, segments))
    if held_wal:
        log(f"disk reading: {segments} removed WAL segments still open, {extents} extents ({counted} of them only "
            f"theirs): counted {held} bytes as WAL, metadata within +-{r['held_meta_bound']} bytes: "
            f"{describe_held(held_wal)}")
    return r, None


def alloc_reading(servers, datadirs, src_dir=None):
    """One allocation reading: {'data': data bytes without WAL, 'meta': metadata bytes, 'held_wal': the bytes of
    removed WAL segments still open, counted as WAL, 'held_segments': how many such segments, 'held_extents': their
    extents, shared ones included, 'held_meta_bound': how far 'meta' can be from the metadata after their close
    (held_meta_bound), 0 with none held}. With src_dir, the data allocation is also accounted for by file, every
    extent whole and once (compsize):
      unacc       data allocated that no file on the data disk references (orphans not yet cleaned up): data
                  used minus the compsize total of the whole disk
      src_xact    the source cluster's transaction status directories (XACT_DIRS)
      src_other   the rest of the source cluster, WAL excluded (with a template fork, the fork's database too)
      elsewhere   everything else: other clusters (golden copy, forks) without their WAL, the guest-only files
    data == src_xact + src_other + elsewhere + unacc. The parts are meaningful while no fork shares extents
    with the source (before a fork and after its drop).
    Each try (read_try) first waits until no removed file other than a WAL segment is held open (wait_released). A
    try is accepted when the allocation after a sync equals the one read before the walks: a write made while the
    walks ran is in the walks at once but in the allocation only after btrfs processes it, which the sync forces, so
    such a write makes the try differ and it is taken again after READ_PAUSE_S.
    A removed WAL segment still open keeps its extents allocated with no path to them, so the walks miss it: after
    the sync, the bytes closing it would free (heldwal.py) are counted as WAL, out of data and unacc, and reported
    as held_wal. Extents a snapshot's copy of the segment still shares are counted through that copy and are not
    among them. After the count, a sync and the allocation and the held fds again: the try is accepted only when
    they are as before. A try is also taken again, the same way, when the held fds differ between the start of the
    try and its end, or when listing or counting them fails: never counted as 0.
    Every reading that was taken more than once, waited, or found removed WAL segments still open (also when
    nothing of them counted, all their extents shared) is logged. No reading starts, and no try
    is accepted or taken again, while a live cluster has autovacuum on or maintenance running (check_maintenance):
    that stops the run."""
    check_maintenance(servers, "before it started")
    settle_disk(servers)
    seen = []
    for i in range(1, READ_TRIES + 1):
        check_maintenance(servers, f"before try {i}")
        try:
            r, moved = read_try(datadirs, src_dir)
        except HeldFailed as e:
            r, moved = None, f"the removed files still open: {e}"
        check_maintenance(servers, f"during try {i}")
        if moved is None:
            if i > 1:
                log(f"disk reading: accepted at try {i} of {READ_TRIES}; earlier tries: {'; '.join(seen)}")
            return r
        seen.append(moved)
        log(f"disk reading: try {i} of {READ_TRIES} was not accepted ({seen[-1]}); "
            + (f"taking it again in {READ_PAUSE_S} s" if i < READ_TRIES else "no tries left"))
        if i < READ_TRIES:
            time.sleep(READ_PAUSE_S)
    raise Stop(f"no try of a disk reading was accepted, each of {READ_TRIES} tries "
               f"{READ_PAUSE_S} s apart: {'; '.join(seen)}")


def fs_free():
    out = sudo("btrfs", "filesystem", "usage", "-b", MNT).stdout
    m = re.search(r"Free \(estimated\):\s+(\d+)", out)
    return int(m.group(1))


def fs_usage_line():
    out = sudo("btrfs", "filesystem", "usage", "-b", MNT).stdout
    get = lambda k: re.search(k + r":\s+(\d+)", out).group(1)
    return f"device_bytes={get('Device size')} used_bytes={get('Used')} free_estimated_bytes={get(r'Free \(estimated\)')}"


def mem_available():
    with open("/proc/meminfo") as f:
        for line in f:
            if line.startswith("MemAvailable:"):
                return int(line.split()[1]) * 1024
    return 0


OOM_RE = re.compile(r"Killed process (\d+) \(([^)]*)\)")     # the kernel's line, one per kill (global or cgroup)


def kernel_log(since):
    """The kernel log from `since` (seconds since the epoch, wall clock) on, one line per message."""
    r = sudo("journalctl", "-k", "-q", "--no-pager", "-o", "short-iso-precise", "--utc", f"--since=@{int(since)}",
             check=False, timeout=120)
    if r.returncode != 0:
        raise Stop(f"the kernel log could not be read (journalctl -k exit {r.returncode}), so its oom-kills are not known")
    return r.stdout


def oom_kills(since):
    """The kernel's oom-kills since `since` (seconds since the epoch): [(time, pid, process name)], oldest first.
    journalctl's --since takes whole seconds, so a kill earlier in that second is left out by its own time; a line
    whose time cannot be read is kept, so that no kill is lost."""
    kills = []
    for line in kernel_log(since).splitlines():
        m = OOM_RE.search(line)
        if not m:
            continue
        t = line.split()[0]
        try:
            if datetime.datetime.fromisoformat(t).timestamp() < since:
                continue
        except ValueError:
            pass
        kills.append((t, int(m.group(1)), m.group(2)))
    return kills


# the kernel's first line of each kill names the memory cgroup of the killed task; a container's is docker-<id>.scope
# (systemd's cgroup driver) or /docker/<id> (cgroupfs), or a cgroup below it
OOM_MEMCG_RE = re.compile(r"oom-kill:.*\btask_memcg=([^,\s]*)")
CONTAINER_MEMCG_RE = re.compile(r"docker[-/]([0-9a-f]{64})(?![0-9a-f])")


def oom_kill_containers(text, since):
    """From kernel log text: the id of each container whose task an oom-kill from `since` on killed, with the number
    of such kills (a Counter). A kill whose line names no container's memory cgroup (the host's, or no task_memcg at
    all) adds none."""
    ids = collections.Counter()
    for line in text.splitlines():
        m = OOM_MEMCG_RE.search(line)
        if not m:
            continue
        try:
            if datetime.datetime.fromisoformat(line.split()[0]).timestamp() < since:
                continue
        except ValueError:
            pass
        c = CONTAINER_MEMCG_RE.search(m.group(1))
        if c:
            ids[c.group(1)] += 1
    return ids


def oom_container_ids(since):
    """The ids of the containers an oom-kill hit since `since` (seconds since the epoch), each with its count."""
    return oom_kill_containers(kernel_log(since), since)


# ---------------------------------------------------------------- pgbench
def pgbench(t, args, logfile, timeout=None):
    """Run pgbench against a target; returns (tps or None, output text)."""
    cmd = [pgbin("pgbench"), "-h", t.server.host, "-p", str(t.server.port), "-U", t.server.user, *args, t.db]
    r = run(cmd, check=False, env=t.server.env(), stderr=subprocess.STDOUT, timeout=timeout)
    with open(logfile, "w") as f:
        f.write(r.stdout)
    m = re.findall(r"tps = ([0-9.]+)", r.stdout)
    return (m[-1] if m and r.returncode == 0 else None), r.stdout
