"""Proofs of guest code that need no VM: python3 test-host/guest_units.py GUEST_DIR.
The clock-step handling (bench.py's clocked, common.py's ClockWatch), the disk reading (common.py's alloc_reading),
the room checks and timings of a unit (bench.py) and the summary (summarize.py).
Imports bench.py with a stand-in for psycopg; no server, disk or clock is touched."""
import contextlib
import csv
import io
import os
import sys
import tempfile
import threading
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
HELD_BYTES = 16 << 20      # one removed WAL segment still open, all of its extents its own


class Disk:
    """A data disk whose allocation (btrfs filesystem df) shows a write only after a sync, while the walks
    (compsize) see it at once, as btrfs does with delayed allocation and delayed references.
    held: what held_deleted answers, call by call, then held_forever on every later call. A removed file still open
    is allocated (held_bytes) and no walk sees it. counts: what the held-bytes count answers, call by call (a value,
    or an exception it raises), then held_bytes."""
    def __init__(self, write_on_walk=0, held=(), always_moving=False, held_forever=(), held_bytes=0, counts=()):
        self.alloc, self.files, self.pending = 3_000_000 + held_bytes, 3_000_000, 0
        self.write_on_walk, self.held, self.always_moving = write_on_walk, list(held), always_moving
        self.held_forever, self.held_bytes, self.counts, self.counted = list(held_forever), held_bytes, list(counts), []
        self.syncs, self.sleeps, self.logs, self.now, self.reads = 0, [], [], 0.0, 0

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

    def held_deleted(self):
        return self.held.pop(0) if self.held else list(self.held_forever)

    def held_wal_bytes(self, fd_paths):
        self.counted.append((list(fd_paths), self.syncs))
        if not fd_paths:
            return 0
        c = self.counts.pop(0) if self.counts else self.held_bytes
        if isinstance(c, Exception):
            raise c
        return c

    def sleep(self, s):
        self.sleeps.append(s)
        self.now += s


src = tempfile.mkdtemp()
for e in ("base", "pg_wal", "global") + C.XACT_DIRS:
    os.mkdir(os.path.join(src, e))
saved = {k: getattr(C, k) for k in ("settle_disk", "fs_sync", "btrfs_alloc", "compsize_bytes", "wal_bytes",
                                    "held_deleted", "held_wal_bytes", "time", "log", "maintenance_state")}
LIVE = [os.path.join(C.MNT, "src")]     # the live clusters' data directories, as alloc_reading is given them
IDLE = {"autovacuum_on": False, "workers": 0, "vacuums": 0, "analyzes": 0}


def busy(**k):
    return dict(IDLE, **k)


def reading(disk, servers=(), states=(), **limits):
    """states: what maintenance_state answers, call by call (IDLE once the list is used up)."""
    for k in ("btrfs_alloc", "fs_sync", "compsize_bytes", "held_deleted", "held_wal_bytes"):
        setattr(C, k, getattr(disk, k))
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
    finally:
        for k, v in old.items():
            setattr(C, k, v)


disk = Disk()
r = reading(disk)
report("a reading splits the data allocation into its parts, WAL out, every part where it is",
       r == {"data": 2_900_000, "meta": 1_000_000, "unacc": 0, "src_xact": 200_000, "src_other": 1_000_000,
             "elsewhere": 1_700_000, "held_wal": 0} and not disk.logs, (r, disk.logs))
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
                    "forks/f_snap_loaded_1/pg_wal/000000010000000000000003")):
    disk = Disk(held_forever=[("backend", path, "/proc/42/fd/9")])
    r = reading(disk, HELD_LIMIT_S=2)
    report(f"{name}, held past the limit, stops the run with the file and its holder",
           isinstance(r, C.Stop) and f"{path} held by backend" in str(r) and "waited 2 s" in str(r) and not disk.counted, r)
