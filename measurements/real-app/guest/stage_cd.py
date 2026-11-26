"""Stages C and D of the real-app measurement, built on stage A (mf.py). Runs as root in
the VM, like mf.py.

  stage_cd.py stage-c PROFILE_DIR quick|full RUN_NAME
  stage_cd.py stage-d PROFILE_DIR quick|full RUN_NAME

Both stages first make the application's reference state the way stage A does (build,
dump, restore, golden), then:

  stage C  records the HTTP session at slice 3's boundary (measurements/record-replay):
           the session's requests and responses at the session's own client, the
           application's database traffic through the boundary's proxy, and its clock
           and random reads through slice 3's preload library. Each recording is then
           replayed against a fresh copy of the reference state, and against the
           recording alone with no database (pg_standin.py), with and without the clock
           and random control; the responses are compared with the recorded ones
           (diffclass.py). Recording's cost is the same session's latency with no
           boundary, with the boundary, and with the boundary and the control.
  stage D  runs the session's pages through slice 4's browser modes
           (measurements/browser-determinism/harness), driven by stage_d.cjs: live
           visits recorded as HAR files, a tryout, then the long runs, and counts per
           page, mode and recording of how many runs gave identical outcomes.

Every recording, response, HAR file, screenshot and page goes to the run's bulk folder
(PRIVATE.bulk, beside the private notes, removed by scrub); the outputs hold counts,
sizes, times and hashes only. A fresh copy is made by FRESH_COPY_METHODS[FRESH_COPY],
the point where another way of making one plugs in.
"""
from __future__ import annotations

import collections
import importlib.util
import json
import os
import pwd
import re
import shutil
import signal
import struct
import subprocess
import sys
import time
import urllib.parse

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)  # python3 -I puts no script folder on the path

import diffclass  # noqa: E402
import mf  # noqa: E402
import pg_standin  # noqa: E402
import session_http  # noqa: E402

# Where run.sh puts slice 3's and slice 4's tools and setup-cd.sh builds them.
CD = "/opt/mf-cd"
BOUNDARY = f"{CD}/boundary"
LIBCTL = f"{CD}/libctl.so"
BENCH = f"{CD}/record-replay/vm/bench.py"
HARNESS = f"{CD}/harness"
BROWSERS = f"{CD}/browsers"
STAGE_D_JS = f"{HERE}/stage_d.cjs"
D_CONFIG = f"{mf.SECRETS_DIR}/stage-d.json"  # one of mf.SECRETS_RUN_FILES, which the scrub removes
APP_USER = "mfapp"
# Chromium makes its singleton socket at TMPDIR/org.chromium.Chromium.XXXXXX/SingletonSocket
# and aborts at launch when that path is longer than a socket's address allows (107 bytes).
SOCKET_PATH_MAX = 107
CHROMIUM_SOCKET_TAIL = len("/org.chromium.Chromium.XXXXXX/SingletonSocket")
# The failed requests of a failed recorded visit that become samples; the rest are counted only.
FAILED_REQUESTS_MAX = 50
# The tryout's rows of failed tries by cause (stage_d.cjs, tryoutGroups) that become samples.
TRYOUT_FAILED_MAX = 200


def node_tmp(bulk):
    """The temporary folder of stage_d.cjs and the browsers it starts: `.tmp` in the
    folder that holds every profile's private folders (/data/private in the VM), which
    the scrub empties and `net.sh open` requires empty. Not in the bulk folder: the
    profile's name and the run id are in that path and would make Chromium's socket
    path too long."""
    return f"{os.path.dirname(os.path.dirname(bulk))}/.tmp"

# The boundary's fixed ports (slice 3, cmd/boundary): the application listens on P_APP;
# the database proxy (or the stand-in) listens on P_PG and forwards to PostgreSQL on
# mf.PGPORT; the downstream proxy listens on P_DOWN. The boundary's inbound proxy (on
# P_IN, forwarding to P_APP) is not used: it follows redirects and rewrites requests, so
# every run of the session goes to P_APP itself, the same bytes in every arm.
P_IN, P_APP, P_PG, P_DOWN = 8080, 8081, 5433, 9100
# Headers that are not the application's (the boundary's own list of hop headers): left
# out of every comparison of responses.
HOP_HEADERS = frozenset(h.lower() for h in ("Connection", "Keep-Alive", "Transfer-Encoding", "Content-Length",
                                             "Upgrade", "Proxy-Connection", "Te", "Trailer"))
# Headers the browser sets itself: left out of stage D's login request.
FORBIDDEN_HEADERS = frozenset(("origin", "host", "cookie", "content-length", "connection", "referer"))

# Merged over mf.MODES (whose builds and restores the stages share with stage A).
CD_MODES = {
    "quick": {"recordings": 2, "visits": 5, "tries": 2, "runs": 2, "conc": 2, "node_timeout_s": 1200},
    "full": {"recordings": 10, "visits": 40, "tries": 3, "runs": 100, "conc": 2, "node_timeout_s": 6 * 3600},
}

# The ways of making a fresh copy of the reference state: each leaves the application's
# directory and the database as the golden snapshots hold them, with the database
# started. Stage A's restore path is the snapshot of both.
FRESH_COPY_METHODS = {"restore": lambda st: st.reset(cold=False)}
FRESH_COPY = "restore"

BASE_CHECKS = tuple(c for c in mf.CHECK_IDS if c not in ("browser_steps", "browser_not_redirected"))

# Stage C. Recording arms: the session with no boundary, through the boundary, and
# through the boundary with the clock and random control recording. Replay arms, each
# answering from one recording made with the control: (database, control environment).
RECORD_ARMS = ("direct", "record", "record_ctl")
REPLAY_ARMS = (
    ("fresh", True, None),
    ("fresh_ctl", True, {}),
    ("canary_clock", True, {"CTL_CLOCK": "pass"}),
    ("canary_random", True, {"CTL_RANDOM": "pass"}),
    ("no_db", False, None),
    ("no_db_ctl", False, {}),
)
CANARY_COUNTER = {"canary_clock": "wall_real", "canary_random": "random_real"}
# The sources each control arm replays (the canaries leave one real).
CONTROLLED = {"canary_clock": ("random",), "canary_random": ("wall",)}
# Clock reads past the recording's end that a replay with full control may make. The
# library answers clock reads in one order over the whole process, and a runtime timer
# that runs on real time (Node's HTTP module refreshes its Date header's value once a
# second) makes the number of reads in a session vary by one or two; more than that is
# a lost control, not the timer. Random reads past the end always fail.
CLOCK_PAST_END_BOUND = 2
CTL_COUNTERS = ("wall_reads", "wall_replayed", "wall_real", "wall_exhausted", "random_calls", "random_replayed",
                "random_real", "random_exhausted", "other_clock_reads", "random_dev_opens")

# Stage D. Kinds of a failed browser run (slice 4, run-one.js and lib.js orderedReplay)
# and the tryout's verdicts (cells.js); anything else is counted as "other".
RUN_KINDS = ("passed", "stall", "unrecorded", "fulfil", "error")
VERDICTS = ("passed", "stalled", "mixed", "other")
SIGNALS = ("shot", "dom", "requests", "console", "all")
CLASSES = ("none", "R", "X", "R+X")
ICON_COUNTS = ("runs", "answered", "with", "max", "fulfil_failed")


def load_bench(path=None):
    """Slice 3's bench.py as a module, for its listening, stats and message helpers."""
    spec = importlib.util.spec_from_file_location("mf_bench", path or BENCH)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def app_ids():
    pw = pwd.getpwnam(APP_USER)
    return pw.pw_uid, pw.pw_gid


def end_process(proc, timeout=30.0):
    """Ends a helper: TERM, then KILL after timeout. True when it was still running and
    ended on the TERM with exit 0 (the boundary writes its recording on the TERM)."""
    clean = False
    if proc.poll() is None:
        try:
            proc.terminate()
            clean = proc.wait(timeout) == 0
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()
    log = getattr(proc, "mf_log", None)
    if log:
        log.close()
    return clean


def ctl_stats(bench, path):
    """The preload's counts (bench.read_stats), or {} when the file is missing or shorter
    than the counts (the preload never ran)."""
    try:
        return bench.read_stats(path) or {}
    except struct.error:
        return {}


# fanotify (linux/fanotify.h): a notification group, non-blocking; open events of one file.
FAN_CLASS_NOTIF, FAN_CLOEXEC, FAN_NONBLOCK = 0x0, 0x1, 0x2
FAN_MARK_ADD, FAN_OPEN, FAN_Q_OVERFLOW = 0x1, 0x20, 0x4000
AT_FDCWD = -100
# struct fanotify_event_metadata: event_len, vers, reserved, metadata_len, mask, fd, pid
FAN_EVENT = struct.Struct("<IBBHQii")


def open_events(buf):
    """The events in a read from a fanotify group: (mask, fd, pid) each."""
    out, off = [], 0
    while off + FAN_EVENT.size <= len(buf):
        length, _, _, _, mask, fd, pid = FAN_EVENT.unpack_from(buf, off)
        if length < FAN_EVENT.size:
            break
        out.append((mask, fd, pid))
        off += length
    return out


