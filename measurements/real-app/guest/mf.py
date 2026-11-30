#!/usr/bin/env python3
"""Guest side of the real-app measurement. Runs as root inside mf-real-app.

  mf.py install PROFILE_DIR RUN_NAME COMMIT fresh|reuse
                                     install the application's dependencies (and build it
                                     when the profile says the build needs the network);
                                     only while the route out is open; reuse keeps a
                                     current install, fresh makes a new one
  mf.py uninstall PROFILE_DIR        remove the profile's install and its manifest, so that
                                     its install window opens with nothing of it on disk
  mf.py install-needed PROFILE_DIR   exit 10 when an install is needed, 11 when it is
                                     current; any other exit is a failure of the check
  mf.py stage-a PROFILE_DIR MODE RUN_NAME
                                     measure stage A (MODE quick or full); refuses to
                                     start unless the route is closed
  mf.py scrub                        remove dumps, databases, builds, notes and outputs;
                                     keeps installed dependencies

PROFILE_DIR holds profile.json and the files it names; run.sh copies it in, with the
application's source as PROFILE_DIR/source(.tar.gz). Layout on the btrfs data disk:

  /data/app/<name>/installed   read-only subvolume: source plus installed dependencies
  /data/app/<name>/built       read-only: the build, only when the build needs the network
  /data/app/<name>/golden      read-only: the build the server runs from
  /data/app/<name>/live        writable snapshot of golden for one run of the server
  /data/app/<name>/home        the application user's home in the install window only: the
                               package manager's cache
  /data/run/<name>/home        the application user's home for everything else (builds,
                               servers, the visitor's hash); emptied by the scrub
  /data/run/<name>/tmp         the application user's temporary folder; emptied by the scrub
  /data/run/<name>/browser-tmp the browser's temporary folder, root's (the browser runs as
                               root); emptied by the scrub
  /data/pg/<name>/golden       read-only: the restored, prepared database with the visitor
  /data/pg/<name>/live         writable snapshot of golden for one run of the server
  /data/dumps/<name>.dump      the dump (copied in by run.sh after the route is closed)
  /data/out/<name>/<run>       this run's public output: counts, timings, sizes, hashes
  /data/private/<name>/<run>   this run's private notes: names, bodies, logs

Only fixed messages and numbers go to standard output, which reaches the host's
terminal; error text goes to the private notes.
"""
from __future__ import annotations

import collections
import datetime
import hashlib
import itertools
import json
import os
import pwd
import re
import resource
import secrets
import shutil
import signal
import statistics
import subprocess
import sys
import time
import traceback
import typing

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import appdata  # noqa: E402
import corequiet  # noqa: E402
import diffclass  # noqa: E402
import session_http  # noqa: E402

HERE = os.path.dirname(os.path.abspath(__file__))
PG_MAJOR = 16
PGBIN = f"/usr/lib/postgresql/{PG_MAJOR}/bin"
SOCK = "/run/mf-pg"
PGPORT = 5432
APP_PORT = 3000
BASE_URL = f"http://127.0.0.1:{APP_PORT}"
DB = "app"
ROLE = "app"
VISITOR_ID = "mf-visitor-1"
SECRETS_DIR = "/var/lib/mf/secrets"
# The files a run writes beside the generated secrets (the scrub removes them).
SECRETS_RUN_FILES = ("creds.json", "stage-d.json")
IDLE_WAIT_S = 120
# A quick run makes two of every loop a full run repeats, so that no loop's second round
# and no comparison between restores runs for the first time in a full run.
MODES = {"quick": {"builds": 2, "restores": 2, "reps": 2, "pairs": 2, "browser": 2},
         "full": {"builds": 5, "restores": 5, "reps": 5, "pairs": 20, "browser": 5}}
# The keys a schema-check or prepare hook may report; any other key fails hook_keys_known.
HOOK_KEYS = ("files", "recorded", "matching", "differing", "unrecorded", "recorded_without_file", "out_of_order", "applied")
# Every check a run can record, by fixed identifier.
CHECK_IDS = (
    "route_closed_start", "build_measured_in_run", "build_exit", "dump_present", "restore_exit", "restore_objects",
    "schema_as_restored", "prepare_exit", "schema_after_prepare", "prepare_applied_all", "hook_keys_known",
    "end_states_identical", "visitor_seeded", "session_steps", "writes_login_only", "state_matches_golden",
    "browser_steps", "browser_not_redirected", "outbound_as_expected", "forwarded_none", "route_closed_end",
    "run_completed",
)
PHASES = ("start", "build", "dump", "restore", "golden", "control", "reps", "pairs", "browser", "end")
# install-needed's answers: apart from 0, 1 and 2, so that a crash or a usage error is
# never read as either answer.
INSTALL_NEEDED, INSTALL_CURRENT = 10, 11

LOG = None


class Abort(Exception):
    """A failed check after which nothing further can be measured."""


def note(msg: str) -> None:
    """Private notes only."""
    if LOG:
        LOG.write(f"{datetime.datetime.now().strftime('%H:%M:%S')} {msg}\n")
        LOG.flush()


def say(msg: str) -> None:
    """A fixed message with numbers: to standard output and the private notes."""
    line = f"{datetime.datetime.now().strftime('%H:%M:%S')} {msg}"
    print(line, flush=True)
    note(msg)


def run(cmd, check=True, capture=False, env=None, cwd=None, input=None, timeout=None):
    r = subprocess.run(cmd, check=False, text=True, env=env, cwd=cwd, input=input, timeout=timeout,
                       stdout=subprocess.PIPE if capture else None,
                       stderr=subprocess.PIPE if capture else None)
    if check and r.returncode != 0:
        note(f"command failed ({r.returncode}): {' '.join(cmd[:6])}\n{(r.stderr or '')[-2000:]}")
        raise RuntimeError(f"command failed with exit {r.returncode}")
    return r


def btrfs_delete(path):
    if os.path.exists(path):
        run(["btrfs", "property", "set", "-ts", path, "ro", "false"], check=False, capture=True)
        run(["btrfs", "subvolume", "delete", path], capture=True)


def btrfs_snapshot(src, dst, readonly=False):
    btrfs_delete(dst)
    run(["btrfs", "subvolume", "snapshot"] + (["-r"] if readonly else []) + [src, dst], capture=True)


def settle():
    """Waits until deleted subvolumes are cleaned up and dirty pages are written, so a
    timed section does not share the disk with that work."""
    run(["btrfs", "subvolume", "sync", "/data"], capture=True)
    run(["sync"])


def drop_caches():
    run(["sync"])
    with open("/proc/sys/vm/drop_caches", "w") as f:
        f.write("3\n")


def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def write_json_atomic(path, obj, mode=0o644):
    """Writes obj under a temporary name beside path, then renames it over path: a
    reader finds the earlier file, no file, or the whole new one, never a part."""
    tmp = f"{path}.tmp"
    if os.path.lexists(tmp):
        os.unlink(tmp)
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL, mode)
    with os.fdopen(fd, "w") as f:
        json.dump(obj, f)
        f.flush()
        os.fsync(f.fileno())
    os.replace(tmp, path)


def is_count(v):
    return isinstance(v, int) and not isinstance(v, bool) and v >= 0


def du_bytes(path):
    return int(run(["du", "-sb", path], capture=True).stdout.split()[0])


def stats(values):
    v = [x for x in values if x is not None]
    if not v:
        return None
    return {"median": statistics.median(v), "min": min(v), "max": max(v), "n": len(v)}


# ---------------------------------------------------------------- profile

class Profile:
    def __init__(self, pdir):
        self.dir = pdir
        with open(os.path.join(pdir, "profile.json")) as f:
            self.p = json.load(f)
        self.name = self.p["name"]
        if not re.fullmatch(r"[a-z0-9-]+", self.name):
            raise ValueError("profile name must be lower-case letters, digits and dashes")
        self.app_root = f"/data/app/{self.name}"
        self.run_home = f"/data/run/{self.name}/home"
        self.run_tmp = f"/data/run/{self.name}/tmp"
        self.browser_tmp = f"/data/run/{self.name}/browser-tmp"
        self.pg_root = f"/data/pg/{self.name}"
        self.dump = f"/data/dumps/{self.name}.dump"
        self.network_build = bool(self.p["build"].get("network"))
        if not is_count(self.p.get("prepared_tables_differing_all_columns")):
            raise ValueError("profile.json must state prepared_tables_differing_all_columns")
        exp = self.p.get("outbound_expected")
        if exp is not None and not (isinstance(exp, dict) and set(exp) == {"packets", "lookups"}
                                    and all(is_count(v) for v in exp.values())):
            raise ValueError("outbound_expected must hold packets and lookups, each a count")

    def path(self, rel):
        return rel if os.path.isabs(rel) else os.path.join(self.dir, rel)

    def run_dirs(self, run_name):
        if not re.fullmatch(r"[0-9a-z-]+", run_name):
            raise ValueError("run id is lower-case letters, digits and dashes")
        return f"/data/out/{self.name}/{run_name}", f"/data/private/{self.name}/{run_name}"


def load_secrets(prof: Profile):
    path = f"/var/lib/mf/secrets/{prof.name}.json"
    s = {}
    if os.path.exists(path):
        with open(path) as f:
            s = json.load(f)
    changed = False
    for key in ["db_password", "visitor_password"] + list(prof.p.get("secrets", [])):
        if key not in s:
            s[key] = secrets.token_hex(32)
            changed = True
    if changed:
        write_json_atomic(path, s, 0o600)
    return s


def app_env(prof: Profile, section: str, sec: dict, port=APP_PORT, pgport=PGPORT, db: str = DB,
            db_host: str = "127.0.0.1", home=None):
    """The section's environment. port is where the application listens, pgport where it
    reaches the database (stage C puts its recording boundary between them); db and
    db_host name the database a stage B copy reaches. HOME is the run-time home
    (prof.run_home) unless the install window gives the install's own: nothing the
    application writes while it runs may land in the install, which appdata.py holds to
    its manifest. TMPDIR is always prof.run_tmp, which the scrub removes with the run
    homes, so that no temporary file of the application is left in /tmp (appdata.py
    refuses one there)."""
    values = {
        "PORT": str(port), "BASE_URL": f"http://127.0.0.1:{port}", "PGHOST": db_host, "PGPORT": str(pgport),
        "PGDATABASE": db, "PGUSER": ROLE, "PGPASSWORD": sec.get("db_password", ""),
        "DATABASE_URL": f"postgresql://{ROLE}:{sec.get('db_password', '')}@{db_host}:{pgport}/{db}",
    }
    for k, v in sec.items():
        values[f"SECRET_{k}"] = v
    env = {"PATH": "/usr/local/bin:/usr/bin:/bin", "HOME": home or prof.run_home, "TMPDIR": prof.run_tmp,
           "LANG": "C.UTF-8", "TZ": "UTC"}
    for k, v in prof.p[section].get("env", {}).items():
        env[k] = session_http.substitute(v, values)
    return env


def app_command(prof: Profile, section: str, port=APP_PORT):
    """The section's command with {PORT} and {BASE_URL} filled in. Secrets are not
    offered here: a command line is visible to every process; they go through env."""
    return session_http.substitute(prof.p[section]["command"], {"PORT": str(port), "BASE_URL": f"http://127.0.0.1:{port}"})


def make_run_dirs(*dirs, user="mfapp"):
    """Run-time folders under /data/run, which the scrub empties, each owned by the user
    whose processes are given it: the application user's for app_env's HOME and TMPDIR
    (the default), root's for the browser's TMPDIR (browser_env). A folder of another
    user is no use as a temporary folder: Chromium, run as root, cannot make its shared
    memory in the application user's 0700 folder, and its page then crashes."""
    for d in dirs:
        run(["install", "-d", "-o", user, "-g", user, "-m", "0700", d])