# the background writer keeps the segment it last wrote WAL to open until it writes WAL into another, which an idle
# source may never do: at 18b566b the reading waited for it and stopped the run after HELD_LIMIT_S
disk = Disk(held_forever=BGW, held_bytes=HELD_BYTES)
r = reading(disk)
report("a removed WAL segment held open forever is counted as WAL, out of data and unacc, at once, with one log line "
       "naming its holder, and counted only after the reading's sync",
       isinstance(r, dict) and r["data"] == 3_000_000 - 100_000 and r["unacc"] == 0 and r["held_wal"] == HELD_BYTES
       and r["elsewhere"] == 1_700_000 and not disk.sleeps and disk.counted == [(["/proc/41/fd/7"], 1)]
       and len(disk.logs) == 1 and f"{seg} held by background writer" in disk.logs[0]
       and f"counted {HELD_BYTES} bytes" in disk.logs[0], (r, disk.sleeps, disk.counted, disk.logs))
disk = Disk(held_forever=BGW + [("backend", seg, "/proc/42/fd/3")], held_bytes=HELD_BYTES)
r = reading(disk)
report("one segment held by two processes is counted from both fds in one count and named once per holder",
       isinstance(r, dict) and r["held_wal"] == HELD_BYTES and disk.counted == [(["/proc/41/fd/7", "/proc/42/fd/3"], 1)]
       and disk.logs[0].count(seg) == 2, (r, disk.counted, disk.logs))
disk = Disk(held_forever=BGW, held_bytes=HELD_BYTES, counts=[C.HeldCountFailed("ENOENT")])
r = reading(disk)
report("a count that fails (its holder closed the file in between) takes the reading again, as a moved allocation "
       "does, and is never taken as 0",
       isinstance(r, dict) and r["held_wal"] == HELD_BYTES and r["data"] == 2_900_000 and disk.sleeps == [C.READ_PAUSE_S]
       and "failed (ENOENT)" in disk.logs[0] and "accepted at try 2" in disk.logs[-1], (r, disk.sleeps, disk.logs))
disk = Disk(held_forever=BGW, held_bytes=HELD_BYTES, counts=[C.HeldCountFailed("ENOENT")] * C.READ_TRIES)
r = reading(disk)
report("a count that fails in every try stops the run with why, and no reading is returned",
       isinstance(r, C.Stop) and "failed (ENOENT)" in str(r) and len(disk.counted) == C.READ_TRIES, r)
disk = Disk(held=[[]], held_forever=BGW, held_bytes=HELD_BYTES)
r = reading(disk)
report("a WAL segment removed while a try was read (held at its end, not at its start) takes the reading again",
       isinstance(r, dict) and r["held_wal"] == HELD_BYTES and r["data"] == 2_900_000 and disk.sleeps == [C.READ_PAUSE_S]
       and "WAL segments still open changed" in disk.logs[0] and len(disk.counted) == 1, (r, disk.sleeps, disk.logs))
disk = Disk(held=[BGW], held_bytes=0)
r = reading(disk)
report("a WAL segment closed while a try was read (held at its start, not at its end) takes the reading again",
       isinstance(r, dict) and r["held_wal"] == 0 and disk.sleeps == [C.READ_PAUSE_S]
       and "WAL segments still open changed" in disk.logs[0], (r, disk.sleeps, disk.logs))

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
titles = {"41": "postgres: background writer ", "42": "postgres: postgres bench 127.0.0.1(5432) idle"}
saved_sudo, saved_title = C.sudo, C.proc_title
C.sudo = lambda *a, **k: types.SimpleNamespace(stdout=finds, returncode=0)
C.proc_title = titles.get
got = C.held_deleted()
C.sudo, C.proc_title = saved_sudo, saved_title
report("removed files still open are named by their path on the data disk, their holder and each fd that holds them",
       got == [("backend", rel, "/proc/42/fd/11"), ("backend", rel, "/proc/42/fd/9"),
               ("background writer", seg, "/proc/41/fd/7")], got)
