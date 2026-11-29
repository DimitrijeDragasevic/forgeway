"""The class guard of guest-quiet: python3 -I test-guest-quiet-guard.py (on the host).

Every measurements/<slice>/ whose files create or start a Lima VM (`limactl create` or `limactl start`, outside a
comment) must mask Ubuntu's automatic package units before it measures and check the guest's package state between the
measurement's start and its end. A slice does both through guest-quiet.sh: it sources it and calls `gq_run quiet`,
`gq_run start` and `gq_run end`. Three slices that guarded themselves before the helper existed are held to their own
calls instead (OWN), for the mask or for both. A slice that does neither fails here, and so does a slice that starts a VM in a file this scan
reads but calls the helper nowhere. Results, rejected and superseded runs are records, not code, and are not read.

A call counts only where it runs. Comments (whole lines, and a shell line's trailing ` # ...`) and the text of quoted
strings (`echo "skipping gq_quiet"`; a `$(...)` inside double quotes runs, so it is kept) are left out, and so is
the body of a shell function that nothing calls: a function counts when its name is used outside its own definition,
in code that itself runs, so a wrapper (`gq_quiet() { gq_run quiet -- ...; }`) counts at the places it is called and
not at its definition. Known limits of that reading: quotes are read one line at a time, so the text of a string
that spans lines, or of a heredoc, is read as code, and so is a quoted string inside a `$(...)` that is itself inside
double quotes (whose `)` can also end the `$(...)` early); a call that cannot run (`false && gq_quiet`) still counts.
A slice that measures in more than one VM (VMS) must reach each step once for each of its VMs:
each step needs a call site whose line names that VM's variable. A slice whose wrapper takes its VM as an argument
(`gq_run ... -- CMD "$1"`) must be named in VMS, so that a second VM cannot go unchecked.

The helper's files take part in every run of a slice that uses its check, so such a slice must also name
../lib/guest-quiet.sh and ../lib/guest-quiet.py in the `git status --porcelain` that its full run's clean-tree check
counts (a `git status --short` that only prints the changes does not count) and record their
hashes (`gq_hashes`) (FILES); otherwise a final could run with an edited helper and say nothing of it.

The tests prove the scan catches each bad form on a scratch tree, that deleting a real slice's call sites fails it,
then run it over the real slices."""
import re
import shutil
import sys
import tempfile
import unittest
from pathlib import Path

MEASUREMENTS = Path(__file__).resolve().parent.parent
RECORDS = {"results", "rejected", "superseded", "node_modules", ".runs", "__pycache__"}
CODE = {".sh", ".py", ".yaml", ".yml", ".js"}
MAKES_VM = re.compile(r"\blimactl\s+(create|start)\b")
SOURCE = r"\.\./lib/guest-quiet\.sh|lib/guest-quiet\.sh"
STEPS = {"quiet": re.compile(r"\bgq_run quiet --"), "start": re.compile(r"\bgq_run start \S+ --"),
         "end": re.compile(r"\bgq_run end \S+ --")}
SHARED = {"mask": ["quiet"], "check": ["start", "end"]}
FILES = [r"\bstatus --porcelain\b[^\n]*\.\./lib/guest-quiet\.sh \.\./lib/guest-quiet\.py", r"\bgq_hashes\b"]
# A step whose VM comes in as an argument, in a function: the slice measures in more than one VM.
VM_ARGUMENT = re.compile(r"\bgq_run (quiet|start|end)\b.*--.*\"\$\{?[1-9]")
# Slices that measure in more than one VM: each step needs a call site naming each of these (the restore VM, and
# each load VM through the loop variable of start_load_vms and of the end's loop).
VMS = {"restore-load": ['"$VM"', '"$v"']}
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
FUNC = re.compile(r"^(\s*)(?:function\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*\(\)\s*\{(.*)$")
TRAILING_COMMENT = re.compile(r"(^|\s)#(\s.*)?$")


