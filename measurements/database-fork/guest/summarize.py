#!/usr/bin/env python3
"""Turn SUBJECT_DIR/raw.csv into markdown on stdout. Standard library only.

Every figure is median (minimum to maximum) over the repetitions, with the count. A disk figure whose
absolute value is below the noise floor of its quantity (check.py) is printed as "below N"."""
import csv
import statistics
import sys
from collections import defaultdict

from check import floors, quantity

NAMES = {
    "source": "source, never forked", "harness": "harness (no fork)",
    "dump": "1 pg_dump | pg_restore", "wal_log": "2 TEMPLATE WAL_LOG", "file_clone": "3 TEMPLATE FILE_COPY clone",
    "file_copy": "3c TEMPLATE FILE_COPY copy", "snap": "4 btrfs snapshot", "cpreflink": "4b cp --reflink, live",
    "neon": "5 Neon branch", "neon_source": "5 Neon source, never forked",
}
ORDER = list(NAMES)
EXPERIMENTS = [
    ("harness", "Harness overhead: the first-answer poll against the source, no fork"),
    ("idle_ckpt", "Idle source, checkpointed just before the fork"),
    ("idle_dirty", "Idle source with unflushed changes, no session connected"),
    ("idle_pristine", "Control: source not scanned before the fork (one repetition)"),
    ("control", "Controls: two readings with nothing in between"),
    ("loaded", "Source under load (pgbench -c4 -j4 running during the fork)"),
]


def num(x):
    try:
        return float(x)
    except ValueError:
        return None


def fmt(v, unit, q, fl):
    if q and abs(v) < fl[q]:
        return f"below {fl[q] / 1e6:.1f} MB"
    if unit == "bytes":
        return f"{v / 1e6:,.1f} MB"
    if unit == "ms":
        return f"{v / 1000:,.2f} s" if abs(v) >= 1000 else f"{v:,.1f} ms"
    return f"{v:,.6g}"


def cell(vals, unit, q, fl):
    if not vals:
        return "-"
    med = statistics.median(vals)
    if len(vals) == 1:
        return fmt(med, unit, q, fl)
    return f"{fmt(med, unit, q, fl)} ({fmt(min(vals), unit, q, fl)} to {fmt(max(vals), unit, q, fl)})"


def main():
    d = sys.argv[1]
    rows = list(csv.DictReader(open(f"{d}/raw.csv")))
    fl = floors(rows) if rows else {}
    subject = rows[0]["subject"] if rows else "?"
    print(f"# {subject}\n")
    setup = [r for r in rows if r["experiment"] == "setup"]
    if setup:
        print("Setup: " + "; ".join(f"{r['method'] + ' ' if r['method'] != '-' else ''}{r['metric']} = {r['value']} {r['unit']}".rstrip()
                                    for r in setup) + "\n")
    if fl:
        print("Noise floor (largest control difference, at least 1 MiB): " +
              ", ".join(f"{q} {v:,} bytes" for q, v in fl.items()) + "\n")
    for exp, title in EXPERIMENTS:
        g = defaultdict(list)
        units = {}
        for r in rows:
            if r["experiment"] == exp and r["rep"] != "0":
                v = num(r["value"])
                if v is not None:
                    g[(r["method"], r["metric"])].append(v)
                    units[r["metric"]] = r["unit"]
        if not g:
            continue
        print(f"## {title}\n\n| method | metric | n | median (min to max) |\n|---|---|---|---|")
        for (m, k), vals in sorted(g.items(), key=lambda x: (ORDER.index(x[0][0]) if x[0][0] in ORDER else 99, x[0][1])):
            print(f"| {NAMES.get(m, m)} | {k} | {len(vals)} | {cell(vals, units[k], quantity(k), fl)} |")
        print()
    # series
    s = defaultdict(lambda: defaultdict(list))
    made, stops, units = defaultdict(list), defaultdict(set), {}
    for r in rows:
        e = r["experiment"]
        if not e.startswith("series_"):
            continue
        key = (r["method"], e[len("series_"):])
        if r["metric"] == "forks_made":
            made[key].append(int(r["value"]))
            stops[key].add(r["note"])
        elif num(r["value"]) is not None and r["k"]:
            s[key][(r["metric"], int(r["k"]))].append(float(r["value"]))
            units[r["metric"]] = r["unit"]
    if made:
        print("## Series: forks made one after another (fan: each from the source; chain: each from the previous)\n")
        print("| method | mode | forks made | stopped by |\n|---|---|---|---|")
        for key in sorted(made, key=lambda x: (ORDER.index(x[0]) if x[0] in ORDER else 99, x[1])):
            print(f"| {NAMES.get(key[0], key[0])} | {key[1]} | {cell(made[key], '', None, fl)} | {'; '.join(sorted(stops[key]))} |")
        print("\n| method | mode | metric | fork k | n | median (min to max) |\n|---|---|---|---|---|---|")
        for key in sorted(s, key=lambda x: (ORDER.index(x[0]) if x[0] in ORDER else 99, x[1])):
            ks = sorted({k for _, k in s[key]})
            for (metric, k), vals in sorted(s[key].items()):
                if metric == "time_to_answer_ms" and k not in (1, 2, 10, 100, ks[-1]):
                    continue
                print(f"| {NAMES.get(key[0], key[0])} | {key[1]} | {metric} | {k} | {len(vals)} | {cell(vals, units[metric], quantity(metric), fl)} |")
        print()
    notes = sorted({(r["method"], r["experiment"], r["metric"], r["note"]) for r in rows
                    if r["metric"] in ("failed", "refused", "clock_step_us", "src_unparsed_log_lines")})
    if notes:
        print("## Failures, refusals and notes\n")
        for m, e, k, n in notes:
            print(f"- {m} {e} {k}: {n}")


if __name__ == "__main__":
    main()
