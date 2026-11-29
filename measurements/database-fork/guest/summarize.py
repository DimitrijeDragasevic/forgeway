#!/usr/bin/env python3
"""Turn SUBJECT_DIR/raw.csv into markdown on stdout. Standard library only.

Every figure is median (minimum to maximum) over the repetitions, with the count. A disk figure whose
absolute value is below the noise floor of its quantity (check.py) is printed as "below N bytes"."""
import csv
import statistics
import sys
from collections import defaultdict

from check import CONTROL_BOUND, floors, quantity, stack_notes

HELD = "held_wal_"      # rows on removed WAL segments still open: summarized on their own line (held_wal), not in the tables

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
    ("loaded_nofork", "Source under the same load with no fork, windows placed as by the loaded unit of the same repetition"),
]


def md_row(*cells):
    """One markdown table row. A `|` inside a cell (a method label, a stop reason) is escaped, so it cannot add a column."""
    return "| " + " | ".join(str(c).replace("|", "\\|") for c in cells) + " |"


def label(m):
    return NAMES.get(m, m)


def num(x):
    try:
        return float(x)
    except ValueError:
        return None


def fmt(v, unit, q, fl):
    if q and abs(v) < fl[q]:
        return f"below {fl[q]:,} bytes"
    if unit == "bytes":
        return f"{v / 1e6:,.1f} MB" if abs(v) >= 1e6 else f"{v:,.0f} bytes"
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


def ratios(rows):
    """Window against reference window of the source's throughput and slowest transaction, per repetition: during
    the fork (loaded) beside the same windows with no fork (loaded_nofork), whose spread is what the load alone does."""
    v = defaultdict(dict)
    for r in rows:
        if r["experiment"] in ("loaded", "loaded_nofork") and r["metric"].startswith("src_"):
            v[(r["experiment"], r["method"], r["rep"])][r["metric"]] = num(r["value"])
    g = defaultdict(list)
    for (e, m, rep), d in v.items():
        for name, a, b in (("tps", "src_tps_window", "src_tps_ref"), ("lat", "src_max_latency_window_ms", "src_max_latency_ref_ms")):
            if d.get(a) is not None and d.get(b):
                g[(m, name, e)].append(d[a] / d[b])
    methods = sorted({m for m, _, _ in g}, key=lambda m: ORDER.index(m) if m in ORDER else 99)
    if not methods:
        return
    print("## The source during the fork against the same windows with no fork\n\nRatio of the fork window to the reference "
          "window just before it, median (min to max) over the repetitions; the no-fork column is the spread of the load alone.\n")
    print("| method | throughput, during the fork | throughput, no fork | slowest transaction, during the fork "
          "| slowest transaction, no fork |\n|---|---|---|---|---|")
    for m in methods:
        c = [cell(g[(m, n, e)], "", None, {}) if g[(m, n, e)] else "-" for n in ("tps", "lat") for e in ("loaded", "loaded_nofork")]
        print(md_row(label(m), *c))
    print()


def left_in_source(rows):
    """What an idle_ckpt unit left in the source cluster, both parts, beside the transactions of its write test
    (the writes of the fork, or of the source itself for the source row), per method; no bound is applied here."""
    v = defaultdict(dict)
    for r in rows:
        if r["experiment"] == "idle_ckpt" and r["metric"] in ("left_src_xact_bytes", "left_src_other_bytes", "write_xacts"):
            v[(r["method"], r["rep"])][r["metric"]] = num(r["value"])
    g = defaultdict(lambda: defaultdict(list))
    for (m, rep), d in v.items():
        for k, x in d.items():
            g[m][k].append(x)
        if d.get("left_src_xact_bytes") is not None and d.get("write_xacts"):
            g[m]["per_xact"].append(d["left_src_xact_bytes"] / d["write_xacts"])
    if not g:
        return
    print("## Left in the source cluster by an idle unit, beside the transactions of its write test\n\n"
          "Allocated after the drop minus before the fork, WAL excluded (left_src_*), with the write test's "
          "transactions; median (min to max) over the repetitions, in bytes.\n")
    print("| method | n | transaction status (left_src_xact) | rest of the source (left_src_other) "
          "| write-test transactions | transaction status per write-test transaction |\n|---|---|---|---|---|---|")
    def plain(vals, f=",.0f"):
        if not vals:
            return "-"
        med = format(statistics.median(vals), f)
        return med if len(vals) == 1 else f"{med} ({format(min(vals), f)} to {format(max(vals), f)})"
    for m in sorted(g, key=lambda m: ORDER.index(m) if m in ORDER else 99):
        d = g[m]
        if not d["left_src_xact_bytes"]:     # Neon: its storage has no source cluster to split
            continue
        print(md_row(label(m), len(d['left_src_xact_bytes']), plain(d['left_src_xact_bytes']), plain(d['left_src_other_bytes']),
                     plain(d['write_xacts']), plain(d['per_xact'], ',.2f')))
    print()


def held_wal(rows):
    """How many disk readings found removed WAL segments still open and how many counted bytes of them as WAL, with
    the largest count; when any found one, that the metadata figures built from such readings are within the sum of
    their two readings' bounds, not exact: how many figures, and the largest such sum."""
    vals = lambda m: [int(r["value"]) for r in rows if r["metric"] == m]
    segs, held = vals("held_wal_segments"), vals("held_wal_bytes")
    figs = [int(r["value"]) for r in rows if r["metric"].startswith("held_wal_meta_bound_")
            and r["metric"] != "held_wal_meta_bound_bytes" and int(r["value"]) > 0]
    if held:
        print(f"Readings with removed WAL segments still open (held_wal_segments): {sum(v > 0 for v in segs)} of "
              f"{len(held)} readings; {sum(v > 0 for v in held)} of them counted bytes of them as WAL "
              f"(held_wal_bytes), largest {max(held):,} bytes"
              + (f". Their metadata is not adjusted: a metadata figure built from such a reading is within +- the sum "
                 f"of its two readings' bounds (held_wal_meta_bound_<figure>_bytes), not exact: {len(figs)} figures, "
                 f"largest {max(figs):,} bytes" if figs else
                 ". No metadata figure is built from them" if any(segs) else "") + "\n")