def code_files(slice_dir):
    return [p for p in sorted(slice_dir.rglob("*"))
            if p.is_file() and p.suffix in CODE and not RECORDS & set(p.relative_to(slice_dir).parts)]


def code_lines(path):
    """The lines of a code file that are not comments; a shell line loses its trailing comment."""
    out = []
    for line in path.read_text(errors="replace").splitlines():
        if line.lstrip().startswith(("#", "//")):
            continue
        out.append(TRAILING_COMMENT.sub("", line) if path.suffix == ".sh" else line)
    return out


def split_functions(lines):
    """(lines outside any function, {name: body lines}) of a shell file. A body ends at the line that is `}` at the
    definition's indentation, or on the definition's own line when that ends with `}`."""
    top, funcs, i = [], {}, 0
    while i < len(lines):
        m = FUNC.match(lines[i])
        if not m:
            top.append(lines[i])
            i += 1
            continue
        indent, name, rest = m.groups()
        body = [rest]
        if not rest.rstrip().endswith("}"):
            i += 1
            while i < len(lines) and not re.match(rf"^{re.escape(indent)}\}}\s*(;.*)?$", lines[i]):
                body.append(lines[i])
                i += 1
        funcs.setdefault(name, []).extend(body)
        i += 1
    return top, funcs


def unquoted(line):
    """The line with the text of its quoted strings left out (their quotes stay, so `"$RUN"` is still a word), which
    names no call (`echo "skipping gq_quiet"`); a command substitution inside double quotes (`out="$(gq_quiet)"`)
    runs, so it is kept."""
    out, i, quote, depth = [], 0, None, 0
    while i < len(line):
        c = line[i]
        if quote == "'":
            if c == "'":
                quote = None
                out.append(c)
        elif quote == '"' and not depth:
            if c == "\\":
                i += 1
            elif c == '"':
                quote = None
                out.append(c)
            elif line.startswith("$(", i):
                depth, i = 1, i + 1
                out.append(" ")
        elif c == "\\":
            out.append(line[i:i + 2])
            i += 1
        elif c in "'\"" and not depth:
            quote = c
            out.append(c)
        else:
            if depth:
                depth += (c == "(") - (c == ")")
            out.append(c)
        i += 1
    return "".join(out)


def calls(line, funcs):
    bare = unquoted(line)
    return {f for f in funcs if re.search(rf"(?<![\w$./-]){re.escape(f)}(?![\w-])", bare)}


def reachable(slice_dir):
    """(the code lines that run, {function: the steps it reaches}): the lines outside shell functions and of every
    file that is not shell, and the bodies of the functions those lines call, and of the functions those call."""
    top, funcs = [], {}
    for p in code_files(slice_dir):
        lines = code_lines(p)
        if p.suffix == ".sh":
            t, f = split_functions(lines)
            top += t
            for name, body in f.items():
                funcs.setdefault(name, []).extend(body)
        else:
            top += lines
    called, todo = set(), set().union(*(calls(line, funcs) for line in top)) if top else set()
    while todo:
        f = todo.pop()
        if f not in called:
            called.add(f)
            todo |= set().union(*(calls(line, funcs) for line in funcs[f])) if funcs[f] else set()
    lines = top + [line for f in sorted(called) for line in funcs[f]]

    memo = {}

    def steps_of(f, seen=()):
        if f not in memo:
            memo[f] = set()
            if f not in seen:
                memo[f] = set().union(*(line_steps(line, seen + (f,)) for line in funcs[f]))
        return memo[f]

    def line_steps(line, seen=()):
        direct = {s for s, rx in STEPS.items() if rx.search(unquoted(line))}
        return direct.union(*(steps_of(f, seen) for f in calls(line, funcs)))

    return lines, line_steps


