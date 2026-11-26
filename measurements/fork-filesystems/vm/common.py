"""Shared pieces of the guest-side benchmark: commands, result records, PostgreSQL access, fork verification and the
checks a disk reading makes before it starts. Copied from database-fork's guest/common.py (commit 17c67c6) and cut to
what this slice uses; README.md lists the differences. Runs inside the VM. Standard library plus psycopg."""
import csv
import os
import re
import subprocess
import sys
import time
from dataclasses import dataclass

import psycopg

PGBIN = "/usr/lib/postgresql/18/bin"
SOCK = "/tmp/mf-pg"
SRC_PORT = 5440
DB = "bench"
FIRST_ANSWER_SQL = "SELECT aid FROM pgbench_accounts WHERE aid = 1"


def mono_ns():
    """Every interval is taken from CLOCK_MONOTONIC, which a wall-clock step does not move."""
    return time.monotonic_ns()


def ms(ns):
    return f"{ns / 1e6:.3f}"


def log(msg):
    print(f"[{time.strftime('%H:%M:%S')}] {msg}", file=sys.stderr, flush=True)


def run(args, check=True, env=None, stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=None, text=True):
    return subprocess.run(args, check=check, env=env, stdout=stdout, stderr=stderr, timeout=timeout, text=text)


def sudo(*args, check=True, timeout=None):
    return run(["sudo", "-n", *args], check=check, timeout=timeout)


def pgbin(name):
    return os.path.join(PGBIN, name)


class Fatal(Exception):
    """A failure that ends the run (recorded first, then the run stops)."""


class Stop(Fatal):
    """A stop whose message is the harness's own text (figures, counts and paths the harness made), recorded verbatim."""


# ---------------------------------------------------------------- records
class Rec:
    """Appends result rows to raw.csv, with database-fork's columns."""
    FIELDS = ["subject", "method", "experiment", "rep", "k", "metric", "value", "unit", "note"]

    def __init__(self, path, subject):
        self.path, self.subject = path, subject
        with open(path, "w", newline="") as f:
            csv.writer(f).writerow(self.FIELDS)

    def __call__(self, method, experiment, rep, metric, value, unit, note="", k=""):
        row = [self.subject, method, experiment, rep, k, metric, value, unit, " ".join(str(note).split())]
        with open(self.path, "a", newline="") as f:
            csv.writer(f).writerow(row)

    @staticmethod
    def err_note(text):
        """An error's text, home directory and user name replaced, first 300 characters (a pgbench subject holds no
        data of anyone's)."""
        text = " ".join(str(text).split())
        home, user = os.path.expanduser("~"), os.environ.get("USER") or os.path.basename(os.path.expanduser("~"))
        text = text.replace(home, "~")
        return (text.replace(user, "<user>") if user else text)[:300]


# ---------------------------------------------------------------- servers and targets
@dataclass
class Server:
    port: int
    host: str = SOCK
    user: str = "postgres"
    role: str = "cluster"        # what the cluster is to the harness ("source", "fork"); the only name a stop prints

    def conn(self, db="postgres", timeout=30):
        return psycopg.connect(host=self.host, port=self.port, dbname=db, user=self.user, autocommit=True,
                               connect_timeout=timeout)

    def q(self, db, sql, params=None):
        with self.conn(db) as c:
            cur = c.execute(sql, params)
            if cur.description is None:
                return None
            r = cur.fetchone()
            return r[0] if r else None

    def lsn(self):
        return int(self.q("postgres", "SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), '0/0')::bigint"))

    def checkpoint(self):
        self.q("postgres", "CHECKPOINT")

    def env(self):
        return dict(os.environ, PGHOST=self.host, PGPORT=str(self.port), PGUSER=self.user)


@dataclass
class Target:
    server: Server
    db: str = DB
    name: str = ""


def first_answer(t, deadline_ns, alive=None, sql=FIRST_ANSWER_SQL):
    """Poll until a fresh connection to the fork reads the row (every 2 ms, as in database-fork). Returns the
    monotonic time of the answer, or None at the deadline or when the fork's server died."""
    while True:
        try:
            with psycopg.connect(host=t.server.host, port=t.server.port, dbname=t.db, user=t.server.user,
                                 autocommit=True, connect_timeout=10) as c:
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


# ---------------------------------------------------------------- verification (database-fork's, without the
# object-count structure check: a pgbench subject has a fixed schema, which the row counts of every table cover)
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