def browser_env(prof: Profile):
    """The browser's environment. It runs as root, so the firewall counts what it sends
    apart from the application's. Its profile and cache hold the pages, so its temporary
    folder is under /data/run, which the scrub removes: prof.browser_tmp, root's own, which
    phase_browser makes."""
    return {"PATH": "/usr/local/bin:/usr/bin:/bin", "HOME": "/root", "TMPDIR": prof.browser_tmp,
            "PLAYWRIGHT_BROWSERS_PATH": "/opt/mf-browsers"}


def no_cores():
    """No process of the stage, and so none of the application, its copies or its
    databases, writes a core dump: one would hold their memory outside /data (appdata.py
    refuses any core dump)."""
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))


def as_app_user(command):
    return ["setpriv", "--reuid=mfapp", "--regid=mfapp", "--init-groups", "--", "bash", "-c", command]


def route_state():
    return run(["bash", f"{HERE}/net.sh", "state"], capture=True).stdout.strip()


def window_state():
    """"open" only in a window (net.sh window); a guard changed since its close, which
    route_state reads open, is "closed"."""
    return run(["bash", f"{HERE}/net.sh", "window"], capture=True).stdout.strip()


# ---------------------------------------------------------------- install (route open)

def source_key(prof: Profile):
    tar = os.path.join(prof.dir, "source.tar.gz")
    if os.path.exists(tar):
        return sha256_file(tar)
    r = run(["bash", "-c", "cd source && find . -type f -print0 | sort -z | xargs -0 sha256sum | sha256sum"],
            capture=True, cwd=prof.dir)
    return r.stdout.split()[0]


def install_key(prof: Profile):
    node = run(["node", "-v"], capture=True).stdout.strip()
    parts = {"source": source_key(prof), "install": prof.p["install"], "node": node}
    if prof.network_build:
        parts["build"] = prof.p["build"]
    return hashlib.sha256(json.dumps(parts, sort_keys=True).encode()).hexdigest(), node


def install_unchanged(prof: Profile):
    """Whether the install is exactly as its window left it (appdata.py's manifest)."""
    return appdata.install_matches(prof.name, prof.app_root)


def install_current(prof: Profile, key):
    """An install is reused only when its key is current and nothing changed it since its
    window: one that changed (or has no manifest) is made again, never trusted."""
    info = f"{prof.app_root}/install.json"
    if not (os.path.exists(info) and os.path.exists(f"{prof.app_root}/installed")):
        return False
    if prof.network_build and not os.path.exists(f"{prof.app_root}/built"):
        return False
    with open(info) as f:
        return json.load(f).get("key") == key and install_unchanged(prof)


def remove_install(prof: Profile):
    remove_install_at(prof.name, prof.app_root)


def remove_install_at(name, root):
    """The records go before any tree, so that an install cut off at any point leaves no
    record; then the trees, the install's home and the manifest."""
    for rec in INSTALL_RECORDS:
        if os.path.lexists(f"{root}/{rec}"):
            os.unlink(f"{root}/{rec}")
    for sub in ("live", "golden", "buildrep", "built", "installed"):
        btrfs_delete(f"{root}/{sub}")
    if os.path.isdir(f"{root}/home"):
        shutil.rmtree(f"{root}/home")
    if os.path.lexists(appdata.manifest_path(name)):
        os.unlink(appdata.manifest_path(name))


def timed_app_command(prof: Profile, section: str, cwd: str, logpath: str, home=None):
    with open(logpath, "a") as logf:
        t0 = time.monotonic()
        r = subprocess.run(as_app_user(app_command(prof, section)), cwd=cwd, env=app_env(prof, section, {}, home=home),
                           stdout=logf, stderr=subprocess.STDOUT)
        return r.returncode, time.monotonic() - t0


def output_bytes(prof: Profile, root: str):
    out = prof.p["build"].get("output")
    return du_bytes(os.path.join(root, out)) if out and os.path.exists(os.path.join(root, out)) else None


# What describes an install, beside its trees: the record install_current reads, and the
# window file run.sh writes after the install and reads when a later run reuses it.
INSTALL_RECORDS = ("install.json", "install.json.tmp", "install-window.txt")


def cmd_install(prof: Profile, run_name: str, commit="", fresh=False, check_only=False):
    """With fresh, installs (and builds) again even when the kept install is current:
    a full run measures its own install and build."""
    key, node = install_key(prof)
    if check_only:
        return INSTALL_CURRENT if install_current(prof, key) else INSTALL_NEEDED
    _, private = prof.run_dirs(run_name)
    os.makedirs(private, exist_ok=True)
    if not fresh and install_current(prof, key):
        say("install: current")
        return 0
    if window_state() != "open":
        say("install: refused, the route is closed")
        return 1
    root = prof.app_root
    os.makedirs(root, exist_ok=True)
    # The new record is written only once everything it describes is complete: an
    # install that fails or is cut off at any point leaves no record, so the next run
    # installs again.
    remove_install(prof)
    # The application user's home in the window holds the package manager's cache; made
    # empty, so that an install's time and window do not depend on what earlier runs
    # fetched. The harness's own tools are under /opt, not here.
    home = f"{root}/home"
    os.makedirs(home)
    installed = f"{root}/installed"
    run(["btrfs", "subvolume", "create", installed], capture=True)
    tar = os.path.join(prof.dir, "source.tar.gz")
    if os.path.exists(tar):
        run(["tar", "-xzf", tar, "-C", installed])
    else:
        run(["cp", "-a", os.path.join(prof.dir, "source") + "/.", installed])
    run(["chown", "-R", "mfapp:mfapp", installed, home])
    make_run_dirs(prof.run_tmp)
    say("install: running")
    rc, seconds = timed_app_command(prof, "install", installed, f"{private}/install.log", home=home)
    if rc != 0:
        say(f"install: failed, exit {rc}")
        return 1
    # The run and commit that made it, so that a stage can tell whether it measured it.
    info = {"key": key, "node": node, "run": run_name, "commit": commit, "seconds": round(seconds, 1),
            "size_bytes": du_bytes(installed)}
    if prof.network_build:
        built = f"{root}/built"
        btrfs_snapshot(installed, built)
        say("build: running with the route open")
        rc, b_seconds = timed_app_command(prof, "build", built, f"{private}/build.log", home=home)
        if rc != 0:
            say(f"build: failed, exit {rc}")
            return 1
        info["build"] = {"seconds": round(b_seconds, 1), "size_total_bytes": du_bytes(built),
                         "size_output_bytes": output_bytes(prof, built)}
        run(["btrfs", "property", "set", "-ts", built, "ro", "true"])
    run(["btrfs", "property", "set", "-ts", installed, "ro", "true"])
    write_json_atomic(f"{root}/install.json", info)
    say(f"install: done in {info['seconds']} s")
    return 0


# ---------------------------------------------------------------- PostgreSQL

class Conditions(typing.NamedTuple):
    """The database conditions of a stage (README.md, Database conditions)."""
    cluster_settings: str     # appended to the postgresql.conf of every cluster the stage makes
    golden_settle: tuple      # the statements that settle the golden copy, in order


# Stages A, C and D replay the application on its own database: PostgreSQL's defaults,
# autovacuum on, the golden copy analyzed.
REPLAY = Conditions("", ("ANALYZE", "CHECKPOINT"))
# Stage B measures what a copy costs, as slice 1 does (database-fork): no background
# maintenance writes in any cluster, the golden copy settled so none is due in a copy;
# and no cluster on huge pages, which stage B's pool keeps for its microVMs.
COPY_COST = Conditions("autovacuum = off\nhuge_pages = off\n", ("VACUUM (FREEZE, ANALYZE)", "CHECKPOINT"))


class Pg:
    def __init__(self, logfile, conditions=REPLAY):
        self.datadir = None
        self.logfile = logfile
        self.conditions = conditions

    def settle_golden(self):
        for statement in self.conditions.golden_settle:
            self.sql(statement)

    def init(self, datadir, sec):
        btrfs_delete(datadir)
        run(["btrfs", "subvolume", "create", datadir], capture=True)
        run(["chown", "postgres:postgres", datadir])
        os.chmod(datadir, 0o700)
        run(["runuser", "-u", "postgres", "--", f"{PGBIN}/initdb", "-D", datadir, "-U", "postgres", "-E", "UTF8",
             "--locale=C.UTF-8", "-A", "peer"], capture=True)
        # Local socket: the OS user; TCP from loopback (the application): a password.
        with open(f"{datadir}/pg_hba.conf", "w") as f:
            f.write("local all all peer\n"
                    "host all all 127.0.0.1/32 scram-sha-256\n"
                    "host all all ::1/128 scram-sha-256\n")
        with open(f"{datadir}/postgresql.conf", "a") as f:
            f.write("\n# mf real-app\n"
                    f"listen_addresses = '127.0.0.1'\nport = {PGPORT}\nunix_socket_directories = '{SOCK}'\n"
                    "shared_preload_libraries = 'pg_stat_statements'\npg_stat_statements.track = 'top'\n"
                    + self.conditions.cluster_settings)
        self.datadir = datadir
        self.start()
        self.sql(f"CREATE ROLE {ROLE} LOGIN PASSWORD '{sec['db_password']}'", db="postgres")
        self.sql(f"CREATE DATABASE {DB} OWNER {ROLE}", db="postgres")
        self.sql("CREATE EXTENSION IF NOT EXISTS pg_stat_statements", db="postgres")

    def start(self, datadir=None):
        if datadir:
            self.datadir = datadir
        os.makedirs(SOCK, exist_ok=True)
        run(["chown", "postgres:postgres", SOCK])
        run(["runuser", "-u", "postgres", "--", f"{PGBIN}/pg_ctl", "-D", self.datadir, "-l", self.logfile,
             "-w", "-t", "300", "start"], capture=True)

    def stop(self):
        if self.datadir and os.path.exists(f"{self.datadir}/postmaster.pid"):
            run(["runuser", "-u", "postgres", "--", f"{PGBIN}/pg_ctl", "-D", self.datadir, "-m", "fast",
                 "-w", "-t", "300", "stop"], capture=True)

    def sql(self, sql, db=DB, check=True):
        """Runs SQL as the superuser through stdin, so values never appear in a command line."""
        r = run(["runuser", "-u", "postgres", "--", f"{PGBIN}/psql", "-h", SOCK, "-p", str(PGPORT), "-d", db,
                 "-XAtq", "-v", "ON_ERROR_STOP=1", "-F", "\t"], capture=True, input=sql, check=False)
        if check and r.returncode != 0:
            note("psql failed: " + (r.stderr or "")[-1000:])
            raise RuntimeError("psql failed")
        return r

    def rows(self, sql, db=DB):
        return [line.split("\t") for line in self.sql(sql, db).stdout.splitlines() if line]

    def app_db_statements(self):
        """Top-level statements run in the application's database since the last reset."""
        return int(self.rows("SELECT coalesce(sum(calls), 0) FROM pg_stat_statements "
                             f"WHERE dbid = (SELECT oid FROM pg_database WHERE datname = '{DB}')", db="postgres")[0][0])

    def reset_statements(self):
        self.sql("SELECT pg_stat_statements_reset()", db="postgres")


