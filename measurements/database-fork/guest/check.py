#!/usr/bin/env python3
"""Fail a subject's run (exit 1) when a result the README relies on does not hold. Standard library only.

usage: check.py SUBJECT_DIR [--min-n N] [--no-neon]     checks SUBJECT_DIR/raw.csv, prints one line per failure
       check.py --selftest                              shows that every rule below can fail

Rules:
  failed       any row with metric `failed` (a fork that did not answer, under load or not, a write test that
               printed no result, a unit whose clock stepped twice, a run that stopped); a refusal under load is
               recorded as `refused` and passes only when its note is PostgreSQL's own message (loaded_outcome)
  verified     every `complete`, `independent` and `consistent` flag is 1 (`consistent` of method 4b, a
               non-atomic copy of a live data directory, is a result and is not gated)
  series       a series ended by anything other than a stated physical limit or its planned length
  count        every metric of the unit experiments, and every series' fork count, has at least N values (under
               load: answers and refusals together, and the source's window figures)
  control      no control difference (two readings with nothing in between) is larger than CONTROL_BOUND
  disk         no disk figure is below minus the noise floor (left_on_source is a result and is not gated)
  accounting   in units with an idle source (and the never-forked baseline), every data byte stays accounted for
               by file: the data allocated that no file references does not change between any two readings
               (unacc_change_*), nothing is left anywhere but in the source cluster once the fork is dropped
               (left_elsewhere_bytes) and no file of the fork is left (fork_files_left). The data growth after the
               writes then differs from the space freed by the drop by exactly what the unit left in the source
               cluster, recorded as its transaction status (left_src_xact_bytes) and the rest (left_src_other_bytes)
  repeated     a unit repeated because the guest clock stepped keeps its first attempt under `<experiment>_repeated`,
               which must carry the step (clock_step_us); its timings, counts and disk figures are not gated
  stopped      an attempt that raised an exception is kept (as a `stopped` row) only in a repeated attempt, and
               only when the exception is not the harness's own check (Fatal, Stop), which a clock step cannot
               cause; every stopped row that passes is printed as a note, so it never passes unseen
  oom          the run records its count of the kernel's oom-kills (oom_kills); a kill is a run condition, not a
               failure: each is printed as a note, with the series it stopped, if any (bench.py's OomGuard)
The noise floor of a quantity (allocated data, allocated metadata, exclusive bytes, Neon directory sizes) is the
largest absolute control difference. The accounting differences have no tolerance: both readings count the same
extents (btrfs's data allocation, and compsize's count of the extents the files reference, each extent once).
"""
import csv
import os
import re
import sys
from collections import defaultdict

UNIT_EXPERIMENTS = ("idle_ckpt", "idle_dirty", "loaded", "loaded_nofork", "control")
LOADED = ("dump", "wal_log", "file_clone", "snap", "cpreflink")
EXPECTED = {   # (experiment, method): metric that must have N values; loaded counts answers and refusals together
    ("idle_ckpt", "source"): "write_tps",
    **{("idle_ckpt", m): "time_to_answer_ms" for m in ("dump", "wal_log", "file_copy", "file_clone", "snap")},
    **{("idle_dirty", m): "time_to_answer_ms" for m in ("dump", "wal_log", "file_copy", "file_clone", "snap")},
    **{("loaded", m): "answered_or_refused" for m in LOADED},
    **{("loaded_nofork", m): "src_tps_window" for m in LOADED},
    **{(f"series_{mode}", m): "forks_made" for m, mode in (
        ("dump", "fan"), ("dump", "chain"), ("wal_log", "fan"), ("wal_log", "chain"), ("file_copy", "fan"),
        ("file_copy", "chain"), ("file_clone", "fan"), ("file_clone", "chain"), ("snap", "fan_running"),
        ("snap", "fan_stopped"), ("snap", "chain"))},
}
EXPECTED_NEON = {("idle_ckpt", "neon"): "time_to_answer_ms", ("idle_ckpt", "neon_source"): "write_tps",
                 ("idle_dirty", "neon"): "time_to_answer_ms", ("loaded", "neon"): "answered_or_refused",
                 ("loaded_nofork", "neon"): "src_tps_window",
                 **{(f"series_{m}", "neon"): "forks_made" for m in ("fan_running", "fan_stopped", "chain")}}
