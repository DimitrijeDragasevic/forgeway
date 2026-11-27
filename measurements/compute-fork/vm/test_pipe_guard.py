"""Static guard: no shell pipeline in this slice ends in a reader that stops early.

Run: python3 -I pipe_guard.py   (from anywhere; it scans the .sh files of the slice that holds this file)

Under `set -o pipefail`, `cmd | grep -q pat` fails even when pat matched: grep exits at its first match, cmd gets
SIGPIPE (status 141) if it is still writing, and the pipeline's status is 141. `| head`, `| sed ...q`,
`| awk ... exit` and `| read` stop early the same way. Capture first instead:
    grep -q pat <<<"$(cmd)"
A line that is safe on purpose carries `# pipe-ok: <reason>`.

The scan is textual and knows nothing of `set` options, so it also flags scripts without pipefail. It sees only
files named *.sh; shell inside other files (a command string in a .py, .js or .yaml, a README snippet) is not
scanned. The file is identical in every slice that has it; the floor of expected files is per slice.
"""
import re
import sys
import unittest
from pathlib import Path

SLICE = Path(__file__).resolve().parent.parent
# the scan must see at least this many .sh files, so an emptied or moved tree cannot pass
MIN_FILES = {"browser-determinism": 7, "compute-fork": 8, "record-replay": 3}

GREP = re.compile(r"\|\s*(?:e|f)?grep\b([^|;&)]*)")
SHORT = re.compile(r"(?:^|\s)-[A-Za-z0-9]*[qml]")
LONG = re.compile(r"(?:^|\s)--(?:quiet|silent|max-count|files-with-matches)\b")
OTHERS = [
    re.compile(r"\|\s*head\b"),
    re.compile(r"\|\s*sed\b[^|]*(?<![\w\\])q(?!\w)"),
    re.compile(r"\|\s*awk\b[^|]*\bexit\b"),
    re.compile(r"\|\s*(?:\{\s*)?read\b"),
]


def logical_lines(text):
    """(first line number, text) with `\\` and trailing-`|` continuations joined."""
    out, buf, start = [], "", 0
    for n, raw in enumerate(text.splitlines(), 1):
        if not buf:
            start = n
        buf += raw
        if raw.rstrip().endswith("\\"):
            buf = buf.rstrip()[:-1] + " "
        elif raw.rstrip().endswith("|") and not raw.rstrip().endswith("||"):
            buf += " "
        else:
            out.append((start, buf))
            buf = ""
    if buf:
        out.append((start, buf))
    return out


def findings(text):
    """[(line, reason)] for every early-exit reader in text, skipping comment lines and `# pipe-ok:` lines."""
    found = []
    for n, line in logical_lines(text):
        if line.lstrip().startswith("#") or "# pipe-ok:" in line:
            continue
        for m in GREP.finditer(line):
            if SHORT.search(m.group(1)) or LONG.search(m.group(1)):
                found.append((n, "grep that exits at its first match"))
        for rx in OTHERS:
            if rx.search(line):
                found.append((n, "reader that stops early: " + rx.pattern))
    return found


def shell_files():
    return sorted(p for p in SLICE.rglob("*.sh") if not any(part.startswith("results") for part in p.relative_to(SLICE).parts))


class Catches(unittest.TestCase):
    """The detector flags the bad forms and leaves the safe ones."""

    BAD = [
        "cmd | grep -q pat",
        "cmd | grep -qx pat || echo no",
        "cmd | grep -Fq pat",
        "cmd | grep -m1 pat",
        "cmd | grep --quiet pat",
        "cmd 2>&1 | grep -q pat",
        "cmd |\n  grep -q pat",
        "cmd | head -1",
        "cmd | head -n 2 | tr a b",
        "cmd | sed q",
        "cmd | sed -n '1{p;q}'",
        "cmd | awk '{print; exit}'",
        "cmd | read -r x",
        "[ -e f ] || ! cmd | grep -q pat",
    ]
    GOOD = [
        'grep -q pat <<<"$(cmd)"',
        'out=$(cmd); grep -qx pat <<<"$out"',
        "cmd | grep -E 'a|b' | sort",
        "cmd | grep -c pat",
        "cmd | grep -o pat | tail -1",
        "cmd | sed -n 1p",
        "cmd | sed 's/a/b/'",
        "cmd | awk '{print $1}'",
        "# cmd | grep -q pat",
        "cmd | head -1  # pipe-ok: one line of output",
        "grep -q pat file",
    ]

    def test_bad_forms_are_flagged(self):
        for s in self.BAD:
            with self.subTest(s=s):
                self.assertTrue(findings(s), s)

    def test_safe_forms_are_not_flagged(self):
        for s in self.GOOD:
            with self.subTest(s=s):
                self.assertEqual(findings(s), [], s)

    def test_a_bad_file_fails_the_scan(self):
        self.assertEqual([n for n, _ in findings("set -o pipefail\nx=1\nls | grep -q a\n")], [3])


class Tree(unittest.TestCase):
    def test_scan_sees_the_slice_and_finds_nothing(self):
        files = shell_files()
        print(f"pipe_guard: scanned {len(files)} .sh files in {SLICE.name}")
        self.assertGreaterEqual(len(files), MIN_FILES[SLICE.name])
        bad = [f"{p.relative_to(SLICE)}:{n}: {why}" for p in files for n, why in findings(p.read_text())]
        self.assertEqual(bad, [], "pipeline whose reader exits early; capture first: grep -q pat <<<\"$(cmd)\"")


if __name__ == "__main__":
    unittest.main(argv=[sys.argv[0], "-v"] + sys.argv[1:])