class ControlWatch:
    """Every process that loads the control library while the watch runs, by pid: the
    kernel reports each open of the library's file (fanotify), and the loader opens it in
    every process that LD_PRELOAD reaches. A process that execs keeps its pid, so the
    start chain setpriv, bash -c 'exec SERVER' and the server counts as one; a start
    command that runs the server as a child (npm start, a shell without exec) counts two
    or more. error is set when the watch could not run."""

    def __init__(self, path=None):
        self.path = path or LIBCTL
        self.fd = None
        self.pids = set()
        self.overflow = False
        self.error = None

    def start(self):
        try:
            import ctypes
            libc = ctypes.CDLL(None, use_errno=True)
            libc.fanotify_mark.argtypes = [ctypes.c_int, ctypes.c_uint, ctypes.c_uint64, ctypes.c_int, ctypes.c_char_p]
            fd = libc.fanotify_init(FAN_CLASS_NOTIF | FAN_CLOEXEC | FAN_NONBLOCK, os.O_RDONLY)
            if fd < 0:
                raise OSError(ctypes.get_errno(), "fanotify_init")
            if libc.fanotify_mark(fd, FAN_MARK_ADD, FAN_OPEN, AT_FDCWD, self.path.encode()) != 0:
                err = ctypes.get_errno()
                os.close(fd)
                raise OSError(err, "fanotify_mark")
            self.fd = fd
        except (OSError, AttributeError) as e:
            self.error = e
        return self

    def drain(self):
        while self.fd is not None:
            try:
                buf = os.read(self.fd, 64 * FAN_EVENT.size)
            except BlockingIOError:
                return
            if not buf:
                return
            for mask, fd, pid in open_events(buf):
                if fd >= 0:
                    os.close(fd)
                if mask & FAN_Q_OVERFLOW:
                    self.overflow = True
                elif mask & FAN_OPEN:
                    self.pids.add(pid)

    def stop(self):
        if self.fd is not None:
            self.drain()
            os.close(self.fd)
            self.fd = None
        return self

    def facts(self):
        return {"processes": len(self.pids), "watch_ran": int(self.error is None), "watch_overflow": int(self.overflow)}


def jsonl(path):
    if not os.path.exists(path):
        return []
    with open(path) as f:
        return [json.loads(line) for line in f if line.strip()]


def normalized(rec):
    """A session record as diffclass compares it, without the hop headers."""
    return {"status": rec["status"], "body": rec["body"],
            "headers": [(k, v) for k, v in rec["headers"] if k.lower() not in HOP_HEADERS]}


def compare_session(ref, got, declared):
    """Per step of the reference session the replay reached: diffclass's comparison of
    the replayed response with the recorded one, its difference units and whether it is
    identical. A step the replay did not reach, or reached out of place, is left out: it
    is a failure of the replay (served_ok), never a difference."""
    out = []
    for i, r in enumerate(ref):
        if i >= len(got) or got[i]["step"] != r["step"]:
            continue
        a, b = normalized(r), normalized(got[i])
        cmp = diffclass.compare(a, b, declared[i] if i < len(declared) else [])
        units = (cmp["status_differs"] + sum(cmp["headers"].values()) + cmp["header_other"] + sum(cmp["declared"])
                 + cmp["unexplained"])
        identical = int(not cmp["status_differs"] and not cmp["headers"] and not cmp["header_other"]
                        and cmp["body_identical"])
        out.append({"step": r["step"], "identical": identical, "units": units, **cmp})
    return out


# ---------------------------------------------------------------- acceptance rules

def recording_ok(ended, ready_status, inbound, requested, pg_client, ctl=None):
    """A recording is whole: the boundary wrote it on the TERM, the application was ready,
    the session sent its requests (recorded at the session's client) and none went
    through the boundary's inbound proxy, and the database was used through the
    boundary. With the control (ctl: the preload's stats, or None when unreadable, and
    the log's size), the control saw clock or random reads and logged them."""
    ok = ended and ready_status == 200 and inbound == 0 and requested > 0 and pg_client > 0
    if ctl is not None:
        st, log_bytes = ctl
        ok = ok and bool(st) and st["wall_reads"] + st["random_calls"] > 0 and log_bytes > 0
    return bool(ok)


def set_cookie_names(rec):
    return sorted(v.split("=", 1)[0].strip() for k, v in rec["headers"] if k.lower() == "set-cookie")


def passed_on_ok(direct, recs):
    """A recording arm's session got what the same round's session with no boundary got:
    the same steps, each with the same status and the same names of cookies set. A
    boundary that changed the application's answers fails here."""
    return len(direct) == len(recs) > 0 and all(
        d["step"] == r["step"] and d["status"] == r["status"] and set_cookie_names(d) == set_cookie_names(r)
        for d, r in zip(direct, recs))


def served_ok(ref, steps):
    """The replay served every step of the reference session, each in its place: a step
    it did not reach fails the replay and is never counted as a difference."""
    return len(ref) > 0 and len(steps) == len(ref)


def replay_controlled_ok(st, arm, served):
    """The replay served every step, and no read of a source the arm controls went to the
    real source; an open of the random devices is a real read of the random source. A
    full-control arm also answered at least one read from the recording, read no random
    bytes past the recording's end, and at most CLOCK_PAST_END_BOUND clock reads past it
    (clock_alignment reports them). A canary is held to no real read only: how often it
    reads the source it still controls, and whether it reads it past the end, follow the
    application's path, which the source left real changes (canary_past_end_lines
    reports the reads past the end)."""
    sources = CONTROLLED.get(arm, ("wall", "random"))
    if not (served and st):
        return False
    real = any(st[f"{s}_real"] for s in sources) or ("random" in sources and st["random_dev_opens"] > 0)
    if arm in CANARY_COUNTER:
        return not real
    return (not real and sum(st[f"{s}_replayed"] for s in sources) > 0 and st["random_exhausted"] == 0
            and st["wall_exhausted"] <= CLOCK_PAST_END_BOUND)


def log_wall_reads(path):
    """The clock reads a control log holds: the library writes one line, starting with
    W, per read."""
    with open(path, "rb") as f:
        return sum(1 for line in f if line.startswith(b"W"))


def clock_alignment(st, recorded):
    """How a replay with full control lined up with its recording's clock reads: the
    reads it made past the recording's end, and the recorded reads it left unused. Either
    one means the reads were out of line, so that answers went to other reads than the
    ones they were recorded for. None when the library wrote no counts."""
    if not st:
        return None
    return {"past_end": st["wall_exhausted"], "unused": recorded - st["wall_replayed"]}


def canary_ok(arm, st, served):
    """A canary really left its source real, in a replay that served every step: the
    preload passed real reads through."""
    return bool(served and st) and st.get(CANARY_COUNTER[arm], 0) > 0


def clock_canary_noticed(canary_units, full_units):
    """The comparison notices a real clock: the replay with the clock left real differs
    in more units than the same recording's replay with full control. Each is None when
    that replay did not run or did not serve every step, which fails the check."""
    return canary_units is not None and full_units is not None and canary_units > full_units


def control_one_process_ok(watch):
    """The control library ran in one process only. Each process that loads it truncates
    the recording's files (record) or answers from the log's start (replay), so a second
    one makes the recording or the replay wrong; a watch that could not run proves
    nothing."""
    return watch.error is None and not watch.overflow and len(watch.pids) == 1


def no_database_ok(sstats, nodb):
    """The replay with no database ran with none: nothing listened on the database's port,
    no database process ran, the stand-in served a connection and ended every thread."""
    return (sstats is not None and nodb is not None and sstats["threads_left"] == 0 and sstats["connections"] > 0
            and not nodb["pg_listening"] and not nodb["postgres_running"])


def replays_complete(planned, finished):
    return planned > 0 and planned == finished


def page_ok(found):
    """A page discovered live has a title and text, its visit passed (its login accepted)
    and reached its target signed in."""
    return (bool(found.get("title")) and found.get("body_chars", 0) > 0 and found.get("login_ok", 0) == 1
            and found.get("off_target", 1) == 0)


def pages_ok(rc, pages, failing, unresolved):
    return rc == 0 and pages > 0 and failing == 0 and unresolved == 0


LOGIN_WINDOW_MS = 60_000


def login_accepted(status, expected):
    """stage_d.cjs's loginAccepted: the stated status, or a redirect (300) where one is stated."""
    return status == expected or (status == 300 and 300 <= expected < 400)


def login_counts(lines, expected):
    """The logins of the login log (stage_d.cjs's, and the stage's own HTTP login): how
    many, the largest number sent within any 60 s, how many were refused, and the first
    refusal: its number (from 1, 0 for none), its status and the recorded visit it was
    sent in (-1 outside the recording)."""
    rows = []
    for line in lines:
        try:
            r = json.loads(line)
            rows.append((int(r["t"]), int(r["status"]), int(r.get("visit", -1))))
        except (ValueError, KeyError, TypeError, AttributeError):
            continue
    times, largest, j = sorted(t for t, _, _ in rows), 0, 0
    for i, t in enumerate(times):
        while t - times[j] >= LOGIN_WINDOW_MS:
            j += 1
        largest = max(largest, i - j + 1)
    refused = [(n, st, v) for n, (_, st, v) in enumerate(rows, start=1) if not login_accepted(st, expected)]
    at, status, visit = refused[0] if refused else (0, 0, -1)
    return {"attempts": len(rows), "largest_in_window": largest, "refused": len(refused), "refused_number": at,
            "refused_status": status, "refused_in_visits": visit}


