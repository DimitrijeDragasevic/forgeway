"""The class guard of guest-quiet: python3 -I test-guest-quiet-guard.py (on the host).

Every measurements/<slice>/ whose files create or start a Lima VM (`limactl create` or `limactl start`, outside a
comment) must mask Ubuntu's automatic package units before it measures and check the guest's package state between the
measurement's start and its end. A slice does both through guest-quiet.sh: it sources it and calls `gq_run quiet`,
`gq_run start` and `gq_run end`. Three slices that guarded themselves before the helper existed are held to their own
calls instead (OWN), for the mask or for both. A slice that does neither fails here, and so does a slice that starts a VM in a file this scan
reads but calls the helper nowhere. Results, rejected and superseded runs are records, not code, and are not read.

The helper's files take part in every run of a slice that uses its check, so such a slice must also name
../lib/guest-quiet.sh and ../lib/guest-quiet.py in the `git status --porcelain` that its full run's clean-tree check
counts (a `git status --short` that only prints the changes does not count) and record their
hashes (`gq_hashes`) (FILES); otherwise a final could run with an edited helper and say nothing of it.

The tests prove the scan catches the bad form on a scratch tree, then run it over the real slices."""
import re
import sys
import tempfile
import unittest
from pathlib import Path

MEASUREMENTS = Path(__file__).resolve().parent.parent
RECORDS = {"results", "rejected", "superseded", "node_modules", ".runs", "__pycache__"}
CODE = {".sh", ".py", ".yaml", ".yml", ".js"}
MAKES_VM = re.compile(r"\blimactl\s+(create|start)\b")
SHARED = {"mask": [r"\.\./lib/guest-quiet\.sh|lib/guest-quiet\.sh", r"\bgq_run quiet --"],
          "check": [r"\bgq_run start \S+ --", r"\bgq_run end \S+ --"]}
FILES = [r"\bstatus --porcelain\b[^\n]*\.\./lib/guest-quiet\.sh \.\./lib/guest-quiet\.py", r"\bgq_hashes\b"]
# Slices with a guard of their own from before the shared helper, each call named here so that removing it fails.
OWN = {
    # run.sh masks the three units in provisioning; guest/sysguard.py compares dpkg's status hash, the apt, dpkg and
    # unattended-upgrades logs and stamps, and the apt services' journal from the start to the end.
    "database-fork": {"mask": [r'APT_UNITS="apt-daily\.timer apt-daily-upgrade\.timer unattended-upgrades\.service"',
                               r"systemctl mask \$APT_UNITS"],
                      "check": [r"sysguard\.py snap", r"sysguard\.py compare"]},
    # vm/provision.sh masks the units analysis.py --upgrade-units names and fails unless each is masked.
    "replay-concurrency": {"mask": [r'systemctl mask "\$\{UNITS\[@\]\}"', r"analysis\.py --check-masked"]},
    # run.sh runs guest/aptquiet.py quiet, which masks the units and fails unless each is masked, before any setup;
    # its check is the shared start and end, beside aptquiet.py's own guard.
    "real-app": {"mask": [r"aptquiet\.py quiet\b", r'command\(\["systemctl", "mask", \*UNITS\]\)',
                          r'reasons\.append\("not_masked"\)']},
}


def code_lines(slice_dir):
    """(file, line) of each line of the slice's code that is not a comment."""
    for p in sorted(slice_dir.rglob("*")):
        if p.is_file() and p.suffix in CODE and not RECORDS & set(p.relative_to(slice_dir).parts):
            for line in p.read_text(errors="replace").splitlines():
                if not line.lstrip().startswith(("#", "//")):
                    yield p, line


