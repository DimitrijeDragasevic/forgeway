"""Fail the run (exit 1) when a check the README relies on does not hold. Stdlib only.

Gated: every fork of every method held all rows and was independent of its source; every idle-source fork
answered; every pgbench run printed a result; a fork taken by pg_dump or by a snapshot while the source
was being written to was a consistent point in time. Not gated, because they are results: whether the
template methods refuse a busy source, and whether a plain cp --reflink of a live data directory is consistent.
Neon may fail to run (recorded as such); every other failure is fatal.
"""
import csv, glob, os, sys

bad = []
n_rows = 0
for path in sorted(glob.glob(os.path.join(sys.argv[1], "raw_*.csv"))):
    for r in csv.DictReader(open(path)):
        n_rows += 1
        m, e, k, v = r["method"], r["experiment"], r["metric"], r["value"]
        where = f'{r["size"]} {m} {e} rep {r["rep"]}'
        if k == "failed" and not (m == "neon" and e == "setup"):
            bad.append(f"{where}: failed: {r['note']}")
        elif k in ("independent", "fork_complete") and v != "1":
            bad.append(f"{where}: {k} = {v} ({r['note']})")
        elif k == "consistent" and v != "1" and m != "cpreflink":
            bad.append(f"{where}: fork is not a consistent point in time ({r['note']})")
        elif k == "write_tps" and not v:
            bad.append(f"{where}: empty throughput")
if n_rows == 0:
    bad.append("no results were recorded")
for b in bad:
    print("CHECK FAILED:", b)
sys.exit(1 if bad else 0)
