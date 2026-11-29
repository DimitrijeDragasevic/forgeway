#!/usr/bin/env python3
"""Fail (exit 1) when an object name from a restored dump appears in the files that leave the VM.

usage: leakcheck.py NAMES_FILE... -- PATH...
NAMES_FILE holds one name per line, written inside the VM from the restored database's catalog and the dump's
table of contents (bench.py, never copied out). PATH is a file or directory of output. Every identifier-like
token in the output is compared, case-insensitively, with the names. A name that is also a word of the harness's
own vocabulary (its source files, PostgreSQL's system names) cannot be told apart from it and is exempt; the
exempt names are counted, never printed. Only file:line and counts are printed.

Before reporting, the check proves it can fail: it writes one non-exempt name into a scratch file and must find it.
"""
import glob
import os
import re
import sys
import tempfile

TOKEN = re.compile(r"[A-Za-z_][A-Za-z0-9_$]*")
HERE = os.path.dirname(os.path.abspath(__file__))
SYSTEM = {"public", "postgres", "template0", "template1", "pg_catalog", "information_schema", "pg_toast", "plpgsql",
          "btree_gin", "id"}


def vocabulary():
    v = set(SYSTEM)
    for path in glob.glob(f"{HERE}/**/*", recursive=True):
        if os.path.isfile(path):
            with open(path, errors="replace") as f:
                v |= {t.lower() for t in TOKEN.findall(f.read())}
    return v


def files(paths):
    for p in paths:
        if os.path.isdir(p):
            for root, _, fs in os.walk(p):
                for f in fs:
                    yield os.path.join(root, f)
        elif os.path.isfile(p):
            yield p


def scan(names, paths):
    hits = []
    for path in files(paths):
        with open(path, "rb") as f:
            for i, line in enumerate(f.read().decode("utf-8", "replace").splitlines(), 1):
                n = sum(1 for t in TOKEN.findall(line) if t.lower() in names)
                if n:
                    hits.append((path, i, n))
    return hits


def main():
    a = sys.argv[1:]
    sep = a.index("--")
    names = set()
    for nf in a[:sep]:
        with open(nf) as f:
            names |= {l.strip().lower() for l in f if l.strip()}
    voc = vocabulary()
    exempt = names & voc
    names -= voc
    print(f"names from the restored catalog: {len(names) + len(exempt)}; exempt as harness vocabulary: {len(exempt)}; checked: {len(names)}")
    if not names:
        print("LEAK CHECK FAILED: no names to check")
        sys.exit(1)
    with tempfile.TemporaryDirectory() as d:     # the check must be able to fail
        with open(f"{d}/probe.txt", "w") as f:
            f.write(f"x {sorted(names)[0]} y\n")
        if not scan(names, [d]):
            print("LEAK CHECK FAILED: a planted name was not found")
            sys.exit(1)
    print("planted name found by the scan: yes")
    hits = scan(names, a[sep + 1:])
    for path, line, n in hits:
        print(f"LEAK CHECK FAILED: {path}:{line}: {n} name(s) from the dump")
    print(f"files scanned: {sum(1 for _ in files(a[sep + 1:]))}; lines with a name: {len(hits)}")
    sys.exit(1 if hits else 0)


if __name__ == "__main__":
    main()
