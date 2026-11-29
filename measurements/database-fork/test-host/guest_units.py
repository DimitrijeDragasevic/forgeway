"""Proofs of guest code that need no VM: python3 test-host/guest_units.py GUEST_DIR.
The clock-step handling (bench.py's clocked, common.py's ClockWatch), the disk reading (common.py's alloc_reading),
the room checks and timings of a unit (bench.py), the summary (summarize.py), the guest-system record (sysguard.py)
and Neon's check of its stack's containers (neon.py).
Imports bench.py with a stand-in for psycopg; no server, disk or clock is touched."""
import collections
import contextlib
import csv
import datetime
import io
import os
import subprocess
import sys
import tempfile
import threading
import time
import re
import types

sys.modules["psycopg"] = types.ModuleType("psycopg")
sys.path.insert(0, sys.argv[1])
import bench            # noqa: E402
import common as C      # noqa: E402
import summarize        # noqa: E402

d = tempfile.mkdtemp()
ok = True


def report(name, good, detail=""):
    global ok
    print(f"{'ok  ' if good else 'MISS'} {name}{'' if good else ': ' + str(detail)}")
    ok &= good


# ---- Bench.clocked: which units are repeated, and how their rows are kept
b = bench.Bench.__new__(bench.Bench)
b.subject = "t"
b.rec = C.Rec(f"{d}/raw.csv", "t", False, f"{d}/e")


class PlannedClock:
    """between() answers the planned list of steps, one entry per attempt."""
    def __init__(self, plan):
        self.plan, self.unit = list(plan), "-"

    def sample(self):
        pass

    def between(self, a, z):
        return self.plan.pop(0)


def unit(fail):
    b.span = (0, 1)
    b.rec("dump", "loaded", 1, "failed" if fail else "time_to_answer_ms", 5, "ms")


STEP = [(0, 1, 150_000_000)]
cases = [   # name, steps per attempt, repeated only on a failure, the unit fails, rows (experiment, metric)
    ("a unit with no clock step runs once", [[]], False, False, [("loaded", "time_to_answer_ms")]),
    ("a step inside a loaded unit repeats it once and keeps the first attempt with its step", [STEP, []], False, False,
     [("loaded_repeated", "time_to_answer_ms"), ("loaded_repeated", "clock_step_us"), ("loaded", "time_to_answer_ms")]),
    ("a step in both attempts fails the unit", [STEP, STEP], False, False,
     [("loaded_repeated", "time_to_answer_ms"), ("loaded_repeated", "clock_step_us"), ("loaded", "time_to_answer_ms"),
      ("clock", "failed")]),
    ("a Neon unit that did not fail is kept despite a step", [STEP], True, False, [("loaded", "time_to_answer_ms")]),
    ("a Neon unit that failed with a step inside it is repeated once", [STEP, []], True, True,
     [("loaded_repeated", "failed"), ("loaded_repeated", "clock_step_us"), ("loaded", "failed")]),
    ("a Neon unit that failed with no step stays failed", [[]], True, True, [("loaded", "failed")]),
]
for name, plan, on_failure, fail, want in cases:
    with open(f"{d}/raw.csv", "w") as f:
        f.write(",".join(C.Rec.FIELDS) + "\n")
    b.clock = PlannedClock(plan)
    b.clocked("dump", "loaded", 1, lambda: unit(fail), only_on_failure=on_failure)
    got = [(r["experiment"], r["metric"]) for r in csv.DictReader(open(f"{d}/raw.csv"))]
    report(name, got == want, got)


def fresh():
    with open(f"{d}/raw.csv", "w") as f:
        f.write(",".join(C.Rec.FIELDS) + "\n")


def got_rows():
    return [(r["experiment"], r["metric"]) for r in csv.DictReader(open(f"{d}/raw.csv"))]


class Boom(Exception):
    pass


def raising(times):
    """A unit that records an answer, then raises in its first `times` attempts."""
    calls = []
    def fn():
        calls.append(1)
        b.rec("dump", "loaded", 1, "time_to_answer_ms", 5, "ms")
        if len(calls) <= times:
            raise Boom("lost the connection")
    return fn


ex_cases = [   # name, steps per attempt, attempts that raise, only on failure, raises in the end, cleanups, rows
    ("an exception with a clock step inside the unit repeats it once, both attempts kept", [STEP, []], 1, False, False, 1,
     [("loaded_repeated", "time_to_answer_ms"), ("loaded_repeated", "stopped"), ("loaded_repeated", "clock_step_us"),
      ("loaded", "time_to_answer_ms")]),
    ("an exception with a step in a unit repeated only on a failure (Neon idle) repeats it too", [STEP, []], 1, True, False, 1,
     [("loaded_repeated", "time_to_answer_ms"), ("loaded_repeated", "stopped"), ("loaded_repeated", "clock_step_us"),
      ("loaded", "time_to_answer_ms")]),
    ("an exception with no clock step stops the run, its rows kept", [[]], 1, False, True, 0, [("loaded", "time_to_answer_ms")]),
    ("an exception in the second attempt stops the run", [STEP, STEP], 2, False, True, 1,
     [("loaded_repeated", "time_to_answer_ms"), ("loaded_repeated", "stopped"), ("loaded_repeated", "clock_step_us"),
      ("loaded", "time_to_answer_ms")]),
]
for name, plan, times, on_failure, raises, n_clean, want in ex_cases:
    fresh()
    b.clock = PlannedClock(plan)
    cleaned = []
    try:
        b.clocked("dump", "loaded", 1, raising(times), only_on_failure=on_failure, cleanup=lambda: cleaned.append(1))
        raised = False
    except Boom:
        raised = True
    got = got_rows()
    report(name, got == want and raised == raises and len(cleaned) == n_clean, (got, raised, cleaned))
stopped = [r for r in csv.DictReader(open(f"{d}/raw.csv")) if r["metric"] == "stopped"]
report("the stopped row of a repeated attempt names the exception", stopped and "Boom" in stopped[0]["note"], stopped)

import neon   # noqa: E402

for name, make, repeats in (
        ("the harness's own Stop is never repeated for a clock step: it stops the run",
         lambda: C.Stop("the allocation moved"), False),
        ("the harness's own Fatal check is never repeated for a clock step: it stops the run",
         lambda: C.Fatal("server did not start"), False),
        ("a storage API's error answer (neon.HTTPFail) with a step inside the unit is repeated",
         lambda: neon.HTTPFail(503, "timeline create: HTTP 503"), True)):
    fresh()
    b.clock = PlannedClock([STEP, []])
    cleaned, calls = [], []
    def fn():
        calls.append(1)
        b.rec("dump", "loaded", 1, "time_to_answer_ms", 5, "ms")
        if len(calls) == 1:
            raise make()
    try:
        b.clocked("dump", "loaded", 1, fn, cleanup=lambda: cleaned.append(1))
        raised = False
    except C.Fatal:
        raised = True
    got = got_rows()
    want = ([("loaded_repeated", "time_to_answer_ms"), ("loaded_repeated", "stopped"), ("loaded_repeated", "clock_step_us"),
             ("loaded", "time_to_answer_ms")] if repeats else [("loaded", "time_to_answer_ms")])
    report(name, got == want and raised != repeats and len(cleaned) == int(repeats) and len(calls) == 1 + int(repeats),
           (got, raised, cleaned, calls))


class Steered(C.ClockWatch):
    """A real watcher whose offset the test sets, and whose own thread never samples within the test (PERIOD_S),
    so that only the samples clocked takes can see a step."""
    PERIOD_S, off = 3600, 0

    @classmethod
    def offset(cls):
        return cls.off, C.mono_ns()


def step_then(raise_it):
    def fn():
        b.span = None
        b.rec("dump", "loaded", 1, "time_to_answer_ms", 5, "ms")
        Steered.off += 150_000_000      # a 150 ms step, then at once the end of the unit
        if raise_it:
            raise Boom("a wall-clock deadline cut short")
    return fn


for name, raise_it in (("a clock step just before the exception that ends a unit is seen, and the unit repeated", True),
                       ("a clock step just before a unit returns is seen, and the unit repeated", False)):
    fresh()
    Steered.off = 0
    w = Steered(f"{d}/clock-steered.csv")
    w.sample()                            # the watcher's sample before the unit
    b.clock = w
    fns = [step_then(raise_it), lambda: b.rec("dump", "loaded", 1, "time_to_answer_ms", 5, "ms")]
    try:
        b.clocked("dump", "loaded", 1, lambda: fns.pop(0)(), cleanup=lambda: None)
        raised = False
    except Boom:
        raised = True
    w.close()
    got = got_rows()
    report(name, not raised and ("loaded_repeated", "clock_step_us") in got and got[-1] == ("loaded", "time_to_answer_ms"),
           (raised, got, w.steps))


# ---- common.alloc_reading: a write during the walks, removed files still open, the split of a reading
# The stand-ins answer at the commands (sudo find for held_deleted, sudo ... heldwal.py for the count), so that these
# proofs run unchanged against earlier guest code and fail there on what it does.
HELD_BYTES = 16 << 20      # one removed WAL segment still open, all of its extents its own
TITLES = {"background writer": "postgres: background writer ", "backend": "postgres: postgres bench 127.0.0.1(5432) idle"}


class Disk:
    """A data disk whose allocation (btrfs filesystem df) shows a write only after a sync, while the walks
    (compsize) see it at once, as btrfs does with delayed allocation and delayed references.
    held: what each find for removed files still open answers, call by call (a list of (holder, path relative to
    MNT, fd path), or a finished command such as a failed find), then held_forever on every later call. A removed
    file still open is allocated (held_bytes) and no walk sees it. counts: what each run of the count helper answers,
    call by call (bytes; a finished command; an exception it raises; or a function, called, whose result is used),
    then held_bytes; with the bytes the helper reports shape: the extents they are, the files' extents, shared ones
    included, and the files (one extent of one file by default)."""
    def __init__(self, write_on_walk=0, held=(), always_moving=False, held_forever=(), held_bytes=0, counts=(),
                 shape=(1, 1, 1)):
        self.alloc, self.files, self.pending = 3_000_000 + held_bytes, 3_000_000, 0
        self.write_on_walk, self.held, self.always_moving = write_on_walk, list(held), always_moving
        self.held_forever, self.held_bytes, self.counts, self.counted = list(held_forever), held_bytes, list(counts), []
        self.syncs, self.sleeps, self.logs, self.now, self.reads, self.titles = 0, [], [], 0.0, 0, {}
        self.shape = shape

    def btrfs_alloc(self):
        self.reads += 1
        if self.always_moving:
            self.alloc += 4096
        return self.alloc, 1_000_000

    def fs_sync(self):
        self.syncs += 1
        self.alloc, self.pending = self.alloc + self.pending, 0

    def compsize_bytes(self, paths):
        if paths == [C.MNT]:
            if self.write_on_walk:
                self.files += self.write_on_walk
                self.pending += self.write_on_walk
                self.write_on_walk = 0
            return self.files
        return 200_000 if paths[0].endswith(C.XACT_DIRS) else 1_000_000

    def sudo(self, *args, check=True, timeout=None):
        if args[0] == "find":
            a = self.held.pop(0) if self.held else list(self.held_forever)
            if not isinstance(a, list):
                return a
            for holder, _, fd in a:
                self.titles[fd.split("/")[2]] = TITLES[holder]
            return done("".join(f"{fd}\t{C.MNT}/{path} (deleted)\n" for _, path, fd in a))
        if "python3" in args:
            fds = list(args[args.index("python3") + 2:])
            self.counted.append((fds, self.syncs, args[:args.index("python3")], timeout))
            c = self.counts.pop(0) if self.counts else self.held_bytes
            c = c() if callable(c) else c
            if isinstance(c, Exception):
                raise c
            return done(" ".join(map(str, (c,) + self.shape)) + "\n") if isinstance(c, int) else c
        raise AssertionError(f"unexpected command {args[0]}")

    def sleep(self, s):
        self.sleeps.append(s)
        self.now += s


def done(stdout="", returncode=0, stderr=""):
    return types.SimpleNamespace(stdout=stdout, returncode=returncode, stderr=stderr)


src = tempfile.mkdtemp()
for e in ("base", "pg_wal", "global") + C.XACT_DIRS:
    os.mkdir(os.path.join(src, e))
saved = {k: getattr(C, k) for k in ("settle_disk", "fs_sync", "btrfs_alloc", "compsize_bytes", "wal_bytes",
                                    "sudo", "proc_title", "time", "log", "maintenance_state")}
LIVE = [os.path.join(C.MNT, "src")]     # the live clusters' data directories, as alloc_reading is given them
IDLE = {"autovacuum_on": False, "workers": 0, "vacuums": 0, "analyzes": 0}


def busy(**k):
    return dict(IDLE, **k)


def reading(disk, servers=(), states=(), **limits):
    """states: what maintenance_state answers, call by call (IDLE once the list is used up)."""
    for k in ("btrfs_alloc", "fs_sync", "compsize_bytes", "sudo"):
        setattr(C, k, getattr(disk, k))
    C.proc_title = lambda pid: disk.titles.get(pid, "")
    C.settle_disk, C.wal_bytes, C.log = (lambda s: None), (lambda dd: 100_000), disk.logs.append
    states = list(states)
    C.maintenance_state = lambda s: states.pop(0) if states else IDLE
    C.time = types.SimpleNamespace(monotonic=lambda: disk.now, sleep=disk.sleep)
    old = {k: getattr(C, k) for k in limits}
    for k, v in limits.items():
        setattr(C, k, v)
    try:
        return C.alloc_reading(list(servers), LIVE, src)
    except C.Stop as e:
        return e
    except Exception as e:      # earlier guest code may lack what a proof relies on: a failed proof, not a crash
        return e
    finally:
        for k, v in old.items():
            setattr(C, k, v)


def accepted_at_2(r, disk, held, why, data=2_900_000):
    """The reading was taken again once, for why, and the second try was accepted with held bytes counted."""
    return (isinstance(r, dict) and r.get("held_wal") == held and r["data"] == data and r["unacc"] == 0
            and disk.sleeps == [C.READ_PAUSE_S] and why in disk.logs[0] and "accepted at try 2" in disk.logs[-1])


disk = Disk()
r = reading(disk)
report("a reading splits the data allocation into its parts, WAL out, every part where it is; with nothing held the "
       "count helper is not run",
       r == {"data": 2_900_000, "meta": 1_000_000, "unacc": 0, "src_xact": 200_000, "src_other": 1_000_000,
             "elsewhere": 1_700_000, "held_wal": 0, "held_segments": 0, "held_extents": 0, "held_meta_bound": 0}
       and not disk.logs and not disk.counted, (r, disk.logs))