REFUSAL_RE = re.compile(r'^source database "[a-z0-9_]+" is being accessed by other users'
                        r'( \(There (is|are) \d+ other sessions? using the database\.\))?$')
# The largest control difference each quantity may have before the subject is rejected. The quick runs saw at
# most one 4 KiB data block, one 16 KiB metadata node and nothing else; each bound allows four times that (one
# node for exclusive bytes and Neon sizes) and stays below the smallest disk figure the summary reports (20 KiB).
CONTROL_BOUND = {"data": 16384, "meta": 65536, "excl": 16384, "neon": 16384}
ACCOUNTED = ("idle_ckpt", "control")   # experiments whose accounting is gated
# A first attempt kept for a clock step is held to the rules on what a fork is (failed, refused, complete,
# independent, consistent); the step excuses only its timings, counts and disk figures. One failure is excused: a
# Neon idle fork that never answered, since neon.py repeats an idle unit only for a step inside the timed fork
# (whose deadlines are HTTP and container timeouts on the wall clock).
NEON_IDLE_REPEATED = ("idle_ckpt_repeated", "idle_dirty_repeated")
# The note of a `stopped` row begins with the exception's type (bench.py's clocked); these are the harness's own.
HARNESS_STOPS = ("Fatal:", "Stop:")


def loaded_outcome(answered, fork_made, err):
    """What a fork attempt under load counts as: 'answered'; 'refused' when no fork was made and the error is
    PostgreSQL's refusal to copy a template that other sessions use; anything else 'failed'."""
    if answered:
        return "answered"
    if not fork_made and REFUSAL_RE.match(" ".join((err or "").split())):
        return "refused"
    return "failed"


def quantity(metric):
    """Which noise floor applies to a disk metric, or None for a metric that is not a disk figure."""
    if not metric.endswith("_bytes") or metric.startswith("wal_"):
        return None
    if metric.startswith("alloc_data_"):
        return "data"
    if metric.startswith("alloc_meta_"):
        return "meta"
    if metric.startswith("excl_"):
        return "excl"
    if metric.startswith("neon_"):
        return "neon"
    return None


def floors(rows):
    fl = {"data": 0, "meta": 0, "excl": 0, "neon": 0}
    for r in rows:
        m = r["metric"]
        if r["experiment"] == "control":
            q = "excl" if m == "control_excl_bytes" else quantity(m)
            if q:
                fl[q] = max(fl[q], abs(int(r["value"])))
    return fl