def problems(measurements, vms=VMS):
    """(slices that make a VM, the reasons a slice fails the guard)."""
    makers, out = [], []
    for d in sorted(x for x in measurements.iterdir() if x.is_dir() and x.name != "lib"):
        all_lines = [line for p in code_files(d) for line in code_lines(p)]
        if not any(MAKES_VM.search(line) for line in all_lines):
            continue
        makers.append(d.name)
        lines, line_steps = reachable(d)
        text = "\n".join(lines)
        own = OWN.get(d.name, {})
        for need in ("mask", "check"):
            if need in own:
                for pattern in own[need]:
                    if not re.search(pattern, text):
                        out.append(f"{d.name}: no {need} call ({pattern})")
                continue
            if need == "mask" and not re.search(SOURCE, text):
                out.append(f"{d.name}: guest-quiet.sh not sourced")
            reached = [(line, line_steps(line)) for line in lines]
            for step in SHARED[need]:
                sites = [line for line, steps in reached if step in steps]
                if not sites:
                    out.append(f"{d.name}: no gq_run {step} call that runs")
                for vm in vms.get(d.name, []):
                    if sites and not any(vm in line for line in sites):
                        out.append(f"{d.name}: no gq_run {step} call that runs for the VM {vm}")
        if d.name not in vms and any(VM_ARGUMENT.search(line) for line in all_lines):
            out.append(f"{d.name}: a guest-quiet step takes its VM as an argument; name each VM in VMS")
        if "check" not in own:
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

# The same through wrappers, one written on one line and one over several.
WRAPPED = '''#!/usr/bin/env bash
. "$HERE/../lib/guest-quiet.sh"
DIRTY=$(git -C "$HERE" status --porcelain -- . ../lib/guest-quiet.sh ../lib/guest-quiet.py)
gq_quiet() { local out; out=$(gq_run quiet -- vm sudo) || fail "$out"; }
gq_start() {
  gq_run start "$RUN" -- vm sudo || fail start
}
gq_end() { gq_run end "$RUN" -- vm sudo; }
measure() {
  gq_start &&
  run_it
  gq_end
}
limactl start --tty=false "$VM"
gq_quiet
measure
echo "helper: $(gq_hashes)" >> host.txt
'''

# Two VMs, each step through a wrapper that takes the VM.
TWO_VMS = '''#!/usr/bin/env bash
. "$HERE/../lib/guest-quiet.sh"
DIRTY=$(git -C "$HERE" status --porcelain -- . ../lib/guest-quiet.sh ../lib/guest-quiet.py)
gq_quiet() { gq_run quiet -- lvm "$1" sudo; }
gq_start() { gq_run start "$RUN-$1" -- lvm "$1" sudo; }
gq_end() { gq_run end "$RUN-$1" -- lvm "$1" sudo; }
start_loads() {
  for v in $LOADS; do
    limactl start "$v"
    gq_quiet "$v"
    gq_start "$v"
  done
}
limactl start --tty=false "$VM"
gq_quiet "$VM"
start_loads
gq_start "$VM"
measure
for v in $LOADS; do gq_end "$v"; done
gq_end "$VM"
echo "helper: $(gq_hashes)" >> host.txt
'''

