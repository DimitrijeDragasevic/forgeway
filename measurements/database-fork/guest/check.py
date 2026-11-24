#!/usr/bin/env python3
"""Fail a subject's run (exit 1) when a result the README relies on does not hold. Standard library only.

usage: check.py SUBJECT_DIR [--min-n N] [--no-neon]     checks SUBJECT_DIR/raw.csv, prints one line per failure
       check.py --selftest                              shows that every rule below can fail

Rules:
  failed       any row with metric `failed` (a fork that did not answer, under load or not, a write test that
               printed no result, a run that stopped); a refusal under load is recorded as `refused` and passes
               only when its note is PostgreSQL's own message
  verified     every `complete`, `independent` and `consistent` flag is 1 (`consistent` of method 4b, a
               non-atomic copy of a live data directory, is a result and is not gated)
  series       a series ended by anything other than a stated physical limit or its planned length
  count        every metric of the unit experiments, and every series' fork count, has at least N values
  disk         no disk figure is below minus the noise floor; in units with an idle source the data growth
               from before the fork to after the writes equals the data space freed by dropping the fork, within
               the floor (metadata is reported only: the writes grow btrfs trees that no drop gives back)
The noise floor of a quantity (allocated data, allocated metadata, exclusive bytes) is the largest absolute
difference between two readings taken with nothing in between (the `control` rows), and at least FLOOR_MIN.
"""
import csv
import os
import re
import sys
from collections import defaultdict

UNIT_EXPERIMENTS = ("idle_ckpt", "idle_dirty", "loaded", "control")
EXPECTED = {   # (experiment, method): metric that must have N values; loaded counts answers and refusals together
    ("idle_ckpt", "source"): "write_tps",
    **{("idle_ckpt", m): "time_to_answer_ms" for m in ("dump", "wal_log", "file_copy", "file_clone", "snap")},
    **{("idle_dirty", m): "time_to_answer_ms" for m in ("dump", "wal_log", "file_copy", "file_clone", "snap")},
    **{("loaded", m): "answered_or_refused" for m in ("dump", "wal_log", "file_clone", "snap", "cpreflink")},
    **{(f"series_{mode}", m): "forks_made" for m, mode in (
        ("dump", "fan"), ("dump", "chain"), ("wal_log", "fan"), ("wal_log", "chain"), ("file_copy", "fan"),
        ("file_copy", "chain"), ("file_clone", "fan"), ("file_clone", "chain"), ("snap", "fan_running"),
        ("snap", "fan_stopped"), ("snap", "chain"))},
}
EXPECTED_NEON = {("idle_ckpt", "neon"): "time_to_answer_ms", ("idle_ckpt", "neon_source"): "write_tps",
                 ("idle_dirty", "neon"): "time_to_answer_ms", ("loaded", "neon"): "answered_or_refused",
                 **{(f"series_{m}", "neon"): "forks_made" for m in ("fan_running", "fan_stopped", "chain")}}
REFUSAL_RE = re.compile(r'^source database "[a-z0-9_]+" is being accessed by other users'
                        r'( \(There (is|are) \d+ other sessions? using the database\.\))?$')
FLOOR_MIN = 1 << 20     # 1 MiB: smaller than one 8 KiB page per table of the smallest subject is not resolvable here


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
    return {q: max(v, FLOOR_MIN) for q, v in fl.items()}


