"""Shared pieces of the guest-side benchmark: clock, result records, PostgreSQL access, disk accounting
and fork verification. Runs inside the VM. Standard library plus psycopg."""
import csv
import hashlib
import os
import re
import subprocess
import sys
import time
from dataclasses import dataclass, field

import psycopg

PGBIN = "/usr/lib/postgresql/18/bin"
MNT = "/mnt/data"
SOCK = "/tmp/mf-pg"
SRC_PORT = 5440
DB = "bench"                      # the forked database is called this in every subject
PGBENCH_SCALE_IN_DUMP = 10        # pgbench tables added to a restored dump for the write and load tests
FIRST_ANSWER_SQL = "SELECT aid FROM pgbench_accounts WHERE aid = 1"
# The refusal PostgreSQL gives a template fork while other sessions use the template. Only this message,
# naming our own database, may be recorded verbatim for a dump subject.
REFUSAL_RE = re.compile(r'^source database "[a-z0-9_]+" is being accessed by other users'
                        r'( \(There (is|are) \d+ other sessions? using the database\.\))?$')


def mono_ns():
    """Every interval is taken from CLOCK_MONOTONIC, which a wall-clock step does not move."""
    return time.monotonic_ns()


def ms(ns):
    return f"{ns / 1e6:.3f}"


def log(msg):
    print(f"[{time.strftime('%H:%M:%S')}] {msg}", file=sys.stderr, flush=True)


def run(args, check=True, env=None, stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=None, text=True):
    return subprocess.run(args, check=check, env=env, stdout=stdout, stderr=stderr, timeout=timeout, text=text)


def sudo(*args, check=True):
    return run(["sudo", "-n", *args], check=check)


def pgbin(name):
    return os.path.join(PGBIN, name)


class Fatal(Exception):
    """A failure that ends the subject's run (recorded first, then the run stops)."""


# ---------------------------------------------------------------- records
class Rec:
    """Appends result rows to raw.csv. For a dump subject, nothing that could show the dump's content
    (error output of pg_restore, psql, ...) is written: such output is kept in a guest-only file."""
    FIELDS = ["subject", "method", "experiment", "rep", "k", "metric", "value", "unit", "note"]

    def __init__(self, path, subject, dump_subject, errdir):
        self.path, self.subject, self.dump_subject, self.errdir = path, subject, dump_subject, errdir
        self.n_err = 0
        os.makedirs(errdir, exist_ok=True)
        with open(path, "w", newline="") as f:
            csv.writer(f).writerow(self.FIELDS)

    def __call__(self, method, experiment, rep, metric, value, unit, note="", k=""):
        note = " ".join(str(note).split())
        with open(self.path, "a", newline="") as f:
            csv.writer(f).writerow([self.subject, method, experiment, rep, k, metric, value, unit, note])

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


def wal_bytes(datadirs):
    """Bytes the extents behind the pg_wal directories of these clusters occupy on disk, each extent counted
    once and whole (compsize's disk usage). Whole extents, because btrfs keeps an extent allocated until no
    byte of it is referenced: a recycled WAL segment overwritten in 8 KiB writes pins the rest of its old
    extents, which the referenced ranges alone would miss. Counted once, because a snapshot shares its
    source's WAL extents. Subtracted from the filesystem's allocation so that every disk figure excludes WAL,
    which is reported as LSN bytes."""
    dirs = [os.path.join(d, "pg_wal") for d in datadirs if os.path.isdir(os.path.join(d, "pg_wal"))]
    if not dirs:
        return 0
    out = sudo("compsize", "-b", *dirs, check=False).stdout
    m = re.search(r"^TOTAL\s+\d+%\s+(\d+)\s", out, re.M)
    if m:
        return int(m.group(1))
    if "No files" in out:
        return 0
    raise RuntimeError(f"compsize gave no total for {dirs}: {out!r}")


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


def alloc_reading(servers, datadirs):
    """One allocation reading: {'data': data bytes without WAL, 'meta': metadata bytes}."""
    settle_disk(servers)
    data, meta = btrfs_alloc()
    return {"data": data - wal_bytes(datadirs), "meta": meta}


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


# ---------------------------------------------------------------- pgbench
def pgbench(t, args, logfile, timeout=None):
    """Run pgbench against a target; returns (tps or None, output text)."""
    cmd = [pgbin("pgbench"), "-h", t.server.host, "-p", str(t.server.port), "-U", t.server.user, *args, t.db]
    r = run(cmd, check=False, env=t.server.env(), stderr=subprocess.STDOUT, timeout=timeout)
    with open(logfile, "w") as f:
        f.write(r.stdout)
    m = re.findall(r"tps = ([0-9.]+)", r.stdout)
    return (m[-1] if m and r.returncode == 0 else None), r.stdout