disk = Disk(write_on_walk=8192)
r = reading(disk)
report("a write made while the walks ran is caught by the sync before the second allocation read, "
       "and the reading is taken again after the pause, which is logged",
       isinstance(r, dict) and r["unacc"] == 0 and r["data"] == 3_000_000 + 8192 - 100_000
       and disk.sleeps == [C.READ_PAUSE_S] and len(disk.logs) == 2 and "data +8192" in disk.logs[0]
       and "accepted at try 2" in disk.logs[1], (r, disk.sleeps, disk.logs))
disk = Disk(always_moving=True)
r = reading(disk)
report("an allocation that moves in every try stops the run after the last, with what moved",
       isinstance(r, C.Stop) and f"each of {C.READ_TRIES} tries" in str(r) and "data +" in str(r)
       and disk.sleeps == [C.READ_PAUSE_S] * (C.READ_TRIES - 1) and len(disk.logs) == C.READ_TRIES, (r, disk.sleeps))
seg = "src/pg_wal/000000010000000000000003"
rel = "forks/f_dump_loaded_1/base/16384/16397"
BGW = [("background writer", seg, "/proc/41/fd/7")]
disk = Disk(held=[[("backend", rel, "/proc/42/fd/9")]] * 3)
r = reading(disk)
report("a removed file that is not WAL still open is waited for, logged with its holder, and synced before the reading",
       isinstance(r, dict) and r["unacc"] == 0 and len(disk.sleeps) == 3 and disk.syncs == 2
       and len(disk.logs) == 1 and f"{rel} held by backend" in disk.logs[0], (r, disk.sleeps, disk.syncs, disk.logs))
for name, path in (("a removed file that is not WAL", rel),
                   ("a removed WAL segment of a cluster that is not live (not among the reading's data directories)",
                    "forks/f_snap_loaded_1/pg_wal/000000010000000000000003"),
                   ("a partial WAL segment", seg + ".partial"), ("a timeline history file", "src/pg_wal/00000002.history")):
    disk = Disk(held_forever=[("backend", path, "/proc/42/fd/9"), ("backend", path, "/proc/42/fd/11")])
    r = reading(disk, HELD_LIMIT_S=2)
    report(f"{name}, held past the limit by two fds, stops the run naming the file once with its holder",
           isinstance(r, C.Stop) and str(r).count(f"{path} held by backend") == 1 and "waited 2 s" in str(r)
           and not disk.counted, r)
# the background writer keeps the segment it last wrote WAL to open until it writes WAL into another, which an idle
# source may never do: at 18b566b the reading waited for it and stopped the run after HELD_LIMIT_S
disk = Disk(held_forever=BGW, held_bytes=HELD_BYTES)
r = reading(disk)
report("a removed WAL segment held open forever is counted as WAL, out of data and unacc, at once, with one log line "
       "naming its holder; counted after the reading's sync, as root under a time limit, then synced and checked "
       "again; its metadata bound comes with it",
       isinstance(r, dict) and r.get("held_wal") == HELD_BYTES and r["data"] == 2_900_000 and r["unacc"] == 0
       and r.get("held_segments") == 1 and r.get("held_extents") == 1 and r.get("held_meta_bound") == 49152
       and "within +-49152 bytes" in disk.logs[0]
       and r["elsewhere"] == 1_700_000 and not disk.sleeps and disk.syncs == 2
       and disk.counted == [(["/proc/41/fd/7"], 1, ("timeout", "120"), 150)]
       and len(disk.logs) == 1 and f"{seg} held by background writer" in disk.logs[0]
       and f"counted {HELD_BYTES} bytes" in disk.logs[0], (r, disk.sleeps, disk.counted, disk.logs))
# a snap fork's copy of the segment shares all of its extents: nothing of it counts, but closing it still frees the
# segment's items for every extent, so the reading records and logs the segment with a bound
disk = Disk(held_forever=BGW, counts=[0] * 2, shape=(0, 300, 1))
r = reading(disk)
report("a removed WAL segment held open whose extents a snapshot's copy all shares counts 0 bytes, yet is recorded "
       "with its extents and a metadata bound from them, and logged",
       isinstance(r, dict) and r.get("held_wal") == 0 and r["data"] == 2_900_000 and r.get("held_segments") == 1
       and r.get("held_extents") == 300 and r.get("held_meta_bound") == 114688 and len(disk.logs) == 1
       and f"{seg} held by background writer" in disk.logs[0] and "300 extents (0 of them only theirs)" in disk.logs[0]
       and "within +-114688 bytes" in disk.logs[0], (r, disk.logs))
disk = Disk(held_forever=BGW + [("backend", seg, "/proc/42/fd/3")], held_bytes=HELD_BYTES)
r = reading(disk)
report("one segment held by two processes is counted from both fds in one count and named once per holder",
       isinstance(r, dict) and r.get("held_wal") == HELD_BYTES and [c[0] for c in disk.counted] == [["/proc/42/fd/3", "/proc/41/fd/7"]]
       and disk.logs[0].count(seg) == 2, (r, disk.counted, disk.logs))
for name, answer, why in (
        ("its helper fails (its holder closed the file in between)", done("", 1, "ENOENT\n"), "counting them failed (ENOENT)"),
        ("its helper prints no figure", done(""), "counting them failed (exit 0)"),
        ("its helper is ended by its time limit", done("", 124), "counting them took longer than 120 s"),
        ("its helper does not end", subprocess.TimeoutExpired("sudo", 150), "counting them took longer than 120 s")):
    disk = Disk(held_forever=BGW, held_bytes=HELD_BYTES, counts=[answer])
    r = reading(disk)
    report(f"a count whose {name} takes the reading again, as a moved allocation does, and is never taken as 0",
           accepted_at_2(r, disk, HELD_BYTES, why), (r, disk.sleeps, disk.logs))
disk = Disk(held_forever=BGW, held_bytes=HELD_BYTES, counts=[done("", 1, "ENOENT\n")] * C.READ_TRIES)
r = reading(disk)
report("a count that fails in every try stops the run with why, and no reading is returned",
       isinstance(r, C.Stop) and "counting them failed (ENOENT)" in str(r) and len(disk.counted) == C.READ_TRIES, r)
disk = Disk(held=[[]], held_forever=BGW, held_bytes=HELD_BYTES)
r = reading(disk)
report("a WAL segment removed while a try was read (held at its end, not at its start) takes the reading again",
       accepted_at_2(r, disk, HELD_BYTES, "WAL segments still open changed") and len(disk.counted) == 1,
       (r, disk.sleeps, disk.logs))
disk = Disk(held=[BGW])
r = reading(disk)
report("a WAL segment closed while a try was read (held at its start, not at its end) takes the reading again",
       accepted_at_2(r, disk, 0, "WAL segments still open changed") and not disk.counted, (r, disk.sleeps, disk.logs))
# the count opens the fds anew: the holder may have closed the segment and opened a live file at the same fd number
disk = Disk(held=[BGW, BGW, []], held_forever=BGW, held_bytes=HELD_BYTES)
r = reading(disk)
report("held fds that changed while they were counted take the reading again",
       accepted_at_2(r, disk, HELD_BYTES, "changed while they were counted") and len(disk.counted) == 2,
       (r, disk.sleeps, disk.logs))
disk = Disk(held_forever=BGW, held_bytes=HELD_BYTES)
def write_8k():
    disk.pending, disk.files = disk.pending + 8192, disk.files + 8192
    return HELD_BYTES
disk.counts = [write_8k]
r = reading(disk)
report("a write while they were counted (it can end another file's share of a held extent) takes the reading again",
       accepted_at_2(r, disk, HELD_BYTES, "moved while the removed WAL segments still open were counted: data +8192",
                     data=2_900_000 + 8192), (r, disk.sleeps, disk.logs))
GONE = "find: '/proc/77/fd': No such file or directory\n"
disk = Disk(held=[done("", 1, GONE)] * 2, held_forever=BGW, held_bytes=HELD_BYTES)
r = reading(disk)
report("a find that only saw a process end while it walked /proc is a listing, not a failure",
       isinstance(r, dict) and r.get("held_wal") == 0 and not disk.sleeps, (r, disk.logs))
for name, answer in (("finds an error other than a process that ended", done("", 1, GONE + "find: '/proc': Input/output error\n")),
                     ("exits 1 with no error printed", done("", 1)),
                     ("cannot run as root", done("", 1, "sudo: a password is required\n"))):
    disk = Disk(held=[answer], held_forever=BGW, held_bytes=HELD_BYTES)
    r = reading(disk)
    report(f"a listing of the removed files still open that {name} takes the reading again, never as nothing held",
           accepted_at_2(r, disk, HELD_BYTES, "listing them failed"), (r, disk.sleeps, disk.logs))
disk = Disk(held=[done("", 2, "find: unknown predicate\n")] * C.READ_TRIES)
r = reading(disk)
report("a listing that fails in every try stops the run", isinstance(r, C.Stop) and "listing them failed" in str(r), r)

bound = getattr(C, "held_meta_bound", None)
try:
    got = [bound(*a) for a in ((0, 0, 0), (0, 0, 1), (0, 300, 1), (8192, 1, 1), (16 << 20, 1, 1),
                               (16 << 20, 2048, 1))]
except TypeError as e:      # earlier guest code: a bound from the counted bytes and extents only
    got = e
report("the metadata bound of a reading that holds WAL segments is the nodes the items of all their extents, shared "
       "ones included, and the counted bytes' checksums fill, plus one node: at least a node whenever one is held, "
       "also with nothing counted; 0 with none held",
       got == [0, 16384, 114688, 32768, 49152, 688128], got)

# ---- common.check_maintenance: no reading while background maintenance could write (README.md, Background maintenance)
report("clusters with autovacuum off and no maintenance running let a reading run",
       C.maintenance_problems([("source", IDLE), ("fork", IDLE)]) == [])
for key, n, words in (("autovacuum_on", True, "1 with autovacuum on"), ("workers", 3, "3 autovacuum workers"),
                      ("vacuums", 2, "2 VACUUM running"), ("analyzes", 1, "1 ANALYZE running")):
    p = C.maintenance_problems([("source", IDLE), ("fork", busy(**{key: n}))])
    report(f"maintenance found ({key}) is named by the cluster's role and its count only", p == [f"fork (1 cluster): {words}"], p)
p = C.maintenance_problems([("fork", busy(workers=1)), ("fork", busy(workers=2, autovacuum_on=True)), ("source", IDLE)])
report("the counts of clusters with one role are summed",
       p == ["fork (2 clusters): 1 with autovacuum on, 3 autovacuum workers"], p)
SRC = [types.SimpleNamespace(role="source")]
disk = Disk()
r = reading(disk, SRC, [busy(workers=3, vacuums=3)])
report("a reading does not start while maintenance runs, and the stop says where and how much",
       isinstance(r, C.Stop) and disk.reads == 0 and "before it started: source (1 cluster): 3 autovacuum workers, "
       "3 VACUUM running" in str(r), (r, disk.reads))
disk = Disk()
r = reading(disk, SRC, [busy(autovacuum_on=True)])
report("autovacuum on stops a reading even with no worker running yet",
       isinstance(r, C.Stop) and disk.reads == 0 and "source (1 cluster): 1 with autovacuum on" in str(r), r)
disk = Disk()
r = reading(disk, SRC, [IDLE, IDLE, busy(analyzes=1)])
report("maintenance that started while a try was read stops the run even when the allocation did not move",
       isinstance(r, C.Stop) and disk.reads == 2 and "during try 1" in str(r), (r, disk.reads))
disk = Disk(always_moving=True)
r = reading(disk, SRC, [IDLE, IDLE, IDLE, busy(workers=1)])
report("maintenance found before a further try stops the run before that try reads the disk",
       isinstance(r, C.Stop) and disk.reads == 2 and "before try 2" in str(r), (r, disk.reads))
disk = Disk()
r = reading(disk, SRC + [types.SimpleNamespace(role="fork")])
report("with no maintenance in any live cluster the reading is taken as before",
       isinstance(r, dict) and r["data"] == 2_900_000 and disk.reads == 2 and not disk.logs, (r, disk.logs))
for k, v in saved.items():
    setattr(C, k, v)

finds = ("/proc/41/fd/7\t/mnt/data/src/pg_wal/000000010000000000000003 (deleted)\n"
         "/proc/42/fd/9\t/mnt/data/forks/f_dump_loaded_1/base/16384/16397 (deleted)\n"
         "/proc/42/fd/11\t/mnt/data/forks/f_dump_loaded_1/base/16384/16397 (deleted)\n")
saved_sudo, saved_title = C.sudo, C.proc_title
C.sudo = lambda *a, **k: done(finds)
C.proc_title = {"41": TITLES["background writer"], "42": TITLES["backend"]}.get
got = C.held_deleted()
C.sudo, C.proc_title = saved_sudo, saved_title
report("removed files still open are named by their path on the data disk, their holder and each fd that holds them",
       got == [("backend", rel, "/proc/42/fd/11"), ("backend", rel, "/proc/42/fd/9"),
               ("background writer", seg, "/proc/41/fd/7")], got)

# ---- heldwal.py: what it counts, and what it refuses to count (its btrfs ioctls stand in; the VM step runs them)
try:
    import heldwal as H     # noqa: E402
except ImportError as e:
    H = None
    report("heldwal.py counts what closing removed files would free", False, e)
