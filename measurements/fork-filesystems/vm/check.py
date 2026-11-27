"""The checks that fail a run when a result the README relies on does not hold, and the run's summary. bench.py calls
check() and summary() at its end; standard library only.

Rules (database-fork's, for the units this slice runs, and two of its own):
  failed       any row with metric `failed` (a fork that did not answer, a write test that printed no result, did not
               finish in its time or did another number of transactions, a run that stopped)
  verified     every `complete`, `independent` and `consistent` flag is 1; `consistent` is this slice's: the source
               wrote no WAL while its data and its WAL were copied, which are two steps here (README.md "Method")
  count        every metric of the units has at least N values, and each configuration has N fork and N source units
  control      no control difference (two readings with nothing in between) is larger than CONTROL_BOUND
  disk         no disk figure is below minus the noise floor of its quantity, except those NEGATIVE_OK names
  crosscheck   this slice's: on XFS, each figure by statfs (df_*) is within crosscheck_bound of the same figure by
               the free-space btrees (alloc_*)
  files        no file of the fork is left once it is dropped (fork_files_left)
  checkpoint   this slice's: no write test, of a fork or of a source, wrote WAL at or above the checkpoint trigger
               (checkpoint_trigger), and the settings the trigger is computed from were recorded
The noise floor of a quantity is its largest absolute control difference.
"""
import csv
import os
import sys
from collections import defaultdict

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import figures as F  # noqa: E402

CONFIGS = ("xfs", "zfs8k", "zfs128k", "btrfs_snap", "btrfs_reflink")
UNIT_EXPERIMENTS = ("idle_ckpt", "control")
# (experiment, method, metric) that must have N values even when no row of them was recorded at all
EXPECTED = [("idle_ckpt", f"{c}_{who}", k) for c in CONFIGS
            for who, k in (("fork", "time_to_answer_ms"), ("fork", "alloc_after_writes_bytes"),
                           ("source", "write_tps"), ("source", "alloc_after_writes_bytes"))]
# The largest control difference each quantity may have before the run is rejected (README.md "Noise floor"). XFS
# one 4 KiB block four times over, as database-fork allowed for Btrfs data; the exclusive bytes and the WAL filesystem
# as XFS; Btrfs database-fork's own bounds for its data, metadata and exclusive bytes, and their sum for the
# headline. ZFS by the parts of its reading (figures.zfs_reading): the datasets (ds) and the blocks charged
# to no dataset (pool_other) as XFS; the pool's own metadata (pool_meta) 2 MiB, the weakest-grounded number: in the
# probe of the readings, pool_meta's largest move between consecutive units was 1,953,792 bytes (third readings;
# 1,904,640 between first readings), 143,360 under it; the root's used (ds + pool_meta) and the headline (all three)
# the sums of their parts.
ZFS_DS, ZFS_OTHER, ZFS_META = 16384, 16384, 2097152
CONTROL_BOUND = {"xfs": 16384, "xfs_excl": 16384, "walfs": 16384,
                 "zfs": ZFS_DS + ZFS_META + ZFS_OTHER, "zfs_used": ZFS_DS + ZFS_META, "zfs_ds": ZFS_DS,
                 "zfs_meta": ZFS_META, "zfs_other": ZFS_OTHER, "zfs_excl": 16384,
                 "btrfs": 16384 + 65536, "btrfs_data": 16384, "btrfs_meta": 65536, "btrfs_excl": 16384}
# Quantities whose figures may be negative by more than the noise floor and are not gated: the WAL filesystem's
# (PostgreSQL removes and recycles segments), the pool's own metadata and what no dataset is charged for, and the
# ZFS figures that contain the pool's metadata (the headline, the root's used): its frees between two readings can
# outweigh a small figure. The datasets' figures (zfs_ds) are gated.
NEGATIVE_OK = ("walfs", "zfs", "zfs_used", "zfs_meta", "zfs_other")


def fs_of(method):
    return next(k for k in ("xfs", "zfs", "btrfs") if method.startswith(k))


CHECKPOINT_SETTINGS = ("max_wal_size_bytes", "checkpoint_completion_target", "wal_segment_size_bytes")


