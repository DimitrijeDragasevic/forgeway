"""Static guard: no shell pipeline in this slice ends in a reader that stops early.

Run: python3 -I pipe_guard.py   (from anywhere; it scans the tracked .sh files of the slice that holds this file)

Under `set -o pipefail`, `cmd | grep -q pat` fails even when pat matched: grep exits at its first match, cmd gets
SIGPIPE (status 141) if it is still writing, and the pipeline's status is 141. `| head`, `| sed ...q`,
`| awk ... exit` and `| read` stop early the same way. Capture first instead, keeping the command's own status:
    out=$(cmd) && grep -q pat <<<"$out"
A line that is safe on purpose carries `# pipe-ok: <reason>`; an empty reason is itself a finding.

Flagged after a pipe (`|` or `|&`, not `||`), also behind a path, `sudo`, `env`, `VAR=x`, `xargs`, `nice`, `(` or `{`:
grep/egrep/fgrep with -q, -m, -l, -L (before or after the pattern) or --quiet, --silent, --max-count,
--files-with-matches, --files-without-match; head; sed with a q or Q command; awk/gawk/mawk/nawk with exit; read.

The scan is textual and knows nothing of `set` options, so it also flags scripts without pipefail. It reads only the
files git tracks as *.sh in the slice; shell inside other files (a command string in a .py, .js or .yaml, a README
snippet) is not scanned. Each slice that has this guard holds its own copy of the same check, not a shared file, because a
slice is copied, synced and hashed on its own and may not reach outside its directory; only the floor (MIN_FILES) is per slice.
"""
import re
import subprocess
import sys
import unittest
from pathlib import Path

SLICE = Path(__file__).resolve().parent.parent
# the scan must see at least this many tracked .sh files, so an emptied or moved tree cannot pass
MIN_FILES = {"browser-determinism": 7, "compute-fork": 8, "record-replay": 3}

PIPE = r"(?<!\|)\|(?!\|)&?\s*"
PREFIX = r"(?:[({]\s*)?(?:(?:\w+=\S*|sudo|env|command|exec|nice|xargs|time|stdbuf|timeout|-[ugCD]\s+\S+|-\S+|\d+)\s+)*(?:[\w./-]*/)?"
CMD = re.compile(PIPE + PREFIX + r"(grep|egrep|fgrep|head|sed|[gmn]?awk|read)\b")
SHORT = re.compile(r"(?:^|\s)-[A-Za-z0-9]*[qmlL]")
LONG = re.compile(r"(?:^|\s)--(?:quiet|silent|max-count|files-with-matches|files-without-match)\b")
SED_Q = re.compile(r"(?<![A-Za-z_\\])[qQ](?![A-Za-z_0-9])")
AWK_EXIT = re.compile(r"\bexit\b")
PIPE_OK = re.compile(r"# pipe-ok:(.*)")


def args_after(line, pos):
    """The text of a command's arguments from pos to the first unquoted | ; & ) or the end of the line."""
    quote = ""
    for i in range(pos, len(line)):
        c = line[i]
        if quote:
            if c == quote:
                quote = ""
        elif c in "'\"":
            quote = c
        elif c in "|;&)":
            return line[pos:i]
    return line[pos:]


def unquoted(s):
    return re.sub(r"'[^']*'|\"[^\"]*\"", "''", s)


def logical_lines(text):
    """(first line number, text) with `\\` and trailing-`|` continuations joined; a comment line never continues."""
    out, buf, start = [], "", 0
    for n, raw in enumerate(text.splitlines(), 1):
        if not buf:
            start = n
            if raw.lstrip().startswith("#"):
                out.append((n, raw))
                continue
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
    """[(line, reason)] for every early-exit reader in text, skipping comment lines and lines with a `# pipe-ok:` reason."""
    found = []
    for n, line in logical_lines(text):
        if line.lstrip().startswith("#"):
            continue
        ok = PIPE_OK.search(line)
        if ok:
            if not ok.group(1).strip():
                found.append((n, "pipe-ok without a reason"))
            continue
        for m in CMD.finditer(line):
            cmd, args = m.group(1), args_after(line, m.end())
            if cmd.endswith("grep"):
                a = unquoted(args)
                if SHORT.search(a) or LONG.search(a):
                    found.append((n, "grep that exits at its first match"))
            elif cmd == "sed":
                if SED_Q.search(args):
                    found.append((n, "sed that quits early"))
            elif cmd.endswith("awk"):
                if AWK_EXIT.search(args):
                    found.append((n, "awk that exits early"))
            else:  # head, read
                found.append((n, f"{cmd} stops after its first line(s)"))
    return found