def check(rows, min_n, neon=True):
    bad = []
    if not rows:
        return ["no results were recorded"]
    fl = floors(rows)
    count = defaultdict(int)
    for r in rows:
        m, e, k, v = r["method"], r["experiment"], r["metric"], r["value"]
        where = f"{m} {e} rep {r['rep']}" + (f" k {r['k']}" if r["k"] else "")
        if k == "failed":
            bad.append(f"{where}: failed: {r['note']}")
        elif k == "refused" and not REFUSAL_RE.match(r["note"]):
            bad.append(f"{where}: refusal without PostgreSQL's message: {r['note']}")
        elif k in ("complete", "independent") and v != "1":
            bad.append(f"{where}: {k} = {v} ({r['note']})")
        elif k == "consistent" and v != "1" and m != "cpreflink":
            bad.append(f"{where}: the fork is not a consistent point in time ({r['note']})")
        elif k == "forks_made" and not r["note"].startswith(("limit: ", "planned: ")):
            bad.append(f"{where}: series ended by {r['note']!r}, not by a physical limit or its planned length")
        q = quantity(k)
        if q and e != "control" and "left_on_source" not in k and int(v) < -fl[q]:
            bad.append(f"{where}: {k} = {v}, below minus the noise floor {fl[q]}")
        if e in UNIT_EXPERIMENTS and r["rep"] not in ("-", "0"):
            count[(e, m, k)] += 1
            if e == "loaded" and k in ("time_to_answer_ms", "refused"):
                count[(e, m, "answered_or_refused")] += 1
        if e.startswith("series_") and k == "forks_made":
            count[(e, m, k)] += 1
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
    # data growth after writes against data space freed by the drop, per idle unit. Metadata is reported, not
    # checked: the writes' WAL and the source's own trees grow btrfs metadata that no drop gives back.
    by_unit = defaultdict(dict)
    for r in rows:
        if r["experiment"] == "idle_ckpt" and r["metric"].startswith("alloc_data_"):
            by_unit[(r["method"], r["rep"])][r["metric"]] = int(r["value"])
    for (m, rep), d in sorted(by_unit.items()):
        g, f = d.get("alloc_data_after_writes_bytes"), d.get("alloc_data_freed_on_drop_bytes")
        if g is not None and f is not None and abs(g - f) > fl["data"]:
            bad.append(f"{m} idle_ckpt rep {rep}: data growth {g} and space freed on drop {f} differ by more than "
                       f"the noise floor {fl['data']}")
    return bad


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
        add("snap", "idle_ckpt", rep, "alloc_data_after_writes_bytes", 50_000_000)
        add("snap", "idle_ckpt", rep, "alloc_data_freed_on_drop_bytes", 50_000_000 - 4096)
        add("snap", "idle_ckpt", rep, "complete", 1)
        add("snap", "idle_ckpt", rep, "independent", 1)
        add("snap", "loaded", rep, "consistent", 1)
    return rows


def selftest():
    import copy
    n = 3
    good = _good(n)
    assert check(good, n) == [], check(good, n)
    def mutated(fn):
        rows = copy.deepcopy(good)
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
    cases = {
        "a fork under load that never answered": mutated(lambda rows: (drop(loaded_dump)(rows), append(
            method="dump", experiment="loaded", metric="failed", note="no answer before the deadline")(rows))),
        "a refusal without PostgreSQL's message": mutated(append(method="wal_log", experiment="loaded", metric="refused",
                                                                 note="something else")),
        "a series cut short by an error": mutated(setv({"method": "snap", "experiment": "series_chain", "metric": "forks_made"},
                                                       note="error: fork 2 failed")),
        "a metric with fewer than N values": mutated(drop({"method": "wal_log", "experiment": "idle_ckpt",
                                                           "metric": "time_to_answer_ms", "rep": "2"})),
        "a metric of a unit experiment with fewer than N values": mutated(append(method="dump", experiment="idle_ckpt",
                                                                                 metric="write_tps", value="100")),
        "a fork missing rows": mutated(setv({"metric": "complete"}, 0)),
        "a fork not independent": mutated(setv({"metric": "independent"}, 0)),
        "an inconsistent fork under load": mutated(setv({"metric": "consistent"}, 0)),
        "a negative disk figure": mutated(setv({"metric": "alloc_data_after_writes_bytes"}, -(2 << 20))),
        "growth and freed space that disagree": mutated(setv({"metric": "alloc_data_freed_on_drop_bytes"}, 10_000_000)),
        "a run that stopped": mutated(append(method="-", experiment="run", rep="-", metric="failed", note="Fatal")),
        "no rows at all": [],
    }
    ok = True
    for name, rows in cases.items():
        res = check(rows, n)
        print(f"{'ok  ' if res else 'MISS'} {name}: {res[0] if res else 'not caught'}")
        ok &= bool(res)
    # a near-zero negative within the floor and a recorded refusal pass
    fine = mutated(lambda rows: (setv({"metric": "alloc_data_after_writes_bytes"}, -4096)(rows),
                                 setv({"metric": "alloc_data_freed_on_drop_bytes"}, -8192)(rows),
                                 drop(loaded_dump)(rows),
                                 append(method="dump", experiment="loaded", metric="refused",
                                        note='source database "bench" is being accessed by other users (There are 4 other sessions using the database.)')(rows)))
    res = check(fine, n)
    print(f"{'ok  ' if not res else 'MISS'} values within the floor and a recorded refusal pass: {res[:1]}")
    ok &= not res
    return 0 if ok else 1


def main():
    args = sys.argv[1:]
    if args == ["--selftest"]:
        sys.exit(selftest())
    min_n = int(args[args.index("--min-n") + 1]) if "--min-n" in args else 5
    path = os.path.join(args[0], "raw.csv")
    bad = check(read(path) if os.path.exists(path) else [], min_n, neon="--no-neon" not in args)
    for b in bad:
        print("CHECK FAILED:", b)
    if not bad:
        print("all checks passed")
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