# The real call sites the guard must not miss, per slice: deleting any one of these lines, or all of them, fails it.
REAL_SITES = {
    "browser-animation": ["gq_quiet &&", "gq_start &&"],
    "browser-determinism": ["gq_quiet &&", "gq_start &&"],
    "restore-load": ['gq_quiet "$VM"', 'gq_quiet "$v"', 'gq_start "$v"', 'gq_start "$VM"',
                     'for v in $LOAD_VM_NAMES; do gq_end "$v"; done', 'gq_end "$VM"'],
}
# Groups of those deleted together: restore-load's load-VM calls alone, which leave the restore VM's.
REAL_GROUPS = {"restore-load": ['gq_quiet "$v"', 'gq_start "$v"', 'for v in $LOAD_VM_NAMES; do gq_end "$v"; done']}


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
        for bad in (GOOD.replace("gq_run end", "# gq_run end"), GOOD.replace("measure\n", "measure  # gq_run end x --\n")
                    .replace('gq_run end "$RUN" -- vm sudo\n', "")):
            with self.subTest(bad):
                self.assertEqual(len(problems(self.tree({"a/run.sh": bad}))[1]), 1)

    def test_wrappers_count_where_they_are_called(self):
        self.assertEqual(problems(self.tree({"a/run.sh": WRAPPED})), (["a"], []))
        # called inside a double-quoted command substitution, it still runs
        inside = WRAPPED.replace("\ngq_quiet\n", '\nout="$(gq_quiet)"\n')
        self.assertEqual(problems(self.tree({"a/run.sh": inside})), (["a"], []))

    def test_a_call_named_only_in_a_quoted_string_does_not_count(self):
        for said in ('echo "skipping gq_quiet"', "echo 'skipping gq_quiet'", 'echo "gq_run quiet -- vm sudo"'):
            with self.subTest(said):
                out = problems(self.tree({"a/run.sh": WRAPPED.replace("\ngq_quiet\n", f"\n{said}\n")}))[1]
                self.assertEqual(out, ["a: no gq_run quiet call that runs"])

    def test_a_wrapper_that_is_defined_but_not_called_fails(self):
        # the review's case: deleting the call sites left the definitions, which named gq_run, and the guard passed
        for call in ("gq_quiet\n", "  gq_start &&\n", "  gq_end\n"):
            with self.subTest(call):
                out = problems(self.tree({"a/run.sh": WRAPPED.replace(call, "")}))[1]
                self.assertEqual(len(out), 1, out)

    def test_a_call_in_a_function_nothing_calls_fails(self):
        out = problems(self.tree({"a/run.sh": WRAPPED.replace("\nmeasure\n", "\n")}))[1]
        self.assertEqual(out, ["a: no gq_run start call that runs", "a: no gq_run end call that runs"])

    def test_each_vm_of_a_slice_with_several_needs_each_step(self):
        vms = {"a": ['"$VM"', '"$v"']}
        self.assertEqual(problems(self.tree({"a/run.sh": TWO_VMS}), vms), (["a"], []))
        for call in ('gq_quiet "$VM"\n', '    gq_quiet "$v"\n', '    gq_start "$v"\n', 'gq_start "$VM"\n',
                     'for v in $LOADS; do gq_end "$v"; done\n', 'gq_end "$VM"\n', "\nstart_loads\n"):
            with self.subTest(call):
                out = problems(self.tree({"a/run.sh": TWO_VMS.replace(call, "\n")}), vms)[1]
                self.assertTrue(out)

    def test_a_vm_passed_as_an_argument_needs_its_slice_named(self):
        out = problems(self.tree({"a/run.sh": TWO_VMS}), {})[1]
        self.assertEqual(out, ["a: a guest-quiet step takes its VM as an argument; name each VM in VMS"])

    def test_a_vm_started_in_any_code_file_counts_but_records_do_not(self):
        start = "limactl start mf-x\n"
        self.assertEqual(problems(self.tree({"a/vm/helper.py": start, "b/results/run.sh": start,
                                             "c/rejected/x/run.sh": start}))[0], ["a"])

    def test_deleting_a_real_slices_call_sites_fails(self):
        for name, sites in REAL_SITES.items():
            src = MEASUREMENTS / name
            d = Path(tempfile.mkdtemp())
            self.addCleanup(shutil.rmtree, d)
            for p in code_files(src):
                q = d / name / p.relative_to(src)
                q.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(p, q)
            run = d / name / "run.sh"
            text = run.read_text()
            self.assertEqual(problems(d)[1], [], name)
            deletions = [[s] for s in sites] + [sites] + ([REAL_GROUPS[name]] if name in REAL_GROUPS else [])
            for gone_sites in deletions:
                with self.subTest(name=name, sites=gone_sites):
                    lines = text.splitlines(keepends=True)
                    gone = [i for i, line in enumerate(lines) if line.strip() in gone_sites]
                    self.assertEqual(len(gone), len(gone_sites), gone)
                    run.write_text("".join(line for i, line in enumerate(lines) if i not in gone))
                    self.assertTrue(problems(d)[1])
                    run.write_text(text)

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