USER_NS = "n.nspname NOT IN ('pg_catalog', 'information_schema') AND n.nspname NOT LIKE 'pg_toast%' AND n.nspname NOT LIKE 'pg_temp%'"
NOT_EXT = "NOT EXISTS (SELECT 1 FROM pg_depend d WHERE d.classid = 'pg_class'::regclass AND d.objid = c.oid AND d.deptype = 'e')"
NOT_EXT_PROC = "NOT EXISTS (SELECT 1 FROM pg_depend d WHERE d.classid = 'pg_proc'::regclass AND d.objid = p.oid AND d.deptype = 'e')"

# The object types the restore proof compares: for each, how many entries of that type
# the dump's table of contents (pg_restore -l) lists, and how many such objects the
# restored database has. Comments, ACLs, data and sequence values are not objects and
# are not compared.
TOC_TYPES = ("TABLE", "VIEW", "SEQUENCE", "INDEX", "CONSTRAINT", "FK CONSTRAINT", "TRIGGER", "FUNCTION")


def key_of(t):
    return t.lower().replace(" ", "_")


def toc_counts(dump: str):
    """Entries per type in the dump's table of contents, by exact type: a line is
    "id; tableoid oid TYPE schema name owner", and "FK CONSTRAINT" is not "CONSTRAINT"."""
    out = run(["runuser", "-u", "postgres", "--", f"{PGBIN}/pg_restore", "-l", dump], capture=True).stdout
    multi = ("FK CONSTRAINT", "TABLE DATA", "SEQUENCE SET", "SEQUENCE OWNED BY", "INDEX ATTACH", "TABLE ATTACH",
             "CHECK CONSTRAINT", "DEFAULT ACL", "MATERIALIZED VIEW", "FOREIGN TABLE", "EVENT TRIGGER", "TEXT SEARCH", "LARGE OBJECT")
    counts = collections.Counter()
    for line in out.splitlines():
        m = re.match(r"^\d+; \d+ \d+ (.*)$", line)
        if not m:
            continue
        rest = m.group(1)
        kind = next((t for t in multi if rest.startswith(t + " ")), rest.split(" ", 1)[0])
        if kind in TOC_TYPES:
            counts[kind] += 1
    return {t: counts.get(t, 0) for t in TOC_TYPES}


def catalog_counts(pg: Pg):
    """The database's objects per TOC type, counted the way pg_dump emits them: no
    objects an extension brings; an index that backs a primary key, unique or exclusion
    constraint is part of its CONSTRAINT entry; a check constraint is part of its table,
    or a separate CHECK CONSTRAINT entry, which is not compared; objects a partition
    inherits from its parent are not separate entries. Extensions are a count; their
    names are not in the results (see extensions_hash)."""
    rel = f"FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE {USER_NS} AND {NOT_EXT}"
    con = f"FROM pg_constraint k JOIN pg_namespace n ON n.oid = k.connamespace WHERE {USER_NS} AND k.conrelid <> 0 AND k.conparentid = 0"
    q = f"""
      SELECT
        (SELECT count(*) {rel} AND c.relkind IN ('r','p')),
        (SELECT count(*) {rel} AND c.relkind = 'v'),
        (SELECT count(*) {rel} AND c.relkind = 'S'),
        (SELECT count(*) {rel} AND c.relkind IN ('i','I')
           AND NOT EXISTS (SELECT 1 FROM pg_constraint k WHERE k.conindid = c.oid AND k.contype IN ('p','u','x'))),
        (SELECT count(*) {con} AND k.contype IN ('p','u','x')),
        (SELECT count(*) {con} AND k.contype = 'f'),
        (SELECT count(*) FROM pg_trigger t JOIN pg_class c ON c.oid = t.tgrelid JOIN pg_namespace n ON n.oid = c.relnamespace
           WHERE {USER_NS} AND NOT t.tgisinternal AND t.tgparentid = 0),
        (SELECT count(*) FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace WHERE {USER_NS} AND p.prokind = 'f' AND {NOT_EXT_PROC}),
        (SELECT count(*) {rel} AND c.relkind IN ('i','I')),
        (SELECT count(*) FROM pg_constraint k JOIN pg_namespace n ON n.oid = k.connamespace WHERE {USER_NS}),
        (SELECT count(*) FROM pg_extension WHERE extname <> 'pg_stat_statements')
    """
    row = pg.rows(q)[0]
    counts = {key_of(t): int(v) for t, v in zip(TOC_TYPES, row[:len(TOC_TYPES)])}
    counts["indexes_all"] = int(row[8])
    counts["constraints_all"] = int(row[9])
    counts["extensions"] = int(row[10])
    return counts


def extensions_hash(pg: Pg):
    """sha256 of the sorted extension names. Extension names come from a short public
    list, so this hash would give them back: it goes to the private notes and into the
    comparison of restores, never into the results."""
    names = pg.rows("SELECT coalesce(string_agg(extname, ',' ORDER BY extname), '') FROM pg_extension "
                    "WHERE extname <> 'pg_stat_statements'")
    return hashlib.sha256((names[0][0] if names else "").encode()).hexdigest()


def catalog_names(pg: Pg):
    """Every name an application defines in its database: relations, columns,
    constraints, triggers, functions, schemas and types, without what extensions bring;
    and the names of the extensions it installs (plpgsql, which every database has, and
    the harness's own pg_stat_statements are left out)."""
    q = f"""
      SELECT c.relname FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE {USER_NS} AND {NOT_EXT}
      UNION SELECT a.attname FROM pg_attribute a JOIN pg_class c ON c.oid = a.attrelid JOIN pg_namespace n ON n.oid = c.relnamespace
            WHERE {USER_NS} AND {NOT_EXT} AND a.attnum > 0 AND NOT a.attisdropped AND c.relkind IN ('r','p','v','m')
      UNION SELECT k.conname FROM pg_constraint k JOIN pg_namespace n ON n.oid = k.connamespace WHERE {USER_NS}
      UNION SELECT t.tgname FROM pg_trigger t WHERE NOT t.tgisinternal
      UNION SELECT p.proname FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace WHERE {USER_NS} AND {NOT_EXT_PROC}
      UNION SELECT n.nspname FROM pg_namespace n WHERE {USER_NS} AND n.nspname <> 'public'
      UNION SELECT t.typname FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace
            WHERE {USER_NS} AND t.typcategory <> 'A'
              AND NOT EXISTS (SELECT 1 FROM pg_depend d WHERE d.classid = 'pg_type'::regclass AND d.objid = t.oid AND d.deptype = 'e')
              AND NOT EXISTS (SELECT 1 FROM pg_class c JOIN pg_depend d ON d.classid = 'pg_class'::regclass AND d.objid = c.oid
                              AND d.deptype = 'e' WHERE c.oid = t.typrelid)
      UNION SELECT extname FROM pg_extension WHERE extname NOT IN ('plpgsql', 'pg_stat_statements')
    """
    return sorted({r[0] for r in pg.rows(q)})


def user_tables(pg: Pg):
    """(schema.name as text, quoted identifier) of every table the application defines."""
    q = f"""SELECT n.nspname || '.' || c.relname, format('%I.%I', n.nspname, c.relname)
            FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
            WHERE {USER_NS} AND c.relkind IN ('r','p') AND {NOT_EXT} ORDER BY 1"""
    return [(r[0], r[1]) for r in pg.rows(q)]


def write_counters(pg: Pg):
    rows = pg.rows("SELECT schemaname || '.' || relname, n_tup_ins, n_tup_upd, n_tup_del FROM pg_stat_user_tables")
    return {r[0]: int(r[1]) + int(r[2]) + int(r[3]) for r in rows}


# Per column of one table: position, quoted name, and whether its type is a date or time
# type (pg_type.typcategory 'D': date, time, time with time zone, timestamp, timestamp
# with time zone), directly or through a domain.
TIME_COLUMNS = """SELECT a.attnum, format('%I', a.attname),
                         (CASE WHEN t.typtype = 'd' THEN b.typcategory ELSE t.typcategory END) = 'D'
                  FROM pg_attribute a JOIN pg_type t ON t.oid = a.atttypid LEFT JOIN pg_type b ON b.oid = t.typbasetype
                  WHERE a.attrelid = '{rel}'::regclass AND a.attnum > 0 AND NOT a.attisdropped ORDER BY 1"""


def fingerprint(pg: Pg, only=None):
    """Per table (schema.name), or per table in only: (row count, sum of a 60-bit hash of
    every row's text, the same sum with the date and time columns left out)."""
    h = "coalesce(sum(('x' || substr(md5({}), 1, 15))::bit(60)::bigint::numeric), 0)"
    out = {}
    for plain, quoted in user_tables(pg):
        if only is not None and plain not in only:
            continue
        kept = [r[1] for r in pg.rows(TIME_COLUMNS.format(rel=quoted.replace("'", "''"))) if r[2] != "t"]
        without_time = f"ROW({', '.join('x.' + c for c in kept)})::text" if kept else "''"
        r = pg.rows(f"SELECT count(*), {h.format('x::text')}, {h.format(without_time)} FROM ONLY {quoted} x")[0]
        out[plain] = (int(r[0]), r[1], r[2])
    return out


def compare_states(states, expected_differing_all):
    """states: per restore, (catalog counts, fingerprint). Every restore is compared
    with the first. Passes when the catalog counts are equal, every table is identical
    with the date and time columns left out, and the number of tables that differ over
    every column is the number the profile states. Returns (ok, facts as counts)."""
    counts0, fp0 = states[0]
    tables = set().union(*(fp for _, fp in states))

    def same(t, form):
        a = fp0.get(t)
        return a is not None and all(fp.get(t) is not None and fp[t][0] == a[0] and fp[t][form] == a[form]
                                     for _, fp in states)
    identical_all = sum(1 for t in tables if same(t, 1))
    identical_without_time = sum(1 for t in tables if same(t, 2))
    catalogs = sum(1 for c, _ in states if c == counts0)
    facts = {"restores": len(states), "tables": len(tables), "identical_all": identical_all,
             "identical_without_time": identical_without_time, "differing_all": len(tables) - identical_all,
             "expected_differing_all": expected_differing_all, "catalogs_identical": catalogs}
    ok = (catalogs == len(states) and identical_without_time == len(tables)
          and len(tables) - identical_all == expected_differing_all)
    return ok, facts


def table_in(name, listed):
    """True when name (schema.table, unquoted) is in the profile's list, where an entry
    without a schema means the public schema."""
    return any(name == (e if "." in e else f"public.{e}") for e in listed)


# ---------------------------------------------------------------- application server