if H is not None:
    def count(paths, ext, refs, target=" (deleted)"):
        """freed_bytes with extents ext [(bytenr, bytes)] for every file and refs {bytenr: {(root, ino)}}; OWN
        stands for the held file's own identity."""
        saved_h = H.root_of, H.extents, H.refs, H.fd_target
        H.root_of = lambda fd: 5
        H.extents = lambda fd, ino: list(ext)
        H.refs = lambda fd, b: {(5, os.fstat(fd).st_ino) if x == "OWN" else x for x in refs[b]}
        H.fd_target = lambda fd: "/mnt/data/src/pg_wal/000000010000000000000003" + target
        try:
            return H.freed_bytes(paths)
        except H.Failed as e:
            return f"failed: {e}"
        finally:
            H.root_of, H.extents, H.refs, H.fd_target = saved_h
    f = tempfile.NamedTemporaryFile(dir=d, delete=False)
    f.write(b"x")
    f.flush()
    ino = os.fstat(f.fileno()).st_ino
    linked = count([f.name], [(4096, 8 << 20)], {4096: {"OWN"}})
    os.unlink(f.name)
    fd_path = f"/dev/fd/{f.fileno()}"       # opens the removed file again, as /proc/PID/fd/N does on the guest
    E2 = [(4096, 8 << 20), (12 << 20, 4 << 20)]       # (bytenr, its on-disk bytes)
    got = [count([fd_path], E2, {4096: {"OWN"}, 12 << 20: {"OWN", (6, ino)}}),
           count([fd_path, fd_path], E2, {4096: {"OWN"}, 12 << 20: {"OWN"}}),
           count([fd_path], E2, {4096: {"OWN"}, 12 << 20: set()}),
           count([fd_path], E2, {4096: {"OWN"}, 12 << 20: {(6, ino)}}),
           count([fd_path], E2, {4096: {"OWN"}, 12 << 20: {"OWN"}}, target="")]
    g = tempfile.NamedTemporaryFile(dir=d, delete=False)
    os.unlink(g.name)
    both = {(5, ino), (5, os.fstat(g.fileno()).st_ino)}
    # two removed files sharing both extents (a segment and a snapshot's copy of it, both held)
    got.append(count([fd_path, f"/dev/fd/{g.fileno()}"], E2, {4096: both, 12 << 20: both}))
    g.close()
    f.close()
    report("the count takes each extent whose references are all the held files' once, whole, however many fds hold "
           "it; leaves out one another file shares; reports every extent of each file once per file, shared ones "
           "included, and the files; fails on an extent with no reference to its file, and on an fd that names a "
           "file with a link or no longer a removed one",
           linked == "failed: a given fd no longer names a removed file"
           and got == [(8 << 20, 1, 2, 1), (12 << 20, 2, 2, 1),
                       "failed: an extent of a held file has no reference to that file",
                       "failed: an extent of a held file has no reference to that file",
                       "failed: a given fd no longer names a removed file", (12 << 20, 2, 4, 2)], (linked, got))


# ---- bench.py: room on the root disk, the minimum load before a fork, the write test's count, idle readings
b.logs, b.p = d, {"ramp_s": 10, "write_s": 30, "dirty_s": 5}
saved_free = bench.root_free
bench.root_free = lambda p: bench.ROOT_RESERVE + 60 * bench.LOG_RATE_MAX - 1
saved_pgbin, C.pgbin = C.pgbin, (lambda name: "/nonexistent/" + name)   # never starts a load
try:
    b.start_load(60, {}, f"{d}/pgl")
    report("a load whose log does not fit on the root disk stops the run with the room it had", False, "not stopped")
except C.Stop as e:
    report("a load whose log does not fit on the root disk stops the run with the room it had",
           "below the" in str(e) and str(bench.ROOT_RESERVE + 60 * bench.LOG_RATE_MAX - 1) in str(e), e)
except OSError as e:
    report("a load whose log does not fit on the root disk stops the run with the room it had", False, e)
C.pgbin = saved_pgbin
bench.root_free = lambda p: bench.ROOT_RESERVE + 60 * bench.LOG_RATE_MAX
try:
    b.root_room(60)
    report("a load whose log fits on the root disk starts", True)
except C.Stop as e:
    report("a load whose log fits on the root disk starts", False, e)
bench.root_free = saved_free
report("the fork comes after the ramp and at least 6 s of load, or 1.5 idle medians when longer",
       b.load_wait(0.1) == 16 and b.load_wait(10) == 25, (b.load_wait(0.1), b.load_wait(10)))

fresh()
saved_pgbench = C.pgbench
C.pgbench = lambda t, args, logfile, timeout=None: ("401.5", "tps = 401.5 (without initial connection time)\n"
                                                    "number of transactions actually processed: 12045\n")
target = types.SimpleNamespace(server=types.SimpleNamespace(lsn=lambda: 0))
b.write_test(target, "dump", "idle_ckpt", 1)
C.pgbench = saved_pgbench
xr = [r for r in csv.DictReader(open(f"{d}/raw.csv")) if r["metric"] == "write_xacts"]
report("the write test records its number of transactions", [r["value"] for r in xr] == ["12045"], xr)

fresh()
saved_reading = C.alloc_reading
C.alloc_reading = lambda servers, datadirs, src_dir=None: {"data": 1, "meta": 1, "held_wal": HELD_BYTES if src_dir else 0,
                                                           "held_segments": 1 if src_dir else 0,
                                                           "held_extents": 2 if src_dir else 0,
                                                           "held_meta_bound": 49152 if src_dir else 0}
b.driver, b.forks, b.src, b.src_dir = None, [], None, "/mnt/data/src"
try:
    bench.Bench.reading(b, "snap", "idle_ckpt", 2, "u0", full=True)
    bench.Bench.reading(b, "snap", "series_fan", 1, "with 3 forks", k=3)
    hr = [(r["method"], r["experiment"], r["rep"], r["k"], r["metric"], r["value"]) for r in csv.DictReader(open(f"{d}/raw.csv"))]
except TypeError as e:      # earlier guest code: a reading knew no unit to record under
    hr = e
finally:
    C.alloc_reading = saved_reading
report("every reading records the removed WAL segments still open it found, their extents, the bytes it counted and "
       "its metadata bound, 0 included, under its unit (and fork count in a series)",
       hr == [("snap", "idle_ckpt", "2", "", "held_wal_segments", "1"), ("snap", "idle_ckpt", "2", "", "held_wal_extents", "2"),
              ("snap", "idle_ckpt", "2", "", "held_wal_bytes", str(HELD_BYTES)),
              ("snap", "idle_ckpt", "2", "", "held_wal_meta_bound_bytes", "49152"),
              ("snap", "series_fan", "1", "3", "held_wal_segments", "0"), ("snap", "series_fan", "1", "3", "held_wal_extents", "0"),
              ("snap", "series_fan", "1", "3", "held_wal_bytes", "0"),
              ("snap", "series_fan", "1", "3", "held_wal_meta_bound_bytes", "0")], hr)
fresh()
try:
    bench.Bench.rec_alloc(b, "snap", "idle_ckpt", 1, "at_fork", {"data": 0, "meta": 0, "held_meta_bound": 32768},
                          {"data": 8192, "meta": 16384, "held_meta_bound": 49152})
    bench.Bench.rec_alloc(b, "snap", "idle_ckpt", 1, "after_writes", {"data": 0, "meta": 0, "held_meta_bound": 0},
                          {"data": 8192, "meta": 16384, "held_meta_bound": 0})
    fr = [(r["metric"], r["value"]) for r in csv.DictReader(open(f"{d}/raw.csv"))]
except KeyError as e:
    fr = e
report("every metadata figure records its bound, the sum of its two readings' bounds, 0 included",
       fr == [("alloc_data_at_fork_bytes", "8192"), ("alloc_meta_at_fork_bytes", "16384"),
              ("held_wal_meta_bound_at_fork_bytes", "81920"),
              ("alloc_data_after_writes_bytes", "8192"), ("alloc_meta_after_writes_bytes", "16384"),
              ("held_wal_meta_bound_after_writes_bytes", "0")], fr)


class Stopped(Exception):
    pass


for cond in ("ckpt", "dirty", "pristine"):
    fresh()
    taken = []
    b.prep, b.src, b.srcT = (lambda scan=True: None), None, None
    b.reading = lambda *a, full=False, **k: taken.append(full) or {"data": 0, "meta": 0, "unacc": 0}
    b.rec_alloc = b.rec_unacc = lambda *a, **k: None
    def stop(*a, **k):
        raise Stopped()
    b.wait_idle, saved_pgbench, C.pgbench = stop, C.pgbench, stop
    try:
        b.idle_unit("dump", 1, cond)
    except Stopped:
        pass
    C.pgbench = saved_pgbench
    report(f"an idle_{cond} unit takes the same two full readings before its fork", taken == [True, True], taken)

steps = []
b.prep = lambda scan=True: steps.append("prep")
b.reading = lambda *a, full=False, **k: steps.append(f"reading full={full}")
b.idle_median = {}
b.nofork_windows = lambda waits, exp, rep, env, prefix: steps.append("load")
b.src = types.SimpleNamespace(env=lambda: {})
b.loaded_nofork(1)
report("the no-fork unit starts its load after the same preparation and full reading as the loaded unit",
       steps == ["prep", "reading full=True", "load"], steps)

n = neon.NeonEnv.__new__(neon.NeonEnv)
events = []
srcf = types.SimpleNamespace(target=types.SimpleNamespace(server=types.SimpleNamespace(env=lambda: {})))
n.new_source = lambda b_: srcf
n.connect = lambda f: (events.append("connect"), setattr(f, "driver", types.SimpleNamespace(close=lambda: events.append("close"))))
n.drop = lambda f: events.append("drop")
b.nofork_windows = lambda waits, exp, rep, env, prefix: events.append("load")
try:
    n.loaded_nofork(b, 1, 1.0)
except Exception as e:     # a missing connection fails on its close; report it as a miss, not a crash
    events.append(f"raised {type(e).__name__}")
report("Neon's no-fork unit holds a connection to its source during the load, as its loaded unit does",
       events == ["connect", "load", "close", "drop"], events)

# neon.unit: the span a clock step is looked for in is the timed fork alone, not the source's making or the drop
fresh()
tick = iter(range(1, 1000))
marks = {}
mono_saved = neon.mono_ns
neon.mono_ns = lambda: next(tick)
srcn = types.SimpleNamespace(target=types.SimpleNamespace(server=types.SimpleNamespace(lsn=lambda: 0)),
                             driver=types.SimpleNamespace(closed=True))
n = neon.NeonEnv.__new__(neon.NeonEnv)
n.p = {"dirty_s": 1}
n.new_source = lambda b_: (marks.setdefault("source", neon.mono_ns()), srcn)[1]
n.connect = lambda f: marks.setdefault("connect", neon.mono_ns())
n.fork = lambda parent, name: (marks.setdefault("fork", neon.mono_ns()), (None, None, "no answer before the deadline"))[1]
n.drop = lambda f: marks.setdefault("drop", neon.mono_ns())
b.span = None
try:
    n.unit(b, 1, "ckpt")
finally:
    neon.mono_ns = mono_saved
sp = b.span
report("a Neon idle unit's clock-step span brackets the timed fork alone",
       sp is not None and marks["connect"] < sp[0] < marks["fork"] < sp[1] < marks["drop"], (sp, marks))

# neon.clean_attempt: a failed attempt's branches are deleted, newest first, before the unit is repeated
calls = []
def fake_http(method, url, body=None):
    calls.append((method, url.rsplit("/timeline/", 1)[-1], url.startswith(neon.PS)))
    return 200, {}
def gone(tl):
    raise neon.HTTPFail(404, "gone")
http_saved = neon.http
neon.http = fake_http
n = neon.NeonEnv.__new__(neon.NeonEnv)
n.tenant, n.live = "t", []
n.timeline = gone
n.remove_computes = lambda: calls.append(("rm", "computes", False))
try:
    src_tl = n.branch("golden")
    fork_tl = n.branch(src_tl)
    kept = list(n.live)
    n.drop(types.SimpleNamespace(timeline=None, running=False))     # a fork whose branch was never made
    n.clean_attempt()
finally:
    neon.http = http_saved
deleted = [c[1] for c in calls if c[0] == "DELETE" and c[2]]
report("a repeat's cleanup removes the computes and deletes every branch the attempt left, a fork before its source",
       kept == [src_tl, fork_tl] and ("rm", "computes", False) in calls and deleted == [fork_tl, src_tl] and n.live == [],
       (kept, calls, n.live))


# ---- ClockWatch: a change of the offset by more than 1 ms is recorded with its time and its span
class Offsets(C.ClockWatch):
    """The offset readings come from a list: unchanged, a 5 ms step, then a 0.5 ms drift (not a step)."""
    seq = iter([(0, 1), (0, 2), (5_000_000, 3), (5_000_000, 4), (5_500_000, 5)])
    done = threading.Event()

    @classmethod
    def offset(cls):
        try:
            return next(cls.seq)
        except StopIteration:
            cls.done.set()
            return 5_500_000, 6


w = Offsets(f"{d}/clock-steps.csv")
Offsets.done.wait(5)
w.close()
lines = open(f"{d}/clock-steps.csv").read().splitlines()
report("a 5 ms step is recorded with its time, and a 0.5 ms drift is not",
       len(lines) == 2 and lines[1].split(",")[1:] == ["5000", "-"], lines)
report("the step is found in a span that overlaps the two samples around it, and not outside them",
       w.between(2, 2) and w.between(3, 9) and not w.between(4, 9) and not w.between(0, 1), w.steps)


# ---- summarize.py: the counts and the no-fork comparison the summary must show
def row(method, exp, rep, metric, value, note=""):
    return dict(subject="t", method=method, experiment=exp, rep=str(rep), k="", metric=metric, value=str(value), unit="",
                note=note)


rows = [row("snap", "loaded", 1, "time_to_answer_ms", 9, "load ended before the fork answered"),
        row("neon", "loaded", 1, "time_to_answer_ms", 900, "load ended before the fork answered"),
        row("dump", "loaded", 1, "time_to_answer_ms", 9000),
        row("neon", "loaded_repeated", 1, "clock_step_us", 150000),
        row("snap", "loaded_nofork_repeated", 2, "clock_step_us", 150000),
        row("dump", "loaded_nofork_repeated", 2, "clock_step_us", 150000),
        row("dump", "loaded_repeated", 3, "stopped", 1, "Stop: a reason"),
        row("snap", "idle_ckpt", 1, "left_src_xact_bytes", 49152), row("snap", "idle_ckpt", 1, "left_src_other_bytes", 73728),
        row("snap", "idle_ckpt", 1, "write_xacts", 12000),
        row("dump", "idle_ckpt", 1, "left_src_xact_bytes", 40960), row("dump", "idle_ckpt", 2, "left_src_xact_bytes", 57344),
        row("dump", "idle_ckpt", 1, "left_src_other_bytes", 0), row("dump", "idle_ckpt", 2, "left_src_other_bytes", 8192),
        row("dump", "idle_ckpt", 1, "write_xacts", 10000), row("dump", "idle_ckpt", 2, "write_xacts", 14000),
        row("neon", "idle_ckpt", 1, "write_xacts", 4000),
        # four readings: none held; one held, 9,379,840 bytes counted; the warm-up's held, 16 MiB counted; one held
        # with all its extents shared, 0 counted. Two figures carry a bound (the sum of their readings').
        row("snap", "idle_ckpt", 1, "held_wal_segments", 0), row("snap", "idle_ckpt", 1, "held_wal_segments", 1),
        row("dump", "idle_ckpt", 0, "held_wal_segments", 1), dict(row("snap", "series_fan", 1, "held_wal_segments", 1), k="2"),
        row("snap", "idle_ckpt", 1, "held_wal_bytes", 0), row("snap", "idle_ckpt", 1, "held_wal_bytes", 9379840),
        row("dump", "idle_ckpt", 0, "held_wal_bytes", 16777216), dict(row("snap", "series_fan", 1, "held_wal_bytes", 0), k="2"),
        row("snap", "idle_ckpt", 1, "held_wal_meta_bound_bytes", 0), row("snap", "idle_ckpt", 1, "held_wal_meta_bound_bytes", 32768),
        row("dump", "idle_ckpt", 0, "held_wal_meta_bound_bytes", 49152),
        dict(row("snap", "series_fan", 1, "held_wal_meta_bound_bytes", 114688), k="2"),
        row("snap", "idle_ckpt", 1, "held_wal_meta_bound_at_fork_bytes", 32768),
        row("snap", "idle_ckpt", 1, "held_wal_meta_bound_after_writes_bytes", 0),
        dict(row("snap", "series_fan", 1, "held_wal_meta_bound_remaining_bytes", 147456), k="2")]