def shell_files():
    r = subprocess.run(["git", "ls-files", "*.sh"], cwd=SLICE, capture_output=True, text=True)
    if r.returncode != 0:
        raise RuntimeError("git ls-files failed in " + str(SLICE) + ": " + r.stderr.strip())
    return sorted(SLICE / p for p in r.stdout.split("\n") if p and not p.startswith("results"))


class Catches(unittest.TestCase):
    """The detector flags the bad forms and leaves the safe ones."""

    BAD = [
        "cmd | grep -q pat",
        "cmd | grep -qx pat || echo no",
        "cmd | grep -Fq pat",
        "cmd | grep -m1 pat",
        "cmd | grep --quiet pat",
        "cmd | grep --max-count=1 pat",
        "cmd 2>&1 | grep -q pat",
        "cmd |\n  grep -q pat",
        "cmd | grep pat -q",
        "cmd | grep -e pat -qs file",
        "cmd | grep -L pat",
        "cmd | grep -l pat",
        "cmd |& grep -q pat",
        "cmd | /usr/bin/grep -q pat",
        "cmd | sudo grep -q pat",
        "cmd | sudo -u postgres grep -q pat",
        "cmd | LC_ALL=C grep -q pat",
        "cmd | env LC_ALL=C grep -q pat",
        "cmd | xargs grep -q pat",
        "cmd | head -1",
        "cmd | head -n 2 | tr a b",
        "cmd | /usr/bin/head -1",
        "cmd | sed q",
        "cmd | sed 1q",
        "cmd | sed -n '1{p;q}'",
        "cmd | sed -n '/x/{p;Q}'",
        "cmd | sed -e 's/a/b/' -e q",
        "cmd | awk '{print; exit}'",
        "cmd | gawk 'NR==2{exit}'",
        "cmd | mawk 'NR==2 {exit 1}'",
        "cmd | read -r x",
        "cmd | (read -r x)",
        "cmd | { read -r x; }",
        "[ -e f ] || ! cmd | grep -q pat",
        "# a comment ending in a backslash \\\nls | grep -q a",
        "cmd | head -1  # pipe-ok:",
        "cmd | head -1  # pipe-ok:   ",
    ]
    GOOD = [
        'grep -q pat <<<"$(cmd)"',
        'out=$(cmd) && grep -qx pat <<<"$out"',
        "cmd | grep -E 'a|b' | sort",
        "cmd | grep -c pat",
        "cmd | grep -o pat | tail -1",
        "cmd | grep 'a -q b'",
        "cmd | sed -n 1p",
        "cmd | sed 's/a/b/'",
        "cmd | sed 's/aq/b/'",
        "cmd | awk '{print $1}'",
        "cmd | awk '{print $1}' | sort",
        "cmd | while read -r x; do :; done",
        "# cmd | grep -q pat",
        "cmd | head -1  # pipe-ok: one line of output",
        "grep -q pat file",
        "a || grep -q pat file",
        "a ||\n  grep -q pat file",
        "cmd || head -1 file",
    ]

    def test_bad_forms_are_flagged(self):
        for s in self.BAD:
            with self.subTest(s=s):
                self.assertTrue(findings(s), s)

    def test_safe_forms_are_not_flagged(self):
        for s in self.GOOD:
            with self.subTest(s=s):
                self.assertEqual(findings(s), [], s)

    def test_a_bad_file_fails_the_scan_at_its_line(self):
        self.assertEqual([n for n, _ in findings("set -o pipefail\nx=1\nls | grep -q a\n")], [3])

    def test_a_comment_ending_in_a_backslash_does_not_hide_the_next_line(self):
        self.assertEqual([n for n, _ in findings("# note \\\nls | grep -q a\n")], [2])


class Tree(unittest.TestCase):
    def test_scan_sees_the_slice_and_finds_nothing(self):
        files = shell_files()
        print(f"pipe_guard: scanned {len(files)} tracked .sh files in {SLICE.name}")
        self.assertGreaterEqual(len(files), MIN_FILES[SLICE.name])
        bad = [f"{p.relative_to(SLICE)}:{n}: {why}" for p in files for n, why in findings(p.read_text())]
        self.assertEqual(bad, [], 'a pipeline whose reader exits early; capture first: out=$(cmd) && grep -q pat <<<"$out"')


if __name__ == "__main__":
    unittest.main(argv=[sys.argv[0], "-v"] + sys.argv[1:])