def recordings_made_ok(rc, letters, rec):
    """Every page has at least one recording chosen for the long runs."""
    pages = (rec or {}).get("pages", {})
    return rc == 0 and bool(letters) and all(pages.get(x, {}).get("chosen") for x in letters)


def tryout_ok(rc, stopped):
    return rc == 0 and not stopped


def num(v):
    """A count from stage_d.cjs's JSON, -1 for a value that is not a number."""
    try:
        return int(v)
    except (ValueError, TypeError):
        return -1


def icon_counts(icons):
    """The icon requests stage_d.cjs answered outside the recorded order in a tryout group's
    or a long cell's runs (stage_d.cjs, iconTotals), as icon_* sample fields; -1 for a value
    that is not a number."""
    icons = icons if isinstance(icons, dict) else {}
    return {"icon_" + k: num(icons.get(k)) for k in ICON_COUNTS}


def icon_types(icons):
    """The same runs' requests per resource type (stage_d.cjs, iconTotals: matched, those
    answered as icons; passed, those at a recorded icon's method and URL passed on to the
    harness's route), as (matched 1 or 0, type number, requests) rows in type order; a key
    or count that is not a number is -1."""
    icons = icons if isinstance(icons, dict) else {}
    rows = []
    for matched, key in ((1, "matched"), (0, "passed")):
        by = icons.get(key) if isinstance(icons.get(key), dict) else {}
        rows += sorted((matched, num(t), num(n)) for t, n in by.items())
    return rows


def runs_complete(rc, cells, expected, short):
    """Every long cell the tryout kept ran, each with every run."""
    return rc == 0 and cells > 0 and cells == expected and short == 0


def step_kind(step):
    """A step is a page unless it counts its items in JSON or asks for JSON."""
    items = step.get("items") or {}
    return "api" if "json" in items or "json" in step.get("accept", "") else "page"


def make_bulk(path):
    """The run's bulk folder: root's, and only passed through by the application's user
    and postgres, who write into the folders and files made for them."""
    os.makedirs(path, exist_ok=True)
    os.chmod(path, 0o711)


class BulkLogPg(mf.Pg):
    """Stage A's database with its log in the run's bulk folder, which stays in the VM:
    a constraint error's detail in the log holds a row's values, stage C hands the
    database replayed and changed values, and the private notes are fetched to the host.
    The log exists before the database starts, owned by postgres, as the folder is root's."""

    def start(self, datadir=None):
        make_bulk(os.path.dirname(self.logfile))
        open(self.logfile, "a").close()
        mf.run(["chown", "postgres:postgres", self.logfile])
        os.chmod(self.logfile, 0o600)
        super().start(datadir)


class StageCD(mf.StageA):
    CHECK_IDS = BASE_CHECKS + ("tools_present",)

    def __init__(self, prof, mode, run_name):
        super().__init__(prof, mode, run_name)
        self.n = {**mf.MODES[mode], **CD_MODES[mode]}
        self.bulk = f"{self.private}.bulk"
        self.pg = BulkLogPg(f"{self.bulk}/postgres.log")
        self.bench = None
        self.procs = []
        self.standins = []

    # -- phases shared by both stages

    def phase_list(self):
        return tuple((name, self.guarded(fn)) for name, fn in (
            ("build", self.phase_build), ("dump", self.phase_dump), ("restore", self.phase_restore),
            ("golden", self.phase_golden), ("tools", self.phase_tools)) + self.stage_phases())

    def guarded(self, fn):
        """A phase that ends every helper it left running when it fails, before stage A's
        run stops the server and the database."""
        def g():
            try:
                fn()
            except BaseException:
                self.cleanup()
                raise
        return g

    def cleanup(self):
        for p in list(self.procs):
            self.end_proc(p)
        for s in list(self.standins):
            self.end_standin(s)

    def tool_paths(self):
        return [BOUNDARY, LIBCTL, BENCH]

    def phase_tools(self):
        # stage A's control session is not run here; its copy of the restored database goes
        btrfs_gone = f"{self.prof.pg_root}/as_restored"
        mf.btrfs_delete(btrfs_gone)
        missing = sum(1 for p in self.tool_paths() if not os.path.exists(p))
        if not self.check("tools_present", missing == 0, tools=len(self.tool_paths()), missing=missing):
            raise mf.Abort()
        self.bench = load_bench()
        self.make_bulk()

    # -- helpers

    def make_bulk(self):
        make_bulk(self.bulk)

    def new_server(self, **kw):
        """Stage A's server, with its output in the bulk folder: what the application
        prints may hold its data, and the private notes are fetched to the host."""
        self.make_bulk()
        self.servers += 1
        self.server = mf.Server(self.prof, self.sec, self.bulk, self.servers, **kw)
        return self.server

    def arm_dir(self, name):
        """A folder in the bulk folder that the application's user owns: its recording
        and control files are written there."""
        d = f"{self.bulk}/{name}"
        os.makedirs(d, exist_ok=True)
        uid, gid = app_ids()
        os.chown(d, uid, gid)
        os.chmod(d, 0o700)
        return d

    def own(self, path):
        uid, gid = app_ids()
        os.chown(path, uid, gid)

    def fresh_copy(self):
        t0 = time.monotonic()
        FRESH_COPY_METHODS[FRESH_COPY](self)
        self.sample("fresh_copy", method=FRESH_COPY, ms=round((time.monotonic() - t0) * 1000, 1))

    def fresh_app_only(self):
        """The application's directory as the golden snapshot holds it; no database runs."""
        if self.server:
            self.server.stop()
        self.pg.stop()
        mf.btrfs_snapshot(f"{self.prof.app_root}/golden", f"{self.prof.app_root}/live")
        mf.settle()
        self.app_mark = time.time()

    def start_proc(self, cmd, logpath, env=None, cwd=None):
        log = open(logpath, "w")
        p = subprocess.Popen(cmd, stdout=log, stderr=subprocess.STDOUT, env=env, cwd=cwd, start_new_session=True)
        p.mf_log = log
        self.procs.append(p)
        return p

    def end_proc(self, p, timeout=30.0):
        if p in self.procs:
            self.procs.remove(p)
        return end_process(p, timeout)

    def start_standin(self, path):
        s = pg_standin.Standin(pg_standin.load(path), P_PG).start()
        self.standins.append(s)
        return s

    def end_standin(self, s):
        if s in self.standins:
            self.standins.remove(s)
        return s.stop()

    def written_since(self, w0):
        w1 = mf.write_counters(self.pg)
        return {t: w1.get(t, 0) - w0.get(t, 0) for t in set(w0) | set(w1) if w1.get(t, 0) != w0.get(t, 0)}

    def run(self):
        try:
            return super().run()
        finally:
            self.cleanup()


# ---------------------------------------------------------------- stage C