for exp, tps in (("loaded", 50), ("loaded_nofork", 95)):
    rows += [row("snap", exp, 1, "src_tps_window", tps), row("snap", exp, 1, "src_tps_ref", 100),
             row("snap", exp, 1, "src_max_latency_window_ms", 30), row("snap", exp, 1, "src_max_latency_ref_ms", 10)]
with open(f"{d}/raw.csv", "w", newline="") as f:
    w = csv.DictWriter(f, fieldnames=list(rows[0]))
    w.writeheader()
    w.writerows(rows)
out = io.StringIO()
sys.argv = ["summarize.py", d]
with contextlib.redirect_stdout(out):
    summarize.main()
out = out.getvalue()
report("the summary counts answers under load that came after the load ended, Neon's included",
       "Load ended before the fork answered: 2 of 3 answers under load" in out and "5 Neon branch 1" in out, out)
report("the summary counts a no-fork unit covering several methods as one repeated unit",
       "inside them (first attempts under <experiment>_repeated): 2" in out, out)
report("the summary prints the during-fork ratio beside the no-fork ratio",
       "| 4 btrfs snapshot | 0.5 | 0.95 | 3 | 3 |" in out, out)
report("the summary prints what an idle unit left in the source cluster, both parts, beside the write test's "
       "transactions, per method",
       "| 1 pg_dump \\| pg_restore | 2 | 49,152 (40,960 to 57,344) | 4,096 (0 to 8,192) | 12,000 (10,000 to 14,000) "
       "| 4.10 (4.10 to 4.10) |" in out and "| 4 btrfs snapshot | 1 | 49,152 | 73,728 | 12,000 | 4.10 |" in out
       and "| 5 Neon branch | 0 |" not in out, out)
report("the summary lists an attempt stopped by an exception", "- dump loaded_repeated stopped: Stop: a reason" in out, out)
report("the summary counts the readings that found removed WAL segments still open, those with all extents shared "
       "and the warm-up's included, and those that counted bytes of them, with the largest; says the metadata figures "
       "built from them are within the sum of their readings' bounds, not exact, how many, and the largest sum; and "
       "keeps every held_wal_ row out of the tables",
       "Readings with removed WAL segments still open (held_wal_segments): 3 of 4 readings; 2 of them counted bytes "
       "of them as WAL (held_wal_bytes), largest 16,777,216 bytes. Their metadata is not adjusted: a metadata figure "
       "built from such a reading is within +- the sum of its two readings' bounds (held_wal_meta_bound_<figure>_bytes), "
       "not exact: 2 figures, largest 147,456 bytes" in out
       and "| held_wal_" not in out, out)
# segments held whose extents a snapshot's copy all shared: nothing counted, and still the caveat
out = io.StringIO()
with contextlib.redirect_stdout(out):
    summarize.held_wal([row("snap", "idle_ckpt", 1, "held_wal_segments", 1), row("snap", "idle_ckpt", 1, "held_wal_bytes", 0),
                        row("snap", "idle_ckpt", 1, "held_wal_meta_bound_at_fork_bytes", 114688)])
out = out.getvalue()
report("the summary states the metadata caveat for readings that held segments but counted no bytes of them",
       "1 of 1 readings; 0 of them counted bytes" in out and "not exact: 1 figures, largest 114,688 bytes" in out, out)

# ---- bench.py: the memory limit of a series with every fork's server running, and its safety net (OomGuard)
class LostServer(Exception):
    """Stands in for psycopg.OperationalError: a query on a server that was killed."""


bench.psycopg.OperationalError = bench.psycopg.Error = LostServer
GB = 10**9


def oom_line(pid=4242, at=None):
    """A kernel log line of an oom-kill, at `at` (seconds since the epoch; now by default), as journalctl -o
    short-iso-precise --utc writes it."""
    t = datetime.datetime.fromtimestamp(time.time() if at is None else at, datetime.timezone.utc)
    return (f"{t.isoformat(timespec='microseconds')} vm kernel: Out of memory: Killed process {pid} (postgres) "
            "total-vm:786032kB, anon-rss:25616kB, file-rss:0kB\n")


class SeriesEnv:
    """A snap series on stand-ins: forks that answer at once; the kernel kills a process at fork `kill_at`'s verify
    (in the verify pass), or inside fork 1's measure (kill_at=0; at its object count, after the source's hash, with
    kill_late), and the read loses its server unless `silent`; or
    while fork `kill_making` is made, outside any read; the
    kernel log then holds the kill (with oom=True), after any `early` lines; MemAvailable mem(forks made), with a fall
    to `dip` inside fork 1's first object count until the 100 ms sampling has read it; the source can restart
    (`src_restarted`) or answer another row-count hash after fork 1's measure (`src_hash`)."""
    def __init__(self, series_max=3, mem=lambda n: 4 * GB, kill_at=None, silent=False, oom=True, early="", dip=None,
                 src_restarted=False, src_hash="h", kill_making=None, kill_late=False):
        self.made, self.dropped, self.started, self.kernel_reads = 0, [], [], 0
        self.measured = self.killed = self.dipping = False
        self.sampled = threading.Event()
        self.mem, self.kill_at, self.silent, self.oom, self.early, self.dip = mem, kill_at, silent, oom, early, dip
        self.src_restarted, self.src_hash, self.kill_making, self.kill_late = src_restarted, src_hash, kill_making, kill_late
        env = self
        class Held:
            def __init__(self):
                self.before_kill = not env.killed       # a connection made after the restart answers
            def execute(self, sql):
                if env.src_restarted and env.killed and self.before_kill:
                    raise LostServer("terminating connection because of crash of another server process")
            def close(self):
                pass
        b2 = bench.Bench.__new__(bench.Bench)
        b2.subject, b2.p, b2.db_bytes = "t", {"series_max": series_max}, 0
        b2.rec = C.Rec(f"{d}/raw.csv", "t", False, f"{d}/e")
        b2.srcT = types.SimpleNamespace(name="source", db="bench", server=types.SimpleNamespace(conn=lambda *a: Held()))
        b2.prep = lambda *a, **k: None
        b2.fork = self.fork
        b2.start_fork = lambda f: self.started.append(f.target.name)
        b2.stop_fork = lambda f: None
        b2.drop = lambda f: self.dropped.append(f.target.name)
        b2.reading = lambda *a, **k: {"data": 0, "meta": 0, "held_meta_bound": 0}
        b2.rec_alloc = lambda *a, **k: None
        b2.servers = lambda: []
        self.b = b2

    def fork(self, method, parent, name, parent_fork=None):
        self.made += 1
        self.killed |= self.made == self.kill_making
        return bench.Fork(method, types.SimpleNamespace(name=name, db="bench", n=self.made), [name]), 10**6, None

    def mem_available(self):
        if self.dipping and threading.current_thread() is not threading.main_thread():
            self.sampled.set()
            return self.dip
        return self.mem(self.made)

    def kill(self):
        self.killed = True
        if not self.silent:
            raise LostServer("server closed the connection unexpectedly")

    def rowcount_hash(self, t):
        if t.name == "source":            # a restarted source has recovered by the time a new connection reads it
            return self.src_hash if self.measured else "h"
        if t.n == 1 and self.kill_at == 0 and not self.measured:
            self.kill()
        if t.n == self.kill_at and self.measured and not self.killed:
            self.kill()
        return "h"

    def structure(self, t):
        if t.name != "source" and t.n == 1 and self.kill_late and not self.measured:
            self.kill()
        if t.name != "source" and t.n == 1 and self.dip is not None and not self.measured:
            self.dipping = True
            self.sampled.wait(5)      # until the sampling thread has read the fall
            self.dipping = False
        if t.name == "source":
            self.measured = True      # fork 1's measure ends with the source's object counts; the verify pass follows
        return "s"

    def kernel_log(self, since):
        self.kernel_reads += 1
        return self.early + (oom_line() if self.killed and self.oom else "")

    def run(self, mode="fan_running"):
        """The series with every stand-in in place; returns what it raised, or None."""
        names = ("mem_available", "rowcount_hash", "structure", "independent", "kernel_log", "fs_free", "settle_disk",
                 "exclusive_bytes")
        saved, wait = {k: getattr(C, k) for k in names if hasattr(C, k)}, getattr(bench, "OOM_WAIT_S", None)
        C.mem_available, C.rowcount_hash, C.structure, C.kernel_log = self.mem_available, self.rowcount_hash, self.structure, self.kernel_log
        C.independent, C.fs_free, C.settle_disk, C.exclusive_bytes = lambda *a: "ok", lambda: 10**13, lambda s: None, lambda p: 0
        bench.OOM_WAIT_S = 0
        fresh()
        try:
            self.b.series("snap", mode, 1)
            return None
        except Exception as e:
            return e
        finally:
            for k in names:
                if k in saved:
                    setattr(C, k, saved[k])
                elif hasattr(C, k):
                    delattr(C, k)
            if wait is not None:
                bench.OOM_WAIT_S = wait


def series_rows(metric, exp="series_fan_running"):
    return [r for r in csv.DictReader(open(f"{d}/raw.csv")) if r["metric"] == metric and r["experiment"] == exp]


def note_of(rows):
    return rows[0]["note"] if rows else None


NO_FIGURE = "; no further verify or disk figure was made in this series"
ALL_DROPPED = ["s_snap_fan_running_1_3", "s_snap_fan_running_1_2", "s_snap_fan_running_1_1"]

# (a) a verify read that loses its server, with an oom-kill in the kernel log: the series stops there, the run goes on
e = SeriesEnv(series_max=3, kill_at=2, early="2026-11-27T00:59:59.000000+00:00 vm kernel: eth0: link up\n")
raised = e.run()
kills, made = series_rows("oom_kill"), note_of(series_rows("forks_made"))
report("a verify read that loses its server with an oom-kill in the kernel log stops the series and does not raise",
       raised is None and made == "limit: memory: the kernel killed 1 process(es) (oom-kill), found at the verify of fork 2 "
       "with 3 forks running (a read there lost its server); the source answered with its row-count hash unchanged"
       + NO_FIGURE + "; verify pass: 1 of 3 forks verified, reserve 0 bytes (3 x 0 bytes, the largest fall of MemAvailable "
       "while verifying fork 1)", f"raised {raised!r}; forks_made note {made!r}")
report("the oom-kill is recorded under the series at the fork being verified, with its pid",
       [(r["value"], r["k"]) for r in kills] == [("4242", "2")], [(r["value"], r["k"]) for r in kills])
report("a series stopped by an oom-kill makes no further verify or disk figure and drops its forks, last first",
       not series_rows("excl_total_bytes") and [r["k"] for r in series_rows("complete")] == ["1"]
       and not series_rows("mem_available_after_verify_bytes") and e.dropped == ALL_DROPPED,
       f"excl rows {len(series_rows('excl_total_bytes'))}, complete at {[r['k'] for r in series_rows('complete')]}, "
       f"dropped {e.dropped}")

# (b) the same with no oom-kill in the kernel log: the lost server fails the run, after the log was read
e = SeriesEnv(series_max=3, kill_at=2, oom=False)
raised = e.run()
report("a verify read that loses its server with no oom-kill in the kernel log raises its error, the log read",
       isinstance(raised, LostServer) and e.kernel_reads >= 1, f"raised {raised!r}, kernel log read {e.kernel_reads} times")

# a kill from before the series began does not excuse a lost server (the log is read from the series' start, by time)
e = SeriesEnv(series_max=3, kill_at=2, oom=False, early=oom_line(4141, time.time() - 120))
raised = e.run()
report("an oom-kill from before the series began does not excuse a lost server in it",
       isinstance(raised, LostServer) and not series_rows("oom_kill"), f"raised {raised!r}")

# a kill that breaks no read (another process of a server, which restarted) is found in the log after the read
e = SeriesEnv(series_max=3, kill_at=2, silent=True)
raised = e.run()
made = note_of(series_rows("forks_made"))
report("an oom-kill that breaks no verify read is found in the kernel log after the read and stops the series",
       raised is None and made is not None and made.startswith("limit: memory: the kernel killed 1 process(es) (oom-kill), "
                                                               "found at the verify of fork 2 with 3 forks running; the source")
       and "; verify pass: 2 of 3 forks verified" in made and not series_rows("excl_total_bytes") and e.dropped == ALL_DROPPED,
       f"raised {raised!r}; forks_made note {made!r}; dropped {e.dropped}")

# a kill outside any read, while the forks are made: found in the kernel log at the end of the forking
e = SeriesEnv(series_max=3, kill_making=3)
raised = e.run()
made = note_of(series_rows("forks_made"))
report("an oom-kill outside any read is found in the kernel log at the end of the forking and stops the series before "
       "its verify pass starts a fork",
       raised is None and made is not None and made.startswith(
           "limit: memory: the kernel killed 1 process(es) (oom-kill), found at the end of the forking, with 3 forks running;")
       and "; verify pass: 0 of 3 forks verified" in made and e.started == [] and e.dropped == ALL_DROPPED,
       f"raised {raised!r}; note {made!r}; started {e.started}; dropped {e.dropped}")

