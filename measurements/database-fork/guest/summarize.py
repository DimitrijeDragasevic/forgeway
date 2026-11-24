"""Turn raw_<size>.csv files in a directory into markdown tables on stdout. Stdlib only."""
import csv, glob, os, statistics, sys
from collections import defaultdict

d = sys.argv[1]
NAMES = {
    "dump": "1 pg_dump piped to pg_restore",
    "wal_log": "2 TEMPLATE, WAL_LOG",
    "file_copy": "3c TEMPLATE, FILE_COPY, copy (control)",
    "file_clone": "3 TEMPLATE, FILE_COPY, clone",
    "snap": "4 btrfs snapshot + second server",
    "cpreflink": "4b cp --reflink of live data dir",
    "neon": "5 Neon branch + compute container",
    "source": "source",
}
ORDER = ["dump", "wal_log", "file_copy", "file_clone", "snap", "cpreflink", "neon"]


def num(x):
    try:
        return float(x)
    except ValueError:
        return None


def fmt_bytes(b):
    b = float(b)
    sign = "-" if b < 0 else ""
    b = abs(b)
    for u, f in (("GB", 1e9), ("MB", 1e6), ("KB", 1e3)):
        if b >= f:
            return f"{sign}{b / f:.2f} {u}"
    return f"{sign}{b:.0f} B"


def fmt_ms(v):
    return f"{v / 1000:.2f} s" if v >= 1000 else f"{v:.0f} ms"


def stat(vals, f):
    if not vals:
        return "n/a"
    if len(vals) == 1:
        return f(vals[0]) + " (n=1)"
    return f"{f(statistics.median(vals))} ({f(min(vals))} to {f(max(vals))}; n={len(vals)})"