def checkpoint_trigger(rows):
    """The least WAL a write test can write that may have started a checkpoint, from the golden copy's settings (setup
    rows), or None when one of them was not recorded. PostgreSQL (xlog.c) requests a checkpoint when it finishes the
    WAL segment CheckPointSegments - 1 past the one holding the last checkpoint's redo point, CheckPointSegments being
    max_wal_size in segments over 1 + checkpoint_completion_target, rounded down: at the least CheckPointSegments - 1
    segments after the redo point. One segment less covers the WAL written between the last CHECKPOINT and the write
    test (its own record, the verification's markers)."""
    s = {r["metric"]: r["value"] for r in rows if r["experiment"] == "setup"}
    if any(k not in s for k in CHECKPOINT_SETTINGS):
        return None
    seg = int(s["wal_segment_size_bytes"])
    segments = max(int(int(s["max_wal_size_bytes"]) // seg / (1 + float(s["checkpoint_completion_target"]))), 1)
    return max(segments - 2, 0) * seg


def quantity(method, metric):
    """Which noise floor and control bound applies to a disk metric, or None for a metric that is not a disk figure
    (timings, WAL positions, settle_freed_*, the left_after_drop figures, counts)."""
    if not metric.endswith("_bytes") or "left_after_drop" in metric:
        return None
    if metric.startswith("walfs_"):
        return "walfs"
    for prefix, q in (("ds_", "zfs_ds"), ("pool_meta_", "zfs_meta"), ("pool_other_", "zfs_other"),
                      ("zfsused_", "zfs_used")):
        if metric.startswith(prefix):
            return q
    if metric.startswith(("alloc_", "df_")):
        return fs_of(method)
    if metric.startswith(("data_", "meta_")):
        return f"btrfs_{metric.split('_', 1)[0]}"
    if metric.startswith(("excl_", "clone_written_", "snap_used_")) or metric == "control_excl_bytes":
        return fs_of(method) + "_excl"
    return None


def floors(rows):
    fl = dict.fromkeys(CONTROL_BOUND, 0)
    for r in rows:
        if r["experiment"] == "control":
            q = quantity(r["method"], r["metric"])
            if q:
                fl[q] = max(fl[q], abs(int(r["value"])))
    return fl


def check(rows, min_n):
    if not rows:
        return ["no results were recorded"]
    bad = []
    trigger = checkpoint_trigger(rows)
    if trigger is None:
        bad.append("the settings of the checkpoint trigger were not recorded: " + ", ".join(CHECKPOINT_SETTINGS))
    fl = floors(rows)
    for q, v in fl.items():
        if v > CONTROL_BOUND[q]:
            bad.append(f"a {q} control difference of {v} bytes is above its bound {CONTROL_BOUND[q]}")
    count = defaultdict(int)
    by_unit = defaultdict(dict)
    for r in rows:
        m, e, k, v = r["method"], r["experiment"], r["metric"], r["value"]
        where = f"{m} {e} rep {r['rep']}"
        if k == "failed":
            bad.append(f"{where}: failed: {r['note']}")
        elif k in ("complete", "independent", "consistent") and v != "1":
            bad.append(f"{where}: {k} = {v} ({r['note']})")
        elif k == "fork_files_left" and v != "0":
            bad.append(f"{where}: {v} of the fork's files or directories left after its drop")
        elif k == "wal_writes_bytes" and trigger is not None and int(v) >= trigger:
            bad.append(f"{where}: the write test wrote {v} bytes of WAL, at or above the checkpoint trigger {trigger}: "
                       "a checkpoint may have run during it")
        q = quantity(m, k)
        if q and e != "control" and q not in NEGATIVE_OK and int(v) < -fl[q]:
            bad.append(f"{where}: {k} = {v}, below minus the noise floor {fl[q]}")
        if e in UNIT_EXPERIMENTS and r["rep"] not in ("-", "0"):
            count[(e, m, k)] += 1
            by_unit[(m, e, r["rep"])][k] = v
    for (m, e, rep), ks in sorted(by_unit.items()):
        if fs_of(m) != "xfs":
            continue
        for k, v in sorted(ks.items()):
            if k.startswith("alloc_") and "df_" + k[len("alloc_"):] in ks:
                d = int(ks["df_" + k[len("alloc_"):]])
                if abs(d - int(v)) > F.crosscheck_bound(int(v)):
                    bad.append(f"{m} {e} rep {rep}: {k} = {v} but by statfs {d}, more than "
                               f"{F.crosscheck_bound(int(v)):.0f} apart")
    for (e, m, k), n in sorted(count.items()):
        if n < min_n:
            bad.append(f"{m} {e}: {k} has {n} values, fewer than {min_n}")
    for e, m, k in EXPECTED:
        if (e, m, k) not in count:
            bad.append(f"{m} {e}: {k} has {count[(e, m, k)]} values, fewer than {min_n}")
    return bad


# ---------------------------------------------------------------- summary
MIB = 1048576
PARTS = (("ds", "datasets' used"), ("pool_meta", "pool's own metadata"), ("pool_other", "blocks charged to no dataset"))


def zfs_parts(who, figure, ds_unit, label, derived=False):
    """The ZFS rows that add up to one allocated row: the datasets' in ds_unit, the pool's parts in KiB. With derived,
    the pool's parts of what the drop leaves, which bench.py does not record: after the writes less freed by the
    drop."""
    who_label = "ZFS fork" if who == "fork" else "ZFS source never forked"
    def metric(p):
        if derived and p != "ds":
            return f"{p}_after_writes_bytes", f"{p}_freed_on_drop_bytes"
        return f"{p}_{figure}_bytes"
    return [(f"{who_label}: {name} {label}", who, metric(p), ds_unit if p == "ds" else "KiB") for p, name in PARTS]


ROWS = [  # (label, method suffix, metric or (minuend, subtrahend) per unit, unit)
    ("fork: time to first answer", "fork", "time_to_answer_ms", "ms"),
    ("fork: allocated at the fork", "fork", "alloc_at_fork_bytes", "MiB"),
    *zfs_parts("fork", "at_fork", "KiB", "at the fork"),
    ("fork: allocated after the writes", "fork", "alloc_after_writes_bytes", "MiB"),
    *zfs_parts("fork", "after_writes", "MiB", "after the writes"),
    ("source never forked: allocated after the same writes", "source", "alloc_after_writes_bytes", "MiB"),
    *zfs_parts("source", "after_writes", "MiB", "after the same writes"),
    ("fork: exclusive bytes after the writes", "fork", "excl_after_writes_bytes", "MiB"),
    ("fork: freed by its drop", "fork", "alloc_freed_on_drop_bytes", "MiB"),
    *zfs_parts("fork", "freed_on_drop", "MiB", "freed by its drop"),
    ("fork: allocated after the drop less before the fork", "fork", "left_after_drop_bytes", "KiB"),
    *zfs_parts("fork", "left_after_drop", "KiB", "after the drop less before the fork", derived=True),
    ("fork: WAL filesystem allocated after the writes", "fork", "walfs_alloc_after_writes_bytes", "MiB"),
    ("fork: write test", "fork", "write_tps", "tps"),
    ("source: write test", "source", "write_tps", "tps"),
    ("fork: write test, transactions", "fork", "write_xacts", "count"),
    ("source: write test, transactions", "source", "write_xacts", "count"),
    ("fork: write test, elapsed", "fork", "write_elapsed_s", "s"),
    ("source: write test, elapsed", "source", "write_elapsed_s", "s"),
    ("fork: WAL written by the write test", "fork", "wal_writes_bytes", "MiB"),
    ("source: WAL written by the write test", "source", "wal_writes_bytes", "MiB"),
]


def per_rep(rows, method, metric):
    return {r["rep"]: float(r["value"]) for r in rows if r["method"] == method and r["metric"] == metric
            and r["experiment"] == "idle_ckpt" and r["rep"] not in ("-", "0")}


def values(rows, method, metric):
    """A metric's values over the recorded units; for (minuend, subtrahend), their difference in each unit."""
    if isinstance(metric, tuple):
        a, b = (per_rep(rows, method, k) for k in metric)
        return [a[rep] - b[rep] for rep in sorted(a) if rep in b]
    return list(per_rep(rows, method, metric).values())


def fmt(x, unit):
    return {"MiB": lambda: f"{x / MIB:.1f}", "KiB": lambda: f"{x / 1024:.0f}",
            "count": lambda: f"{x:.0f}"}.get(unit, lambda: f"{x:.1f}")()


def cell(vals, unit):
    if not vals:
        return "-"
    med, lo, hi = F.median_range(vals)
    return f"{fmt(med, unit)} ({fmt(lo, unit)}-{fmt(hi, unit)}, n={len(vals)})"


def by_parts(rows, method, figure):
    """A ZFS figure as the sum of its three parts' medians (README.md "Which figure each claim uses"), or None when a
    part has no values."""
    parts = [values(rows, method, f"{p}_{figure}_bytes") for p, _ in PARTS]
    return sum(F.median_range(v)[0] for v in parts) if all(parts) else None


def setup_value(rows, metric):
    return next((r["value"] for r in rows if r["experiment"] == "setup" and r["metric"] == metric), "-")


def summary(rows, bad):
    subject = rows[0]["subject"] if rows else "-"
    out = [f"# fork-filesystems: {subject}", "",
           "Median (min-max, n) per configuration. Allocated figures are the measured filesystem's allocated blocks "
           "from before the fork, WAL excluded (it is on its own filesystem). On ZFS each allocated figure is, unit by "
           "unit, the sum of three parts with rows of their own: the datasets' used, the pool's own metadata and the "
           "blocks charged to no dataset. The pool's metadata moves between readings (its control bound is "
           f"{ZFS_META:,} bytes; this run's largest control move of it was {floors(rows)['zfs_meta']:,}), so one "
           "unit's figure can be off by such a move; a ZFS cost is read from the \"by parts\" rows, the sums of the "
           "three parts' medians (README.md \"Which figure each claim uses\"). README.md \"Figures\" defines each.",
           "",
           f"Every unit's write test is the same work: pgbench -t {setup_value(rows, 'write_xacts_per_client')} for "
           f"each of 4 clients, {setup_value(rows, 'write_xacts_total')} transactions in all.", "",
           "| figure | " + " | ".join(CONFIGS) + " |", "|---|" + "---|" * len(CONFIGS)]
    for label, who, metric, unit in ROWS:
        out.append(f"| {label} ({unit}) | " + " | ".join(cell(values(rows, f"{c}_{who}", metric), unit) for c in CONFIGS) + " |")
    extra = []
    for c in CONFIGS:
        f_, s_ = values(rows, f"{c}_fork", "alloc_after_writes_bytes"), values(rows, f"{c}_source", "alloc_after_writes_bytes")
        extra.append(f"{(F.median_range(f_)[0] - F.median_range(s_)[0]) / MIB:.1f}" if f_ and s_ else "-")
    out.append("| fork's cost beyond the same writes on a source never forked: difference of the medians (MiB) | "
               + " | ".join(extra) + " |")
    zfs = {}
    for label, who, figure, unit in (
            ("ZFS fork: at the fork", "fork", "at_fork", "KiB"),
            ("ZFS fork: after the writes", "fork", "after_writes", "MiB"),
            ("ZFS source never forked: after the same writes", "source", "after_writes", "MiB")):
        sums = {c: by_parts(rows, f"{c}_{who}", figure) for c in CONFIGS}
        zfs[(who, figure)] = sums
        out.append(f"| {label}, by parts: the medians of its three parts' rows, summed ({unit}) | "
                   + " | ".join("-" if v is None else fmt(v, unit) for v in sums.values()) + " |")
    f_, s_ = zfs[("fork", "after_writes")], zfs[("source", "after_writes")]
    out.append("| ZFS fork's cost beyond the same writes on a source never forked, by parts: difference of the sums "
               "(MiB) | " + " | ".join("-" if f_[c] is None or s_[c] is None else fmt(f_[c] - s_[c], "MiB")
                                       for c in CONFIGS) + " |")
    trigger = checkpoint_trigger(rows)
    for who in ("fork", "source"):
        cells = []
        for c in CONFIGS:
            v = values(rows, f"{c}_{who}", "wal_writes_bytes")
            cells.append(f"{sum(x >= trigger for x in v)} of {len(v)}" if v and trigger is not None else "-")
        out.append(f"| {who}: write tests with WAL at or above the checkpoint trigger | " + " | ".join(cells) + " |")
    out += ["", "btrfs_snap and btrfs_reflink are database-fork's two Btrfs cluster methods, measured here with the same "
            "write test as the others; database-fork's own Btrfs figures were taken with a timed write test and are not "
            "directly comparable (README.md \"Comparing the filesystems\").", "",
            "Checkpoint trigger: " + (f"{trigger / MIB:.0f} MiB of WAL in a write test, from max_wal_size "
                                      f"{int(setup_value(rows, 'max_wal_size_bytes')) / MIB:.0f} MiB and "
                                      f"checkpoint_completion_target {setup_value(rows, 'checkpoint_completion_target')}"
                                      "; a write test at or above it fails the run, since it may have had a checkpoint"
                                      if trigger is not None else "not recorded") + " (README.md \"Method\").", "",
            "Checks: " + ("all passed" if not bad else f"{len(bad)} failed (checks.txt)")]
    return "\n".join(out) + "\n"


def medians(rows):
    out = {}
    for c in CONFIGS:
        for who in ("fork", "source"):
            m = f"{c}_{who}"
            for metric in sorted({r["metric"] for r in rows if r["method"] == m and r["experiment"] == "idle_ckpt"}):
                v = values(rows, m, metric)
                if v:
                    out[f"{m} {metric}"] = F.median_range(v)[0]
    return out


def read(path):
    with open(path) as f:
        return list(csv.DictReader(f))