# a kill inside fork 1's measure: no source hash to compare yet, no fork restarted for a verify that will not run
e = SeriesEnv(series_max=3, kill_at=0)
raised = e.run()
made = note_of(series_rows("forks_made"))
report("an oom-kill inside fork 1's measure stops the series at fork 1, says that no source hash was there to compare, "
       "and starts no fork for the verify pass",
       raised is None and made is not None and made.startswith(
           "limit: memory: the kernel killed 1 process(es) (oom-kill), found at fork 1's verify reads, right after it was "
           "made (a read there lost its server); the source answered its row-count hash (none was read before it to "
           "compare)" + NO_FIGURE) and [r["value"] for r in series_rows("forks_made")] == ["1"] and e.started == []
       and e.dropped == ["s_snap_fan_running_1_1"], f"raised {raised!r}; note {made!r}; started {e.started}; dropped {e.dropped}")

# a series whose forking stopped on its memory limit keeps that reason when a kill then stops its verify pass
F = bench.MEM_FLOOR
e = SeriesEnv(series_max=5, kill_at=2, mem=lambda n: 4 * GB if n < 2 else F - 1)
raised = e.run()
made = note_of(series_rows("forks_made"))
report("a kill in the verify pass keeps what had stopped the forking in the note",
       raised is None and made is not None and made.startswith("limit: memory: the kernel killed")
       and f"; forking had stopped on: limit: memory: MemAvailable {F - 1} bytes" in made, repr(made))

# (e) the source hit by the oom-kill stops the run: its held connection lost, or its row-count hash changed
for why, env, want in (("its connection held since the series began is lost", dict(src_restarted=True),
                        "a connection held to it since the series began was lost"),
                       ("its row-count hash changed", dict(src_hash="other"), "its row-count hash differs")):
    e = SeriesEnv(series_max=3, kill_at=2, **env)
    raised = e.run()
    report(f"an oom-kill that hit the source ({why}) stops the run",
           isinstance(raised, C.Stop) and "the source was hit by the oom-kill found at the verify of fork 2" in str(raised)
           and want in str(raised), repr(raised))

# the source restarted by a kill while fork 1 is made, before any read: the connection held from the series' start
# is lost, which one made after the restart would not show
e = SeriesEnv(series_max=3, kill_making=1, src_restarted=True)
raised = e.run()
report("an oom-kill that restarts the source before fork 1's measure stops the run (its connection is held from the "
       "series' start)", isinstance(raised, C.Stop) and "since the series began was lost" in str(raised), repr(raised))

# a kill late in fork 1's measure, after the source's row-count hash was read: that hash is compared
e = SeriesEnv(series_max=3, kill_at=None, kill_late=True)
raised = e.run()
made = note_of(series_rows("forks_made"))
report("an oom-kill after the source's hash was read in fork 1's measure compares the source with that hash",
       raised is None and made is not None and "the source answered with its row-count hash unchanged" in made,
       f"raised {raised!r}; note {made!r}")

# the independence statements on a server that is lost: the error reaches the caller (the safety net), it is not a
# failed marker (independent = 0, which fails the subject)
class LostQ:
    db = "bench"
    class server:
        @staticmethod
        def q(*a):
            raise LostServer("server closed the connection unexpectedly")
try:
    got = C.independent(LostQ, LostQ, "t")
except Exception as ex:
    got = ex
report("the independence statements on a lost server raise its error to the caller", isinstance(got, LostServer), repr(got))

# ... but an OperationalError of a server that answers (disk full, SQLSTATE 53100) is a failed marker, as before
class DiskFull(LostServer):
    sqlstate, diag = "53100", types.SimpleNamespace(message_primary="could not extend file")
class FullQ(LostQ):
    class server:
        @staticmethod
        def q(*a):
            raise DiskFull("could not extend file")
try:
    got = C.independent(FullQ, FullQ, "t")
except Exception as ex:
    got = ex
report("an OperationalError from a server that answers (disk full) is a failed marker, not a lost server",
       got == "query failed: could not extend file", repr(got))

# (c) the limit: fork k is refused exactly when MemAvailable < floor + the forks to verify with k forks x the drop
lim = SeriesEnv().b
saved_mem, saved_free = C.mem_available, C.fs_free
C.fs_free = lambda: 10**13
try:
    got = []
    for k, drop, mem in ((11, 100_000_000, F + 400_000_000 - 1), (11, 100_000_000, F + 400_000_000),
                         (2, 100_000_000, F + 200_000_000 - 1), (2, 100_000_000, F + 200_000_000), (1, None, F - 1), (1, None, F)):
        C.mem_available = lambda mem=mem: mem
        got.append(lim.limit("snap", "fan_running", k, drop))
    refused = [g is not None for g in got]
    good = (refused == [True, False, True, False, True, False]
            and "< 700000000 floor + 400000000 verify reserve (4 forks to verify with fork 11 x 100000000 bytes" in got[0]
            and "+ 200000000 verify reserve (2 forks to verify with fork 2" in got[2] and "none before fork 1" in got[4])
    C.mem_available = lambda: F - 1
    good &= lim.limit("snap", "fan_stopped", 11, 100_000_000) is None
except Exception as ex:
    good, got = False, f"raised {type(ex).__name__}: {ex}"
finally:
    C.mem_available, C.fs_free = saved_mem, saved_free
report("the memory limit refuses fork k exactly when MemAvailable < floor + forks to verify x the drop, and names the "
       "reserve (only with every fork's server running)", good, got)

# (d) a stand-in drop sequence: MemAvailable 3.0 GB less 0.1 GB per fork made, with a fall to 2.5 GB inside fork 1's
# object count that only the 100 ms sampling sees: D = 0.4 GB. Before fork 11 the pass would scan 4 forks:
# 2.0 GB < 0.7 + 4 x 0.4 GB, so 10 forks are made (the floor alone would allow 24).
e = SeriesEnv(series_max=30, mem=lambda n: 3_000_000_000 - 100_000_000 * n, dip=2_500_000_000)
raised = e.run()
made, dropr = series_rows("forks_made"), series_rows("verify_mem_drop_bytes")
after = series_rows("mem_available_after_verify_bytes")
report("the series is sized for its verify pass: R = forks to scan x D, D the fall sampled while verifying fork 1",
       raised is None and [r["value"] for r in made] == ["10"] and [r["value"] for r in dropr] == ["400000000"]
       and "< 700000000 floor + 1600000000 verify reserve (4 forks to verify with fork 11 x 400000000 bytes" in made[0]["note"]
       and made[0]["note"].endswith("; verify pass: 3 of 3 forks verified, reserve 1200000000 bytes (3 x 400000000 bytes, "
                                    "the largest fall of MemAvailable while verifying fork 1)")
       and [(r["value"], r["k"]) for r in after] == [("2000000000", "10")],
       f"raised {raised!r}; forks_made {[(r['value'], r['note']) for r in made]}; drop {[r['value'] for r in dropr]}; "
       f"after {[(r['value'], r['k']) for r in after]}")

# the run's count of kernel oom-kills (record_oom_kills): every kill since the run began, and a kernel log that cannot
# be read fails the run
saved_log = C.kernel_log if hasattr(C, "kernel_log") else None
try:
    fresh()
    start = time.time()
    C.kernel_log = lambda since: oom_line(4141, start - 0.5) + oom_line(4242) + oom_line(4343)
    bench.record_oom_kills(lim, start)
    def failing(since):
        raise C.Stop("the kernel log could not be read (journalctl -k exit 1), so its oom-kills are not known")
    C.kernel_log = failing
    bench.record_oom_kills(lim, start)
    got = [(r["metric"], r["value"]) for r in csv.DictReader(open(f"{d}/raw.csv")) if r["experiment"] == "run"]
except Exception as ex:
    got = f"raised {type(ex).__name__}: {ex}"
finally:
    if saved_log is not None:
        C.kernel_log = saved_log
report("the run records each kernel oom-kill since it began and their count, and fails when the kernel log cannot be read",
       got == [("oom_kill", "4242"), ("oom_kill", "4343"), ("oom_kills", "2"), ("failed", "1")], got)

# the containers an oom-kill hit, from the kernel's oom-kill: line (its task_memcg; not the cpuset or oom_memcg, which
# name the cgroup whose limit was hit: here a parent of the container's, or global_oom for a kill on the whole
# system's memory), with systemd's cgroup driver and with cgroupfs; a kill of a task outside any container, a line
# without task_memcg, and a kill before `since` add none; two kills of one container count two
def memcg_line(memcg, at, cpuset="/", oom_memcg=None, global_oom=False):
    """An oom-kill: line whose task_memcg is memcg (None: neither memcg field), its oom_memcg oom_memcg (memcg by
    default), or a global oom (constraint CONSTRAINT_NONE and global_oom in place of oom_memcg)."""
    t = datetime.datetime.fromtimestamp(at, datetime.timezone.utc).isoformat(timespec="microseconds")
    limit = "global_oom" if global_oom else f"oom_memcg={oom_memcg or memcg}"
    return (f"{t} vm kernel: oom-kill:constraint={'CONSTRAINT_NONE' if global_oom else 'CONSTRAINT_MEMCG'},"
            f"nodemask=(null),cpuset={cpuset},mems_allowed=0,"
            + (f"{limit},task_memcg={memcg}," if memcg else "") + "task=postgres,pid=4242,uid=999\n")


try:
    now_ = time.time()
    ids_ = {x: x * 64 for x in "abcdef"}
    text = (memcg_line(f"/system.slice/docker-{ids_['a']}.scope", now_, oom_memcg="/system.slice")
            + memcg_line(f"/docker/{ids_['b']}", now_) + memcg_line(f"/system.slice/docker-{ids_['a']}.scope", now_)
            + memcg_line(f"/system.slice/docker-{ids_['e']}.scope", now_, global_oom=True)
            + memcg_line("/user.slice", now_, oom_memcg=f"/system.slice/docker-{ids_['f']}.scope")
            + memcg_line("/user.slice/user-1000.slice/session-1.scope", now_, cpuset=f"docker-{ids_['c']}.scope")
            + memcg_line(None, now_, cpuset=f"docker-{ids_['c']}.scope")
            + memcg_line(f"/system.slice/docker-{ids_['d']}.scope", now_ - 5) + oom_line(4242, now_))
    got = C.oom_kill_containers(text, now_ - 1)
except Exception as ex:
    got = f"raised {type(ex).__name__}: {ex}"
report("an oom-kill names its container by task_memcg (docker-<id>.scope or /docker/<id>), whatever its oom_memcg (a "
       "parent's, another's, or a global oom); a kill outside a container, one without task_memcg and one before the "
       "series add none; each kill counts", got == {ids_["a"]: 2, ids_["b"]: 1, ids_["e"]: 1}, got)

# summarize.py: the count, each kill with the series it stopped, and no pid among the series' figures
out = io.StringIO()
try:
    with contextlib.redirect_stdout(out):
        oom_rows = [row("-", "run", "-", "oom_kills", 2), row("-", "run", "-", "oom_kill", 4242, "2026-11-27T01:00:00Z postgres"),
                    row("-", "run", "-", "oom_kill", 4343, "2026-11-27T01:02:00Z postgres"),
                    dict(row("snap", "series_fan_running", 1, "oom_kill", 4242, "2026-11-27T01:00:00Z postgres: killed by "
                             "the kernel (oom-kill), found at the verify of fork 2 with 3 forks running"), k="2"),
                    dict(row("snap", "series_fan_running", 1, "forks_made", 3, "limit: memory: the kernel killed 1"), k="3")]
        summarize.oom_kills(oom_rows)
        mark = len(out.getvalue())
        series_out = tempfile.mkdtemp()
        with open(f"{series_out}/raw.csv", "w", newline="") as f:
            w = csv.DictWriter(f, fieldnames=C.Rec.FIELDS)
            w.writeheader()
            w.writerows(oom_rows)
    lines = out.getvalue()[:mark].splitlines()
    full, sys.argv = io.StringIO(), ["summarize.py", series_out]
    with contextlib.redirect_stdout(full):
        summarize.main()
    full = full.getvalue()
    pid_figure = "4242" in full.replace("process 4242 (postgres)", "") or "4,242" in full
except Exception as ex:
    lines, pid_figure, full = [f"raised {type(ex).__name__}: {ex}"], None, ""
report("the summary counts the run's oom-kills and marks each with the series it stopped, and prints no pid as a figure",
       lines[:3] == ["Kernel oom-kills in the guest during the run (journalctl -k): 2", "",
                     f"- 2026-11-27T01:00:00Z: process 4242 (postgres) killed; stopped {summarize.NAMES.get('snap', 'snap')} "
                     "fan_running rep 1, found at the verify of fork 2 with 3 forks running"]
       and lines[3:4] == ["- 2026-11-27T01:02:00Z: process 4343 (postgres) killed; no series stopped by it"]
       and pid_figure is False, (lines, pid_figure))

# summarize.py: an excused restart of a Neon stack service shows its count and service; none shows no such line
out = io.StringIO()
try:
    with contextlib.redirect_stdout(out):
        summarize.oom_kills([row("-", "run", "-", "oom_kills", 1),
                             row("neon", "series_fan_running", 2, "stack_restarts", 2, "services pageserver, safekeeper1: "
                                 "container mfneon-pageserver-1 restarted; part of this series' memory limit")])
        mark = len(out.getvalue())
        summarize.oom_kills([row("-", "run", "-", "oom_kills", 0)])
    stack_lines, quiet = out.getvalue()[:mark].splitlines(), out.getvalue()[mark:]
except Exception as ex:
    stack_lines, quiet = [f"raised {type(ex).__name__}: {ex}"], ""
report("the summary shows excused stack restarts with their count and services, and no such line without one",
       stack_lines[2:5] == ["Neon stack service restarts excused as part of a series' memory limit: 2", "",
                            "- neon series_fan_running rep 2: 2 stack service restart(s) excused as part of the series' "
                            "memory limit (an oom-kill named the container): pageserver, safekeeper1"]
       and "stack" not in quiet, (stack_lines, quiet))

# summarize.py: a `|` in a method label ("1 pg_dump | pg_restore") must not add a column to any table row of the whole summary
def table_rows(text):
    return [ln for ln in text.splitlines() if ln.startswith("|")]


def columns(ln):
    return len(re.split(r"(?<!\\)\|", ln)) - 2       # cells = unescaped pipes minus one