report("a file held by two fds of one holder is described once",
       C.describe_held(got) == f"{rel} held by backend; {seg} held by background writer", C.describe_held(got))
wal_cases = [(seg, True), ("src/pg_wal/000000010000000000000003.partial", False), ("src/pg_wal/00000002.history", False),
             ("src/base/16384/16397", False), ("forks/f_snap_loaded_1/pg_wal/000000010000000000000003", False)]
got = [(p, C.is_wal(p, LIVE)) for p, _ in wal_cases]
report("a WAL segment is a 24-hex-digit file directly in a live cluster's pg_wal, and nothing else", got == wal_cases, got)
calls = []
def fake_sudo(*a, **k):
    calls.append(a)
    return fake_sudo.answer
C.sudo = fake_sudo
results = []
for answer in (types.SimpleNamespace(returncode=0, stdout="16777216\n", stderr=""),
               types.SimpleNamespace(returncode=1, stdout="", stderr="ENOENT\n"),
               types.SimpleNamespace(returncode=0, stdout="", stderr="")):
    fake_sudo.answer = answer
    try:
        results.append(C.held_wal_bytes(["/proc/41/fd/7"]))
    except C.HeldCountFailed as e:
        results.append(f"failed: {e}")
n_calls = len(calls)
results.append(C.held_wal_bytes([]))
C.sudo = saved_sudo
report("the held-bytes count gives the helper's integer, its one-line error as a failure, no output as a failure, and "
       "0 without running it when nothing is held",
       results == [16777216, "failed: ENOENT", "failed: exit 0", 0] and n_calls == 3 == len(calls)
       and calls[0][:2] == ("python3", C.HELDWAL), (results, calls))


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
C.alloc_reading = lambda servers, datadirs, src_dir=None: {"data": 1, "meta": 1, "held_wal": HELD_BYTES if src_dir else 0}
b.driver, b.forks, b.src, b.src_dir = None, [], None, "/mnt/data/src"
try:
    bench.Bench.reading(b, "snap", "idle_ckpt", 2, "u0", full=True)
    bench.Bench.reading(b, "snap", "series_fan", 1, "with 3 forks", k=3)
finally:
    C.alloc_reading = saved_reading
hr = [(r["method"], r["experiment"], r["rep"], r["k"], r["metric"], r["value"]) for r in csv.DictReader(open(f"{d}/raw.csv"))]
report("every reading records the held WAL it counted, 0 included, under its unit (and fork count in a series)",
       hr == [("snap", "idle_ckpt", "2", "", "held_wal_bytes", str(HELD_BYTES)),
              ("snap", "series_fan", "1", "3", "held_wal_bytes", "0")], hr)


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
        row("snap", "idle_ckpt", 1, "held_wal_bytes", 0), row("snap", "idle_ckpt", 1, "held_wal_bytes", 9379840),
        row("dump", "idle_ckpt", 0, "held_wal_bytes", 16777216), dict(row("snap", "series_fan", 1, "held_wal_bytes", 0), k="2")]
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
       "| 1 pg_dump | pg_restore | 2 | 49,152 (40,960 to 57,344) | 4,096 (0 to 8,192) | 12,000 (10,000 to 14,000) "
       "| 4.10 (4.10 to 4.10) |" in out and "| 4 btrfs snapshot | 1 | 49,152 | 73,728 | 12,000 | 4.10 |" in out
       and "| 5 Neon branch | 0 |" not in out, out)
report("the summary lists an attempt stopped by an exception", "- dump loaded_repeated stopped: Stop: a reason" in out, out)
report("the summary counts the readings that counted removed WAL segments still open as WAL, the warm-up's included, "
       "with the largest, and keeps them out of the tables",
       "Readings with removed WAL segments still open (held_wal_bytes, counted as WAL): 2 of 4 readings; largest "
       "16,777,216 bytes" in out and "| held_wal_bytes |" not in out, out)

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
sys.exit(0 if ok else 1)