class Server:
    """One run of the application's server. port and pgport as in app_env; extra_env is
    added to its environment (stage C: the clock and random control)."""
    def __init__(self, prof: Profile, sec, private, serial, port=APP_PORT, pgport=PGPORT, extra_env=None):
        self.prof, self.sec = prof, sec
        self.port, self.pgport, self.extra_env = port, pgport, dict(extra_env or {})
        self.base_url = f"http://127.0.0.1:{port}"
        self.proc = None
        self.t0 = None
        self.logpath = f"{private}/server-{serial:03d}.log"

    def start(self):
        env = {**app_env(self.prof, "start", self.sec, self.port, self.pgport), **self.extra_env}
        live = f"{self.prof.app_root}/live"
        self.logf = open(self.logpath, "w")
        cmd = as_app_user(app_command(self.prof, "start", self.port))
        self.t0 = time.monotonic()
        self.proc = subprocess.Popen(cmd, cwd=live, env=env, stdout=self.logf, stderr=subprocess.STDOUT, start_new_session=True)

    def wait_ready(self, path, timeout=300.0):
        client = session_http.Client(self.base_url, timeout=30)
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if self.proc.poll() is not None:
                raise RuntimeError("server exited before it was ready")
            try:
                status, _, _, _ = client.request("GET", path)
                if status == 200:
                    return time.monotonic()
            except OSError:
                pass
            time.sleep(0.02)
        raise RuntimeError("server not ready in time")

    @staticmethod
    def pids():
        """Every process of the application's user: the server and whatever it started.
        Empty where the user does not exist yet (a VM before setup.sh makes it)."""
        try:
            uid = pwd.getpwnam("mfapp").pw_uid
        except KeyError:
            return []
        out = []
        for d in os.listdir("/proc"):
            if d.isdigit():
                try:
                    if os.stat(f"/proc/{d}").st_uid == uid:
                        out.append(int(d))
                except OSError:
                    pass
        return out

    def memory(self):
        rss = pss = 0
        pids = self.pids()
        for pid in pids:
            try:
                with open(f"/proc/{pid}/status") as f:
                    for line in f:
                        if line.startswith("VmRSS:"):
                            rss += int(line.split()[1])
                with open(f"/proc/{pid}/smaps_rollup") as f:
                    for line in f:
                        if line.startswith("Pss:"):
                            pss += int(line.split()[1])
            except OSError:
                pass
        return {"rss_mib": round(rss / 1024, 1), "pss_mib": round(pss / 1024, 1), "processes": len(pids)}

    def stop(self):
        if self.proc and self.proc.poll() is None:
            try:
                os.killpg(self.proc.pid, signal.SIGTERM)
                self.proc.wait(timeout=20)
            except subprocess.TimeoutExpired:
                os.killpg(self.proc.pid, signal.SIGKILL)
                self.proc.wait()
            except ProcessLookupError:
                pass
        run(["pkill", "-KILL", "-u", "mfapp"], check=False)
        if getattr(self, "logf", None):
            self.logf.close()
        self.proc = None


# ---------------------------------------------------------------- stage A