# ---------------------------------------------------------------- before a disk reading
HELD_LIMIT_S, HELD_POLL_S = 60, 0.5
AUX_TITLES = ("checkpointer", "background writer", "walwriter", "autovacuum launcher", "autovacuum worker",
              "logical replication launcher", "io worker", "walsummarizer", "startup")
PROC_GONE_RE = re.compile(r"find: .?/proc/[0-9]+(/[^ ]*)?.?: No such file or directory")


def proc_title(pid):
    try:
        with open(f"/proc/{pid}/cmdline", "rb") as f:
            return f.read().replace(b"\0", b" ").decode(errors="replace").strip()
    except OSError:
        return ""


def held_deleted(mnt, run_=None):
    """Files under mnt that were removed while a process still holds them open: XFS, ZFS and Btrfs all keep their
    blocks allocated until the close, and no path leads to them. Returns sorted [(holder, path relative to mnt)].
    find exits 1 when a process ends while it walks /proc; any other error stops the run, since an empty answer would
    read as nothing held."""
    r = (run_ or sudo)("find", "/proc", "-mindepth", "3", "-maxdepth", "3", "-path", "/proc/[0-9]*/fd/*",
                       "-lname", f"{mnt}/* (deleted)", "-printf", "%h/%f\t%l\n", check=False)
    if r.returncode != 0:
        errors = [e for e in r.stderr.splitlines() if not PROC_GONE_RE.fullmatch(e)]
        if r.returncode != 1 or errors or not r.stderr.strip():
            raise Stop(f"listing removed files still open under {mnt} failed: exit {r.returncode}")
    held = set()
    for line in r.stdout.splitlines():
        fd_path, _, target = line.partition("\t")
        title = proc_title(fd_path.split("/")[2])
        if title.startswith("postgres"):
            holder = next((a for a in AUX_TITLES if a in title), "backend")
        else:
            holder = os.path.basename(title.split(" ")[0]) or "a process that has ended"
        held.add((holder, os.path.relpath(target[:-len(" (deleted)")], mnt)))
    return sorted(held)


def wait_released(mnt, listing=held_deleted, sleep=time.sleep, clock=time.monotonic):
    """Wait until no removed file under mnt is held open, up to HELD_LIMIT_S; longer stops the run with what was held.
    bench.py calls it for the measured filesystem only: WAL is on its own filesystem in this slice, so no WAL segment
    is among them and none is exempt (database-fork counted held WAL segments instead). Returns the seconds waited."""
    t0 = clock()
    held = listing(mnt)
    while held:
        if clock() - t0 > HELD_LIMIT_S:
            files = "; ".join(f"{p} held by {h}" for h, p in held[:5])
            raise Stop(f"a disk reading waited {HELD_LIMIT_S} s for removed files under {mnt} that are still open, "
                       f"whose blocks stay allocated: {files}")
        sleep(HELD_POLL_S)
        held = listing(mnt)
    return clock() - t0


def maintenance_state(server):
    with server.conn("postgres") as c:
        q = lambda sql: c.execute(sql).fetchone()[0]
        return {"autovacuum_on": q("SHOW autovacuum") == "on",
                "workers": q("SELECT count(*) FROM pg_stat_activity WHERE backend_type = 'autovacuum worker'"),
                "vacuums": q("SELECT count(*) FROM pg_stat_progress_vacuum"),
                "analyzes": q("SELECT count(*) FROM pg_stat_progress_analyze")}


def maintenance_problems(states):
    """states: [(role, maintenance_state)]. One text per role with autovacuum on or maintenance running."""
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


def check_maintenance(servers, when, state=maintenance_state):
    """Stop the run when background maintenance could write to a live cluster during a reading."""
    problems = maintenance_problems([(s.role, state(s)) for s in servers])
    if problems:
        raise Stop(f"a disk reading found background maintenance {when}: {'; '.join(problems)}")


# ---------------------------------------------------------------- pgbench
def pgbench(t, args, logfile, timeout=None):
    """Run pgbench against a target; returns (tps or None, output text)."""
    cmd = [pgbin("pgbench"), "-h", t.server.host, "-p", str(t.server.port), "-U", t.server.user, *args, t.db]
    r = run(cmd, check=False, env=t.server.env(), stderr=subprocess.STDOUT, timeout=timeout)
    with open(logfile, "w") as f:
        f.write(r.stdout)
    m = re.findall(r"tps = ([0-9.]+)", r.stdout)
    return (m[-1] if m and r.returncode == 0 else None), r.stdout