pipe_dir = tempfile.mkdtemp()
with open(f"{pipe_dir}/raw.csv", "w", newline="") as f:
    w = csv.DictWriter(f, fieldnames=C.Rec.FIELDS)
    w.writeheader()
    w.writerows([row(m, "idle_ckpt", 1, "time_to_answer_ms", 5) for m in ("dump", "snap")]
                + [row(m, "loaded", 1, "src_tps_window", 90) for m in ("dump", "snap")]
                + [row(m, "loaded", 1, "src_tps_ref", 100) for m in ("dump", "snap")])
pipe_out, sys.argv = io.StringIO(), ["summarize.py", pipe_dir]
try:
    with contextlib.redirect_stdout(pipe_out):
        summarize.main()
    trows = table_rows(pipe_out.getvalue())
    dump_rows = [ln for ln in trows if "pg_dump" in ln]
    # each table's rows have as many cells as its header (the line before the |---| separator)
    width, bad = None, []
    for i, ln in enumerate(trows):
        if set(ln) <= set("|-"):
            width = columns(trows[i - 1])
        elif i + 1 < len(trows) and set(trows[i + 1]) <= set("|-"):
            continue                                  # a header: the next line is its separator
        elif width is not None and columns(ln) != width:
            bad.append(ln)
    pipe_detail = (len(dump_rows), bad)
    pipe_ok = len(dump_rows) >= 2 and not bad and all("pg_dump \\| pg_restore" in ln for ln in dump_rows)
except Exception as ex:
    pipe_ok, pipe_detail = False, f"raised {type(ex).__name__}: {ex}"
report("summarize: a pipe in a method label is escaped, so every table row keeps its header's column count", pipe_ok, pipe_detail)

# Bench on an empty data disk (clean_data_disk leaves nothing on it): it makes the subject's base folder, the parent
# that `btrfs subvolume create` needs for the golden copy. HOME points at a temporary folder, so that the logs folder
# Bench makes under it is not made in the host's home.
disk, home = tempfile.mkdtemp(), tempfile.mkdtemp()
mnt_saved, home_saved = C.MNT, os.environ.get("HOME")
C.MNT, os.environ["HOME"] = disk, home
try:
    nb = bench.Bench(f"{d}/out-base", "t-base", "pgbench", "1", bench.QUICK)
    made = (os.path.isdir(nb.base), os.path.dirname(nb.golden) == nb.base, nb.base.startswith(disk + "/"))
except Exception as e:
    made = f"raised {type(e).__name__}: {e}"
finally:
    C.MNT, os.environ["HOME"] = mnt_saved, home_saved
report("Bench makes its subject's base folder (the golden subvolume's parent) on an empty data disk",
       made == (True, True, True), made)

# ---- sysguard.py: the guest system must not change under a run (a package upgrade, a service restart, a reboot)
try:
    import sysguard as G
except Exception as e:      # before sysguard.py exists every case below is a MISS, not a crash of the whole file
    G, guard_import = None, f"{type(e).__name__}: {e}"


def guard_case(name, fn, want):
    try:
        got = fn()
    except Exception as e:
        got = f"raised {type(e).__name__}: {e}"
    report(name, got == want if not callable(want) else want(got), got)


def snap(**k):
    s = {"boot_id": "b1", "dpkg_status_sha256": "d1",
         "units": {"docker.service": {"ActiveState": "active", "ActiveEnterTimestamp": "Thu 2026-11-27 01:00:00 UTC",
                                      "InvocationID": "i1"},
                   "containerd.service": {"ActiveState": "active",
                                          "ActiveEnterTimestamp": "Thu 2026-11-27 01:00:00 UTC", "InvocationID": "i2"}},
         "apt_files": {"/var/log/dpkg.log": "4000 2026-11-27 01:00:00.000000000 +0000",
                       "/var/log/apt/history.log": "900 2026-11-27 01:00:00.000000000 +0000",
                       "/var/lib/apt/periodic/upgrade-stamp": "0 2026-11-26 06:00:00.000000000 +0000"},
         "snaps": "s1",
         "postgres": {"700": "5000"}, "containers": {"mfneon-pageserver-1": "2026-11-27T01:00:00Z"}, "pkg_procs": []}
    for key, v in k.items():
        s[key] = v
    return s


def quiet(**k):
    """A snapshot run.sh's start accepts: the clean left no postgres server or container."""
    return snap(**{"postgres": {}, "containers": {}, **k})


def apt_file(path, value):
    return snap(apt_files={**snap()["apt_files"], path: value})


def changed(unit, **fields):
    s = snap()
    s["units"] = {u: dict(v) for u, v in s["units"].items()}
    s["units"][unit].update(fields)
    return s


def mentions(*words):
    return lambda got: isinstance(got, list) and len(got) == 1 and all(w in got[0] for w in words)


def compare(a, b, journal=0):
    """sysguard.compare with the apt services' journal lines since the start (none unless a case says)."""
    return G.compare(a, b, journal)


if G is None:
    report("sysguard.py imports", False, guard_import)