class StageA:
    # A stage built on this one (stage_b.py, stage_cd.py) names its own checks, phases,
    # summary and database conditions, and the Playwright it runs (versions.txt).
    CHECK_IDS = CHECK_IDS
    PHASES = PHASES
    PLAYWRIGHT_DIR = "/opt/mf-tools"
    CONDITIONS = REPLAY

    def __init__(self, prof: Profile, mode: str, run_name: str):
        self.prof, self.mode, self.n = prof, mode, MODES[mode]
        self.run_name = run_name
        self.out, self.private = prof.run_dirs(run_name)
        self.checks = []
        self.samples = []
        self.pg = Pg(f"{self.private}/postgres.log", self.CONDITIONS)
        self.sec = None
        self.server = None
        self.servers = 0
        self.creds = None
        self.phase = "start"
        self.golden_fp = None
        self.login_tables = list(prof.p.get("login_tables", []))

    # -- records

    def check(self, cid, ok, **numbers):
        if cid not in self.CHECK_IDS:
            raise ValueError("unknown check id")
        rec = {"check": cid, "ok": bool(ok), **numbers}
        self.checks.append(rec)
        say(f"check {'PASS' if ok else 'FAIL'} {cid} " + " ".join(f"{k}={v}" for k, v in numbers.items()))
        return bool(ok)

    def sample(self, kind, **fields):
        rec = {"kind": kind, **fields}
        self.samples.append(rec)
        return rec

    # -- helpers

    def new_server(self, **kw):
        self.servers += 1
        self.server = Server(self.prof, self.sec, self.private, self.servers, **kw)
        return self.server

    def reset(self, cold: bool, pg_source=None):
        """Stops server and database, replaces both live snapshots, settles the disk,
        drops caches when cold, and starts the database."""
        if self.server:
            self.server.stop()
        self.pg.stop()
        btrfs_snapshot(pg_source or f"{self.prof.pg_root}/golden", f"{self.prof.pg_root}/live")
        btrfs_snapshot(f"{self.prof.app_root}/golden", f"{self.prof.app_root}/live")
        settle()
        if cold:
            drop_caches()
        self.pg.start(f"{self.prof.pg_root}/live")
        self.app_mark = time.time()

    def server_files_written(self):
        """Files under the application's directory that changed while the server ran."""
        live = f"{self.prof.app_root}/live"
        n = size = 0
        for root, _, files in os.walk(live):
            if "/node_modules" in root:
                continue
            for f in files:
                try:
                    st = os.lstat(os.path.join(root, f))
                except OSError:
                    continue
                if st.st_mtime >= self.app_mark:
                    n += 1
                    size += st.st_size
        return n, size

    def stmt_hook(self):
        def hook(letter, phase):
            if phase == "before":
                self.pg.reset_statements()
                return None
            time.sleep(0.3)
            return self.pg.app_db_statements()
        return hook

    def connections(self):
        r = self.pg.rows(f"SELECT count(*), count(*) FILTER (WHERE state = 'idle') FROM pg_stat_activity "
                         f"WHERE usename = '{ROLE}' AND backend_type = 'client backend'", db="postgres")
        return {"held": int(r[0][0]), "idle": int(r[0][1])}

    def hook(self, script, label):
        """Runs a profile script as postgres against the database, with APP_DIR, PSQL and
        PG* set. Its output goes to the private notes. Returns (exit, known results, the
        number of unknown result keys, seconds)."""
        env = {"PATH": "/usr/local/bin:/usr/bin:/bin", "PGHOST": SOCK, "PGPORT": str(PGPORT), "PGUSER": "postgres",
               "PGDATABASE": DB, "APP_DIR": f"{self.prof.app_root}/golden", "PSQL": f"{PGBIN}/psql"}
        t0 = time.monotonic()
        r = subprocess.run(["runuser", "-u", "postgres", "--", "env"] + [f"{k}={v}" for k, v in env.items()]
                           + ["bash", self.prof.path(script)], capture_output=True, text=True)
        seconds = time.monotonic() - t0
        with open(f"{self.private}/{label}.txt", "w") as f:
            f.write(r.stdout + r.stderr)
        found = re.findall(r"^result (\w+)=(\d+)$", r.stdout, re.M)
        known = {k: int(x) for k, x in found if k in HOOK_KEYS}
        unknown = sum(1 for k, _ in found if k not in HOOK_KEYS)
        self.check("hook_keys_known", unknown == 0, unknown_keys=unknown)
        return r.returncode, known, unknown, seconds

    def schema_check(self, when, rep):
        sc = self.prof.p["schema_check"]
        rc, results, _, _ = self.hook(sc["script"], f"schema-check-{when}-{rep}")
        self.sample("schema_check", when=when, rep=rep, exit=rc, **results)
        expected = sc[when]
        differing = sum(1 for k in set(expected) | set(results) if expected.get(k) != results.get(k))
        self.check("schema_" + when, rc == 0 and differing == 0, rep=rep, exit=rc, keys_differing=differing)
        return results

    def session_ok(self, where, recs):
        """Every step has its status and, when it counts items, exactly the expected count."""
        bad = sum(1 for r in recs if r["status"] != r["expect_status"] or r.get("capture_failed")
                  or (r["expect_items"] is not None and r["items"] != r["expect_items"]))
        return self.check("session_steps", bad == 0, **where, steps=len(recs), failing=bad)

    def after_run(self, where, written):
        """The write check and the state check, for every run of the server."""
        outside = [t for t in written if not table_in(t, self.login_tables)]
        with open(f"{self.private}/writes.txt", "a") as f:
            f.write(json.dumps({**where, "written": written}) + "\n")
        self.check("writes_login_only", not outside, **where, tables_written=len(written), tables_outside=len(outside))
        fp = fingerprint(self.pg)
        keys = set(fp) | set(self.golden_fp)
        differ = [t for t in keys if not table_in(t, self.login_tables) and fp.get(t) != self.golden_fp.get(t)]
        self.check("state_matches_golden", not differ, **where, tables=len(keys), tables_differing=len(differ))
        return sum(written.values())

    def serve(self, where, cold, passes, hook=None, idle_wait=False):
        """One run of the server from golden: start, first 200, the session `passes`
        times, memory and connections, an optional idle wait, stop, then the write and
        state checks. Returns the run's record."""
        self.reset(cold=cold)
        w0 = write_counters(self.pg)
        srv = self.new_server()
        srv.start()
        t_ready = srv.wait_ready(self.prof.p["ready_path"])
        out = []
        for _ in range(passes):
            out.append(session_http.run_session(self.prof.p, BASE_URL, self.creds, between=hook))
        mem = srv.memory()
        conns = self.connections()
        idle = None
        if idle_wait:
            time.sleep(IDLE_WAIT_S)
            idle = self.connections()
        srv.stop()
        time.sleep(0.5)
        w1 = write_counters(self.pg)
        written = {t: w1.get(t, 0) - w0.get(t, 0) for t in set(w0) | set(w1) if w1.get(t, 0) != w0.get(t, 0)}
        rows = self.after_run(where, written)
        files_n, files_bytes = self.server_files_written()
        self.pg.stop()
        return {"t0": srv.t0, "t_ready": t_ready, "passes": out, "memory": mem, "connections": conns,
                "connections_idle": idle, "rows_written": rows, "tables_written": len(written),
                "files_written": files_n, "files_written_bytes": files_bytes}

    def save_bodies(self, recs, subdir):
        d = f"{self.private}/{subdir}"
        os.makedirs(d, exist_ok=True)
        for r in recs:
            with open(f"{d}/{r['step']}.body", "wb") as f:
                f.write(r["body"])

    # -- phases

    def phase_build(self):
        root = self.prof.app_root
        btrfs_delete(f"{root}/live")
        btrfs_delete(f"{root}/golden")
        with open(f"{root}/install.json") as f:
            info = json.load(f)
        # A quick run may reuse an install (and a build made with it) from an earlier run;
        # a full run measures its own.
        measured = int(info.get("run") == self.run_name)
        if self.mode == "full" and not self.check("build_measured_in_run", measured, measured=measured):
            raise Abort()
        self.sample("install", measured_in_run=measured, seconds=info["seconds"], size_bytes=info["size_bytes"])
        if self.prof.network_build:
            b = info["build"]
            self.sample("build", rep=1, network=1, measured_in_run=measured, seconds=b["seconds"],
                        size_total_bytes=b["size_total_bytes"], size_output_bytes=b["size_output_bytes"])
            btrfs_snapshot(f"{root}/built", f"{root}/golden", readonly=True)
            return
        rep_dir = f"{root}/buildrep"
        for i in range(1, self.n["builds"] + 1):
            btrfs_snapshot(f"{root}/installed", rep_dir)
            settle()
            drop_caches()
            rc, seconds = timed_app_command(self.prof, "build", rep_dir, f"{self.private}/build-{i}.log")
            self.check("build_exit", rc == 0, rep=i, exit=rc)
            if rc != 0:
                raise Abort()
            self.sample("build", rep=i, network=0, measured_in_run=1, seconds=round(seconds, 1), size_total_bytes=du_bytes(rep_dir),
                        size_output_bytes=output_bytes(self.prof, rep_dir))
            say(f"build {i}: {seconds:.1f} s")
            if i < self.n["builds"]:
                btrfs_delete(rep_dir)
        run(["mv", rep_dir, f"{root}/golden"])
        run(["btrfs", "property", "set", "-ts", f"{root}/golden", "ro", "true"])

    def phase_dump(self):
        if self.prof.p.get("dump_sql"):
            scratch = f"{self.prof.pg_root}/scratch"
            self.pg.init(scratch, self.sec)
            run(["runuser", "-u", "postgres", "--", f"{PGBIN}/psql", "-h", SOCK, "-p", str(PGPORT), "-d", DB, "-XAtq",
                 "-v", "ON_ERROR_STOP=1", "-c", f"SET ROLE {ROLE}", "-f", self.prof.path(self.prof.p["dump_sql"])], capture=True)
            # Into the scratch cluster's folder, which the scrub removes, not /tmp.
            made = f"{scratch}/mf-sample.dump"
            run(["runuser", "-u", "postgres", "--", f"{PGBIN}/pg_dump", "-h", SOCK, "-p", str(PGPORT), "-Fc", "-d", DB,
                 "-f", made], capture=True)
            self.pg.stop()
            shutil.move(made, self.prof.dump)
            btrfs_delete(scratch)
        present = os.path.exists(self.prof.dump)
        self.check("dump_present", present)
        if not present:
            raise Abort()
        run(["chown", "postgres:postgres", "/data/dumps", self.prof.dump])
        self.sample("dump", bytes=os.path.getsize(self.prof.dump), sha256=sha256_file(self.prof.dump))

    def phase_restore(self):
        toc = toc_counts(self.prof.dump)
        self.sample("dump_toc", **{key_of(t): n for t, n in toc.items()})
        d = f"{self.prof.pg_root}/restore"
        states = []
        n = self.n["restores"]
        for i in range(1, n + 1):
            self.pg.stop()
            btrfs_delete(d)
            self.pg.init(d, self.sec)
            settle()
            drop_caches()
            t0 = time.monotonic()
            r = run(["runuser", "-u", "postgres", "--", f"{PGBIN}/pg_restore", "-h", SOCK, "-p", str(PGPORT), "-d", DB,
                     "--no-owner", "--no-acl", f"--role={ROLE}", self.prof.dump], capture=True, check=False)
            seconds = time.monotonic() - t0
            err_lines = sum(1 for line in r.stderr.splitlines() if re.search(r"error", line, re.I))
            with open(f"{self.private}/restore-{i}.stderr", "w") as f:
                f.write(r.stderr)
            self.check("restore_exit", r.returncode == 0 and err_lines == 0, rep=i, exit=r.returncode, error_lines=err_lines)
            self.pg.sql("CHECKPOINT")
            counts = catalog_counts(self.pg)
            off = sum(1 for t in TOC_TYPES if counts[key_of(t)] != toc[t])
            self.check("restore_objects", off == 0, rep=i, types_compared=len(TOC_TYPES), types_differing=off)
            self.sample("restore", rep=i, seconds=round(seconds, 2), exit=r.returncode, error_lines=err_lines,
                        database_bytes=int(self.pg.rows(f"SELECT pg_database_size('{DB}')")[0][0]),
                        datadir_bytes=du_bytes(d), **counts)
            say(f"restore {i}: {seconds:.1f} s")
            if i == 1:
                # The database as restored, kept for the control session.
                self.pg.stop()
                btrfs_snapshot(d, f"{self.prof.pg_root}/as_restored", readonly=True)
                self.pg.start(d)

            before = self.schema_check("as_restored", i)
            if self.prof.p.get("prepare"):
                self.pg.reset_statements()
                settle()
                rc, results, _, seconds = self.hook(self.prof.p["prepare"], f"prepare-{i}")
                time.sleep(0.3)
                statements = self.pg.app_db_statements()
                self.sample("prepare", rep=i, exit=rc, seconds=round(seconds, 2), top_level_statements=statements,
                            database_bytes=int(self.pg.rows(f"SELECT pg_database_size('{DB}')")[0][0]), **results)
                # Nothing is measured on a half-prepared database.
                if not self.check("prepare_exit", rc == 0, rep=i, exit=rc):
                    raise Abort()
                say(f"prepare {i}: {seconds:.1f} s")
                after = self.schema_check("after_prepare", i)
                self.check("prepare_applied_all",
                           after.get("unrecorded") == 0 and results.get("applied") == before.get("unrecorded"),
                           rep=i, unrecorded_before=before.get("unrecorded", -1),
                           applied=results.get("applied", -1), unrecorded_after=after.get("unrecorded", -1))
            counts_after = catalog_counts(self.pg)
            fp = fingerprint(self.pg)
            ext = extensions_hash(self.pg)
            with open(f"{self.private}/extensions-sha256.txt", "a") as f:
                f.write(f"restore {i} {ext}\n")
            states.append(({**counts_after, "extensions_sha256": ext}, fp))
            self.sample("prepared_state", rep=i, tables=len(fp), rows=sum(v[0] for v in fp.values()), **counts_after)
        ok, facts = compare_states(states, self.prof.p["prepared_tables_differing_all_columns"])
        self.sample("prepared_states", **facts)
        if not self.check("end_states_identical", ok, **facts):
            raise Abort()

    def phase_golden(self):
        """The last restore, prepared, with the visitor: every run of the server starts from it."""
        p = self.prof.p
        v = p["visitor"]
        env = app_env(self.prof, "start", self.sec)
        env["PASSWORD"] = self.sec["visitor_password"]
        hashed = subprocess.run(as_app_user(v["hash_command"]), cwd=f"{self.prof.app_root}/golden", env=env,
                                capture_output=True, text=True)
        if hashed.returncode != 0 or not hashed.stdout.strip():
            note("hash_command failed: " + hashed.stderr[-1000:])
            raise RuntimeError("hash_command failed")
        self.visitor_hash = hashed.stdout.strip()
        self.creds = {"LOGIN": v["login"], "PASSWORD": self.sec["visitor_password"], "VISITOR_ID": VISITOR_ID}
        ok = self.seed()
        self.check("visitor_seeded", ok)
        if not ok:
            raise Abort()
        self.write_names()
        self.golden_fp = fingerprint(self.pg)
        self.sample("golden", tables=len(self.golden_fp), rows=sum(v[0] for v in self.golden_fp.values()),
                    database_bytes=int(self.pg.rows(f"SELECT pg_database_size('{DB}')")[0][0]))
        self.pg.settle_golden()
        self.pg.stop()
        d = f"{self.prof.pg_root}/restore"
        btrfs_delete(f"{self.prof.pg_root}/live")
        btrfs_delete(f"{self.prof.pg_root}/golden")
        run(["mv", d, f"{self.prof.pg_root}/golden"])
        run(["btrfs", "property", "set", "-ts", f"{self.prof.pg_root}/golden", "ro", "true"])
        self.pg.datadir = None

    def seed_sql(self):
        """The visitor's seed, its values set as psql variables before it."""
        with open(self.prof.path(self.prof.p["visitor"]["seed_sql"])) as f:
            seed = f.read()
        pre = (f"\\set visitor_id '{VISITOR_ID}'\n\\set visitor_login '{self.prof.p['visitor']['login']}'\n"
               f"\\set visitor_secret_hash '{self.visitor_hash}'\n")
        return pre + seed

    def seed(self):
        return self.pg.sql(self.seed_sql(), check=False).returncode == 0

    def write_names(self):
        d = f"{self.private}/names"
        os.makedirs(d, exist_ok=True)
        p = self.prof.p
        names = catalog_names(self.pg)
        sess = p["session"]
        paths = [p["ready_path"], sess["login"]["http"]["path"], sess["login"]["browser"]["path"],
                 sess["login"]["browser"].get("wait_path", "")] + [s["path"] for s in sess["steps"]]
        segs = set()
        for path in paths:
            for seg in re.split(r"[/?&=#]+", re.sub(r"\{[A-Z0-9_]+\}", "", path)):
                if seg:
                    segs.add(seg)
        manifest = []
        for fname, items in (("catalog.txt", names), ("profile.txt", sorted(segs)),
                             ("private.txt", sorted(p.get("private_names", []))), ("allow.txt", sorted(p.get("leak_allow", [])))):
            text = "".join(x + "\n" for x in items)
            with open(f"{d}/{fname}", "w") as f:
                f.write(text)
            manifest.append(f"{fname} {len(items)} {hashlib.sha256(text.encode()).hexdigest()}\n")
        # The host checks its copy of the lists against these counts and hashes.
        with open(f"{d}/manifest.txt", "w") as f:
            f.write("".join(manifest))
        self.sample("names", catalog=len(names), profile_segments=len(segs))

    def phase_control(self):
        """The session against the database as restored (before prepare), plus the
        visitor: recorded, not checked."""
        src = f"{self.prof.pg_root}/as_restored"
        self.reset(cold=False, pg_source=src)
        seeded = self.seed()
        ready = 0
        recs = []
        if seeded:
            srv = self.new_server()
            srv.start()
            try:
                srv.wait_ready(self.prof.p["ready_path"])
                ready = 1
                recs = session_http.run_session(self.prof.p, BASE_URL, self.creds)
            except (RuntimeError, OSError) as e:
                note(f"control: {type(e).__name__}")
            srv.stop()
        self.pg.stop()
        self.sample("control", seeded=int(seeded), ready=ready, steps=len(recs))
        for r in recs:
            self.sample("control_step", step=r["step"], status=r["status"], items=r["items"],
                        expect_status=r["expect_status"], expect_items=r["expect_items"])
        btrfs_delete(f"{self.prof.pg_root}/live")
        btrfs_delete(src)

    def phase_reps(self):
        ws = next((k for k, s in enumerate(self.prof.p["session"]["steps"], start=1) if s.get("workspace")), None)
        for i in range(1, self.n["reps"] + 1):
            r = self.serve({"rep": i, "run": "timed"}, cold=True, passes=2, idle_wait=True)
            cold, warm = r["passes"]
            for label, recs in (("cold", cold), ("warm", warm)):
                self.session_ok({"rep": i, "run": "timed", "pass": label}, recs)
                for rec in recs:
                    self.sample("step", rep=i, pass_=label, step=rec["step"], status=rec["status"], ms=rec["ms"],
                                bytes=rec["bytes"], items=rec["items"])
            self.save_bodies(cold, f"rep{i}-cold")
            ready_ms = (r["t_ready"] - r["t0"]) * 1000
            ws_ms = harness_ms = warm_ms = None
            if ws is not None and cold[ws]["ms"] is not None:
                ws_ms = (cold[ws]["t_end"] - r["t0"]) * 1000
                harness_ms = (cold[ws]["t_end"] - r["t_ready"]) * 1000 - sum(x["ms"] or 0 for x in cold[:ws + 1])
                warm_ms = warm[ws]["ms"]
            self.sample("start", rep=i, ready_ms=round(ready_ms, 1),
                        workspace_complete_ms=round(ws_ms, 1) if ws_ms is not None else None,
                        between_requests_ms=round(harness_ms, 1) if harness_ms is not None else None,
                        workspace_warm_ms=warm_ms)
            self.sample("server", rep=i, **r["memory"], connections_held=r["connections"]["held"],
                        connections_idle_state=r["connections"]["idle"],
                        connections_after_idle=(r["connections_idle"] or {}).get("held"),
                        files_written=r["files_written"], files_written_bytes=r["files_written_bytes"],
                        rows_written=r["rows_written"], tables_written=r["tables_written"])
            say(f"rep {i}: ready {ready_ms:.0f} ms, workspace {ws_ms or 0:.0f} ms")

            # Statement counts come from a separate, untimed run with the counting hook.
            c = self.serve({"rep": i, "run": "counting"}, cold=False, passes=2, hook=self.stmt_hook())
            for label, recs in zip(("cold", "warm"), c["passes"]):
                self.session_ok({"rep": i, "run": "counting", "pass": label}, recs)
                for rec in recs:
                    self.sample("statements", rep=i, pass_=label, step=rec["step"], count=rec.get("between"))

    def phase_pairs(self):
        steps = self.prof.p["session"]["steps"]
        declared = [self.prof.p["session"]["login"]["http"].get("varying", [])] + [s.get("varying", []) for s in steps]
        for letter, decl in zip(session_http.LETTERS, declared):
            self.sample("varying_declarations", step=letter, count=len(decl))
        with open(f"{self.private}/differences.txt", "w") as notes:
            for k in range(1, self.n["pairs"] + 1):
                sides = {}
                for side in ("x", "y"):
                    r = self.serve({"pair": k, "side": side}, cold=False, passes=1)
                    sides[side] = r["passes"][0]
                    self.session_ok({"pair": k, "side": side}, sides[side])
                    self.save_bodies(sides[side], f"pairs/{k}/{side}")
                for rx, ry, decl in zip(sides["x"], sides["y"], declared):
                    cmp = diffclass.compare(rx, ry, decl)
                    notes.write(json.dumps({"pair": k, "step": rx["step"], **cmp}) + "\n")
                    self.sample("pair", pair=k, step=rx["step"], body_identical=cmp["body_identical"],
                                status_differs=cmp["status_differs"],
                                **{"header_" + h.replace("-", "_"): cmp["headers"].get(h, 0) for h in diffclass.VARYING_HEADERS},
                                header_other=cmp["header_other"], declared_parts_differing=sum(cmp["declared"]),
                                unexplained_segments=cmp["unexplained"])

    def phase_browser(self):
        make_run_dirs(self.prof.browser_tmp, user="root")
        creds_path = f"{SECRETS_DIR}/creds.json"
        fd = os.open(creds_path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
        with os.fdopen(fd, "w") as f:
            json.dump(self.creds, f)
        try:
            for i in range(1, self.n["browser"] + 1):
                self.reset(cold=False)
                w0 = write_counters(self.pg)
                srv = self.new_server()
                srv.start()
                srv.wait_ready(self.prof.p["ready_path"])
                r = subprocess.run(["node", f"{HERE}/session_browser.cjs", os.path.join(self.prof.dir, "profile.json"),
                                    BASE_URL, creds_path], capture_output=True, text=True, env=browser_env(self.prof),
                                   timeout=900)
                with open(f"{self.private}/browser-{i}.txt", "w") as f:
                    f.write(r.stdout + r.stderr)
                brecs = [json.loads(x) for x in r.stdout.splitlines() if x.startswith("{")]
                srv.stop()
                time.sleep(0.5)
                w1 = write_counters(self.pg)
                written = {t: w1.get(t, 0) - w0.get(t, 0) for t in set(w0) | set(w1) if w1.get(t, 0) != w0.get(t, 0)}
                self.after_run({"browser": i}, written)
                self.pg.stop()
                want = len(self.prof.p["session"]["steps"]) + 1
                bad = sum(1 for b in brecs if b["status"] != b["expect_status"] or b.get("capture_failed")
                          or (b["expect_items"] is not None and b["items"] != b["expect_items"]))
                self.check("browser_steps", r.returncode == 0 and len(brecs) == want and bad == 0,
                           browser=i, exit=r.returncode, steps=len(brecs), failing=bad)
                self.check("browser_not_redirected", not any(b.get("redirected") for b in brecs), browser=i,
                           redirected=sum(1 for b in brecs if b.get("redirected")))
                for b in brecs:
                    self.sample("browser_step", rep=i, step=b["step"], status=b["status"], ms=b["ms"], bytes=b["bytes"],
                                items=b["items"])
        finally:
            os.unlink(creds_path)

    # -- the run

    def route_check(self, cid, fname):
        state = route_state()
        net = run(["bash", f"{HERE}/net.sh", "check"], capture=True, check=False)
        with open(f"{self.out}/{fname}", "w") as f:
            f.write(net.stdout)
        blocked = net.stdout.count(": blocked")
        reached = net.stdout.count(": reached")
        no_route = net.stdout.count(": no route in this machine")
        return self.check(cid, state == "closed" and net.returncode == 0, probes_blocked=blocked, probes_reached=reached,
                          probes_without_route=no_route, rule_set_closed=int(state == "closed"))

    COUNTERS = ("app_out", "app_dns", "postgres_out", "other_out", "forward_out")

    def counters(self):
        """The guard's five counters. A counter that is missing or not a number (nft could
        not read it) raises, so that it is never taken for zero."""
        out = run(["bash", f"{HERE}/net.sh", "counters"], capture=True).stdout
        counts = {}
        for line in out.splitlines():
            parts = line.split()
            if len(parts) == 2 and parts[1].isdigit():
                counts[parts[0]] = int(parts[1])
        if set(counts) != set(self.COUNTERS):
            raise RuntimeError("the guard's counters could not be read")
        return counts

    def outbound(self, counters0, journal_since):
        """What was sent toward the outside between the start check and the end check:
        the guard's counters, and the distinct destinations of the application's dropped
        packets from the kernel log. The destinations go to the private notes only."""
        time.sleep(1)  # the kernel log lines of the last packets
        counters1 = self.counters()
        diff = {k: counters1.get(k, 0) - counters0.get(k, 0) for k in counters1}
        jr = run(["journalctl", "-k", "--since", journal_since, "--no-pager", "-o", "short-iso"], capture=True, check=False)
        lines = [line for line in jr.stdout.splitlines() if "mfguard" in line]
        dests = set()
        for line in lines:
            if "mfguard-app " in line:
                m = re.search(r" DST=(\S+) .*? PROTO=(\S+)(?: .*? DPT=(\d+))?", line)
                if m:
                    dests.add(m.groups())
        with open(f"{self.private}/outbound.txt", "w") as f:
            f.write("\n".join(lines) + "\n")
        with open(f"{self.private}/outbound-destinations.txt", "w") as f:
            f.write("".join(" ".join(x or "" for x in d) + "\n" for d in sorted(dests, key=str)))
        self.sample("outbound", **diff, app_destinations=len(dests))
        # Nothing in the VM is meant to send through it toward the outside (stage B's
        # containers included), whatever the profile states, so a forwarded packet dropped
        # is a finding.
        self.check("forwarded_none", diff.get("forward_out") == 0, forwarded=diff.get("forward_out"),
                   expected_forwarded=0)
        expected = self.prof.p.get("outbound_expected")
        if expected is not None:
            self.check("outbound_as_expected", diff.get("app_out") == expected["packets"]
                       and diff.get("app_dns") == expected["lookups"],
                       packets=diff.get("app_out"), lookups=diff.get("app_dns"),
                       expected_packets=expected["packets"], expected_lookups=expected["lookups"])

    def run(self):
        t_run = time.monotonic()
        aborted = False
        tcpdump = dns_log = None
        started = False
        counters0 = journal_since = None
        try:
            self.sec = load_secrets(self.prof)
            if not self.route_check("route_closed_start", "net-start.txt"):
                raise Abort()
            # The run-time home and temporary folder (app_env), which the scrub before
            # the stage emptied.
            make_run_dirs(self.prof.run_home, self.prof.run_tmp)
            started = True
            # The log's time is read to the second: a pause, so that no line of the
            # start check's probes falls in the window.
            time.sleep(1.1)
            counters0 = self.counters()
            journal_since = datetime.datetime.now().strftime("%Y-%m-%d %H:%M:%S")
            dns_log = open(f"{self.private}/dns-lookups.txt", "w")
            tcpdump = subprocess.Popen(["tcpdump", "-i", "lo", "-n", "-l", "-tttt", "udp port 53 or tcp port 53"],
                                       stdout=dns_log, stderr=subprocess.DEVNULL)
            for phase, fn in self.phase_list():
                self.phase = phase
                say(f"phase {phase}")
                fn()
            self.phase = "end"
        except Abort:
            aborted = True
        except Exception:  # noqa: BLE001
            aborted = True
            note(traceback.format_exc())
        finally:
            if self.server:
                self.server.stop()
            try:
                self.pg.stop()
            except Exception:  # noqa: BLE001
                note(traceback.format_exc())
            if tcpdump:
                tcpdump.terminate()
            if dns_log:
                dns_log.close()
        if started:
            # Read before the end check, whose probes would otherwise be counted. A failed
            # reading fails the run (run_completed); the end check and the outputs follow.
            try:
                if counters0 is None:
                    raise RuntimeError("no first reading of the counters")
                self.outbound(counters0, journal_since)
            except Exception:  # noqa: BLE001
                aborted = True
                note(traceback.format_exc())
            try:
                self.route_check("route_closed_end", "net-end.txt")
            except Exception:  # noqa: BLE001
                note(traceback.format_exc())
                self.check("route_closed_end", False)
        self.check("run_completed", not aborted, phase=self.PHASES.index(self.phase))
        self.sample("run", mode=self.mode, minutes=round((time.monotonic() - t_run) / 60, 1), phase=self.PHASES.index(self.phase))
        self.write_outputs()
        return 0 if all(c["ok"] for c in self.checks) else 1

    # -- outputs

    def phase_list(self):
        """The phases after the start check, in order, as (name, method)."""
        return (("build", self.phase_build), ("dump", self.phase_dump), ("restore", self.phase_restore),
                ("golden", self.phase_golden), ("control", self.phase_control), ("reps", self.phase_reps),
                ("pairs", self.phase_pairs), ("browser", self.phase_browser))

    def summary(self):
        return summary_md(self.samples, self.checks, self.mode, self.prof.network_build)

    def framework_version(self):
        cmd = self.prof.p.get("framework_version")
        golden = f"{self.prof.app_root}/golden"
        if not cmd or not os.path.isdir(golden):
            return "not recorded"
        # A plain environment: the version command needs no secret and no database.
        env = {"PATH": "/usr/local/bin:/usr/bin:/bin", "HOME": self.prof.run_home, "TMPDIR": self.prof.run_tmp,
               "LANG": "C.UTF-8"}
        try:
            r = subprocess.run(as_app_user(cmd), cwd=golden, env=env, capture_output=True, text=True, timeout=60)
        except (OSError, subprocess.SubprocessError):
            return "not recorded"
        v = r.stdout.strip()
        return v if r.returncode == 0 and re.fullmatch(r"\d+(\.\d+){0,3}", v) else "not recorded"

    def write_outputs(self):
        with open(f"{self.out}/samples.jsonl", "w") as f:
            for s in self.samples:
                f.write(json.dumps(s) + "\n")
        with open(f"{self.out}/checks.txt", "w") as f:
            for c in self.checks:
                f.write(f"{'PASS' if c['ok'] else 'FAIL'} {c['check']} "
                        + " ".join(f"{k}={v}" for k, v in c.items() if k not in ("check", "ok")) + "\n")

        # The summary first, so that a failure while reading versions cannot cost it.
        with open(f"{self.out}/summary.md", "w") as f:
            f.write(self.summary())
        try:
            self.write_versions()
        except Exception:  # noqa: BLE001
            note(traceback.format_exc())
            with open(f"{self.out}/versions.txt", "w") as f:
                f.write("versions: not recorded\n")
            raise

    def summary(self):
        return summary_md(self.samples, self.checks, self.mode, self.prof.network_build)

    def write_versions(self):
        def cmd_out(cmd):
            r = run(cmd, capture=True, check=False)
            return r.stdout.strip() if r.returncode == 0 else "not recorded"
        os_release = open("/etc/os-release").read()
        m = re.search(r'^VERSION_ID="?([0-9.]+)', os_release, re.M)
        pg_v = re.search(r"(\d+\.\d+)", cmd_out([f"{PGBIN}/postgres", "--version"]))
        bt_v = re.search(r"v(\d+(\.\d+)*)", cmd_out(["btrfs", "--version"]))
        vers = [f"guest: Ubuntu {m.group(1) if m else 'not recorded'}",
                f"kernel: {re.sub(r'[^0-9.]', ' ', os.uname().release).split()[0]}",
                f"postgres: {pg_v.group(1) if pg_v else 'not recorded'}",
                f"node: {cmd_out(['node', '-v']).lstrip('v')}",
                f"framework: {self.framework_version()}",
                f"playwright: {json.load(open(f'{self.PLAYWRIGHT_DIR}/node_modules/playwright/package.json'))['version']}",
                f"python: {sys.version.split()[0]}",
                f"btrfs: {bt_v.group(1) if bt_v else 'not recorded'}",
                f"cpus: {os.cpu_count()}",
                f"memory MiB: {int(open('/proc/meminfo').readline().split()[1]) // 1024}"]
        with open(f"{self.out}/versions.txt", "w") as f:
            f.write("\n".join(vers) + "\n")


def fmt(st, scale=1.0, digits=0):
    if not st:
        return "none"
    f = lambda x: f"{x * scale:,.{digits}f}"  # noqa: E731
    return f"{f(st['median'])} ({f(st['min'])} to {f(st['max'])}, n={st['n']})"


def summary_md(samples, checks, mode, network_build):
    by = collections.defaultdict(list)
    for s in samples:
        by[s["kind"]].append(s)
    out = [f"# Stage A ({mode} run)", "",
           "Medians with minimum to maximum and the number of repetitions. Steps are named by letter: "
           "A is the login, B onwards the steps of the session in the profile's order.", ""]
    failed = [c for c in checks if not c["ok"]]
    out += [f"Checks: {len(checks) - len(failed)} of {len(checks)} pass.", ""]

    # A build time is stated only when this run measured it.
    bd = [b for b in by["build"] if b["measured_in_run"]]
    out += ["## Build", ""]
    if by["build"] and not bd:
        out += ["Build reused, not measured in this run.", ""]
    else:
        if network_build:
            out += ["The build needs the route out, so it ran once, in this run's install window, with the route "
                    "open: a single sample. The count of destinations that window reached is in the route window file.", ""]
        out += ["| | value |", "|---|---|",
                f"| build time (s) | {fmt(stats([b['seconds'] for b in bd]), digits=1)} |",
                f"| built tree (MB) | {fmt(stats([b['size_total_bytes'] for b in bd]), 1e-6, 1)} |",
                f"| build output (MB) | {fmt(stats([b['size_output_bytes'] for b in bd]), 1e-6, 1)} |", ""]
    rs = by["restore"]
    out += ["## Restore", "", "| | value |", "|---|---|",
            f"| pg_restore time (s) | {fmt(stats([r['seconds'] for r in rs]), digits=1)} |",
            f"| database size (MB) | {fmt(stats([r['database_bytes'] for r in rs]), 1e-6)} |",
            f"| data directory on disk (MB) | {fmt(stats([r['datadir_bytes'] for r in rs]), 1e-6)} |", ""]
    if rs:
        out += ["Objects in the restored database by type, counted as the dump's table of contents counts them: "
                + ", ".join(f"{t.lower()} {rs[-1][key_of(t)]}" for t in TOC_TYPES)
                + f"; all indexes {rs[-1]['indexes_all']}, all constraints {rs[-1]['constraints_all']}, "
                f"extensions {rs[-1]['extensions']}.", ""]
    ps = by["prepared_states"]
    if ps:
        p = ps[0]
        out += [f"Prepared copies compared, each with the first, over {p['restores']} restores: "
                f"tables identical over all columns {p['identical_all']} of {p['tables']}; "
                f"with the date and time columns left out {p['identical_without_time']} of {p['tables']}; "
                f"the profile states that {p['expected_differing_all']} differ over all columns; "
                f"catalog counts identical {p['catalogs_identical']} of {p['restores']}.", ""]
    pr = by["prepare"]
    if pr:
        out += ["## Prepare", "", "The profile's changes that bring the restored database up to the source. "
                "Statements are the top-level statements the prepare hook ran in the application's database, "
                "its own bookkeeping included (pg_stat_statements, track top).", "",
                "| | value |", "|---|---|",
                f"| prepare time (s) | {fmt(stats([p['seconds'] for p in pr]), digits=1)} |",
                f"| statements | {fmt(stats([p['top_level_statements'] for p in pr]))} |",
                f"| database size after (MB) | {fmt(stats([p['database_bytes'] for p in pr]), 1e-6)} |", ""]
    for when in ("as_restored", "after_prepare"):
        sc = [s for s in by["schema_check"] if s["when"] == when]
        if sc:
            out += [f"Schema check, {when.replace('_', ' ')}: " + ", ".join(
                f"{k.replace('_', ' ')} {sc[-1].get(k)}" for k in HOOK_KEYS if k in sc[-1]) + ".", ""]
    st = by["start"]
    out += ["## Server start", "", "| | ms |", "|---|---|",
            f"| process start to first 200 on the ready path | {fmt(stats([s['ready_ms'] for s in st]))} |",
            f"| process start to the complete workspace page, cold, logged in | {fmt(stats([s['workspace_complete_ms'] for s in st]))} |",
            f"| of which between requests, outside the timed exchanges | {fmt(stats([s['between_requests_ms'] for s in st]), digits=1)} |",
            f"| the same page again, warm | {fmt(stats([s['workspace_warm_ms'] for s in st]), digits=1)} |", ""]
    steps = sorted({s["step"] for s in by["step"]})
    out += ["## Session steps", "",
            "| step | cold ms | warm ms | bytes, cold | statements, cold / warm (median) | items |",
            "|---|---|---|---|---|---|"]
    for step in steps:
        c = [s for s in by["step"] if s["step"] == step and s["pass_"] == "cold"]
        w = [s for s in by["step"] if s["step"] == step and s["pass_"] == "warm"]
        sc = stats([s["count"] for s in by["statements"] if s["step"] == step and s["pass_"] == "cold"])
        sw = stats([s["count"] for s in by["statements"] if s["step"] == step and s["pass_"] == "warm"])
        items = stats([s["items"] for s in c])
        out.append(f"| {step} | {fmt(stats([s['ms'] for s in c]), digits=1)} | {fmt(stats([s['ms'] for s in w]), digits=1)} | "
                   f"{fmt(stats([s['bytes'] for s in c]))} | {sc['median'] if sc else 'none'} / {sw['median'] if sw else 'none'} | "
                   f"{items['median'] if items else 'none'} |")
    sv = by["server"]
    out += ["", "## Server after two sessions, cold then warm", "", "| | value |", "|---|---|",
            f"| resident memory of the server's processes after two sessions (MiB, RSS) | {fmt(stats([s['rss_mib'] for s in sv]), digits=1)} |",
            f"| proportional memory after two sessions (MiB, PSS) | {fmt(stats([s['pss_mib'] for s in sv]), digits=1)} |",
            f"| database connections held after two sessions | {fmt(stats([s['connections_held'] for s in sv]))} |",
            f"| database connections held after {IDLE_WAIT_S} s idle | {fmt(stats([s['connections_after_idle'] for s in sv]))} |",
            f"| rows written per run (two sessions) | {fmt(stats([s['rows_written'] for s in sv]))} |",
            f"| files the server wrote under its directory per run | {fmt(stats([s['files_written'] for s in sv]))} |", ""]
    ctl = by["control"]
    if ctl:
        c = ctl[0]
        out += ["## Control: the session on the database as restored, before prepare", "",
                f"Visitor seeded: {'yes' if c['seeded'] else 'no'}; server ready: {'yes' if c['ready'] else 'no'}.", ""]
        if by["control_step"]:
            out += ["| step | status | items | expected status | expected items |", "|---|---|---|---|---|"]
            for s in by["control_step"]:
                out.append(f"| {s['step']} | {s['status']} | {s['items'] if s['items'] is not None else 'none'} | "
                           f"{s['expect_status']} | {s['expect_items'] if s['expect_items'] is not None else 'none'} |")
            out += ["", "A status of 0: the step was not requested, because an earlier step did not yield the "
                    "value its path needs.", ""]
    pairs = by["pair"]
    decl = {s["step"]: s["count"] for s in by["varying_declarations"]}
    out += ["## Two runs of the HTTP session over the same state, no control", "",
            "Per step over all pairs. A body difference is named only when the profile declares the varying "
            "part; the rest is counted as unexplained segments.", "",
            "| step | bodies identical | status differs | listed headers differ | other headers differ | "
            "declared parts | declared parts differing | unexplained segments |", "|---|---|---|---|---|---|---|---|"]
    hkeys = ["header_" + h.replace("-", "_") for h in diffclass.VARYING_HEADERS]
    for step in sorted({p["step"] for p in pairs}):
        ps = [p for p in pairs if p["step"] == step]
        out.append(f"| {step} | {sum(p['body_identical'] for p in ps)} of {len(ps)} | {sum(p['status_differs'] for p in ps)} | "
                   f"{sum(sum(p[k] for k in hkeys) for p in ps)} | {sum(p['header_other'] for p in ps)} | {decl.get(step, 0)} | "
                   f"{sum(p['declared_parts_differing'] for p in ps)} | {sum(p['unexplained_segments'] for p in ps)} |")
    named = {k: sum(p[k] for p in pairs) for k in hkeys if any(p[k] for p in pairs)}
    if named:
        out += ["", "Listed headers that differ, by name, over all pairs: "
                + ", ".join(f"{k[len('header_'):].replace('_', '-')} {v}" for k, v in named.items()) + "."]
    out.append("")
    g = by["golden"]
    if g:
        out += ["## Database state", "",
                f"Every run's end state is compared with the reference state ({g[0]['tables']} tables), except the "
                "tables the profile lists as written by logging in; see the checks.", ""]
    b = by["browser_step"]
    out += ["## Browser form of the session", "", "| step | status | ms | bytes | items |", "|---|---|---|---|---|"]
    for step in sorted({s["step"] for s in b}):
        bs = [s for s in b if s["step"] == step]
        out.append(f"| {step} | {', '.join(sorted({str(s['status']) for s in bs}))} | {fmt(stats([s['ms'] for s in bs]))} | "
                   f"{fmt(stats([s['bytes'] for s in bs]))} | {fmt(stats([s['items'] for s in bs]))} |")
    o = by["outbound"][0] if by["outbound"] else {}
    out += ["", "## Sent toward the outside between the start check and the end check", "",
            "Read after the start check and again before the end check's probes. The application's and the "
            "database's counts hold neither check's probes. The count for everything else can hold the local "
            "resolver's late retries of the start check's lookups.", "",
            "| | count |", "|---|---|",
            f"| packets from the application, dropped by the guest firewall | {o.get('app_out', 'none')} |",
            f"| distinct destinations of those packets | {o.get('app_destinations', 'none')} |",
            f"| lookups the application made to the local resolver, which are answered locally or fail there "
            f"| {o.get('app_dns', 'none')} |",
            f"| packets from the database, dropped | {o.get('postgres_out', 'none')} |",
            f"| packets from everything else in the machine (the browser and the resolver included), dropped "
            f"| {o.get('other_out', 'none')} |",
            f"| packets forwarded through the machine toward the outside (stage B's containers included), "
            f"dropped; expected none | {o.get('forward_out', 'none')} |", ""]
    out += ["## Checks", ""] + [f"- {'PASS' if c['ok'] else 'FAIL'} {c['check']} "
                                + " ".join(f"{k}={v}" for k, v in c.items() if k not in ("check", "ok")) for c in checks]
    return "\n".join(out) + "\n"


RUNS = "/var/lib/mf/run"   # run.sh's folder for each run: its windows' records, the stage's output
RUN_NAME = re.compile(r"[a-z0-9-]+")


def remove_runs(keep=None):
    """Removes every run's folder in RUNS but keep's (the run that is going on), and fails
    when any other is still there. A run's own cleanup can fail to remove its folder (the
    VM stopping under it); nothing else would."""
    for entry in os.listdir(RUNS) if os.path.isdir(RUNS) else []:
        p = os.path.join(RUNS, entry)
        if entry != keep:
            shutil.rmtree(p) if os.path.isdir(p) and not os.path.islink(p) else os.unlink(p)
    if any(e != keep for e in (os.listdir(RUNS) if os.path.isdir(RUNS) else [])):
        raise RuntimeError("scrub: another run's folder is still there")


def scrub_installs():
    """Removes every install in /data/app that is not exactly as its manifest recorded it
    (one with no manifest included: made before installs had one), which the window's
    check would refuse; the run makes it again in its own window. The folder is left
    empty, as an uninstall leaves it. An empty folder is no install, and an entry that is
    no folder is left to the window's check. Returns the counts it prints."""
    n = {"checked": 0, "removed with no manifest": 0, "removed as changed": 0, "kept": 0}
    app_dir = appdata.at("data", "app")
    for name in sorted(os.listdir(app_dir)) if os.path.isdir(app_dir) else []:
        root = os.path.join(app_dir, name)
        if os.path.islink(root) or not os.path.isdir(root) or not os.listdir(root):
            continue
        n["checked"] += 1
        if appdata.install_matches(name, root):
            n["kept"] += 1
            continue
        n["removed as changed" if os.path.lexists(appdata.manifest_path(name)) else "removed with no manifest"] += 1
        remove_install_at(name, root)
        for e in os.listdir(root):
            p = os.path.join(root, e)
            if os.path.isdir(p) and not os.path.islink(p):
                if run(["btrfs", "subvolume", "show", p], check=False, capture=True).returncode == 0:
                    btrfs_delete(p)
                else:
                    shutil.rmtree(p)
            else:
                os.unlink(p)
        if os.listdir(root):
            raise RuntimeError("scrub: an install that does not match its manifest is still there")
    say("scrub installs: " + ", ".join(f"{k} {v}" for k, v in n.items()))
    return n


def remove_pg_segments():
    """Removes the shared memory segments a database killed while it ran left in /dev/shm
    (no database runs: the scrub's caller checked). Returns how many."""
    shm = appdata.at(appdata.SHM)
    segments = [e for e in sorted(os.listdir(shm)) if e.startswith(appdata.PG_SEGMENT)] if os.path.isdir(shm) else []
    for e in segments:
        p = os.path.join(shm, e)
        shutil.rmtree(p) if os.path.isdir(p) and not os.path.islink(p) else os.unlink(p)
    return len(segments)


def remove_temp_files():
    """Removes what an application user owns in the temporary folders (written by a
    program that ignored its TMPDIR, before it had one, or by a database), no link
    followed; what other users own stays. Returns how many entries it removed."""
    uids, n = appdata.app_uids(), 0
    for top in (appdata.at(d) for d in appdata.TEMP_DIRS):
        for d, dirs, files in os.walk(top):
            for name in list(dirs) + files:
                p = os.path.join(d, name)
                if os.lstat(p).st_uid not in uids:
                    continue
                n += appdata.owned(p, uids)
                shutil.rmtree(p) if os.path.isdir(p) and not os.path.islink(p) else os.unlink(p)
                if name in dirs:
                    dirs.remove(name)
    if sum(appdata.owned(appdata.at(d, e), uids) for d in appdata.TEMP_DIRS for e in appdata.entries(appdata.at(d))):
        raise RuntimeError("scrub: an application user's temporary file is still there")
    return n


# The file names in each store of core dumps (corequiet.STORES), the program's part
# grouped: apport's reports (/var/crash, the program's path with / written _) and cores
# (core.PATH.UID.BOOT.PID.TIME), and systemd-coredump's cores (core.NAME.UID.BOOT.PID.TIME,
# compressed or not, with \xNN escapes).
CORE_NAMES = {
    "var/crash": re.compile(r"(_.*)\.[0-9]+\.(crash|upload|uploaded|lock)"),
    "var/lib/apport/coredump": re.compile(r"core\.(_.*)\.[0-9]+\.[0-9a-f-]{32,36}\.[0-9]+\.[0-9]+"),
    "var/lib/systemd/coredump": re.compile(r"core\.(.+)\.[0-9]+\.[0-9a-f]{32}\.[0-9]+\.[0-9]+(\.[a-z0-9]+)?"),
}


def apport_program(mangled):
    """The program of an apport file name's path, its / written _: the last part of the
    first reading of each _ as / or _ that names a file on this machine, or else what
    follows the last _."""
    parts = mangled[1:].split("_")
    if 1 < len(parts) <= 12:
        for seps in itertools.product("/_", repeat=len(parts) - 1):
            p = parts[0] + "".join(s + q for s, q in zip(seps, parts[1:]))
            if os.path.isfile(appdata.at(p)):
                return os.path.basename(p)
    return parts[-1]


def core_program(store, name):
    """The program a core dump's file name names, and no other part of the name."""
    m = CORE_NAMES[store].fullmatch(name)
    if not m:
        return "unnamed"
    if store == "var/lib/systemd/coredump":
        prog = re.sub(r"\\x([0-9a-f]{2})", lambda x: chr(int(x.group(1), 16)), m.group(1))
    else:
        prog = apport_program(m.group(1))
    return corequiet.clean(prog)


def remove_core_dumps():
    """Empties every store of core dumps without opening an entry, and says of each only
    its program (core_program) and when it was written. An entry gone before its removal
    is skipped; one that cannot be removed does not keep the others, and fails the scrub
    once every other is gone. Returns how many it removed."""
    n, stuck = 0, False
    for store in corequiet.STORES:
        d = appdata.at(store)
        try:
            names = sorted(os.listdir(d))
        except FileNotFoundError:
            continue
        for name in names:
            p = os.path.join(d, name)
            try:
                st = os.lstat(p)
                shutil.rmtree(p) if os.path.isdir(p) and not os.path.islink(p) else os.unlink(p)
            except FileNotFoundError:
                continue
            except OSError:
                stuck = True
                continue
            when = datetime.datetime.fromtimestamp(st.st_mtime, datetime.timezone.utc)
            say(f"core dump removed: program {core_program(store, name)}, modified {when:%Y-%m-%dT%H:%M:%SZ}")
            n += 1
    if stuck:
        # No traceback names the OSError, whose text holds the entry's path.
        raise RuntimeError("scrub: a core dump could not be removed") from None
    if any(appdata.entries(appdata.at(s)) for s in corequiet.STORES):
        raise RuntimeError("scrub: a core dump is still there")
    say(f"scrub core dumps: removed {n}")
    return n


def scrub(keep_run=None):
    """Removes every copy of subject data: dumps, database directories, builds, notes
    and outputs, the run homes and temporary folders, a killed database's shared memory
    segments, a run's files beside the secrets, every run's folder but keep_run's, and
    last the stored core dumps (unread). Keeps installed dependencies that are exactly as
    their manifest recorded them, and removes every other install. Nothing may be
    running. A step that fails does not stop the later ones: the scrub fails with the
    first step's error once all have run, so that a stuck entry anywhere leaves nothing
    else behind."""
    if run(["pgrep", "-x", "postgres"], check=False, capture=True).returncode == 0:
        raise RuntimeError("postgres is running")
    run(["pkill", "-KILL", "-u", "mfapp"], check=False)
    errors = []

    def step(fn, *args):
        try:
            return fn(*args)
        except Exception as e:
            errors.append(e)
            return None

    files, segments = step(remove_temp_files), step(remove_pg_segments)
    if files is not None and segments is not None:
        say(f"scrub outside data: files removed {files}, database memory segments removed {segments}")
    for root in ("pg", "private", "out", "dumps", "profile", "run"):
        step(remove_data_root, root)
    # The run's own trees go first: an install's manifest is taken without them.
    app_dir = appdata.at("data", "app")
    for name in os.listdir(app_dir) if os.path.isdir(app_dir) else []:
        for sub in ("live", "golden", "buildrep"):
            step(btrfs_delete, os.path.join(app_dir, name, sub))
    step(remove_secrets_run_files)
    step(scrub_installs)
    step(remove_runs, keep_run)
    step(remove_core_dumps)
    if errors:
        raise errors[0]
    return 0


def remove_data_root(root):
    """Removes every entry in /data/ROOT; in /data/pg, each entry's btrfs subvolumes first."""
    d = appdata.at("data", root)
    if not os.path.isdir(d):
        return
    for entry in os.listdir(d):
        p = os.path.join(d, entry)
        if root == "pg" and os.path.isdir(p):
            for sub in os.listdir(p):
                q = os.path.join(p, sub)
                if run(["btrfs", "subvolume", "show", q], check=False, capture=True).returncode == 0:
                    btrfs_delete(q)
        shutil.rmtree(p) if os.path.isdir(p) and not os.path.islink(p) else os.unlink(p)


def remove_secrets_run_files():
    """A run's files beside the generated secrets: the visitor's login (stage A's browser
    phase) and stage D's config, which holds the login and the pages' paths. The
    generated secrets stay; they are random and hold no subject data."""
    for name in SECRETS_RUN_FILES:
        if os.path.lexists(f"{SECRETS_DIR}/{name}"):
            os.unlink(f"{SECRETS_DIR}/{name}")


def main(argv):
    global LOG
    no_cores()
    # scrub [RUN]: RUN is the run that is going on, whose folder stays; without it, every
    # run's folder goes (the run's own cleanup, once its files are fetched).
    if argv[1:2] == ["scrub"] and (len(argv) == 2 or (len(argv) == 3 and RUN_NAME.fullmatch(argv[2]))):
        return scrub(argv[2] if len(argv) == 3 else None)
    cmd = argv[1] if len(argv) > 1 else ""
    if cmd == "uninstall" and len(argv) == 3:
        remove_install(Profile(argv[2]))
        return 0
    if cmd == "install-needed" and len(argv) == 3:
        return cmd_install(Profile(argv[2]), "", check_only=True)
    if cmd == "install" and len(argv) == 6 and argv[5] in ("fresh", "reuse"):
        prof = Profile(argv[2])
        _, private = prof.run_dirs(argv[3])
        os.makedirs(private, exist_ok=True)
        LOG = open(f"{private}/install-run.log", "a")
        try:
            return cmd_install(prof, argv[3], commit=argv[4], fresh=argv[5] == "fresh")
        except Exception:  # noqa: BLE001
            note(traceback.format_exc())
            say("install: failed")
            return 1
    if cmd == "stage-a" and len(argv) == 5 and argv[3] in MODES:
        prof = Profile(argv[2])
        open_run(prof, argv[4])
        return StageA(prof, argv[3], argv[4]).run()
    print(__doc__, file=sys.stderr)
    return 2


def open_run(prof: Profile, run_name: str):
    """Makes the run's output and private folders, opens its private log, and lets
    postgres write its log into the private folder. Returns (out, private)."""
    global LOG
    out, private = prof.run_dirs(run_name)
    os.makedirs(out, exist_ok=True)
    os.makedirs(private, exist_ok=True)
    LOG = open(f"{private}/run.log", "a")
    os.makedirs(prof.pg_root, exist_ok=True)
    run(["chown", "postgres:postgres", prof.pg_root, private])
    os.chmod(private, 0o770)
    os.chmod(os.path.dirname(private), 0o711)
    os.chmod("/data/private", 0o711)  # postgres writes its log into the run's private notes
    return out, private


if __name__ == "__main__":
    sys.exit(main(sys.argv))
