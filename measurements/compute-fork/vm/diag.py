"""Splits the service's cold start into its parts on one machine level.

Usage: python3 diag.py DATA_FILE LABEL

Reads DATA_FILE twice (first from the disk, assuming the caller emptied the
page cache, then from the page cache), hashes it with SHA-256, allocates a zeroed
buffer of the same size, and runs a short CPU-only loop. Prints one JSON line
prefixed "mf-diag:".
"""
import hashlib
import json
import sys
import time

path, where = sys.argv[1], sys.argv[2]
feat = next((l.split(":", 1)[1].split() for l in open("/proc/cpuinfo") if l.startswith("Features")), [])


def timed(fn):
    t = time.monotonic()
    r = fn()
    return r, round((time.monotonic() - t) * 1000)


def read_all():
    with open(path, "rb", buffering=0) as f:
        return f.read()


data, cold_ms = timed(read_all)
data, warm_ms = timed(read_all)
_, hash_ms = timed(lambda: hashlib.sha256(data).hexdigest())
_, alloc_ms = timed(lambda: bytearray(len(data)))
# Pure interpreter work that touches almost no memory: separates CPU speed
# from the cost of touching memory.
_, loop_ms = timed(lambda: sum(range(20_000_000)))
print("mf-diag:" + json.dumps({
    "where": where, "bytes": len(data),
    "cpu_has_sha2": "sha2" in feat, "cpu_features": " ".join(feat),
    "read_from_disk_ms": cold_ms, "read_from_page_cache_ms": warm_ms,
    "sha256_ms": hash_ms, "zeroed_alloc_ms": alloc_ms, "cpu_loop_20m_ms": loop_ms}), flush=True)