else:
    guard_case("sysguard: the same state at start and end gives no reason", lambda: compare(snap(), snap()), [])
    guard_case("sysguard: a changed boot id is named as a reboot",
               lambda: compare(snap(), snap(boot_id="b2")), mentions("reboot", "boot id"))
    guard_case("sysguard: a changed dpkg status hash is named as a package change",
               lambda: compare(snap(), snap(dpkg_status_sha256="d2")), mentions("dpkg status"))
    guard_case("sysguard: a unit restarted (new start time and invocation) is named",
               lambda: compare(snap(), changed("docker.service", InvocationID="i9",
                                                 ActiveEnterTimestamp="Thu 2026-11-27 02:00:00 UTC")),
               mentions("docker.service", "restarted"))
    guard_case("sysguard: a unit restarted with only its invocation id changed is named",
               lambda: compare(snap(), changed("containerd.service", InvocationID="i9")),
               mentions("containerd.service", "restarted"))
    guard_case("sysguard: a unit that stopped is named",
               lambda: compare(snap(), changed("docker.service", ActiveState="inactive")),
               mentions("docker.service", "inactive"))
    guard_case("sysguard: a unit that appeared during the run is named",
               lambda: compare(snap(), snap(units={**snap()["units"], "postgresql@18-main.service": {
                   "ActiveState": "active", "ActiveEnterTimestamp": "x", "InvocationID": "i5"}})),
               mentions("postgresql@18-main.service"))
    guard_case("sysguard: a field that could not be read at either end is a reason, never a pass",
               lambda: (compare(snap(), snap(dpkg_status_sha256=None)), compare(snap(boot_id=None), snap()),
                        compare(snap(units=None), snap())),
               lambda got: isinstance(got, tuple) and all(len(r) == 1 and "could not be read" in r[0] for r in got))
    guard_case("sysguard: the postgres servers and containers, which nothing compares, need not be readable at the end",
               lambda: compare(snap(), snap(postgres=None, containers=None)), [])
    guard_case("sysguard: several changes are all named",
               lambda: len(compare(snap(), snap(boot_id="b2", dpkg_status_sha256="d2"))), 2)
    guard_case("sysguard: an apt or dpkg log that grew during the run is named",
               lambda: compare(snap(), apt_file("/var/log/dpkg.log", "4800 2026-11-27 02:00:00.000000000 +0000")),
               mentions("/var/log/dpkg.log", "changed"))
    guard_case("sysguard: an apt periodic stamp touched during the run is named",
               lambda: compare(snap(), apt_file("/var/lib/apt/periodic/upgrade-stamp",
                                                  "0 2026-11-27 06:00:00.000000000 +0000")),
               mentions("upgrade-stamp", "changed"))
    guard_case("sysguard: an apt log that appeared during the run is named",
               lambda: compare(snap(), apt_file("/var/log/apt/term.log", "300 2026-11-27 02:00:00.000000000 +0000")),
               mentions("/var/log/apt/term.log", "absent"))
    guard_case("sysguard: a log rotated away or emptied and not written since is no change; one written since is",
               lambda: (compare(snap(), apt_file("/var/log/dpkg.log", "absent")),
                        compare(snap(), apt_file("/var/log/apt/history.log",
                                                   "0 2026-11-27 02:00:00.000000000 +0000")),
                        compare(snap(), apt_file("/var/log/apt/history.log",
                                                   "120 2026-11-27 02:00:00.000000000 +0000"))),
               lambda got: got[0] == [] and got[1] == [] and mentions("/var/log/apt/history.log")(got[2]))
    # apt-daily.service is a oneshot: it goes from activating to inactive without entering active, so its
    # ActiveEnterTimestamp stays empty. While systemd keeps it loaded, its invocation id is the run's (on the VM, started
    # by hand: empty before, 32 hex digits after, still loaded and inactive); once systemd unloads it, the id reads
    # empty again, as before it ran, and only the journal keeps its lines
    never_ran = {"ActiveState": "inactive", "ActiveEnterTimestamp": "", "InvocationID": ""}
    guard_case("sysguard: apt-daily.service that ran during the run and is still loaded at the end (a new invocation "
               "id, the start time still empty, as on the VM) is named",
               lambda: compare(snap(units={**snap()["units"], "apt-daily.service": never_ran}),
                               snap(units={**snap()["units"], "apt-daily.service": {
                                   "ActiveState": "inactive", "ActiveEnterTimestamp": "",
                                   "InvocationID": "0f3c2a9d8e7b4c1a9f6e5d4c3b2a1908"}}), journal=4),
               lambda got: len(got) == 2 and any("apt-daily.service" in r and "ran during the run" in r for r in got)
               and any("journal" in r and "4" in r for r in got))
    guard_case("sysguard: an apt service that ran and was unloaded again (the same unit state at both ends) is named by "
               "its journal lines since the start",
               lambda: compare(snap(units={**snap()["units"], "apt-daily.service": never_ran}),
                               snap(units={**snap()["units"], "apt-daily.service": never_ran}), journal=3),
               mentions("apt services", "3 journal line"))
    guard_case("sysguard: a journal of the apt services that could not be read is a reason, never a pass",
               lambda: compare(snap(), snap(), journal=None), mentions("journal", "could not be read"))
    guard_case("sysguard: a snap refreshed during the run is named",
               lambda: compare(snap(), snap(snaps="s2")), mentions("snaps"))
    guard_case("sysguard: an apt or dpkg process at the start is named; none is no reason",
               lambda: (G.start_problems(quiet(pkg_procs=["unattended-upgr", "dpkg"])), G.start_problems(quiet())),
               lambda got: len(got[0]) == 1 and "unattended-upgr" in got[0][0] and "dpkg" in got[0][0]
               and got[1] == [])
    guard_case("sysguard: a process list that could not be read at the start is a reason",
               lambda: G.start_problems(quiet(pkg_procs=None)), mentions("could not be read"))
    guard_case("sysguard: every value that could not be read at the start is a reason to refuse the run",
               lambda: [G.start_problems(quiet(**{key: None})) for key, _ in G.START_FIELDS],
               lambda got: len(got) == 8 and all(len(r) == 1 and "could not be read at the start" in r[0] for r in got))
    guard_case("sysguard: a postgres server or container running at the start (left by an interrupted run, or not the "
               "run's) refuses the run, named",
               lambda: (G.start_problems(quiet(postgres={"700": "5000"})), G.start_problems(quiet(
                   containers={"mfneon-pageserver-1": "pid 4242 started 7000, restarts 3"}))),
               lambda got: mentions("postgres server", "700")(got[0]) and mentions("container",
                                                                                   "mfneon-pageserver-1")(got[1]))

    # clean: what an interrupted run left is stopped before the start is recorded; what will not go refuses the run
    def clean_with(containers, pgrep_rc=1):
        state = {"ids": list(containers), "calls": []}

        def call(cmd):
            state["calls"].append(" ".join(cmd))
            if cmd[0] == "pgrep":
                return pgrep_rc, ""
            if cmd[-2:] == ["ps", "-aq"]:
                return 0, "".join(i + "\n" for i in state["ids"])
            if cmd[3:5] == ["rm", "-f"]:
                state["ids"] = [i for i in state["ids"] if i in containers and containers[i] == "stays"]
            return 0, ""
        try:
            left = G.clean(call, sleep=lambda s: None, wait_s=3)
        except Exception as e:
            left = f"raised {type(e).__name__}"
        return left, state["calls"]
    guard_case("sysguard clean: stops this user's postgres (fast shutdown) and pgbench, removes every container, and "
               "reports nothing left",
               lambda: clean_with({"c1": "goes", "c2": "goes"}),
               lambda got: got[0] == [] and f"pkill -INT -u {os.getuid()} -x postgres" in got[1]
               and f"pkill -u {os.getuid()} -x pgbench" in got[1] and "sudo -n docker rm -f c1 c2" in got[1])
    guard_case("sysguard clean: a container that will not go is reported, after the wait",
               lambda: clean_with({"c1": "stays"})[0], ["1 container(s)"])
    guard_case("sysguard clean: a pgrep that fails is an error, never 'nothing left'",
               lambda: clean_with({}, pgrep_rc=3)[0], "raised RuntimeError")

    # snapshot() from stand-in readers: systemctl show's output, /proc/<pid>/stat (a comm with a space and a
    # parenthesis), the process tree (only a postgres whose parent is not postgres is a server), docker inspect
    # 910: an apt-get whose command line cannot be read, which counts as an upgrade
    proc = {"1": ("systemd", "0", "1"), "700": ("postgres", "1", "5000"), "701": ("postgres", "700", "5001"),
            "900": ("unattended-upgr", "1", "6000"), "910": ("apt-get", "1", "6050"), "950": ("a) b", "1", "6100"),
            "960": ("bash", "1", "6200"), "4242": ("pageserver", "1", "7000")}
    cmdline = {"900": "/usr/bin/python3\0/usr/bin/unattended-upgrade\0"}

    def fake_read(path):
        if path == "/proc/sys/kernel/random/boot_id":
            return "b-77\n"
        if path.startswith("/proc/") and path.endswith("/stat"):
            comm, ppid, start = proc[path.split("/")[2]]
            return f"{path.split('/')[2]} ({comm}) S {ppid} " + " ".join(["0"] * 17) + f" {start} 0 0\n"
        if path.startswith("/proc/") and path.endswith("/cmdline") and path.split("/")[2] in cmdline:
            return cmdline[path.split("/")[2]]
        raise OSError(path)

    def fake_run(cmd):
        if cmd[:2] == ["systemctl", "list-units"]:
            return "postgresql@18-main.service loaded inactive dead PostgreSQL Cluster 18-main\n"
        if cmd[:2] == ["systemctl", "show"]:
            return "".join(f"Id={u}\nActiveState=active\nActiveEnterTimestamp=Thu 2026-11-27 01:00:00 UTC\n"
                           f"InvocationID=inv-{u}\n\n" for u in cmd if u.endswith(".service"))
        if cmd[:2] == ["docker", "ps"]:
            return "c1\n"
        if cmd[:2] == ["docker", "inspect"]:
            fields = {"{{.Name}}": "/mfneon-pageserver-1", "{{.State.Status}}": "running", "{{.State.Pid}}": "4242",
                      "{{.RestartCount}}": "0"}
            return " ".join(fields[f] for f in cmd[3].split()) + "\n"
        if cmd[:4] == ["sudo", "-n", "sh", "-c"] and cmd[4] == G.STAT_SH and cmd[5] == "sh":
            return "".join(f"{p} absent\n" if "unattended" in p else f"{p} 10 2026-11-27 01:00:00.000000000 +0000\n"
                           for p in [*cmd[6:], "/var/lib/apt/periodic/update-success-stamp"])
        if cmd == ["snap", "list"]:
            return "Name Version Rev\nsnapd 2.66 23545\n"
        raise OSError(cmd)

    def fake_hash(path):
        return "h-" + path

    def failing_run(cmd):
        raise OSError(cmd)

    def has_snap(name):
        return "/usr/bin/snap" if name == "snap" else None

    def taken():
        s = G.snapshot(read=fake_read, run=fake_run, pids=lambda: list(proc), sha256=fake_hash, which=has_snap,
                       now=lambda: 1795000000.7)
        return (s["time"], s["boot_id"], s["dpkg_status_sha256"], sorted(s["units"]),
                s["units"]["docker.service"]["InvocationID"], s["apt_files"], len(s["snaps"]), s["postgres"],
                s["containers"], sorted(s["pkg_procs"]))
    guard_case("sysguard: snapshot reads the time it was taken, the boot id, dpkg status hash, units (the apt services too), apt and dpkg logs "
               "and stamps, snaps, postgres servers, containers and apt/dpkg processes (one whose command line "
               "cannot be read included)", taken,
               (1795000000, "b-77", "h-/var/lib/dpkg/status",
                ["apt-daily-upgrade.service", "apt-daily.service", "containerd.service", "docker.service",
                 "postgresql.service", "postgresql@18-main.service", "systemd-journald.service"],
                "inv-docker.service",
                {"/var/log/apt/history.log": "10 2026-11-27 01:00:00.000000000 +0000",
                 "/var/log/apt/term.log": "10 2026-11-27 01:00:00.000000000 +0000",
                 "/var/log/dpkg.log": "10 2026-11-27 01:00:00.000000000 +0000",
                 "/var/log/unattended-upgrades/unattended-upgrades.log": "absent",
                 "/var/log/unattended-upgrades/unattended-upgrades-dpkg.log": "absent",
                 "/var/lib/apt/periodic/update-success-stamp": "10 2026-11-27 01:00:00.000000000 +0000"},
                64, {"700": "5000"}, {"mfneon-pageserver-1": "pid 4242 started 7000, restarts 0"},
                ["apt-get", "unattended-upgr"]))
    # between a crash and its restart (restart: always) docker shows a container as restarting, with pid 0
    def docker_two(cmd):
        if cmd[:2] == ["docker", "ps"]:
            return "c1\nc2\n"
        if cmd[:2] == ["docker", "inspect"]:
            rows = [{"{{.Name}}": "/mfneon-pageserver-1", "{{.State.Status}}": "running", "{{.State.Pid}}": "4242",
                     "{{.RestartCount}}": "0"},
                    {"{{.Name}}": "/mfneon-safekeeper1-1", "{{.State.Status}}": "restarting", "{{.State.Pid}}": "0",
                     "{{.RestartCount}}": "2"}]
            return "".join(" ".join(r[f] for f in cmd[3].split()) + "\n" for r in rows)
        raise OSError(cmd)
    guard_case("sysguard: a container docker shows as restarting (pid 0) is read as restarting, not as a stack that "
               "could not be listed",
               lambda: G.containers(run=docker_two, read=fake_read),
               {"mfneon-pageserver-1": "pid 4242 started 7000, restarts 0", "mfneon-safekeeper1-1": "restarting, restarts 2"})

    def docker_ids(cmd):
        calls.append(cmd)
        if cmd[:2] == ["docker", "ps"]:
            return "a" * 64 + "\n" + "b" * 64 + "\n"
        if cmd[:2] == ["docker", "inspect"] and cmd[3] == "{{.Name}} {{.Id}}":
            return f"/mfneon-pageserver-1 {'a' * 64}\n/mfneon_c_f1 {'b' * 64}\n"
        raise OSError(cmd)
    calls = []
    guard_case("sysguard: container_ids gives each running container's full id (docker ps --no-trunc), and None when "
               "docker could not be asked",
               lambda: (G.container_ids(run=docker_ids), "--no-trunc" in calls[0], G.container_ids(run=failing_run)),
               ({"mfneon-pageserver-1": "a" * 64, "mfneon_c_f1": "b" * 64}, True, None))

    def journal_of(answer):
        def run(cmd):
            calls.append(cmd)
            if isinstance(answer, Exception):
                raise answer
            return answer
        return run
    calls = []
    guard_case("sysguard: apt_journal_lines counts the lines of the three apt units since the start (as root, from its "
               "second on), and is None when the journal could not be read or no start time was recorded",
               lambda: (G.apt_journal_lines(1795000000, run=journal_of("")),
                        G.apt_journal_lines(1795000000, run=journal_of("Starting apt-daily.service...\nsome line\n\n")),
                        calls[0][:3], "--since=@1795000000" in calls[0],
                        sorted(calls[0][i + 1] for i, a in enumerate(calls[0]) if a == "-u"),
                        G.apt_journal_lines(1795000000, run=journal_of(subprocess.CalledProcessError(1, "journalctl"))),
                        G.apt_journal_lines(None, run=journal_of(""))),
               (0, 2, ["sudo", "-n", "journalctl"], True,
                ["apt-daily-upgrade.service", "apt-daily.service", "unattended-upgrades.service"], None, None))
    guard_case("sysguard: a /proc/PID/stat whose comm holds a space and a closing parenthesis is read whole",
               lambda: G._stat(fake_read, "950"), ("a) b", "1", "6100"))
    guard_case("sysguard: without snapd the snaps are recorded as absent; a stat answer without every log is None",
               lambda: (G.snapshot(read=fake_read, run=fake_run, pids=lambda: list(proc), sha256=fake_hash,
                                   which=lambda n: None)["snaps"],
                        G.snapshot(read=fake_read, run=lambda c: "" if c[0] == "sudo" else fake_run(c),
                                   pids=lambda: list(proc), sha256=fake_hash, which=has_snap)["apt_files"]),
               ("absent", None))

    # as on a real Ubuntu guest: unattended-upgrades.service keeps its shutdown helper running, also named
    # unattended-upgr; it is no upgrade, or every run would be refused at the start
    def helper_only():
        proc["900"], cmdline["900"] = ("unattended-upgr", "1", "6000"), \
            "/usr/bin/python3\0/usr/share/unattended-upgrades/unattended-upgrade-shutdown\0--wait-for-signal\0"
        apt_get = proc.pop("910")
        try:
            s = G.snapshot(read=fake_read, run=fake_run, pids=lambda: list(proc), sha256=fake_hash, which=has_snap)
            return s["pkg_procs"], [r for r in G.start_problems(s) if "apt or dpkg" in r]
        finally:
            cmdline["900"] = "/usr/bin/python3\0/usr/bin/unattended-upgrade\0"
            proc["910"] = apt_get
    guard_case("sysguard: the always-running unattended-upgrade-shutdown helper is not an apt or dpkg process",
               helper_only, ([], []))

    guard_case("sysguard: snapshot records what it could not read as None, so compare names it",
               lambda: (lambda s: (s["units"], s["containers"]))(
                   G.snapshot(read=fake_read, run=failing_run, pids=lambda: list(proc), sha256=fake_hash)),
               (None, None))

    # the command lines run.sh uses: start FILE and compare A B (exit 1 and one line per reason; exit 0 and nothing
    # when there is none); snap FILE only writes, so it is left to the real guest
    import json
    a, bfile = f"{d}/sys-a.json", f"{d}/sys-b.json"
    with open(a, "w") as f:
        json.dump(snap(time=1795000000), f)
    with open(bfile, "w") as f:
        json.dump(snap(time=1795000100, dpkg_status_sha256="d2"), f)
    guard_py = G.__file__      # sys.argv was replaced above, for summarize.main

    def guard_main(*args, journal=0):
        """sysguard's command line in this process, the apt services' journal answering `journal` lines (the host has
        no guest journal); (exit status, stdout, the start time the journal was asked from)."""
        saved_j, asked, out = G.apt_journal_lines, [], io.StringIO()
        G.apt_journal_lines = lambda since: asked.append(since) or journal
        try:
            with contextlib.redirect_stdout(out):
                rc = G.main(["sysguard.py", *args])
        finally:
            G.apt_journal_lines = saved_j
        return rc, out.getvalue(), asked
    same, diff, gone = guard_main("compare", a, a), guard_main("compare", a, bfile), \
        guard_main("compare", a, f"{d}/missing.json")
    ran = guard_main("compare", a, a, journal=2)
    report("sysguard compare: exit 0 and no output when unchanged; exit 1 with one line per reason when changed or when "
           "the apt services wrote journal lines since the start snapshot's time; exit 1 with a named reason when a "
           "snapshot file is missing",
           (same[:2], diff[0], len(diff[1].splitlines()), gone[0], "could not be read" in gone[1], ran[0],
            "journal" in ran[1], same[2]) == ((0, ""), 1, 1, 1, True, 1, True, [1795000000]),
           (same, diff, gone, ran))
    with open(f"{d}/sys-q.json", "w") as f:
        json.dump(quiet(), f)
    starts = [subprocess.run([sys.executable, guard_py, "start", x], capture_output=True, text=True)
              for x in (f"{d}/sys-q.json", a)]
    report("sysguard start: exit 0 and no output from a quiet snapshot; exit 1 with one line per reason from one with a "
           "postgres server and a container",
           [(r.returncode, len(r.stdout.splitlines())) for r in starts] == [(0, 0), (1, 2)],
           [(r.returncode, r.stdout) for r in starts])
    # neon.py: the stack's services restart on their own (restart: always), so run_subject compares their containers'
    # start times after the golden copy with those before the series and after each series: a restart stops the run,
    # unless the series just run found an oom-kill (its memory limit), when it is recorded on that series
    import neon

    def neon_run(stacks):
        seen = iter(stacks)
        saved = G.containers
        G.containers = lambda run=None: next(seen)
        env = neon.NeonEnv(d, {"reps": 0})
        env.up, env.load_golden, env.down = (lambda b_: None), (lambda b_, m: None), (lambda: None)
        try:
            env.run_subject(types.SimpleNamespace(subject="t", rec=b.rec))
            return "no stop"
        except C.Stop as e:
            return str(e)
        finally:
            G.containers = saved
    ps_ = {n: f"pid {p} started {p}00, restarts 0" for n, p in
           (("mfneon-pageserver-1", 801), ("mfneon-safekeeper1-1", 802), ("mfneon_c_f1", 803))}
    guard_case("neon: the stack unchanged (a compute made and removed by the run aside) does not stop the run",
               lambda: neon_run([ps_, {n: s for n, s in ps_.items() if n != "mfneon_c_f1"}]), "no stop")
    guard_case("neon: a stack service that restarted during the run stops it, named",
               lambda: neon_run([ps_, {**ps_, "mfneon-pageserver-1": "pid 901 started 90100, restarts 1"}]),
               lambda got: got.startswith("neon stack, before the series: container mfneon-pageserver-1 restarted"))
    guard_case("neon: docker that cannot list the stack stops the run",
               lambda: neon_run([ps_, None]), "neon: docker could not list the stack's containers")

    def neon_series_run(stacks, ooms, killed=(), ids=None, reps=1, answers=None, events=None):
        """run_subject with `reps` repetitions, its units stubbed: stacks are each stack it reads: after the golden
        copy, before the series, after each series (fan_stopped, chain, fan_running at rep 1; chain, fan_running,
        fan_stopped at rep 2) and each read while waiting for an excused service to run again (2 s apart on a clock
        that only the waits move; the last stack is read again once the list ends); ooms the OomGuard stop of each
        series; killed the containers whose task an oom-kill since the series began killed (by its task_memcg; a name
        twice: two kills; or a function of (the fake clock, the stack reads so far) giving them, for kills logged
        later); ids the stack's container ids (id-<name> each by default; None: docker could not be asked); answers
        whether a probe of a URL at a clock time is answered (always by default); events, a list that gets each
        series ("series", mode, rep) and each probe ("probe", url, answered) in order. Returns (the Stop's text or
        "no stop", the stack_restarts rows)."""
        rows, clock, reads, events = [], [0.0], [0], [] if events is None else events

        def read_stack(run=None):
            reads[0] += 1
            return stacks[min(reads[0], len(stacks)) - 1]

        def get(url):
            ok = answers is None or answers(url, clock[0])
            events.append(("probe", url, ok))
            if not ok:
                raise ConnectionRefusedError(url)

        def series(b_, mode, r):
            events.append(("series", mode, r))
            return ooms.get(mode)
        saved, saved_rows = (G.containers, G.container_ids, C.oom_container_ids), neon._rows
        saved_clock = (getattr(neon, "_sleep", None), getattr(neon, "_clock", None),     # absent before the waits
                       getattr(neon, "_get", None))
        neon._sleep, neon._clock, neon._get = (lambda s: clock.__setitem__(0, clock[0] + s)), (lambda: clock[0]), get
        G.containers, neon._rows = read_stack, (lambda b_: [])
        G.container_ids = lambda run=None: ({n: f"id-{n}" for n in ps_} if ids is None else ids or None)
        C.oom_container_ids = lambda since: collections.Counter(
            f"id-{n}" for n in (killed(clock[0], reads[0]) if callable(killed) else killed))
        env = neon.NeonEnv(d, {"reps": reps})
        env.tenant, env.golden = "tn", "gl"
        env.up, env.load_golden, env.down = (lambda b_: None), (lambda b_, m: None), (lambda: None)
        env.baseline, env.series = (lambda b_, r: None), series
        bb = types.SimpleNamespace(subject="t", rec=lambda *a, **k: rows.append(a), last_L={},
                                   clocked=lambda *a, **k: None)
        try:
            env.run_subject(bb)
            got = "no stop"
        except C.Stop as e:
            got = str(e)
        finally:
            (G.containers, G.container_ids, C.oom_container_ids), neon._rows = saved, saved_rows
            neon._sleep, neon._clock, neon._get = saved_clock
        return got, [r for r in rows if r[3] == "stack_restarts"]
    re_ = {**ps_, "mfneon-pageserver-1": "pid 901 started 90100, restarts 1"}
    # only fan_running has a memory limit (OomGuard); at rep 1 it is the third series
    oom = {"fan_running": "limit: memory: 1 oom-kill(s)"}
    guard_case("neon: a stack service that restarted in a series whose oom-kill named its own container is part of the "
               "memory limit: recorded on that series with its service, and the run goes on",
               lambda: neon_series_run([ps_, ps_, ps_, ps_, re_], oom, killed=["mfneon-pageserver-1"]),
               lambda got: got[0] == "no stop" and len(got[1]) == 1
               and got[1][0][:5] == ("neon", "series_fan_running", 1, "stack_restarts", 1)
               and got[1][0][6].startswith("services pageserver: container mfneon-pageserver-1 restarted"))
    guard_case("neon: a postgres oom-kill (a compute's container) and an unrelated pageserver restart in the same series "
               "stops the run",
               lambda: neon_series_run([ps_, ps_, ps_, ps_, re_], oom, killed=["mfneon_c_f1"]),
               lambda got: got[0].startswith("neon stack, after series fan_running rep 1: container mfneon-pageserver-1 "
                                             "restarted") and "no oom-kill of this series named the container of "
               "mfneon-pageserver-1" in got[0] and got[1] == [])
    guard_case("neon: a restart in a series whose oom-kill named no container (no task_memcg) stops the run",
               lambda: neon_series_run([ps_, ps_, ps_, ps_, re_], oom, killed=[])[0],
               lambda got: "no oom-kill of this series named the container of mfneon-pageserver-1" in got)
    guard_case("neon: a restart in a series with an oom-kill stops the run when the containers' ids could not be read",
               lambda: neon_series_run([ps_, ps_, ps_, ps_, re_], oom, killed=["mfneon-pageserver-1"], ids={})[0],
               lambda got: "no oom-kill of this series named the container of mfneon-pageserver-1" in got)
    two = {**re_, "mfneon-safekeeper1-1": "pid 902 started 90200, restarts 1"}
    guard_case("neon: two stack services restarted in a series whose oom-kill named only one of them stops the run, "
               "naming the other",
               lambda: neon_series_run([ps_, ps_, ps_, ps_, two], oom, killed=["mfneon-pageserver-1"]),
               lambda got: got[0].startswith("neon stack, after series fan_running rep 1:") and got[0].endswith(
                   "no oom-kill of this series named the container of mfneon-safekeeper1-1") and got[1] == [])
    restarting = {**ps_, "mfneon-pageserver-1": "restarting, restarts 1"}
    back = {**ps_, "mfneon-pageserver-1": "pid 900 started 7000, restarts 1"}
    guard_case("neon: a stack service docker shows as restarting after a series takes the restart path: excused only "
               "with an oom-kill naming its container",
               lambda: (neon_series_run([ps_, ps_, ps_, ps_, restarting, back], oom, killed=["mfneon-pageserver-1"]),
                        neon_series_run([ps_, ps_, ps_, ps_, restarting], oom, killed=["mfneon_c_f1"])[0]),
               lambda got: got[0][0] == "no stop" and len(got[0][1]) == 1
               and "restarting, restarts 1" in got[0][1][0][6]
               and "no oom-kill of this series named the container of mfneon-pageserver-1" in got[1])
    # rep 1 ends with fan_running; rep 2 runs chain, fan_running, fan_stopped after it
    guard_case("neon: after an excused restart seen while docker shows the service restarting, the run waits for it to "
               "run again and compares the later series with that stack, so they go on (two repetitions)",
               lambda: neon_series_run([ps_, ps_, ps_, ps_, restarting, back, back, back, back], oom,
                                       killed=["mfneon-pageserver-1"], reps=2),
               lambda got: got[0] == "no stop" and len(got[1]) == 1 and got[1][0][1:3] == ("series_fan_running", 1))
    guard_case("neon: a service whose excused restart does not run again within RESTART_WAIT_S stops the run, named",
               lambda: neon_series_run([ps_, ps_, ps_, ps_] + [restarting] * 200, oom,
                                       killed=["mfneon-pageserver-1"], reps=2)[0],
               "neon stack, after series fan_running rep 1: mfneon-pageserver-1 did not run again within 120 s of its "
               "restart excused by the series' oom-kill")
    guard_case("neon: another stack service that changes while the run waits for an excused one stops the run",
               lambda: neon_series_run([ps_, ps_, ps_, ps_, restarting,
                                        {**restarting, "mfneon-safekeeper1-1": two["mfneon-safekeeper1-1"]}], oom,
                                       killed=["mfneon-pageserver-1"], reps=2)[0],
               lambda got: got.startswith("neon stack, after series fan_running rep 1, waiting for mfneon-pageserver-1 "
                                          "to run again: container mfneon-safekeeper1-1 restarted"))
    # docker may add a restart to the count when the restart begins (restarting, restarts 1) or when it ends
    # (restarting, restarts 0); either way one crash adds one
    early = {**ps_, "mfneon-pageserver-1": "restarting, restarts 0"}
    again = {**ps_, "mfneon-pageserver-1": "pid 950 started 9500, restarts 2"}
    guard_case("neon: one excused crash whose restart is still under way after the series passes, whether docker counts "
               "the restart when it begins or when it ends",
               lambda: [neon_series_run([ps_, ps_, ps_, ps_, w, back, back, back, back], oom,
                                        killed=["mfneon-pageserver-1"], reps=2) for w in (restarting, early)],
               lambda got: all(g[0] == "no stop" and len(g[1]) == 1 for g in got))
    guard_case("neon: a service that crashed again during the wait, with no second oom-kill naming its container, "
               "stops the run by its restart count",
               lambda: neon_series_run([ps_, ps_, ps_, ps_, restarting, again, again, again, again], oom,
                                       killed=["mfneon-pageserver-1"], reps=2),
               lambda got: got[0] == "neon stack, after series fan_running rep 1: mfneon-pageserver-1 restarted 2 "
               "time(s) (restarts 0, then 2), but 1 oom-kill(s) named its container" and got[1] == [])
    guard_case("neon: two crashes of a service in a series, each answered by an oom-kill naming its container, pass",
               lambda: neon_series_run([ps_, ps_, ps_, ps_, restarting, again, again, again, again], oom,
                                       killed=["mfneon-pageserver-1"] * 2, reps=2),
               lambda got: got[0] == "no stop" and len(got[1]) == 1)
    guard_case("neon: an oom-kill logged during the wait, naming the container of a service that crashed again then, "
               "answers for that crash",
               lambda: neon_series_run([ps_, ps_, ps_, ps_, restarting, restarting, again], oom,
                                       killed=lambda at, reads: ["mfneon-pageserver-1"] * (2 if at else 1), reps=2),
               lambda got: got[0] == "no stop" and len(got[1]) == 1)
    guard_case("neon: an excused service whose restart count fell or cannot be read stops the run",
               lambda: [neon_series_run([{**ps_, "mfneon-pageserver-1": "pid 1 started 1, restarts 3"}] * 4 + [re_],
                                        oom, killed=["mfneon-pageserver-1"])[0],
                        neon_series_run([ps_, ps_, ps_, ps_, {**ps_, "mfneon-pageserver-1": "pid 9"}], oom,
                                        killed=["mfneon-pageserver-1"])[0]],
               lambda got: got[0].endswith("the restart count of mfneon-pageserver-1 fell (restarts 3, then 1)")
               and got[1].startswith("neon stack, after series fan_running rep 1: the restart count of "
                                     "mfneon-pageserver-1 could not be read"))
    guard_case("neon: the oom-kills are read before the restart count they must explain: a second crash in the stack "
               "read after them, its kill logged only after that read, stops the run",
               lambda: neon_series_run([ps_, ps_, ps_, ps_, re_, again], oom,
                                       killed=lambda at, reads: ["mfneon-pageserver-1"] * (2 if reads >= 6 else 1))[0],
               "neon stack, after series fan_running rep 1: mfneon-pageserver-1 restarted 2 time(s) (restarts 0, then "
               "2), but 1 oom-kill(s) named its container")
    guard_case("neon: a service gone while the run waits for its excused restart stops the run, named",
               lambda: neon_series_run([ps_, ps_, ps_, ps_, restarting,
                                        {n: s for n, s in ps_.items() if n != "mfneon-pageserver-1"}], oom,
                                       killed=["mfneon-pageserver-1"], reps=2)[0],
               "neon stack, after series fan_running rep 1, waiting for mfneon-pageserver-1 to run again: container "
               "mfneon-pageserver-1 is gone")

    def late_answer():
        ev = []
        got = neon_series_run([ps_, ps_, ps_, ps_, restarting, back], oom, killed=["mfneon-pageserver-1"], reps=2,
                              answers=lambda url, at: at >= 10, events=ev)
        return got, ev[ev.index(("series", "fan_running", 1)) + 1:][:7]
    guard_case("neon: a service that runs again but answers its probe only later, within ANSWER_WAIT_S, passes, and "
               "the next series starts only after it answered",
               late_answer,
               lambda got: got[0][0] == "no stop" and len(got[0][1]) == 1
               and got[1] == [("probe", "http://127.0.0.1:9898/v1/tenant/tn/timeline/gl", False)] * 5
               + [("probe", "http://127.0.0.1:9898/v1/tenant/tn/timeline/gl", True), ("series", "chain", 2)])

    def never_answers():
        ev = []
        got = neon_series_run([ps_, ps_, ps_, ps_, restarting, back], oom, killed=["mfneon-pageserver-1"], reps=2,
                              answers=lambda url, at: False, events=ev)
        return got, [e for e in ev if e[0] == "series"][-1]
    guard_case("neon: a service that runs again but never answers its probe stops the run, named, before the next "
               "series",
               never_answers,
               lambda got: got[0] == ("neon stack, after series fan_running rep 1: mfneon-pageserver-1 runs again but "
                                      "did not answer within 120 s (ConnectionRefusedError)", [])
               and got[1] == ("series", "fan_running", 1))

    def probes():
        env = neon.NeonEnv(d, {"reps": 1})
        env.tenant, env.golden = "tn", "gl"
        return [env.probe(f"mfneon-{s}-1") for s in ("pageserver", "safekeeper2", "storage_broker", "other")]
    guard_case("neon: each stack service is probed on its own port (pageserver: the golden timeline; safekeeper N: "
               "its status on its port; the broker: its status), and a service without a probe has none",
               probes, ["http://127.0.0.1:9898/v1/tenant/tn/timeline/gl", "http://127.0.0.1:7672/v1/status",
                        "http://127.0.0.1:50051/status", None])
    guard_case("neon: an excused restart of a service without a probe stops the run, named",
               lambda: neon_series_run([{**ps_, "mfneon-other-1": "pid 5 started 5, restarts 0"}] * 4
                                       + [{**ps_, "mfneon-other-1": "pid 6 started 6, restarts 1"}], oom,
                                       killed=["mfneon-other-1"],
                                       ids={n: f"id-{n}" for n in [*ps_, "mfneon-other-1"]})[0],
               "neon stack, after series fan_running rep 1: no request is known that shows mfneon-other-1 answering")
    guard_case("neon: a stack service that restarted in a series without an oom-kill stops the run after that series",
               lambda: neon_series_run([ps_, ps_, re_, re_, re_], {})[0],
               lambda got: got.startswith("neon stack, after series fan_stopped rep 1: container mfneon-pageserver-1 "
                                          "restarted"))
    guard_case("neon: a restart in the series with a memory limit but no oom-kill found stops the run",
               lambda: neon_series_run([ps_, ps_, ps_, ps_, re_], {"fan_running": None})[0],
               lambda got: got.startswith("neon stack, after series fan_running rep 1: container mfneon-pageserver-1 "
                                          "restarted"))
    guard_case("neon: a stack service gone after a series stops the run, an oom-kill in it or not",
               lambda: neon_series_run([ps_, ps_, ps_, ps_, {"mfneon-safekeeper1-1": ps_["mfneon-safekeeper1-1"]}],
                                       oom)[0],
               lambda got: got.startswith("neon stack, after series fan_running rep 1: container mfneon-pageserver-1 "
                                          "running at the start is gone"))
    guard_case("neon: a stack service that restarted before the series stops the run, whatever a series finds later",
               lambda: neon_series_run([ps_, re_, re_, re_, re_], oom)[0],
               lambda got: got.startswith("neon stack, before the series: container mfneon-pageserver-1 restarted"))