def check(rows, min_n, neon=True):
    bad = []
    if not rows:
        return ["no results were recorded"]
    fl = floors(rows)
    for q, v in fl.items():
        if v > CONTROL_BOUND[q]:
            bad.append(f"a {q} control difference of {v} bytes is above its bound {CONTROL_BOUND[q]}")
    count = defaultdict(int)
    repeated = defaultdict(set)
    for r in rows:
        if r["experiment"].endswith("_repeated"):
            repeated[(r["method"], r["experiment"], r["rep"])].add(r["metric"])
    for r in rows:
        m, e, k, v = r["method"], r["experiment"], r["metric"], r["value"]
        where = f"{m} {e} rep {r['rep']}" + (f" k {r['k']}" if r["k"] else "")
        first = e.endswith("_repeated")
        if k == "failed":
            if not (first and m == "neon" and e in NEON_IDLE_REPEATED
                    and "time_to_answer_ms" not in repeated[(m, e, r["rep"])]):
                bad.append(f"{where}: failed: {r['note']}")
        elif k == "refused" and not REFUSAL_RE.match(r["note"]):
            bad.append(f"{where}: refusal without PostgreSQL's message: {r['note']}")
        elif k in ("complete", "independent") and v != "1":
            bad.append(f"{where}: {k} = {v} ({r['note']})")
        elif k == "consistent" and v != "1" and m != "cpreflink":
            bad.append(f"{where}: the fork is not a consistent point in time ({r['note']})")
        elif k == "stopped" and not first:
            bad.append(f"{where}: stopped outside a repeated attempt: {r['note']}")
        elif k == "stopped" and r["note"].startswith(HARNESS_STOPS):
            bad.append(f"{where}: stopped by the harness's own check, which a clock step does not excuse: {r['note']}")
        if first:
            continue
        if k == "forks_made" and not r["note"].startswith(("limit: ", "planned: ")):
            bad.append(f"{where}: series ended by {r['note']!r}, not by a physical limit or its planned length")
        elif e in ACCOUNTED and (k.startswith("unacc_change_") or k in ("left_elsewhere_bytes", "fork_files_left")) and v != "0":
            bad.append(f"{where}: {k} = {v}, not 0: data on the disk is not accounted for by the source cluster")
        q = quantity(k)
        if q and e != "control" and "left_on_source" not in k and int(v) < -fl[q]:
            bad.append(f"{where}: {k} = {v}, below minus the noise floor {fl[q]}")
        if e in UNIT_EXPERIMENTS and r["rep"] not in ("-", "0"):
            count[(e, m, k)] += 1
            if e == "loaded" and k in ("time_to_answer_ms", "refused"):
                count[(e, m, "answered_or_refused")] += 1
        if e.startswith("series_") and k == "forks_made":
            count[(e, m, k)] += 1
    if not any(r["experiment"] == "run" and r["metric"] == "oom_kills" for r in rows):
        bad.append("the run has no count of the kernel's oom-kills (oom_kills)")
    for (m, e, rep), ks in sorted(repeated.items()):
        if "clock_step_us" not in ks:
            bad.append(f"{m} {e} rep {rep}: a repeated unit without the clock step it was repeated for")
    for (e, m, k), n in sorted(count.items()):
        # under load a method may answer in some repetitions and be refused in others: what must reach N there
        # is answers and refusals together (EXPECTED) and the source's window figures, recorded either way
        if e == "loaded" and not k.startswith("src_"):
            continue
        if e in UNIT_EXPERIMENTS and n < min_n:
            bad.append(f"{m} {e}: {k} has {n} values, fewer than {min_n}")
    for (e, m), k in {**EXPECTED, **(EXPECTED_NEON if neon else {})}.items():
        if count[(e, m, k)] < min_n:
            bad.append(f"{m} {e}: {k} has {count[(e, m, k)]} values, fewer than {min_n}")
    return bad


def kept_stops(rows):
    """The stopped attempts that the rules let pass (each repeated for its clock step), one line each."""
    return [f"{r['method']} {r['experiment']} rep {r['rep']}: an attempt stopped by an exception, repeated for its "
            f"clock step: {r['note']}" for r in rows if r["metric"] == "stopped"
            and r["experiment"].endswith("_repeated") and not r["note"].startswith(HARNESS_STOPS)]


def oom_notes(rows):
    """One line per oom-kill of the run, with the series it stopped, if any."""
    stopped = {r["value"]: f"{r['method']} {r['experiment']} rep {r['rep']}, found at "
                           f"{r['note'].partition('found at ')[2] or 'fork ' + r['k']}"
               for r in rows if r["metric"] == "oom_kill" and r["experiment"].startswith("series_")}
    return [f"the kernel killed process {r['value']} (oom-kill) at {r['note']}; "
            + (f"it stopped {stopped[r['value']]}" if r["value"] in stopped else "no series was stopped by it")
            for r in rows if r["experiment"] == "run" and r["metric"] == "oom_kill"]


def stack_notes(rows):
    """One line per series whose memory limit excused a restart of a Neon stack service (neon.py check_stack): the
    count and the services."""
    return [f"{r['method']} {r['experiment']} rep {r['rep']}: {r['value']} stack service restart(s) excused as part of "
            f"the series' memory limit (an oom-kill named the container): "
            f"{r['note'][len('services '):].partition(':')[0] if r['note'].startswith('services ') else 'service not named'}"
            for r in rows if r["metric"] == "stack_restarts"]


def read(path):
    with open(path) as f:
        return list(csv.DictReader(f))


