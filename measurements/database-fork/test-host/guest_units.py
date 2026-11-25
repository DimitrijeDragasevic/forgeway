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


# ---- common.alloc_reading: a write during the walks, removed files still open, the split of a reading
class Disk:
    """A data disk whose allocation (btrfs filesystem df) shows a write only after a sync, while the walks
    (compsize) see it at once, as btrfs does with delayed allocation and delayed references."""
    def __init__(self, write_on_walk=0, held=(), always_moving=False):
        self.alloc, self.files, self.pending = 3_000_000, 3_000_000, 0
        self.write_on_walk, self.held, self.always_moving = write_on_walk, list(held), always_moving
        self.syncs, self.sleeps, self.logs, self.now = 0, [], [], 0.0

    def btrfs_alloc(self):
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
        return self.held.pop(0) if self.held else []

    def sleep(self, s):
        self.sleeps.append(s)
        self.now += s


src = tempfile.mkdtemp()
for e in ("base", "pg_wal", "global") + C.XACT_DIRS:
    os.mkdir(os.path.join(src, e))
saved = {k: getattr(C, k) for k in ("settle_disk", "fs_sync", "btrfs_alloc", "compsize_bytes", "wal_bytes",
                                    "held_deleted", "time", "log")}


def reading(disk, **limits):
    for k in ("btrfs_alloc", "fs_sync", "compsize_bytes", "held_deleted"):
        setattr(C, k, getattr(disk, k))
    C.settle_disk, C.wal_bytes, C.log = (lambda s: None), (lambda dd: 100_000), disk.logs.append
    C.time = types.SimpleNamespace(monotonic=lambda: disk.now, sleep=disk.sleep)
    old = {k: getattr(C, k) for k in limits}
    for k, v in limits.items():
        setattr(C, k, v)
    try:
        return C.alloc_reading([], [], src)
    except C.Stop as e:
        return e
    finally:
        for k, v in old.items():
            setattr(C, k, v)


disk = Disk()
r = reading(disk)
report("a reading splits the data allocation into its parts, WAL out, every part where it is",
       r == {"data": 2_900_000, "meta": 1_000_000, "unacc": 0, "src_xact": 200_000, "src_other": 1_000_000,
             "elsewhere": 1_700_000} and not disk.logs, (r, disk.logs))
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
disk = Disk(held=[[("walwriter", seg)]] * 3)
r = reading(disk)
report("a removed WAL segment still open is waited for, logged with its holder, and synced before the reading",
       isinstance(r, dict) and r["unacc"] == 0 and len(disk.sleeps) == 3 and disk.syncs == 2
       and len(disk.logs) == 1 and f"{seg} held by walwriter" in disk.logs[0], (r, disk.sleeps, disk.syncs, disk.logs))
disk = Disk(held=[[("backend", seg)]] * 1000)
r = reading(disk, HELD_LIMIT_S=2)
report("a removed file held past the limit stops the run with the file and its holder",
       isinstance(r, C.Stop) and f"{seg} held by backend" in str(r) and "waited 2 s" in str(r), r)
for k, v in saved.items():
    setattr(C, k, v)

finds = ("/proc/41/fd\t/mnt/data/src/pg_wal/000000010000000000000003 (deleted)\n"
         "/proc/42/fd\t/mnt/data/forks/f_dump_loaded_1/base/16384/16397 (deleted)\n"
         "/proc/42/fd\t/mnt/data/forks/f_dump_loaded_1/base/16384/16397 (deleted)\n")
titles = {"41": "postgres: walwriter ", "42": "postgres: postgres bench 127.0.0.1(5432) idle"}
saved_sudo, saved_title = C.sudo, C.proc_title
C.sudo = lambda *a, **k: types.SimpleNamespace(stdout=finds, returncode=0)
C.proc_title = titles.get
got = C.held_deleted()
C.sudo, C.proc_title = saved_sudo, saved_title
report("removed files still open are named by their path on the data disk and their holder, each once",
       got == [("backend", "forks/f_dump_loaded_1/base/16384/16397"), ("walwriter", seg)], got)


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


class Stopped(Exception):
    pass


for cond in ("ckpt", "dirty", "pristine"):
    fresh()
    taken = []
    b.prep, b.src, b.srcT = (lambda scan=True: None), None, None
    b.reading = lambda full=False: taken.append(full) or {"data": 0, "meta": 0, "unacc": 0}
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
b.reading = lambda full=False: steps.append(f"reading full={full}")
b.idle_median = {}
b.nofork_windows = lambda waits, exp, rep, env, prefix: steps.append("load")
b.src = types.SimpleNamespace(env=lambda: {})
b.loaded_nofork(1)
report("the no-fork unit starts its load after the same preparation and full reading as the loaded unit",
       steps == ["prep", "reading full=True", "load"], steps)

import neon   # noqa: E402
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
        row("neon", "idle_ckpt", 1, "write_xacts", 4000)]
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
sys.exit(0 if ok else 1)