for path in sorted(glob.glob(os.path.join(d, "raw_*.csv"))):
    rows = list(csv.DictReader(open(path)))
    size = rows[0]["size"] if rows else "?"
    g = defaultdict(list)       # (method, experiment, metric) -> [(rep, value, note)]
    for r in rows:
        g[(r["method"], r["experiment"], r["metric"])].append((int(r["rep"]) if r["rep"].lstrip("-").isdigit() else 0, r["value"], r["note"]))

    def vals(m, e, k):
        return [num(v) for _, v, _ in g.get((m, e, k), []) if num(v) is not None]

    dbb = vals("-", "setup", "db_bytes")
    print(f"## Data size `{size}`: database {fmt_bytes(dbb[0]) if dbb else '?'}\n")
    print("Median (min to max; n runs).\n")
    print("### One fork at a time from an idle source\n")
    base = vals("source", "baseline", "write_tps")
    methods = [m for m in ORDER if vals(m, "idle", "time_to_answer_ms") or g.get((m, "idle", "failed"))]
    for m in ORDER:
        for _, _, nt in g.get((m, "setup", "failed"), []):
            print(f"**{NAMES[m]} could not run:** {nt}\n")
    print("**Time to first answer**, from the fork command to the first successful query that reads a row. Checks: forks that held every row and stayed independent of the source.\n")
    print("| Method | Time to first answer | Failed forks | Complete | Independent |")
    print("|---|---|---|---|---|")
    for m in methods:
        ind = vals(m, "idle", "independent"); com = vals(m, "idle", "fork_complete")
        print(f"| {NAMES[m]} | {stat(vals(m, 'idle', 'time_to_answer_ms'), fmt_ms)} | {len(g.get((m, 'idle', 'failed'), []))} | {int(sum(com))} of {len(com)} | {int(sum(ind))} of {len(ind)} |")
    print("\n**Extra disk.** Filesystem-wide used bytes (btrfs's own counter) minus the source's pg_wal pool; and, for the fork's own files, the bytes btrfs reports as used by no other file (exclusive) and as also referenced elsewhere (shared).\n")
    print("| Method | Extra disk at fork | Extra disk after writes | Fork files, total | Fork files, exclusive at fork | Fork files, shared at fork | Fork files, exclusive after writes | WAL written at fork | WAL written by the writes |")
    print("|---|---|---|---|---|---|---|---|---|")
    for m in methods:
        w = bool(vals(m, "idle", "write_tps"))
        nr = "not run"
        print(f"| {NAMES[m]} | {stat(vals(m, 'idle', 'extra_disk_at_fork'), fmt_bytes)} | {stat(vals(m, 'idle', 'extra_disk_after_writes'), fmt_bytes) if w else nr} | "
              f"{stat(vals(m, 'idle', 'fork_files_total_at_fork'), fmt_bytes)} | {stat(vals(m, 'idle', 'fork_files_exclusive_at_fork'), fmt_bytes)} | "
              f"{stat(vals(m, 'idle', 'fork_files_shared_at_fork'), fmt_bytes)} | "
              f"{stat(vals(m, 'idle', 'fork_files_exclusive_after_writes'), fmt_bytes) if w else nr} | "
              f"{stat(vals(m, 'idle', 'wal_written_at_fork'), fmt_bytes)} | {stat(vals(m, 'idle', 'wal_written_during_writes'), fmt_bytes) if w else nr} |")
    print("\n**Write throughput** of `pgbench -c4 -j4` (TPC-B-like, writes) on a fresh fork, against the source started from the same state.\n")
    print("| Method | Throughput | Median against source |")
    print("|---|---|---|")
    if base:
        print(f"| source (no fork) | {stat(base, lambda x: f'{x:.0f} tps')} | 100 % |")
    for m in methods:
        tps = vals(m, "idle", "write_tps")
        if tps:
            b = vals("neon_source", "baseline", "write_tps") if m == "neon" else base
            rel = f"{statistics.median(tps) / statistics.median(b) * 100:.0f} % of {'Neon main timeline' if m == 'neon' else 'source'} ({stat(b, lambda x: f'{x:.0f} tps')})" if b else "n/a"
            print(f"| {NAMES[m]} | {stat(tps, lambda x: f'{x:.0f} tps')} | {rel} |")
    print()

    print("### Series of forks (one sequence per mode)\n")
    print("Fan: every fork is made from the source. Chain: every fork is made from the previous fork. Spread is over the forks in the window, not over repeated sequences.\n")
    print("| Method | Mode | Forks made | Fork 1 | Fork 10 | Fork 100 | Forks 1 to 10 | Last 10 forks | Extra disk with 1 / 10 / 100 / all forks | Stopped because |")
    print("|---|---|---|---|---|---|---|---|---|---|")
    for m in ORDER:
        for mode in ("fan", "chain"):
            ts = {k: num(v) for k, v, _ in g.get((m, f"series_{mode}", "time_to_answer_ms"), [])}
            if not ts:
                continue
            n = len(ts)
            def at(k): return fmt_ms(ts[k]) if k in ts else "not reached"
            first = [ts[k] for k in range(1, min(10, n) + 1)]
            last = [ts[k] for k in range(max(1, n - 9), n + 1)]
            disk = {k: num(v) for k, v, _ in g.get((m, f"series_{mode}", "extra_disk_total"), [])}
            dtxt = " / ".join(fmt_bytes(disk[k]) if k in disk else "-" for k in (1, 10, 100)) + f" / {fmt_bytes(disk[n]) if n in disk else '-'}"
            stop = [nt for _, _, nt in g.get((m, f"series_{mode}", "forks_made"), [])]
            print(f"| {NAMES[m]} | {mode} | {n} | {at(1)} | {at(10)} | {at(100)} | {stat(first, fmt_ms)} | {stat(last, fmt_ms)} | {dtxt} | {stop[0] if stop else ''} |")
    print()

    print("### Fork while the source is being written to (pgbench, 4 clients)\n")
    print("| Method | Fork answered | Time to answer / to refusal | Consistent point in time (TPC-B sums equal) | Source tps during | Refusal message |")
    print("|---|---|---|---|---|---|")
    for m in ["wal_log", "file_clone", "dump", "snap", "cpreflink"]:
        ans = vals(m, "loaded", "time_to_answer_ms"); ref = vals(m, "loaded", "fork_refused_after_ms")
        if not ans and not ref:
            continue
        cons = vals(m, "loaded", "consistent")
        msg = next((nt for _, _, nt in g.get((m, "loaded", "fork_refused_after_ms"), [])), "")
        bad = [nt for _, v, nt in g.get((m, "loaded", "consistent"), []) if v == "0"]
        print(f"| {NAMES[m]} | {len(ans)} of {len(ans) + len(ref)} | {stat(ans or ref, fmt_ms)} | {f'{int(sum(cons))} of {len(cons)}' if cons else 'n/a'}{' (' + bad[0] + ')' if bad else ''} | "
              f"{stat(vals(m, 'loaded', 'source_tps_during'), lambda x: f'{x:.0f}')} | {msg} |")
    print()