# ---------------------------------------------------------------- self test
def _good(min_n):
    rows = []
    def add(m, e, rep, k, v, note="", kk=""):
        rows.append(dict(subject="t", method=m, experiment=e, rep=str(rep), k=str(kk), metric=k, value=str(v), unit="", note=note))
    for (e, m), k in {**EXPECTED, **EXPECTED_NEON}.items():
        for rep in range(1, min_n + 1):
            if k == "forks_made":
                add(m, e, rep, k, 3, "planned: all 3 forks made", 3)
            elif k == "answered_or_refused":
                add(m, e, rep, "time_to_answer_ms", 12.5)
            else:
                add(m, e, rep, k, 12.5)
    for rep in range(1, min_n + 1):
        add("snap", "control", rep, "alloc_data_control_bytes", 4096)
        add("snap", "control", rep, "unacc_change_control_bytes", 0)
        add("snap", "idle_ckpt", rep, "alloc_data_after_writes_bytes", 50_000_000)
        add("snap", "idle_ckpt", rep, "alloc_data_freed_on_drop_bytes", 50_000_000 - 73_728)
        add("snap", "idle_ckpt", rep, "left_src_other_bytes", 73_728)
        for k in ("unacc_change_after_writes_bytes", "unacc_change_after_drop_bytes", "left_elsewhere_bytes", "fork_files_left"):
            add("snap", "idle_ckpt", rep, k, 0)
        add("snap", "idle_ckpt", rep, "complete", 1)
        add("snap", "idle_ckpt", rep, "independent", 1)
        add("snap", "loaded", rep, "consistent", 1)
        add("snap", "loaded", rep, "alloc_data_left_on_source_bytes", 100_000_000)
        add("cpreflink", "loaded", rep, "consistent", 1)
    add("-", "run", "-", "oom_kills", 0)
    return rows