# ---- bench.py under run.sh: its launcher's asynchronous subshell starts it with SIGINT ignored, which Python keeps
# (the control child shows the inheritance); bench.py puts Python's handler back, so run.sh's INT ends it
SIGINT_CHILD = ("import signal, sys, time, types; sys.modules['psycopg'] = types.ModuleType('psycopg'); "
                "sys.path.insert(0, sys.argv[1]); sys.argv[2] == 'bench' and __import__('bench'); "
                "print('ready', flush=True); time.sleep(30)")


def int_ignored_child(what):
    """The child's exit status after an INT, or why there is none. sys.argv was replaced above, so the guest directory
    is taken from bench itself; a child that never got ready (bench not imported) is no exit on INT."""
    import signal
    p = subprocess.Popen([sys.executable, "-B", "-c", SIGINT_CHILD, os.path.dirname(bench.__file__), what],
                         stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                         preexec_fn=lambda: signal.signal(signal.SIGINT, signal.SIG_IGN))
    if p.stdout.readline() != b"ready\n":
        p.kill()
        p.wait()
        return "never ready"
    p.send_signal(signal.SIGINT)
    try:
        return p.wait(timeout=5)
    except subprocess.TimeoutExpired:
        p.kill()
        p.wait()
        return "still running 5 s after INT"


got = (int_ignored_child("control"), int_ignored_child("bench"))
# an uncaught KeyboardInterrupt ends Python by SIGINT itself: exit status -SIGINT
report("bench.py: started with SIGINT ignored (as run.sh's launcher starts it), it still exits on INT; a plain Python "
       "started so does not", got == ("still running 5 s after INT", -2), got)
sys.exit(0 if ok else 1)
