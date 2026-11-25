"""Proofs of guest code that need no VM: python3 test-host/guest_units.py GUEST_DIR.
The clock-step handling (bench.py's clocked, common.py's ClockWatch) and the summary's counts (summarize.py).
Imports bench.py with a stand-in for psycopg; no server, disk or clock is touched."""
import contextlib
import csv
import io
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
    b.clocked("loaded dump 1", lambda: unit(fail), only_on_failure=on_failure)
    got = [(r["experiment"], r["metric"]) for r in csv.DictReader(open(f"{d}/raw.csv"))]
    report(name, got == want, got)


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
        row("dump", "loaded_nofork_repeated", 2, "clock_step_us", 150000)]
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
sys.exit(0 if ok else 1)