def oom_kills(rows):
    """The run's count of kernel oom-kills, and each kill with its time, process and the series it stopped, if any."""
    count = [r["value"] for r in rows if r["experiment"] == "run" and r["metric"] == "oom_kills"]
    stopped = {r["value"]: f"stopped {NAMES.get(r['method'], r['method'])} {r['experiment'][len('series_'):]} rep {r['rep']}, "
                           f"found at {r['note'].partition('found at ')[2] or 'fork ' + r['k']}"
               for r in rows if r["metric"] == "oom_kill" and r["experiment"].startswith("series_")}
    print(f"Kernel oom-kills in the guest during the run (journalctl -k): {count[0] if count else 'not recorded'}\n")
    for r in rows:
        if r["experiment"] == "run" and r["metric"] == "oom_kill":
            t, _, comm = r["note"].partition(" ")
            print(f"- {t}: process {r['value']} ({comm}) killed; {stopped.get(r['value'], 'no series stopped by it')}")
    if any(r["experiment"] == "run" and r["metric"] == "oom_kill" for r in rows):
        print()
    excused = stack_notes(rows)
    if excused:
        print(f"Neon stack service restarts excused as part of a series' memory limit: "
              f"{sum(int(r['value']) for r in rows if r['metric'] == 'stack_restarts')}\n")
        for n in excused:
            print(f"- {n}")
        print()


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
        print("Noise floor (largest control difference; a subject with a control above its bound fails): " +
              ", ".join(f"{q} {v:,} bytes (bound {CONTROL_BOUND[q]:,})" for q, v in fl.items()) + "\n")
    for exp, title in EXPERIMENTS:
        g = defaultdict(list)
        units = {}
        for r in rows:
            if r["experiment"] == exp and r["rep"] != "0" and not r["metric"].startswith(HELD):
                v = num(r["value"])
                if v is not None:
                    g[(r["method"], r["metric"])].append(v)
                    units[r["metric"]] = r["unit"]
        if not g:
            continue
        print(f"## {title}\n\n| method | metric | n | median (min to max) |\n|---|---|---|---|")
        for (m, k), vals in sorted(g.items(), key=lambda x: (ORDER.index(x[0][0]) if x[0][0] in ORDER else 99, x[0][1])):
            print(md_row(label(m), k, len(vals), cell(vals, units[k], quantity(k), fl)))
        print()
    held_wal(rows)
    left_in_source(rows)
    ratios(rows)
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
        elif num(r["value"]) is not None and r["k"] and not r["metric"].startswith(HELD) and r["metric"] != "oom_kill":
            s[key][(r["metric"], int(r["k"]))].append(float(r["value"]))
            units[r["metric"]] = r["unit"]
    if made:
        print("## Series: forks made one after another (fan: each from the source; chain: each from the previous)\n")
        print("| method | mode | forks made | stopped by |\n|---|---|---|---|")
        for key in sorted(made, key=lambda x: (ORDER.index(x[0]) if x[0] in ORDER else 99, x[1])):
            print(md_row(label(key[0]), key[1], cell(made[key], '', None, fl), '; '.join(sorted(stops[key]))))
        print("\n| method | mode | metric | fork k | n | median (min to max) |\n|---|---|---|---|---|---|")
        for key in sorted(s, key=lambda x: (ORDER.index(x[0]) if x[0] in ORDER else 99, x[1])):
            ks = sorted({k for _, k in s[key]})
            for (metric, k), vals in sorted(s[key].items()):
                if metric == "time_to_answer_ms" and k not in (1, 2, 10, 100, ks[-1]):
                    continue
                print(md_row(label(key[0]), key[1], metric, k, len(vals), cell(vals, units[metric], quantity(metric), fl)))
        print()
    answers = [r for r in rows if r["experiment"] == "loaded" and r["metric"] == "time_to_answer_ms"]
    if answers:
        late = defaultdict(int)
        for r in answers:
            late[r["method"]] += r["note"] == "load ended before the fork answered"
        print(f"Load ended before the fork answered: {sum(late.values())} of {len(answers)} answers under load ("
              + ", ".join(f"{NAMES.get(m, m)} {n}" for m, n in sorted(late.items(), key=lambda x: ORDER.index(x[0]) if x[0] in ORDER else 99))
              + ")\n")
    # one unit per (experiment, repetition, method), except the no-fork unit, which covers methods 1 to 4 at once
    # (Neon's has its own source and is a unit of its own)
    repeated = {(r["experiment"], r["rep"], r["method"] if r["experiment"] != "loaded_nofork_repeated" else r["method"] == "neon")
                for r in rows if r["experiment"].endswith("_repeated") and r["metric"] == "clock_step_us"}
    oom_kills(rows)
    print(f"Units repeated because the guest clock stepped inside them (first attempts under <experiment>_repeated): {len(repeated)}\n")
    notes = sorted({(r["method"], r["experiment"], r["metric"], r["note"]) for r in rows
                    if r["metric"] in ("failed", "refused", "stopped", "clock_step_us", "src_unparsed_log_lines")})
    if notes:
        print("## Failures, refusals and notes\n")
        for m, e, k, n in notes:
            print(f"- {m} {e} {k}: {n}")


if __name__ == "__main__":
    main()