def selftest():
    import copy
    n = 3
    good = _good(n)
    assert check(good, n) == [], check(good, n)
    def mutated(*fns):
        rows = copy.deepcopy(good)
        for fn in fns:
            fn(rows)
        return rows
    def setv(match, value=None, note=None):
        def fn(rows):
            r = next(r for r in rows if all(r[a] == b for a, b in match.items()))
            if value is not None:
                r["value"] = str(value)
            if note is not None:
                r["note"] = note
        return fn
    def drop(match):
        def fn(rows):
            rows.remove(next(r for r in rows if all(r[a] == b for a, b in match.items())))
        return fn
    def append(**kw):
        def fn(rows):
            rows.append(dict(dict(subject="t", rep="1", k="", unit="", note="", value="1"), **kw))
        return fn
    loaded_dump = {"method": "dump", "experiment": "loaded", "metric": "time_to_answer_ms", "rep": "1"}
    refusal = 'source database "bench" is being accessed by other users (There are 4 other sessions using the database.)'
    must_fail = {
        "a refusal without PostgreSQL's message": mutated(append(method="wal_log", experiment="loaded", metric="refused",
                                                                 note="something else")),
        "a series cut short by an error": mutated(setv({"method": "snap", "experiment": "series_chain", "metric": "forks_made"},
                                                       note="error: fork 2 failed")),
        "a metric with fewer than N values": mutated(drop({"method": "wal_log", "experiment": "idle_ckpt",
                                                           "metric": "time_to_answer_ms", "rep": "2"})),
        "a metric of a unit experiment with fewer than N values": mutated(append(method="dump", experiment="idle_ckpt",
                                                                                 metric="write_tps", value="100")),
        "a no-fork window figure with fewer than N values": mutated(drop({"method": "snap", "experiment": "loaded_nofork",
                                                                         "metric": "src_tps_window", "rep": "1"})),
        "a fork missing rows": mutated(setv({"metric": "complete"}, 0)),
        "a fork not independent": mutated(setv({"metric": "independent"}, 0)),
        "an inconsistent fork under load": mutated(setv({"method": "snap", "metric": "consistent"}, 0)),
        "a negative disk figure": mutated(setv({"metric": "alloc_data_after_writes_bytes"}, -8192)),
        "a control difference above its bound, however large the figures": mutated(
            setv({"metric": "alloc_data_control_bytes"}, CONTROL_BOUND["data"] + 4096)),
        "data no file accounts for, appearing during the unit": mutated(setv({"metric": "unacc_change_after_drop_bytes"}, 4096)),
        "data no file accounts for, appearing between two control readings": mutated(setv({"metric": "unacc_change_control_bytes"}, -4096)),
        "data left elsewhere than in the source cluster": mutated(setv({"metric": "left_elsewhere_bytes"}, 4096)),
        "a file of the fork left after the drop": mutated(setv({"metric": "fork_files_left"}, 1)),
        "a repeated unit without the clock step it was repeated for": mutated(append(
            method="dump", experiment="loaded_repeated", metric="time_to_answer_ms", value="5")),
        "a failed fork under load in an attempt repeated for a clock step": mutated(
            append(method="dump", experiment="loaded_repeated", metric="failed", note="no answer before the deadline"),
            append(method="dump", experiment="loaded_repeated", metric="clock_step_us", value="150000")),
        "an inconsistent fork in an attempt repeated for a clock step": mutated(
            append(method="snap", experiment="loaded_repeated", metric="consistent", value="0", note="rows differ"),
            append(method="snap", experiment="loaded_repeated", metric="clock_step_us", value="150000")),
        "a Neon idle failure after its fork answered, in an attempt repeated for a clock step": mutated(
            append(method="neon", experiment="idle_ckpt_repeated", metric="time_to_answer_ms", value="900"),
            append(method="neon", experiment="idle_ckpt_repeated", metric="failed", note="verify failed"),
            append(method="neon", experiment="idle_ckpt_repeated", metric="clock_step_us", value="150000")),
        "a Neon fork under load that did not answer, in an attempt repeated for a clock step": mutated(
            append(method="neon", experiment="loaded_repeated", metric="failed", note="no answer before the deadline"),
            append(method="neon", experiment="loaded_repeated", metric="clock_step_us", value="150000")),
        "a run that stopped": mutated(append(method="-", experiment="run", rep="-", metric="failed", note="Fatal")),
        "an attempt stopped by the harness's own Stop, even with its clock step": mutated(
            append(method="dump", experiment="loaded_repeated", metric="stopped", note="Stop: a reading kept moving"),
            append(method="dump", experiment="loaded_repeated", metric="clock_step_us", value="150000")),
        "an attempt stopped by the harness's own Fatal check, even with its clock step": mutated(
            append(method="neon", experiment="loaded_repeated", metric="stopped", note="Fatal: no answer"),
            append(method="neon", experiment="loaded_repeated", metric="clock_step_us", value="150000")),
        "a stopped row outside a repeated attempt": mutated(
            append(method="dump", experiment="loaded", metric="stopped", note="OperationalError: lost")),
        "no rows at all": [],
        "a run without its count of kernel oom-kills": mutated(drop({"metric": "oom_kills"})),
    }
    must_pass = {
        "values within the floor and a recorded refusal": mutated(
            setv({"metric": "alloc_data_after_writes_bytes"}, -4096), drop(loaded_dump),
            append(method="dump", experiment="loaded", metric="refused", note=refusal)),
        "an inconsistent copy of a live data directory (cpreflink) is a result": mutated(
            setv({"method": "cpreflink", "metric": "consistent"}, 0)),
        "space left on the source below minus the floor is a result": mutated(
            setv({"metric": "alloc_data_left_on_source_bytes"}, -(2 << 20))),
        "a loaded figure other than answers, refusals and the window may have fewer than N values": mutated(
            drop({"method": "snap", "experiment": "loaded", "metric": "consistent", "rep": "1"})),
        "a Neon idle fork that did not answer, in an attempt repeated for a clock step inside the fork": mutated(
            append(method="neon", experiment="idle_ckpt_repeated", metric="failed", note="no answer before the deadline"),
            append(method="neon", experiment="idle_ckpt_repeated", metric="clock_step_us", value="150000")),
        "an attempt stopped by an exception, kept with its clock step": mutated(
            append(method="dump", experiment="loaded_repeated", metric="stopped",
                   note="OperationalError: server closed the connection unexpectedly"),
            append(method="dump", experiment="loaded_repeated", metric="clock_step_us", value="150000")),
        "a first attempt's timings and disk figures are not gated": mutated(
            append(method="dump", experiment="idle_ckpt_repeated", metric="alloc_data_after_writes_bytes", value="-1000000"),
            append(method="dump", experiment="idle_ckpt_repeated", metric="unacc_change_after_drop_bytes", value="8192"),
            append(method="dump", experiment="idle_ckpt_repeated", metric="clock_step_us", value="150000")),
        "accounting figures of a loaded unit are results, not gated": mutated(
            append(method="snap", experiment="loaded", metric="unacc_change_after_drop_bytes", value="16384"),
            append(method="snap", experiment="loaded", metric="left_elsewhere_bytes", value="8192")),
        "an oom-kill that stopped a series is a run condition, not a failure": mutated(
            setv({"metric": "oom_kills"}, 1), append(method="-", experiment="run", rep="-", metric="oom_kill", value="4242",
                                                     note="2026-11-27T01:00:00.000000+00:00 postgres"),
            append(method="snap", experiment="series_fan_running", metric="oom_kill", value="4242", k="2",
                   note="2026-11-27T01:00:00.000000+00:00 postgres: killed by the kernel (oom-kill), found at the verify "
                        "of fork 2 with 3 forks running"),
            setv({"method": "snap", "experiment": "series_fan_running", "metric": "forks_made"},
                 note="limit: memory: the kernel killed 1 process(es) (oom-kill), found at the verify of fork 2 with 3 "
                      "forks running")),
        "a stack service restart excused by its series' oom-kill is a run condition, not a failure": mutated(
            append(method="neon", experiment="series_fan_running", metric="stack_restarts", value="1", unit="count",
                   note="services pageserver: container mfneon-pageserver-1 restarted during the run (started pid 1, "
                        "then pid 2); part of this series' memory limit (an oom-kill of the series named the container)")),
    }
    ok = True
    for name, rows in must_fail.items():
        res = check(rows, n)
        print(f"{'ok  ' if res else 'MISS'} {name}: {res[0] if res else 'not caught'}")
        ok &= bool(res)
    for name, rows in must_pass.items():
        res = check(rows, n)
        print(f"{'ok  ' if not res else 'MISS'} passes: {name}{': ' + res[0] if res else ''}")
        ok &= not res
    kept = kept_stops(must_pass["an attempt stopped by an exception, kept with its clock step"])
    good_note = len(kept) == 1 and "OperationalError" in kept[0]
    print(f"{'ok  ' if good_note else 'MISS'} a stopped attempt that passes is printed as a note: {kept}")
    ok &= good_note
    oom = oom_notes(must_pass["an oom-kill that stopped a series is a run condition, not a failure"])
    good_oom = oom == ["the kernel killed process 4242 (oom-kill) at 2026-11-27T01:00:00.000000+00:00 postgres; it stopped "
                       "snap series_fan_running rep 1, found at the verify of fork 2 with 3 forks running"]
    print(f"{'ok  ' if good_oom else 'MISS'} an oom-kill is printed as a note with the series it stopped: {oom}")
    ok &= good_oom
    stack = stack_notes(must_pass["a stack service restart excused by its series' oom-kill is a run condition, not a "
                                  "failure"])
    good_stack = stack == ["neon series_fan_running rep 1: 1 stack service restart(s) excused as part of the series' "
                           "memory limit (an oom-kill named the container): pageserver"]
    print(f"{'ok  ' if good_stack else 'MISS'} an excused stack restart is printed as a note with its count and service: "
          f"{stack}")
    ok &= good_stack
    outcomes = {   # (answered, fork made, error): outcome under load
        "an answer": ((True, True, None), "answered"),
        "PostgreSQL's refusal, no fork made": ((False, False, refusal), "refused"),
        "PostgreSQL's refusal over several lines": ((False, False, refusal.replace(" (", "\n(")), "refused"),
        "the refusal's text after a fork was made (it then never answered)": ((False, True, refusal), "failed"),
        "another error, no fork made": ((False, False, "server closed the connection unexpectedly"), "failed"),
        "no answer before the deadline": ((False, True, "no answer before the deadline"), "failed"),
    }
    for name, (args, want) in outcomes.items():
        got = loaded_outcome(*args)
        print(f"{'ok  ' if got == want else 'MISS'} under load, {name} is {want}: {got}")
        ok &= got == want
    return 0 if ok else 1


def main():
    args = sys.argv[1:]
    if args == ["--selftest"]:
        sys.exit(selftest())
    min_n = int(args[args.index("--min-n") + 1]) if "--min-n" in args else 5
    path = os.path.join(args[0], "raw.csv")
    rows = read(path) if os.path.exists(path) else []
    bad = check(rows, min_n, neon="--no-neon" not in args)
    for b in bad:
        print("CHECK FAILED:", b)
    for k in kept_stops(rows) + oom_notes(rows) + stack_notes(rows):
        print("NOTE:", k)
    if not bad:
        print("all checks passed")
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