class StageC(StageCD):
    CHECK_IDS = StageCD.CHECK_IDS + ("recording_complete", "recording_passed_on", "control_one_process",
                                     "replay_served", "replay_controlled", "canaries_live",
                                     "clock_canary_noticed", "replay_no_database", "runs_complete")
    PHASES = ("start", "build", "dump", "restore", "golden", "tools", "record", "replay", "end")

    def __init__(self, prof, mode, run_name):
        super().__init__(prof, mode, run_name)
        self.declared = ([prof.p["session"]["login"]["http"].get("varying", [])]
                         + [s.get("varying", []) for s in prof.p["session"]["steps"]])
        self.recordings = {}
        self.units = {}
        self.planned = self.finished = 0

    def stage_phases(self):
        return (("record", self.phase_record), ("replay", self.phase_replay))

    def tool_paths(self):
        return [BOUNDARY, LIBCTL, BENCH]

    def ctl_env(self, mode, d):
        """The preload's environment. Its files exist beforehand, owned by the
        application's user, because each process it runs in opens them again."""
        for name in ("ctl.log", "ctl.stats"):
            p = f"{d}/{name}"
            if not (mode == "replay" and name == "ctl.log"):
                open(p, "w").close()
            self.own(p)
        return {"LD_PRELOAD": LIBCTL, "CTL_MODE": mode, "CTL_LOG": f"{d}/ctl.log", "CTL_STATS": f"{d}/ctl.stats"}

    def wait_ready_once(self, srv, timeout=300.0):
        """Waits until the application listens, then asks for the ready path, retrying
        only while the connection is refused, so that every run asks the same number of
        times once it listens. Returns (attempts, status)."""
        deadline = time.monotonic() + timeout
        while not self.bench.listening(P_APP):
            if srv.proc.poll() is not None:
                raise RuntimeError("server exited before it listened")
            if time.monotonic() > deadline:
                raise RuntimeError("server did not listen in time")
            time.sleep(0.02)
        client = session_http.Client(srv.base_url, timeout=60)
        attempts = 0
        while True:
            attempts += 1
            try:
                return attempts, client.request("GET", self.prof.p["ready_path"])[0]
            except OSError:
                if srv.proc.poll() is not None or time.monotonic() > deadline:
                    raise RuntimeError("server did not answer the ready path") from None
                time.sleep(0.02)

    # -- recording

    def phase_record(self):
        for rep in range(1, self.n["recordings"] + 1):
            k = (rep - 1) % len(RECORD_ARMS)
            got = {arm: self.record_arm(arm, rep) for arm in RECORD_ARMS[k:] + RECORD_ARMS[:k]}
            # The floor under the boundary: every arm through it got what the arm with no
            # boundary got, or the round gives no recording to replay.
            for arm in RECORD_ARMS[1:]:
                ok = passed_on_ok(got["direct"], got[arm])
                differing = sum(1 for d, r in zip(got["direct"], got[arm]) if d["status"] != r["status"]
                                or set_cookie_names(d) != set_cookie_names(r))
                self.check("recording_passed_on", ok, arm=arm, rep=rep, steps=len(got[arm]),
                           steps_direct=len(got["direct"]), steps_differing=differing)
                if not ok:
                    self.recordings.pop(rep, None)

    def record_arm(self, arm, rep):
        """One run of the session from a fresh copy, recorded at the session's client.
        Through the boundary (record, record_ctl), the boundary records the database and
        downstream traffic; the session goes to the application itself in every arm, so
        its requests are the same bytes in every arm and in every replay. Returns the
        session's records."""
        d = self.arm_dir(f"record-{rep}-{arm}")
        where = {"arm": arm, "rep": rep}
        proxied, ctl = arm != "direct", arm == "record_ctl"
        self.fresh_copy()
        w0 = mf.write_counters(self.pg)
        boundary = srv = None
        ended = False
        watch = ControlWatch() if ctl else None
        try:
            if proxied:
                boundary = self.start_proc([BOUNDARY, "record", "-dir", d], f"{d}/boundary.log")
                for port in (P_DOWN, P_PG):
                    self.bench.wait_listen(port, boundary, 30)
            srv = self.new_server(port=P_APP, pgport=P_PG if proxied else mf.PGPORT,
                                  extra_env=self.ctl_env("record", d) if ctl else None)
            if watch:
                watch.start()
            srv.start()
            attempts, ready_status = self.wait_ready_once(srv)
            recs = session_http.run_session(self.prof.p, srv.base_url, self.creds)
        finally:
            if srv:
                srv.stop()
            if watch:
                watch.stop()
            if boundary:
                ended = self.end_proc(boundary)
        time.sleep(0.5)
        self.after_run(where, self.written_since(w0))
        self.pg.stop()
        self.session_ok(where, recs)
        for r in recs:
            self.sample("record_step", arm=arm, rep=rep, step=r["step"], status=r["status"], ms=r["ms"], bytes=r["bytes"])
        if not proxied:
            self.sample("recording", arm=arm, rep=rep, ready_attempts=attempts, ready_status=ready_status)
            return recs
        inbound = jsonl(f"{d}/inbound.jsonl")
        pg = jsonl(f"{d}/pg.jsonl")
        requested = sum(1 for r in recs if r["ms"] is not None)
        client = sum(1 for e in pg if e["dir"] == "C")
        facts = {"inbound": len(inbound), "requested": requested, "pg_client_messages": client,
                 "pg_server_messages": len(pg) - client, "pg_connections": len({e["conn"] for e in pg}),
                 "boundary_ended": int(ended)}
        ctl_facts = None
        one = True
        if ctl:
            st = ctl_stats(self.bench, f"{d}/ctl.stats")
            log_bytes = os.path.getsize(f"{d}/ctl.log") if os.path.exists(f"{d}/ctl.log") else 0
            facts.update(ctl_log_bytes=log_bytes, **{k: st.get(k, -1) for k in CTL_COUNTERS})
            ctl_facts = (st, log_bytes)
            one = self.check("control_one_process", control_one_process_ok(watch), **where, **watch.facts())
        ok = recording_ok(ended, ready_status, len(inbound), requested, client, ctl_facts)
        if ctl and ok and one:
            self.recordings[rep] = {"dir": d, "recs": recs}
        self.sample("recording", arm=arm, rep=rep, ready_attempts=attempts, ready_status=ready_status, **facts)
        self.check("recording_complete", ok, **where, **facts)
        return recs

    # -- replay

    def phase_replay(self):
        with open(f"{self.private}/replay-notes.jsonl", "w") as notes:
            for rep in range(1, self.n["recordings"] + 1):
                for arm, db, ctl in REPLAY_ARMS:
                    self.planned += 1
                    if rep in self.recordings:
                        self.replay_arm(rep, arm, db, ctl, notes)
                        self.finished += 1
                if rep in self.recordings:
                    clock, full = self.units.get((rep, "canary_clock")), self.units.get((rep, "fresh_ctl"))
                    self.check("clock_canary_noticed", clock_canary_noticed(clock, full), rec=rep,
                               units_clock_real=-1 if clock is None else clock, units_full_control=-1 if full is None else full)
        self.check("runs_complete", replays_complete(self.planned, self.finished), planned=self.planned,
                   finished=self.finished)

    def replay_arm(self, rep, arm, db, ctl, notes):
        rec_dir, ref = self.recordings[rep]["dir"], self.recordings[rep]["recs"]
        d = self.arm_dir(f"replay-{rep}-{arm}")
        where = {"arm": arm, "rec": rep}
        if db:
            self.fresh_copy()
            w0 = mf.write_counters(self.pg)
        else:
            self.fresh_app_only()
        env = None
        if ctl is not None:
            shutil.copyfile(f"{rec_dir}/ctl.log", f"{d}/ctl.log")
            env = {**self.ctl_env("replay", d), **ctl}
        boundary = standin = srv = None
        ended, sstats, recs, attempts, ready_status, nodb = False, None, [], 0, 0, None
        watch = ControlWatch() if ctl is not None else None
        try:
            if db:
                boundary = self.start_proc([BOUNDARY, "replay", "-rec", rec_dir, "-out", d], f"{d}/boundary.log")
                for port in (P_DOWN, P_PG):
                    self.bench.wait_listen(port, boundary, 30)
            else:
                standin = self.start_standin(f"{rec_dir}/pg.jsonl")
            srv = self.new_server(port=P_APP, pgport=P_PG, extra_env=env)
            if watch:
                watch.start()
            srv.start()
            try:
                attempts, ready_status = self.wait_ready_once(srv)
                recs = session_http.run_session(self.prof.p, srv.base_url, self.creds)
            except (RuntimeError, OSError) as e:
                # the steps it did not reach are left out, never counted as differing: with
                # the control the replay fails replay_served; with none, it is reported
                mf.note(f"replay {rep} {arm}: {type(e).__name__}")
            if not db:
                nodb = {"pg_listening": int(self.bench.listening(mf.PGPORT)),
                        "postgres_running": int(mf.run(["pgrep", "-x", "postgres"], check=False, capture=True).returncode == 0)}
        finally:
            if srv:
                srv.stop()
            if watch:
                watch.stop()
            if boundary:
                ended = self.end_proc(boundary)
            if standin:
                sstats = self.end_standin(standin)
        if db:
            time.sleep(0.5)
            self.after_run(where, self.written_since(w0))
            self.pg.stop()

        steps = compare_session(ref, recs, self.declared)
        served = served_ok(ref, steps)
        if ctl is not None:
            # the control's checks are read over the whole session; an arm with no control
            # that cannot serve is a result (the steps it served, in summary.md)
            self.check("replay_served", served, **where, steps=len(ref), served_steps=len(steps))
        for s in steps:
            self.sample("replay_step", arm=arm, rec=rep, step=s["step"], identical=s["identical"], units=s["units"],
                        status_differs=s["status_differs"],
                        **{"header_" + h.replace("-", "_"): s["headers"].get(h, 0) for h in diffclass.VARYING_HEADERS},
                        header_other=s["header_other"], declared_parts_differing=sum(s["declared"]),
                        unexplained_segments=s["unexplained"])
        facts = {"served": int(served), "ready_attempts": attempts, "ready_status": ready_status,
                 "steps": len(steps), "reference_steps": len(ref), "identical": sum(s["identical"] for s in steps),
                 "units": sum(s["units"] for s in steps)}
        if db:
            facts["boundary_ended"] = int(ended)
            for side in ("C", "S"):
                diff = self.bench.sym_diff_by_type(self.bench.pg_messages(f"{rec_dir}/pg.jsonl", side),
                                                   self.bench.pg_messages(f"{d}/pg.jsonl", side)
                                                   if os.path.exists(f"{d}/pg.jsonl") else collections.Counter())
                diff = {t: n for t, n in diff.items() if t not in self.bench.TEARDOWN}
                notes.write(json.dumps({"arm": arm, "rec": rep, "side": side, "types": diff}) + "\n")
                facts["pg_client_differing" if side == "C" else "pg_server_differing"] = sum(diff.values())
        else:
            facts.update({f"standin_{k}": v for k, v in (sstats or {}).items()}, **(nodb or {}))
            self.check("replay_no_database", no_database_ok(sstats, nodb), **where, connections=(sstats or {}).get("connections", -1),
                       threads_left=(sstats or {}).get("threads_left", -1),
                       pg_listening=(nodb or {}).get("pg_listening", -1),
                       postgres_running=(nodb or {}).get("postgres_running", -1))
        if ctl is not None:
            st = ctl_stats(self.bench, f"{d}/ctl.stats")
            facts.update({k: st.get(k, -1) for k in CTL_COUNTERS})
            if arm not in CANARY_COUNTER:
                recorded = log_wall_reads(f"{d}/ctl.log")
                al = clock_alignment(st, recorded) or {"past_end": -1, "unused": -1}
                facts.update(clock_recorded=recorded, clock_past_end=al["past_end"], clock_unused=al["unused"])
            self.check("control_one_process", control_one_process_ok(watch), **where, **watch.facts())
            sources = CONTROLLED.get(arm, ("wall", "random"))
            self.check("replay_controlled", replay_controlled_ok(st, arm, served), **where,
                       **{f"{s}_{k}": st.get(f"{s}_{k}", -1) for s in sources for k in ("replayed", "real", "exhausted")},
                       random_dev_opens=st.get("random_dev_opens", -1))
            if arm in CANARY_COUNTER:
                self.check("canaries_live", canary_ok(arm, st, served), **where,
                           **{CANARY_COUNTER[arm]: st.get(CANARY_COUNTER[arm], -1)})
        # a replay that did not serve every step is compared with nothing
        self.units[(rep, arm)] = facts["units"] if served else None
        self.sample("replay", arm=arm, rec=rep, **facts)

    def summary(self):
        return summary_c(self.samples, self.checks, self.mode)


