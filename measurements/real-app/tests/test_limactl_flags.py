"""Every flag real-app passes to limactl exists in the limactl of this host:
python3 -I tests/test_limactl_flags.py (read-only; skipped, with the reason printed, when limactl is absent).

The offline tests run real-app's scripts against stand-in limactls, which answer what they are given. Such a stand-in
answered `limactl disk list --format`, a flag Lima 2.3's `disk list` does not have, so the offline tests passed while
every real run that had to create its VM refused. This reads every limactl call in the slice's shell scripts (outside
tests/ and results/; comments left out, continued lines joined), takes its command (one word, or two where limactl
has subcommands, such as `disk list`) and the long flags it passes to limactl, and requires each flag in the real
`limactl COMMAND --help`. Words after `--`, after `shell`'s instance and in `limactl yq` (yq's own) are not
limactl's flags. Text that names limactl but no command of it, such as a message, is no call."""
import functools
import re
import shutil
import subprocess
import sys
import unittest
from pathlib import Path

SLICE = Path(__file__).resolve().parent.parent
SKIP = {"tests", "results", ".runs", "node_modules"}
CALL = re.compile(r"\blimactl\s+([a-z][a-z-]*)(?:\s+([a-z][a-z-]*))?((?:[^|;&)\n]|&(?!&))*)")
TOKEN = re.compile(r"""'[^']*'|"(?:\\.|[^"\\])*"|\S+""")


def help_text(*command):
    p = subprocess.run(["limactl", *command, "--help"], capture_output=True, text=True, timeout=30)
    return p.stdout if p.returncode == 0 else None


@functools.lru_cache(maxsize=None)
def commands(*parent):
    """The commands limactl PARENT lists in its help (sections named "... Commands:")."""
    text = help_text(*parent) or ""
    out, inside = set(), False
    for line in text.splitlines():
        if line.endswith("Commands:"):
            inside = True
        elif not line.strip():
            inside = False
        elif inside and (m := re.match(r"^  ([a-z][a-z-]*)\s", line)):
            out.add(m.group(1))
    return frozenset(out)


@functools.lru_cache(maxsize=None)
def flags(*command):
    """The long flags limactl COMMAND --help lists, its global flags included."""
    return frozenset(re.findall(r"(?m)^\s+(?:-\w, )?(--[a-z][a-z0-9-]*)", help_text(*command) or ""))


def calls(text, where="?"):
    """[(where, command, [long flags])] of the limactl calls in shell TEXT."""
    lines, buf, start = [], "", 0   # (number of its first line, logical line)
    for n, line in enumerate(text.splitlines(), 1):
        if not buf:
            start = n
        if line.lstrip().startswith("#"):
            line = ""
        if line.endswith("\\"):
            buf += line[:-1] + " "
            continue
        lines.append((start, re.sub(r"(^|\s)#(\s.*)?$", "", buf + line)))
        buf = ""
    out = []
    for n, line in lines:
        for m in CALL.finditer(line):
            first, second, rest = m.groups()
            if first not in commands() or first == "yq":
                continue
            command = [first]
            if second and second in commands(first):
                command.append(second)
            elif second:
                rest = " " + second + rest
            got = []
            for tok in TOKEN.findall(rest):
                if tok == "--":
                    break
                if tok.startswith("--"):
                    got.append(tok.split("=", 1)[0])
                elif command == ["shell"] and not tok.startswith("-") and not got[-1:] == ["--workdir"]:
                    break   # the instance: what follows is the guest's command
            out.append((f"{where}:{n}", " ".join(command), got))
    return out


def unknown(found):
    return [f"{where}: limactl {cmd} {flag}" for where, cmd, got in found for flag in got
            if flag not in flags(*cmd.split())]


def slice_calls():
    found = []
    for p in sorted(SLICE.rglob("*.sh")):
        if not SKIP & set(p.relative_to(SLICE).parts):
            found += calls(p.read_text(errors="replace"), str(p.relative_to(SLICE)))
    return found


@unittest.skipIf(shutil.which("limactl") is None, "limactl is not installed, so its flags cannot be read")
class LimactlFlags(unittest.TestCase):
    def test_a_flag_limactl_does_not_have_is_found(self):
        # the defect: disk list takes --json, not --format
        bad = "disks=$(limactl disk list --format '{{.Name}}' 2>/dev/null) || return 2\n"
        self.assertEqual(unknown(calls(bad, "bad")), ["bad:1: limactl disk list --format"])
        self.assertEqual(unknown(calls(bad.replace("--format '{{.Name}}'", "--json"), "good")), [])

    def test_only_limactls_own_flags_are_read(self):
        text = ('limactl shell --workdir / "$VM" -- ls --all\n'
                'limactl shell "$VM" sudo rm --recursive x\n'
                "limactl yq -o json --indent 0 '.provision' lima.yaml\n"
                'die "limactl not found --quietly"\n'
                'limactl create --name "$VM" \\\n  --no-such-flag x.yaml\n')
        self.assertEqual(unknown(calls(text, "t")), ["t:5: limactl create --no-such-flag"])

    def test_every_flag_real_app_passes_exists(self):
        found = slice_calls()
        seen = {cmd for _, cmd, _ in found}
        # a scan that misses the calls proves nothing: these carry the flags run.sh depends on
        self.assertLessEqual({"disk list", "disk create", "create", "edit", "start", "list", "shell"}, seen, seen)
        self.assertEqual(unknown(found), [])


if __name__ == "__main__":
    if shutil.which("limactl") is None:
        print("test_limactl_flags: skipped: limactl is not installed, so its flags cannot be read", file=sys.stderr)
    unittest.main(verbosity=1)