def problems(measurements):
    """(slices that make a VM, the reasons a slice fails the guard)."""
    makers, out = [], []
    for d in sorted(x for x in measurements.iterdir() if x.is_dir() and x.name != "lib"):
        lines = list(code_lines(d))
        if not any(MAKES_VM.search(line) for _, line in lines):
            continue
        makers.append(d.name)
        text = "\n".join(line for _, line in lines)
        for need in ("mask", "check"):
            for pattern in OWN.get(d.name, {}).get(need, SHARED[need]):
                if not re.search(pattern, text):
                    out.append(f"{d.name}: no {need} call ({pattern})")
        if "check" not in OWN.get(d.name, {}):
            for pattern in FILES:
                if not re.search(pattern, text):
                    out.append(f"{d.name}: the helper's files not checked or recorded ({pattern})")
    return makers, out


GOOD = '''#!/usr/bin/env bash
. "$HERE/../lib/guest-quiet.sh"
DIRTY=$(git -C "$HERE" status --porcelain -- . ../lib/guest-quiet.sh ../lib/guest-quiet.py)
limactl start --tty=false "$VM"
gq_run quiet -- vm sudo
gq_run start "$RUN" -- vm sudo
measure
gq_run end "$RUN" -- vm sudo
echo "helper: $(gq_hashes)" >> host.txt
'''


class Guard(unittest.TestCase):
    def tree(self, files):
        d = tempfile.TemporaryDirectory()
        self.addCleanup(d.cleanup)
        for rel, text in files.items():
            p = Path(d.name, rel)
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_text(text)
        return Path(d.name)

    def test_a_slice_with_the_calls_passes(self):
        self.assertEqual(problems(self.tree({"a/run.sh": GOOD})), (["a"], []))

    def test_each_missing_call_fails(self):
        for line in GOOD.splitlines()[1:]:
            if "gq" not in line and "guest-quiet.py" not in line:
                continue
            with self.subTest(line):
                makers, out = problems(self.tree({"a/run.sh": GOOD.replace(line + "\n", "")}))
                self.assertEqual(makers, ["a"])
                self.assertEqual(len(out), 1, out)

    def test_a_clean_tree_check_without_the_py_fails(self):
        # the count misses guest-quiet.py; the listing printed on a refusal names it, which does not make up for that
        bad = GOOD.replace(" ../lib/guest-quiet.py)", ")") + \
            'git -C "$HERE" status --short -- . ../lib/guest-quiet.sh ../lib/guest-quiet.py >&2\n'
        self.assertEqual(len(problems(self.tree({"a/run.sh": bad}))[1]), 1)

    def test_a_slice_with_its_own_check_is_not_held_to_the_files(self):
        own = {"database-fork/run.sh": "limactl start mf-x\nsystemctl mask $APT_UNITS\nsysguard.py snap\n"
                                       'APT_UNITS="apt-daily.timer apt-daily-upgrade.timer unattended-upgrades.service"\n'
                                       "sysguard.py compare\n"}
        self.assertEqual(problems(self.tree(own)), (["database-fork"], []))

    def test_a_call_in_a_comment_does_not_count(self):
        bad = GOOD.replace("gq_run end", "# gq_run end")
        self.assertEqual(len(problems(self.tree({"a/run.sh": bad}))[1]), 1)

    def test_a_vm_started_in_any_code_file_counts_but_records_do_not(self):
        start = "limactl start mf-x\n"
        self.assertEqual(problems(self.tree({"a/vm/helper.py": start, "b/results/run.sh": start,
                                             "c/rejected/x/run.sh": start}))[0], ["a"])

    def test_every_slice_that_makes_a_vm_passes(self):
        makers, out = problems(MEASUREMENTS)
        # a scan that finds no slice proves nothing: every measurement slice of the plan makes its own VM
        self.assertGreaterEqual(len(makers), 10, makers)
        self.assertEqual(out, [])


if __name__ == "__main__":
    if sys.argv[1:] == ["--list"]:
        makers, out = problems(MEASUREMENTS)
        print("\n".join(makers + out))
        sys.exit(1 if out else 0)
    unittest.main(verbosity=1)