# ---------------------------------------------------------------- stage D

class StageD(StageCD):
    CHECK_IDS = StageCD.CHECK_IDS + ("pages_load_live", "recordings_made", "tryout_settled", "runs_complete")
    PHASES = ("start", "build", "dump", "restore", "golden", "tools", "pages", "visits", "tryout", "long", "end")
    PLAYWRIGHT_DIR = CD

    def __init__(self, prof, mode, run_name):
        super().__init__(prof, mode, run_name)
        self.pages = []
        self.w0 = None
        self.login_log = f"{self.bulk}/logins.jsonl"
        self.record_failed = f"{self.bulk}/record-failed.json"

    def stage_phases(self):
        return (("pages", self.phase_pages), ("visits", self.phase_visits), ("tryout", self.phase_tryout),
                ("long", self.phase_long))

    def tool_paths(self):
        return [HARNESS + "/run.js", HARNESS + "/record-har.js", f"{CD}/node_modules/playwright/package.json", BROWSERS,
                STAGE_D_JS, BENCH]

    def cleanup(self):
        super().cleanup()
        if os.path.exists(D_CONFIG):
            os.unlink(D_CONFIG)

    def node(self, label, args, timeout=None):
        """One command of stage_d.cjs, in its own process group, which is ended with it
        (the browsers it started go with it). Returns the exit code, None on a timeout.
        Its temporary folders (the browsers' profiles among them) are made in node_tmp,
        so that a killed run leaves them where the scrub removes them."""
        tmp = node_tmp(self.bulk)
        os.makedirs(tmp, mode=0o700, exist_ok=True)
        env = {"PATH": "/usr/local/bin:/usr/bin:/bin", "HOME": "/root", "LANG": "C.UTF-8",
               "PLAYWRIGHT_BROWSERS_PATH": BROWSERS, "TMPDIR": tmp}
        p = self.start_proc(["node", STAGE_D_JS, D_CONFIG] + list(args), f"{self.bulk}/node-{label}.log", env=env,
                            cwd=self.bulk)
        rc = None
        try:
            rc = p.wait(timeout or self.n["node_timeout_s"])
        except subprocess.TimeoutExpired:
            mf.note(f"node {label}: timeout")
        finally:
            try:
                os.killpg(p.pid, signal.SIGKILL)
            except (ProcessLookupError, PermissionError):
                pass
            self.end_proc(p, timeout=10)
        self.sample("node", command=label, exit=-1 if rc is None else rc)
        self.login_sample(label)
        return rc

    def login_sample(self, label):
        """The logins so far, counted after each command (numbers only)."""
        lines = []
        if os.path.exists(self.login_log):
            with open(self.login_log) as f:
                lines = f.readlines()
        self.sample("login", command=label, **login_counts(lines, self.login_spec()["expect_status"]))

    def log_http_login(self, recs):
        """The stage's own HTTP login, in the login log beside the page's: its wall-clock time."""
        if not recs:
            return
        t = (time.time() - (time.monotonic() - recs[0]["t_end"])) * 1000
        with open(self.login_log, "a") as f:
            f.write(json.dumps({"cmd": "http", "visit": -1, "t": int(t), "status": recs[0]["status"]}) + "\n")

    def write_config(self):
        cfg = {"base": mf.BASE_URL, "harness": HARNESS, "bulk": self.bulk, "settle_ms": 300,
               "pages": self.pages, "login": self.login_spec(), "login_log": self.login_log,
               "session_file": f"{self.bulk}/session.json", "record_failed": self.record_failed,
               "icon_log": f"{self.bulk}/icons.jsonl", "visits": self.n["visits"]}
        fd = os.open(D_CONFIG, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
        with os.fdopen(fd, "w") as f:
            json.dump(cfg, f)

    def login_spec(self):
        """The profile's HTTP login as the page's own fetch sends it."""
        s = session_http.substitute_tree(self.prof.p["session"]["login"]["http"], {"BASE_URL": mf.BASE_URL, **self.creds})
        headers = {k: v for k, v in s.get("headers", {}).items() if k.lower() not in FORBIDDEN_HEADERS}
        if "json" in s:
            body = json.dumps(s["json"])
            headers.setdefault("Content-Type", "application/json")
        elif "form" in s:
            body = urllib.parse.urlencode(s["form"])
            headers.setdefault("Content-Type", "application/x-www-form-urlencoded")
        else:
            body = None
        return {"method": s.get("method", "POST"), "path": s["path"], "headers": headers, "body": body,
                "expect_status": s.get("expect_status", 200)}

    def page_list(self, recs):
        """The login page (A) and every page step of the session, by letter, with the
        path the session reached it at (captures re-derived from the live session)."""
        sess = self.prof.p["session"]
        values = dict(self.creds)
        for rec, step in zip(recs[1:], sess["steps"]):
            for name, expr in (step.get("capture") or {}).items():
                try:
                    values[name] = str(session_http.json_path(json.loads(rec["body"]), expr))
                except (ValueError, KeyError, IndexError, TypeError):
                    pass
        pages = [{"letter": session_http.LETTERS[0], "path": sess["login"]["browser"]["path"], "target": None}]
        for i, step in enumerate(sess["steps"], start=1):
            if step_kind(step) != "page":
                continue
            try:
                target = session_http.substitute(step["path"], values)
            except KeyError:
                target = None
            pages.append({"letter": session_http.LETTERS[i], "path": sess["login"]["browser"]["path"],
                          "target": target, "unresolved": int(target is None)})
        return pages

    def phase_pages(self):
        self.fresh_copy()
        self.w0 = mf.write_counters(self.pg)
        srv = self.new_server()
        srv.start()
        srv.wait_ready(self.prof.p["ready_path"])
        recs = session_http.run_session(self.prof.p, mf.BASE_URL, self.creds)
        self.log_http_login(recs)
        self.session_ok({"run": "pages"}, recs)
        self.pages = [p for p in self.page_list(recs) if not p.get("unresolved")]
        unresolved = len(self.page_list(recs)) - len(self.pages)
        self.write_config()
        rc = self.node("discover", ["discover", f"{self.bulk}/pages.json"], timeout=600)
        found = {}
        if rc == 0 and os.path.exists(f"{self.bulk}/pages.json"):
            with open(f"{self.bulk}/pages.json") as f:
                found = {p["letter"]: p for p in json.load(f)}
        bad = 0
        for p in self.pages:
            got = found.get(p["letter"], {})
            ok = page_ok(got)
            bad += not ok
            p["title"] = got.get("title", "")
            p["password_fields"] = num(got.get("password_fields", -1))
            self.sample("page", page=p["letter"], logged_in=int(p["target"] is not None), loaded=int(ok),
                        body_chars=got.get("body_chars", 0), off_target=num(got.get("off_target", -1)),
                        password_fields=p["password_fields"])
        if not self.check("pages_load_live", pages_ok(rc, len(self.pages), bad, unresolved), pages=len(self.pages),
                          failing=bad, unresolved=unresolved, exit=-1 if rc is None else rc):
            raise mf.Abort()
        self.write_config()  # now with the titles and password fields each later visit is checked against

    def phase_visits(self):
        har = f"{self.bulk}/har"
        rc = self.node("record", ["record", har, f"{self.bulk}/visits"])
        rec = {}
        if rc == 0 and os.path.exists(f"{har}/recordings.json"):
            with open(f"{har}/recordings.json") as f:
                rec = json.load(f)
        self.record_failed_sample(rc)
        pages = rec.get("pages", {})
        for p in self.pages:
            c = pages.get(p["letter"], {})
            self.sample("recordings", page=p["letter"], visits=c.get("visits", 0), orders=len(c.get("orders", [])),
                        chosen=len(c.get("chosen", [])),
                        **{"class_" + k.replace("+", "_"): c.get("classes", {}).get(k, 0) for k in CLASSES})
        self.recording_icons(rec.get("icons"))
        empty = sum(1 for p in self.pages if not pages.get(p["letter"], {}).get("chosen"))
        if not self.check("recordings_made", recordings_made_ok(rc, [p["letter"] for p in self.pages], rec),
                          pages=len(self.pages), without_recording=empty,
                          exit=-1 if rc is None else rc):
            raise mf.Abort()

    def recording_icons(self, icons):
        """Per page (stage_d.cjs, record): a recording_icons sample for each recording (build
        full, its number) and each shell visit (build shell, its number) with its icon
        requests before the target's document and in all, and its entries at an icon URL of
        another type. A page that is not the stage's is left out; a value that is not a
        number is -1."""
        letters = {p["letter"] for p in self.pages}
        for letter, by in (icons if isinstance(icons, dict) else {}).items():
            if letter not in letters or not isinstance(by, dict):
                continue
            for build, key in (("full", "rec"), ("shell", "visit")):
                for c in by.get(build) if isinstance(by.get(build), list) else []:
                    c = c if isinstance(c, dict) else {}
                    n = c.get(key)
                    self.sample("recording_icons", page=letter, build=build,
                                number=num(n[1:] if isinstance(n, str) and n.startswith("r") else n),
                                before_target=num(c.get("before_target")), total=num(c.get("total")),
                                other_type=num(c.get("other_type")))

    def record_failed_sample(self, rc):
        """The visit the recording failed in: its page's letter, the visits of that page
        recorded before it, the command's exit code and the number of its failed requests,
        then one sample per failed request (up to FAILED_REQUESTS_MAX): to the application's
        host or not, its resource type and Chromium error code as numbers, the ms after the
        visit began, whether its context was closing, and whether its flow had started leaving
        the login page for its target (0 there: a real failure, not one cut off by our own
        navigation) (numbers and a letter only)."""
        if not os.path.exists(self.record_failed):
            return
        try:
            with open(self.record_failed) as f:
                got = json.load(f)
            letter, before = str(got["page"]), int(got["visit"])
        except (ValueError, KeyError, TypeError, AttributeError):
            got, letter, before = {}, "", -1
        requests = got.get("requests") if isinstance(got, dict) else None
        requests = requests if isinstance(requests, list) else []
        letters = [p["letter"] for p in self.pages]
        self.sample("record_failed", page=letter if letter in letters else "other", visits_before=before,
                    exit=-1 if rc is None else rc, failed_requests=len(requests))
        for r in requests[:FAILED_REQUESTS_MAX]:
            keys = ("app", "type", "error", "ms", "closing", "leaving")
            try:
                n = {k: int(r[k]) for k in keys}
            except (ValueError, KeyError, TypeError):
                n = {k: -1 for k in keys}
            self.sample("record_failed_request", app=n["app"], type=n["type"], error=n["error"], ms=n["ms"],
                        at_close=n["closing"], leaving=n["leaving"])

    def phase_tryout(self):
        b = self.bulk
        rc = self.node("tryout", ["run", "tryout", "--out", f"{b}/runs", "--har", f"{b}/har", "--tryout-runs",
                                  str(self.n["tries"]), "--tryout-out", f"{b}/tryout.json", "--stop-out", f"{b}/stop.txt",
                                  "--conc", str(self.n["conc"])])
        stopped = os.path.exists(f"{b}/stop.txt")
        if not self.check("tryout_settled", tryout_ok(rc, stopped), exit=-1 if rc is None else rc, stopped=int(stopped)):
            self.table()
            raise mf.Abort()

    def phase_long(self):
        b = self.bulk
        try:
            rc = self.node("long", ["run", "long", "--runs", str(self.n["runs"]), "--out", f"{b}/runs", "--har", f"{b}/har",
                                    "--tryout", f"{b}/tryout.json", "--conc", str(self.n["conc"])])
            t = self.table()
            cells = t.get("cells", [])
            short = sum(1 for c in cells if c["runs"] != self.n["runs"])
            expected = t.get("expected_cells")
            self.check("runs_complete", runs_complete(rc, len(cells), expected, short), exit=-1 if rc is None else rc,
                       cells=len(cells), expected_cells=-1 if expected is None else expected, cells_short=short)
        finally:
            if os.path.exists(D_CONFIG):
                os.unlink(D_CONFIG)
            self.server.stop()
            time.sleep(0.5)
            self.after_run({"run": "browser"}, self.written_since(self.w0))
            self.pg.stop()

    def tryout_groups(self, groups, letters, modes):
        """Per page and mode of the tryout (stage_d.cjs, tryoutGroups): a tryout_group sample
        with its cells, verdicts, stops, tries per kind and icon counts (icon_counts), an
        icon_type sample for each resource type of its icon requests (icon_types), and a
        tryout_failed sample for each cause of its failed tries (numbers from stage_d.cjs's
        tables), the first TRYOUT_FAILED_MAX in all. A group of an unknown page or mode is
        left out; a value that is not a number is -1."""
        rows = 0
        for g in groups if isinstance(groups, list) else []:
            if not isinstance(g, dict) or g.get("page") not in letters or g.get("mode") not in modes:
                continue
            verdicts, kinds = g.get("verdicts") or {}, g.get("kinds") or {}
            self.sample("tryout_group", page=g["page"], mode=g["mode"], cells=num(g.get("cells")),
                        left_out=num(g.get("left_out")), stops=num(g.get("stops")),
                        **{"verdict_" + v: num(verdicts.get(v, 0)) for v in VERDICTS},
                        **{"tries_" + k: num(kinds.get(k, 0)) for k in RUN_KINDS}, **icon_counts(g.get("icons")))
            self.icon_type_samples("tryout", g["page"], g["mode"], "all", g.get("icons"))
            for f in g.get("failures") or []:
                if rows == TRYOUT_FAILED_MAX:
                    return
                rows += 1
                f = f if isinstance(f, dict) else {}
                self.sample("tryout_failed", page=g["page"], mode=g["mode"],
                            **{k: num(f.get(k)) for k in ("cause", "net", "type", "part", "icon", "match", "wait", "error",
                                                          "tries")})

    def table(self):
        """stage_d.cjs's counts of the tryout and the long runs, as samples. Returns the
        table with only the cells it took (of a known page, mode and class)."""
        out = f"{self.bulk}/table.json"
        rc = self.node("table", ["table", f"{self.bulk}/runs", f"{self.bulk}/tryout.json", f"{self.bulk}/har", out],
                       timeout=600)
        if rc != 0 or not os.path.exists(out):
            return {}
        with open(out) as f:
            t = json.load(f)
        letters = {p["letter"] for p in self.pages}
        tr = t.get("tryout") or {}
        self.sample("tryout", cells=tr.get("cells", 0), left_out=tr.get("left_out", 0), stops=tr.get("stops", 0),
                    tried_twice=tr.get("tried_twice", 0),
                    **{"verdict_" + v: tr.get("verdicts", {}).get(v, 0) for v in VERDICTS},
                    **{"tries_" + k: tr.get("kinds", {}).get(k, 0) for k in RUN_KINDS},
                    tries_other=sum(n for k, n in tr.get("kinds", {}).items() if k not in RUN_KINDS))
        self.tryout_groups(tr.get("groups", []), letters, t.get("modes", []))
        kept = []
        for c in t.get("cells", []):
            if c.get("page") not in letters or c.get("mode") not in t.get("modes", []) or c.get("class") not in CLASSES + (None,):
                continue
            kept.append(c)
            kinds = c.get("kinds", {})
            rec = c["rec"] if re.fullmatch(r"r[0-9]+", str(c["rec"])) else "live"
            self.sample("cell", page=c["page"], mode=c["mode"], rec=rec, rec_class=c["class"] or "live", runs=c["runs"],
                        failed=c["failed"], **{"failed_" + k: kinds.get(k, 0) for k in RUN_KINDS if k != "passed"},
                        failed_off_target=num(c.get("off_target")),
                        **{f"{s}_{m}": c["stats"][s][m] for s in SIGNALS for m in ("first", "largest", "distinct")},
                        **icon_counts(c.get("icons")))
            self.icon_type_samples("long", c["page"], c["mode"], rec, c.get("icons"))
        return {**t, "cells": kept}

    def icon_type_samples(self, set_, page, mode, rec, icons):
        """An icon_type sample per row of icon_types: the runs' set (tryout or long), page,
        mode and recording (all for a tryout group), whether the requests were answered as
        icons (1) or passed on (0), their type number and how many."""
        for matched, type_, n in icon_types(icons):
            self.sample("icon_type", set=set_, page=page, mode=mode, rec=rec, matched=matched, type=type_, requests=n)

    def summary(self):
        return summary_d(self.samples, self.checks, self.mode)


# ---------------------------------------------------------------- summaries

def _head(title, mode, checks):
    failed = [c for c in checks if not c["ok"]]
    return [f"# {title} ({mode} run)", "", f"Checks: {len(checks) - len(failed)} of {len(checks)} pass.", ""]


def _checks(checks):
    return ["## Checks", ""] + [f"- {'PASS' if c['ok'] else 'FAIL'} {c['check']} "
                                + " ".join(f"{k}={v}" for k, v in c.items() if k not in ("check", "ok")) for c in checks]


def _fresh(by):
    fc = by["fresh_copy"]
    method = fc[0]["method"] if fc else "none"
    return ["## Fresh copy", "", f"Each run of the server starts from a fresh copy of the reference state, made by the "
            f"method {method}: {mf.fmt(mf.stats([s['ms'] for s in fc]))} ms.", ""]


def canary_lines(rp):
    """What each control shows, from the replays with it and with its source left real,
    over the recordings whose two replays both served every step."""
    def units(arm, recs):
        return sum(s["units"] for s in rp if s["arm"] == arm and s["rec"] in recs)

    def served(arm):
        return {s["rec"] for s in rp if s["arm"] == arm and s["served"]}
    out = []
    for name, arm in (("Clock", "canary_clock"), ("Random", "canary_random")):
        recs = served(arm) & served("fresh_ctl")
        if not recs:
            out.append(f"{name} control: not compared, since no recording has its replay with full control and its canary served in full.")
            continue
        with_it, without = units("fresh_ctl", recs), units(arm, recs)
        if without > with_it:
            out.append(f"{name} control: leaving it out adds {without - with_it} difference units ({with_it} with it, "
                       f"{without} without it, over {len(recs)} recordings).")
        elif without == with_it:
            out.append(f"{name} control: no visible effect ({with_it} difference units with it and without it, over "
                       f"{len(recs)} recordings).")
        else:
            out.append(f"{name} control: no visible effect ({with_it} difference units with it, {without} without it, "
                       f"over {len(recs)} recordings).")
    return out


# What a canary's controlled source counts past the recording's end, and what the library answers.
PAST_END = {"canary_clock": ("random_exhausted", "random bytes", "zero bytes"),
            "canary_random": ("wall_exhausted", "clock reads", "the time zero")}


def canary_past_end_lines(rp):
    """Each canary's reads past the end of its recording, per recording: reported, never
    counted as a failure or a pass."""
    out = []
    for name, arm in (("Canary clock", "canary_clock"), ("Canary random", "canary_random")):
        counter, what, answer = PAST_END[arm]
        per_rec = sorted((s["rec"], s.get(counter, 0)) for s in rp if s["arm"] == arm)
        if per_rec:
            out.append(f"{name}: {sum(n for _, n in per_rec)} {what} past the recording's end, answered with {answer} ("
                       + ", ".join(f"recording {r}: {n}" for r, n in per_rec) + ").")
    return out


def clock_alignment_rows(rp):
    """Per arm with full control: the replays whose clock reads were out of line with
    their recording's (any read past the end or any recorded read left unused), of the
    replays the library wrote counts for, and the two counts summed."""
    out = []
    for arm in (a for a, _, c in REPLAY_ARMS if c is not None and a not in CANARY_COUNTER):
        a = [s for s in rp if s["arm"] == arm and s.get("clock_past_end", -1) >= 0]
        if a:
            off = sum(1 for s in a if s["clock_past_end"] or s["clock_unused"])
            out.append(f"| {arm.replace('_', ' ')} | {off} of {len(a)} | {sum(s['clock_past_end'] for s in a)} | "
                       f"{sum(s['clock_unused'] for s in a)} |")
    return out


def summary_c(samples, checks, mode):
    by = collections.defaultdict(list)
    for s in samples:
        by[s["kind"]].append(s)
    out = _head("Stage C", mode, checks)
    out += ["Steps are named by letter: A is the login, B onwards the steps of the session in the profile's order. "
            "Medians with minimum to maximum and the number of samples.", ""]
    out += _fresh(by)
    rs = by["record_step"]
    steps = sorted({s["step"] for s in rs})
    med = lambda arm, step: mf.stats([s["ms"] for s in rs if s["arm"] == arm and s["step"] == step and s["ms"] is not None])  # noqa: E731
    out += ["## What recording costs", "",
            "The same session from a fresh copy, sent to the application itself and recorded at the session's client: "
            "with no boundary (direct), with the boundary recording the database and downstream traffic (record), and "
            "with the boundary and the clock and random control recording (record with control). The added time is the "
            "difference of the medians. It leaves out the boundary's inbound hop, which stage C does not use; its cost "
            "is slice 3's figure.", "",
            "| step | direct ms | record ms | record with control ms | added by recording ms | added by recording with control ms |",
            "|---|---|---|---|---|---|"]
    for step in steps:
        d, r, c = med("direct", step), med("record", step), med("record_ctl", step)
        add = lambda x: f"{x['median'] - d['median']:,.1f}" if x and d else "none"  # noqa: E731
        out.append(f"| {step} | {mf.fmt(d, digits=1)} | {mf.fmt(r, digits=1)} | {mf.fmt(c, digits=1)} | {add(r)} | {add(c)} |")
    rec = [s for s in by["recording"] if s["arm"] == "record_ctl"]
    if rec:
        out += ["", "| recording with control | value |", "|---|---|",
                f"| database messages from the application | {mf.fmt(mf.stats([s['pg_client_messages'] for s in rec]))} |",
                f"| database messages to the application | {mf.fmt(mf.stats([s['pg_server_messages'] for s in rec]))} |",
                f"| database connections | {mf.fmt(mf.stats([s['pg_connections'] for s in rec]))} |",
                f"| wall clock reads | {mf.fmt(mf.stats([s['wall_reads'] for s in rec]))} |",
                f"| random source calls | {mf.fmt(mf.stats([s['random_calls'] for s in rec]))} |",
                f"| control log (bytes) | {mf.fmt(mf.stats([s['ctl_log_bytes'] for s in rec]))} |"]
    out.append("")
    rp = by["replay"]
    hkeys = ["header_" + h.replace("-", "_") for h in diffclass.VARYING_HEADERS]
    out += ["## Replay", "",
            "Each recording made with the control is replayed: against a fresh copy of the reference state through the "
            "boundary's replay (fresh), and against the recording alone, with no database, by the stand-in (no database); "
            "each with no control and with the clock and random control replaying (with control). The two canaries replay "
            "with the control but leave the clock (canary clock) or the random source (canary random) real; a replay "
            "with the clock real must differ in more units than the one with full control (check clock_canary_noticed). "
            "Every response is compared with the recorded one, the hop headers left out. "
            "A difference unit is a differing status, a differing header, a declared part that differs, or a segment of "
            "the body that differs outside the declared parts.", "",
            "| arm | replays | served | responses identical | difference units | status | listed headers | other headers "
            "| declared parts | unexplained segments | database messages differing, sent / received |",
            "|---|---|---|---|---|---|---|---|---|---|---|"]
    for arm, db, _ in REPLAY_ARMS:
        a = [s for s in rp if s["arm"] == arm]
        st = [s for s in by["replay_step"] if s["arm"] == arm]
        if not a:
            continue
        pgd = (f"{sum(s.get('pg_client_differing', 0) for s in a)} / {sum(s.get('pg_server_differing', 0) for s in a)}"
               if db else "no database")
        out.append(f"| {arm.replace('_', ' ')} | {len(a)} | {sum(s['served'] for s in a)} | "
                   f"{sum(s['identical'] for s in a)} of {sum(s['steps'] for s in a)} | {sum(s['units'] for s in a)} | "
                   f"{sum(s['status_differs'] for s in st)} | {sum(sum(s[k] for k in hkeys) for s in st)} | "
                   f"{sum(s['header_other'] for s in st)} | {sum(s['declared_parts_differing'] for s in st)} | "
                   f"{sum(s['unexplained_segments'] for s in st)} | {pgd} |")
    named = {k: sum(s[k] for s in by["replay_step"]) for k in hkeys if any(s[k] for s in by["replay_step"])}
    if named:
        out += ["", "Listed headers that differ, by name, over all replays: "
                + ", ".join(f"{k[len('header_'):].replace('_', '-')} {v}" for k, v in named.items()) + "."]
    out += ["", "Per step, responses identical over all replays of the arm:", "",
            "| step | " + " | ".join(a.replace("_", " ") for a, _, _ in REPLAY_ARMS) + " |",
            "|---|" + "---|" * len(REPLAY_ARMS)]
    for step in sorted({s["step"] for s in by["replay_step"]}):
        cells = []
        for arm, _, _ in REPLAY_ARMS:
            st = [s for s in by["replay_step"] if s["arm"] == arm and s["step"] == step]
            cells.append(f"{sum(s['identical'] for s in st)} of {len(st)}" if st else "none")
        out.append(f"| {step} | " + " | ".join(cells) + " |")
    ctl_arms = [a for a, _, c in REPLAY_ARMS if c is not None]
    plain = [s for s in rp if s["arm"] not in ctl_arms]
    if plain:
        out += ["", "Steps served per recording by the replays with no control. These counts never fail the run; "
                "only the replays with the control are checked for it (replay_served).", ""]
        out += [f"- {s['arm'].replace('_', ' ')}, recording {s['rec']}: served {s['steps']} of {s['reference_steps']} steps."
                for s in plain]
    aligned = clock_alignment_rows(rp)
    if aligned:
        out += ["", "## Clock alignment in the replays with full control", "",
                "The library answers clock reads in the order the process made them when recorded, whichever part of "
                "the application reads. A runtime timer that runs on real time changes how many reads a session makes, "
                "so a replay can make more reads than its recording (past the end, answered with the time zero) or "
                "fewer (recorded reads left unused); either way the reads after the first one out of line get answers "
                "recorded for other reads. A replay is out of line when it has either. The responses compared above "
                f"and the checks replay_served and, with a database, state_matches_golden judge whether that mattered; more than {CLOCK_PAST_END_BOUND} reads past the end fail "
                "replay_controlled. Replays the library wrote no counts for are left out; they fail that check.", "",
                "| arm | replays out of line | clock reads past the end | recorded clock reads left unused |",
                "|---|---|---|---|"] + aligned
    out += ["", "## Clock and random control in the replays", "",
            "Counts of the preload library, summed over the replays of the arm. Wall clock reads answered from the "
            "recording, from the real clock, or after the recording ran out (which answer the time zero); random bytes "
            "likewise.", "",
            "| arm | wall reads | replayed | real | after the end | random calls | bytes replayed | bytes real | "
            "bytes after the end | opens of the random devices |", "|---|---|---|---|---|---|---|---|---|---|"]
    for arm in ctl_arms:
        a = [s for s in rp if s["arm"] == arm]
        if a:
            out.append(f"| {arm.replace('_', ' ')} | " + " | ".join(str(sum(s.get(k, 0) for s in a)) for k in (
                "wall_reads", "wall_replayed", "wall_real", "wall_exhausted", "random_calls", "random_replayed",
                "random_real", "random_exhausted", "random_dev_opens")) + " |")
    out += [""] + canary_lines(rp) + [""]
    past_end = canary_past_end_lines(rp)
    if past_end:
        out += ["A canary leaves one source real, which changes the application's path and with it the number of "
                "reads of the other source. Its reads of that source past the recording's end are counted in these "
                "lines and fail no check. No figure from a canary is a figure of a controlled replay.", ""] + past_end + [""]
    nodb = [s for s in rp if s["arm"].startswith("no_db")]
    if nodb:
        out += ["## The stand-in", "", "Summed over the replays with no database.", "",
                "| arm | connections | connections without a recorded one | messages from the application as recorded | "
                "differing | past the recorded connection's end | messages sent |", "|---|---|---|---|---|---|---|"]
        for arm in ("no_db", "no_db_ctl"):
            a = [s for s in nodb if s["arm"] == arm]
            if a:
                out.append(f"| {arm.replace('_', ' ')} | " + " | ".join(str(sum(s.get('standin_' + k, 0) for s in a)) for k in (
                    "connections", "connections_unmatched", "client_identical", "client_differing", "client_beyond",
                    "server_sent")) + " |")
        out.append("")
    return "\n".join(out + _checks(checks)) + "\n"


def summary_d(samples, checks, mode):
    by = collections.defaultdict(list)
    for s in samples:
        by[s["kind"]].append(s)
    out = _head("Stage D", mode, checks)
    out += ["Pages are named by the letter of their step: A is the login page, the others the session's pages, each "
            "reached after logging in. Modes are slice four's browser modes.", ""]
    out += _fresh(by)
    out += ["## Pages and recordings", "",
            "A page with a target is checked at each visit for reaching it signed in: by its URL and, when its target "
            "showed no password field at the end of discovery's visit, by having none at the visit's end either; by its "
            "URL only when the target showed one. A signed-out view that keeps the target's URL and shows no password "
            "field passes either check (see the README).", "",
            "| page | logged in | password fields at the target, discovered | checked by | off its target, live | "
            "text characters, live | visits recorded | distinct orders | chosen for the long runs | "
            "visits of class none / R / X / R+X |",
            "|---|---|---|---|---|---|---|---|---|---|"]
    recs = {s["page"]: s for s in by["recordings"]}
    for p in by["page"]:
        r = recs.get(p["page"], {})
        off = {1: "yes", 0: "no"}.get(_known_count(p.get("off_target")), "unknown")
        out.append(f"| {p['page']} | {'yes' if p['logged_in'] else 'no'} | {_fields_found(p)} | {_landing_check(p)} | "
                   f"{off} | {p['body_chars']} | {r.get('visits', 0)} | {r.get('orders', 0)} | {r.get('chosen', 0)} | "
                   + " / ".join(str(r.get("class_" + c.replace("+", "_"), 0)) for c in CLASSES) + " |")
    tr = by["tryout"][-1] if by["tryout"] else None
    if tr:
        out += ["", "## Tryout", "",
                f"Cells tried: {tr['cells']}; tried twice: {tr['tried_twice']}; verdicts: "
                + ", ".join(f"{v} {tr['verdict_' + v]}" for v in VERDICTS)
                + f". Left out of the long runs: {tr['left_out']}; cells that stop the run: {tr['stops']}. Tries by kind: "
                + ", ".join(f"{k} {tr['tries_' + k]}" for k in RUN_KINDS) + f", other {tr['tries_other']}.", ""]
    cells = by["cell"]
    if cells:
        out += ["## Long runs", "",
                "Each signal cell is: runs identical to the first run / size of the largest group of identical runs / "
                "number of distinct outcomes; a failed run is an outcome of its own. The recording is the one a replay "
                "mode answered from, with its class; live is a mode without replay.", "",
                "| page | mode | recording | runs (failed) | off its target | screenshot | serialised page | request order "
                "| console | all four |", "|---|---|---|---|---|---|---|---|---|---|"]
        for c in cells:
            sig = lambda s: f"{c[s + '_first']} / {c[s + '_largest']} / {c[s + '_distinct']}"  # noqa: E731
            rec = "live" if c["rec"] == "live" else f"{c['rec']} ({c['rec_class']})"
            out.append(f"| {c['page']} | {c['mode']} | {rec} | {c['runs']} ({c['failed']}) | {c.get('failed_off_target', -1)} | "
                       + " | ".join(sig(s) for s in SIGNALS) + " |")
        out.append("")
    out += _icon_table(by)
    return "\n".join(out + _checks(checks)) + "\n"


def _known_count(v):
    """A count from the samples, or None when it is missing or not a count (-1)."""
    return v if isinstance(v, int) and not isinstance(v, bool) and v >= 0 else None


def _fields_found(p):
    """The password fields discovery counted at a page's target: "no target" for a page without one, unknown when
    discovery did not count them."""
    n = _known_count(p.get("password_fields"))
    return "no target" if not p.get("logged_in") else "unknown" if n is None else str(n)


def _landing_check(p):
    """How a page's visits are checked for reaching their target signed in (README, "Reaching the target")."""
    n = _known_count(p.get("password_fields"))
    return ("none" if not p.get("logged_in") else "unknown" if n is None
            else "URL and password field" if n == 0 else "URL only")


def _icon_table(by):
    """Stage D's icon requests per tryout group and long cell (tryout_group, cell and
    icon_type samples); none when no run was counted."""
    rows = [("tryout", g, "all") for g in by["tryout_group"]] + [("long", c, c["rec"]) for c in by["cell"]]
    rows = [r for r in rows if r[1].get("icon_runs", 0) > 0]
    if not rows:
        return []
    types = collections.defaultdict(list)
    for s in by["icon_type"]:
        types[(s["set"], s["page"], s["mode"], s["rec"], s["matched"])].append(f"{s['type']}: {s['requests']}")
    out = ["## Icon requests", "",
           "The browser's own icon requests stage D answered outside the recorded order, per tryout group (both sets) and "
           "long cell: the runs counted, the icon requests answered in all, the runs with one, the most in one run, the "
           "answers that could not be given, and by resource type number (the list in stage D's browser script, from 1) "
           "the requests answered as icons and those at a recorded icon's method and address passed on to the replay.", "",
           "| runs | page | mode | recording | runs counted | answered | runs with one | most in a run | answers failed | "
           "answered by type | passed on by type |", "|---|---|---|---|---|---|---|---|---|---|---|"]
    for set_, s, rec in rows:
        by_type = lambda m: ", ".join(types.get((set_, s["page"], s["mode"], rec, m), [])) or "none"  # noqa: E731
        out.append(f"| {set_} | {s['page']} | {s['mode']} | {rec} | {s['icon_runs']} | {s['icon_answered']} | "
                   f"{s['icon_with']} | {s['icon_max']} | {s['icon_fulfil_failed']} | {by_type(1)} | {by_type(0)} |")
    return out + [""]


class Stopped(BaseException):
    """A stop signal: unwinds the run so that its cleanup (helpers ended, the stage D
    config removed) and stage A's stop of the server and database run."""


def stop_on_signals():
    """TERM, INT and HUP end the run through its cleanup instead of killing it there and
    then. Only the first is raised; a second during the cleanup is ignored, so that the
    cleanup finishes (systemd's final KILL still ends a cleanup that hangs)."""
    def handler(signum, _frame):
        if not handler.raised:
            handler.raised = True
            raise Stopped(signum)
    handler.raised = False
    for sig in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
        signal.signal(sig, handler)


def main(argv):
    stages = {"stage-c": StageC, "stage-d": StageD}
    if len(argv) == 5 and argv[1] in stages and argv[3] in CD_MODES:
        stop_on_signals()
        try:
            prof = mf.Profile(argv[2])
            mf.open_run(prof, argv[4])
            return stages[argv[1]](prof, argv[3], argv[4]).run()
        except Stopped as e:
            return 128 + e.args[0]
    print(__doc__, file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv))
