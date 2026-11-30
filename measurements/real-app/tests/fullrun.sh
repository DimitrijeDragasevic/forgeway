#!/bin/bash
# The full-run path of run.sh, executed by /bin/bash (on a Mac, bash 3.2) against
# stand-ins for the host's machine tools (tests/fake-host.sh): scenarios that reach
# acceptance, and one for each refusal and each rejection, so that nothing a full run
# does is executed for the first time in a full run. No VM and no network: the slice is
# copied into a scratch git repository and run there.
#
#   tests/fullrun.sh
#
# Prints one "PASS|FAIL <scenario>: <expectation>" line per scenario; exits 1 if any failed.
set -uo pipefail
SRC=$(cd "$(dirname "$0")/.." && pwd -P)
# The copy is made from git's list of the slice's files.
if ! git -C "$SRC" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
  echo "fullrun: needs a git checkout of the slice (it copies the files git lists); stopping"; exit 2
fi
# Without symbolic links in its path, as run.sh prints its own folder's path.
WORK=$(cd "$(mktemp -d "${TMPDIR:-/tmp}/mf-fullrun.XXXXXX")" && pwd -P)
trap 'rm -rf "$WORK"' EXIT
failures=0
result() {  # ok label
  # A check split into more words (by brace expansion, say) would pass or fail on its first
  # word alone and print another as its label.
  if (($# != 2)); then echo "FAIL result was given $# arguments, not 2: $*"; failures=$((failures + 1)); return; fi
  if [[ $1 == 1 ]]; then echo "PASS $2"; else echo "FAIL $2"; failures=$((failures + 1)); fi
}
echo "# /bin/bash $(/bin/bash -c 'echo $BASH_VERSION')"

# ------------------------------------------------------------------ the slice, committed in a scratch repository
REPO=$WORK/repo S=$WORK/repo/s
mkdir -p "$S"
git -C "$SRC" ls-files -z --cached --others --exclude-standard -- . | tar -C "$SRC" --null -T - -cf - | tar -C "$S" -xf -
# Stages C and D copy slice 3's sources and slice 4's harness from beside the slice.
mkdir -p "$REPO/record-replay/src/go" "$REPO/record-replay/vm" "$REPO/browser-determinism/harness"
echo stub > "$REPO/record-replay/src/go/main.go"; echo stub > "$REPO/record-replay/vm/bench.py"
echo stub > "$REPO/browser-determinism/harness/run.js"
# Stage B runs the measurements lib's census helper from beside the slice.
mkdir -p "$REPO/lib"; cp "$SRC/../lib/vm-census.sh" "$REPO/lib/vm-census.sh"
# Every stage runs the shared guest-quiet helper from beside the slice; tests/fake-host.sh
# runs it against its stand-in guest.
cp -R "$SRC/../lib/guest-quiet.sh" "$SRC/../lib/guest-quiet.py" "$SRC/../lib/guest-quiet-standins" "$REPO/lib/"
# Stage B's fc and fc_both copies, and the restore diagnostic, need the uffd handler: a
# stand-in whose sha256 the fixture's commit records in place of the real one, and
# another whose sha256 it does not.
UF=$WORK/uffd-handler UF2=$WORK/uffd-other
printf 'a handler\n' > "$UF"; printf 'another handler\n' > "$UF2"
UF_SHA=$(shasum -a 256 "$UF" | cut -c1-64)
echo "$UF_SHA  mf-uffd-handler" > "$S/uffd/handler.sha256"
git -C "$REPO" init -q
git -C "$REPO" add -A
# The commit is written by fast-import from the index, so that no git identity is needed.
{ printf 'commit refs/heads/fixture\ncommitter t <t@t> 0 +0000\ndata 7\nfixture\n'
  git -C "$REPO" ls-files -s | awk -F '\t' '{ split($1, m, " "); print "M " m[1] " " m[2] " " $2 }'
} | git -C "$REPO" fast-import --quiet
git -C "$REPO" symbolic-ref HEAD refs/heads/fixture
# shellcheck disable=SC2034  # read by the functions of lib.sh, sourced below
SLICE=$S
# shellcheck source=../lib.sh
. "$S/lib.sh"
[[ $(slice_dirty) == 0 ]] || { echo "FAIL setup: the slice copy is not clean"; exit 1; }

mkdir "$WORK/bin"
for t in limactl caffeinate pmset vm_stat sleep lsof ps footprint perl; do ln -s "$SRC/tests/fake-host.sh" "$WORK/bin/$t"; done

# Profiles outside the slice: one that is accepted (a source archive and a dump, so the
# list of folders the leak check skips is empty), and one for each profile refusal.
P=$WORK/profiles NOTES=$WORK/notes
mkdir -p "$P/outside" "$P/badname" "$P/nosource" "$P/nodump" "$P/nodumpnamed" "$P/nonotes" "$P/notsample" "$NOTES"
echo source > "$P/outside/source.tar.gz"; echo dump > "$P/outside/data.dump"
echo '{"name":"outside","source":"source.tar.gz","dump":"data.dump","notes_dir":"'"$NOTES"'"}' > "$P/outside/profile.json"
echo '{"name":"Bad_Name"}' > "$P/badname/profile.json"
echo '{"name":"x","source":"absent"}' > "$P/nosource/profile.json"
echo '{"name":"x","source":"'"$WORK"'","dump":"absent"}' > "$P/nodump/profile.json"
echo '{"name":"x","source":"'"$WORK"'"}' > "$P/nodumpnamed/profile.json"
echo '{"name":"x","source":"'"$WORK"'","dump_sql":"data.sql"}' > "$P/nonotes/profile.json"
echo '{"name":"x","source":"'"$WORK"'","dump_sql":"data.sql","notes_dir":"'"$NOTES"'"}' > "$P/notsample/profile.json"
mkdir -p "$P/innotes"
echo '{"name":"x","source":"'"$WORK"'","dump_sql":"data.sql","notes_dir":"'"$REPO"'/private/notes"}' > "$P/innotes/profile.json"

# fullrun LABEL [VAR=VALUE]... [-- RUN.SH ARG...]: one run of the copy's run.sh, full mode,
# named LABEL, with the stand-ins first on PATH. Sets RC, TERM_OUT (its terminal output),
# PRIVATE (its private folder) and VM_END (the fake VM's state at the end).
fullrun() {
  local label=$1 vars=() args=()
  shift
  while (($#)) && [[ $1 != -- ]]; do vars+=("$1"); shift; done
  if (($#)); then shift; args=("$@"); fi
  FAKE=$WORK/fake/$label
  mkdir -p "$FAKE"
  # Every run is given the stand-in handler, unless its scenario's own differs.
  env PATH="$WORK/bin:$PATH" FAKE="$FAKE" FAKE_SLICE="$S" MF_RUN_NAME="$label" MF_UFFD_HANDLER="$UF" \
    ${vars[@]+"${vars[@]}"} \
    /bin/bash "$S/run.sh" ${args[@]+"${args[@]}"} > "$FAKE/terminal.txt" 2>&1
  RC=$?
  TERM_OUT=$(cat "$FAKE/terminal.txt")
  if [[ ${args[*]+"${args[*]}"} == *"$P/outside"* ]]; then PRIVATE=$NOTES/$label; else PRIVATE=$S/.runs/$label; fi
  VM_END=$(cat "$FAKE/state/vm-status" 2>/dev/null || echo absent)
  # Nothing in the run may fail for a reason other than the scenario's: no shell error
  # and no command the stand-ins do not know.
  if grep -rqsE 'unbound variable|bad substitution|syntax error|command not found|not handled|not understood' \
      "$FAKE/terminal.txt" "$PRIVATE"/*.log; then
    result 0 "$label: the run hit a shell error or an unknown command"
  fi
  # Only run.sh's fixed messages and the VM's time-stamped lines reach the terminal.
  if grep -vqE '^(\[run\] |[0-9]{2}:[0-9]{2}:[0-9]{2} )' "$FAKE/terminal.txt"; then
    result 0 "$label: a line other than a fixed message reached the terminal"
  fi
}
refused() {  # label message: exit 1 with the message, the VM stopped again
  result "$([[ $RC == 1 && $TERM_OUT == *"$2"* && $VM_END != Running ]] && echo 1 || echo 0)" \
    "$1: refused (\"$2\"), the VM stopped"
}
rejected() {  # label reason: exit 1, the reason in the private acceptance file, the VM stopped again
  result "$([[ $RC == 1 && $TERM_OUT == *"rejected:"* && $VM_END != Running ]] \
    && grep -qx "  $2" "$PRIVATE/acceptance.txt" 2>/dev/null && echo 1 || echo 0)" "$1: rejected ($2), the VM stopped"
}

# ------------------------------------------------------------------ acceptance
fullrun created FAKE_VM=absent FAKE_SETUP=needed FAKE_INSTALL=needed
ok=$([[ $RC == 0 && $TERM_OUT == *"accepted; results in results/sample/full"* && $VM_END == Stopped \
  && -s $S/results/sample/full/checks.txt && $(cat "$PRIVATE/acceptance.txt") == accepted ]] && echo 1 || echo 0)
result "$ok" "created: a VM that does not exist is created, set up and installed; the run is accepted and copied to results/sample/full"
result "$([[ $(grep -c '^limactl disk create mf-real-app-data --size 60GiB ' "$FAKE/calls.log") == 1 ]] && echo 1 || echo 0)" \
  "created: a data disk Lima does not list is created"
result "$([[ $(grep -cE '^(lsof|ps|footprint) ' "$FAKE/calls.log") == 0 && ! -e $PRIVATE/vm-census.txt ]] \
  && ! grep -q 'census' "$S/results/sample/full/host.txt" && echo 1 || echo 0)" \
  "created: stage A takes no census of the host's virtual machines, and its host.txt holds none"
result "$([[ $(grep -cE '^vm_stat|\.memory' "$FAKE/calls.log") == 0 && $(cat "$FAKE/state/vm-memory") == 8589934592 ]] \
  && ! grep -q 'memory' "$S/results/sample/full/host.txt" && echo 1 || echo 0)" \
  "created: stage A reads no host memory and keeps lima.yaml's 8 GiB"
avg='[0-9]+\.[0-9]+ [0-9]+\.[0-9]+ [0-9]+\.[0-9]+'
result "$([[ $(grep -cE "^host load averages \(1, 5 and 15 minutes\): $avg at start, $avg at end$" \
  "$S/results/sample/full/host.txt") == 1 ]] && echo 1 || echo 0)" \
  "created: host.txt records the host's three load averages at the start and at the end"
windows=$(cat "$S/results/sample/full/route-windows.txt" 2>/dev/null)
result "$([[ $windows == *"setup: window destinations 2"* && $windows == *"install: window destinations 2"* ]] && echo 1 || echo 0)" \
  "created: the setup and install windows are counted in route-windows.txt"
HEAD_COMMIT=$(git -C "$REPO" rev-parse HEAD)
result "$([[ $(cat "$FAKE/state/install-args" 2>/dev/null) == "$HEAD_COMMIT fresh" ]] && echo 1 || echo 0)" \
  "created: the install is told to make a fresh install and is given the run's commit"
rm -rf "$S/results/sample/full"

# A full run never reuses a kept install: its build time must be measured in the run.
fullrun second-full FAKE_VM=running FAKE_VM_DIR="$WORK/fake/created/vm"
windows=$(cat "$S/results/sample/full/route-windows.txt" 2>/dev/null)
result "$([[ $RC == 0 && $VM_END == Running && $windows == "install: window destinations 2" \
  && $(cat "$FAKE/state/install-args" 2>/dev/null) == *" fresh" ]] && echo 1 || echo 0)" \
  "second-full: a second full run on a running VM with a current install installs again in its own window and leaves the VM running"
rm -rf "$S/results/sample/full"

fullrun quick-reuse FAKE_VM=running FAKE_VM_DIR="$WORK/fake/created/vm" -- --quick
windows=$(cat "$S/results/sample/quick/route-windows.txt" 2>/dev/null)
result "$([[ $RC == 0 && $windows == "install, earlier run: window destinations 2" && ! -e $FAKE/state/install-args ]] \
  && echo 1 || echo 0)" "quick-reuse: a quick run reuses a current install and reports its earlier window"
rm -rf "$S/results/sample/quick"

fullrun quick-needed FAKE_VM=running FAKE_VM_DIR="$WORK/fake/created/vm" FAKE_INSTALL=needed -- --quick
result "$([[ $RC == 0 && $(cat "$FAKE/state/install-args" 2>/dev/null) == *" reuse" ]] && echo 1 || echo 0)" \
  "quick-needed: a quick run whose install is not current installs, in reuse mode"
rm -rf "$S/results/sample/quick"

fullrun outside -- --profile "$P/outside"
result "$([[ $RC == 0 && $VM_END == Stopped && -s $S/results/outside/full/checks.txt && -s $NOTES/outside/out/checks.txt \
  && -s $WORK/fake/outside/vm/data/dumps/outside.dump && -s $WORK/fake/outside/vm/data/profile/outside/source.tar.gz ]] && echo 1 || echo 0)" \
  "outside: a profile outside the slice (no folder to skip) is accepted; the dump and source archive reach the VM"
last=$(tail -n 1 <<<"$TERM_OUT")
result "$([[ $last == "[run] before every commit of the slice: "*"/commit-check.sh "*"/notes/outside/vm/names" ]] && echo 1 || echo 0)" \
  "outside: the last message after a profile with private notes names the commit check with the run's names lists"
rm -rf "$S/results/outside"

# ------------------------------------------------------------------ stages C and D
# Stage C on its own VM, created with its own data disk: the tools of slices 3 and 4 are
# copied in, their setup runs once under its key, and the run is accepted to its own
# folder. The stage leaves its recording, the server's, the browser commands' and the
# database's output and the page list in the run's bulk folder in the VM; none of it
# reaches the host.
# no_bulk DIR...: 1 when none of the bulk folder's kinds of file is under any DIR.
no_bulk() {
  [[ -z $(find "$@" \( -name '*.har' -o -name 'server-*.log' -o -name 'node-*.log' -o -name pages.json \
    -o -name postgres.log \) 2>/dev/null) ]] && echo 1 || echo 0
}
probe=$WORK/no-bulk
mkdir -p "$probe"; caught=$(no_bulk "$probe")
for f in r1.har server-001.log node-discover.log pages.json postgres.log; do
  mkdir -p "$probe/$f.d"; : > "$probe/$f.d/$f"; caught+=$(no_bulk "$probe"); rm -rf "$probe/$f.d"
done
rm -rf "$probe"
result "$([[ $caught == 100000 ]] && echo 1 || echo 0)" \
  "no_bulk: finds each of the bulk folder's kinds of file (recording, server, browser command and database logs, page list)"
fullrun stage-c FAKE_VM_NAME=mf-real-app-cd FAKE_VM=absent FAKE_SETUP=needed FAKE_INSTALL=needed -- --stage c --quick
result "$([[ $RC == 0 && $TERM_OUT == *"accepted; results in results/sample/stage-c/quick"* && $VM_END == Stopped \
  && $(cat "$S/results/sample/stage-c/quick/summary.md" 2>/dev/null) == "Stage C, quick run: every check passed." \
  && $(grep -c '^stage: C$' "$S/results/sample/stage-c/quick/host.txt" 2>/dev/null) == 1 && ! -e $S/results/sample/quick ]] \
  && echo 1 || echo 0)" "stage-c: a quick run of stage C is accepted to results/sample/stage-c/quick, its record names the stage"
result "$([[ $(grep -c 'limactl create --name mf-real-app-cd .*mf-real-app-cd-data' "$FAKE/calls.log") == 1 \
  && $(grep -c 'limactl shell --workdir / mf-real-app ' "$FAKE/calls.log") == 0 \
  && -s $FAKE/vm/opt/mf-cd/record-replay/vm/bench.py && -s $FAKE/vm/opt/mf-cd/harness/run.js ]] && echo 1 || echo 0)" \
  "stage-c: the run creates and uses its own VM and data disk only, and copies slice 3's tools and slice 4's harness into it"
key=$(cat "$FAKE/state/setup-cd" 2>/dev/null)
windows=$(cat "$PRIVATE/out/route-windows.txt" 2>/dev/null)
result "$([[ $key =~ ^[0-9a-f]{16}$ && -e $FAKE/vm/var/lib/mf/setup-cd-$key && $windows == *"setup-cd: window destinations 2"* ]] \
  && echo 1 || echo 0)" "stage-c: the setup of stages C and D runs once in its own counted window and leaves the marker that names its key"
bulk=$FAKE/vm/data/private/sample/stage-c.bulk
result "$([[ -s $bulk/har/A/r1.har && -s $bulk/server-001.log && -s $bulk/node-discover.log && -s $bulk/pages.json \
  && -s $bulk/postgres.log && $(no_bulk "$S" "$PRIVATE") == 1 ]] && echo 1 || echo 0)" \
  "stage-c: the recording, the outputs and the page list in the run's bulk folder in the VM are not fetched to the host"
rm -rf "$S/results/sample/stage-c"
# Stage D on the same VM, whose setup is current: it is not run again.
fullrun stage-d FAKE_VM_NAME=mf-real-app-cd FAKE_VM=running FAKE_VM_DIR="$WORK/fake/stage-c/vm" -- --stage d --quick
result "$([[ $RC == 0 && $TERM_OUT == *"accepted; results in results/sample/stage-d/quick"* && $VM_END == Running \
  && ! -e $FAKE/state/setup-cd && $(no_bulk "$S" "$PRIVATE") == 1 ]] && echo 1 || echo 0)" \
  "stage-d: a quick run of stage D on the VM stage C set up is accepted to results/sample/stage-d/quick without a second setup"
rm -rf "$S/results/sample/stage-d"
# A changed slice 3 changes the key: the setup runs again.
echo changed >> "$REPO/record-replay/src/go/main.go"
fullrun stage-c-tools FAKE_VM_NAME=mf-real-app-cd FAKE_VM=running FAKE_VM_DIR="$WORK/fake/stage-c/vm" -- --stage c --quick
result "$([[ $RC == 0 && $(cat "$FAKE/state/setup-cd" 2>/dev/null) =~ ^[0-9a-f]{16}$ && $(cat "$FAKE/state/setup-cd") != "$key" ]] \
  && echo 1 || echo 0)" "stage-c-tools: a change to slice 3's sources changes the key, and the setup runs again"
git -C "$REPO" checkout -q -- record-replay/src/go/main.go
rm -rf "$S/results/sample/stage-c"
fullrun stage-c-notes-in-repo -- --stage c --profile "$P/innotes"
refused stage-c-notes-in-repo "for stages C and D, notes_dir must be outside the repository"
result "$([[ ! -e $REPO/private ]] && echo 1 || echo 0)" \
  "stage-c-notes-in-repo: the refusal makes no folder in the repository"
# ------------------------------------------------------------------ stage B
# Slice 1's code is read from its pinned commit, which the scratch repository lacks: the
# runs that get that far read it from this slice's own repository.
S1R=$(git -C "$SRC" rev-parse --show-toplevel)
S1_SHA=$(sed -n 's/^S1_SHA=//p' "$S/run.sh")
fullrun stage-b-created FAKE_VM=absent FAKE_SETUP=needed FAKE_INSTALL=needed MF_S1_REPO="$S1R" -- --stage b
result "$([[ $RC == 0 && $TERM_OUT == *"accepted; results in results/sample/stage-b/full"* && $VM_END == Stopped \
  && -s $S/results/sample/stage-b/full/checks.txt && ! -e $S/results/sample/full ]] && echo 1 || echo 0)" \
  "stage-b-created: a stage B run is accepted and copied to results/sample/stage-b/full, not to stage A's folder"
result "$(grep -qF 'limactl create --name mf-real-app-b --tty=false --set .additionalDisks[0].name = "mf-real-app-b-data" | .memory = "12GiB" ' \
  "$FAKE/calls.log" && echo 1 || echo 0)" "stage-b-created: the VM mf-real-app-b is created with its own data disk and 12 GiB"
result "$(grep -qE '^limactl edit --tty=false mf-real-app-b --set \.provision = .* \| \.memory = "12GiB"$' "$FAKE/calls.log" \
  && grep -qx 'VM memory: 12GiB; host memory at start (vm_stat): 8192 MB free, 8192 MB inactive, 147 MB speculative; needed: 14000 MB free or inactive' \
    "$S/results/sample/stage-b/full/host.txt" && echo 1 || echo 0)" \
  "stage-b-created: the start sets the VM's 12 GiB, and host.txt records it and the host's free memory at the start"
windows=$(cat "$S/results/sample/stage-b/full/route-windows.txt" 2>/dev/null)
result "$([[ $windows == *"setup: window destinations 2"*"setup-b: window destinations 2"*"setup-neon: window destinations 2"* ]] \
  && echo 1 || echo 0)" \
  "stage-b-created: stage B's setup and then its Neon setup run after the common one, each in a window of its own that is counted"
result "$([[ -n $S1_SHA && $(tree_hash "$FAKE/vm/opt/mf/s1") == "$S1_SHA" ]] \
  && grep -qx "slice 1's code: commit [0-9a-f]\{40\}, sha256 over its guest files $S1_SHA" "$S/results/sample/stage-b/full/host.txt" \
  && echo 1 || echo 0)" "stage-b-created: slice 1's code reaches the VM with the recorded hash, which host.txt records"
result "$([[ $(grep -c 'stage_b\.py scrub' "$FAKE/calls.log") -ge 2 && $(grep -c 'mf\.py scrub' "$FAKE/calls.log") == 0 \
  && $(grep -c 'systemd-run .*--unit=mf-stage-b-stage-b-created .*stage_b\.py stage-b ' "$FAKE/calls.log") == 1 \
  && $(cat "$FAKE/state/stage-fault" 2>/dev/null) == "" && -e $FAKE/state/stage-fault ]] && echo 1 || echo 0)" \
  "stage-b-created: the stage runs as unit mf-stage-b-*, with no fault, and every scrub is stage B's"
result "$([[ $(grep -c "^uffd handler: SHA-256 $UF_SHA\$" "$S/results/sample/stage-b/full/host.txt") == 1 \
  && $(cmp -s "$UF" "$FAKE/vm/opt/mf-uffd/mf-uffd-handler" && echo same) == same ]] && echo 1 || echo 0)" \
  "stage-b-created: the handler reaches the VM, and host.txt records it"
host=$S/results/sample/stage-b/full/host.txt
oks=$(grep -c '^census [0-9.]* [0-9-]* [0-9:]* ok$' "$PRIVATE/vm-census.txt" 2>/dev/null)
first=$(awk '/^census / { n++ } n == 1' "$PRIVATE/vm-census.txt" 2>/dev/null)
result "$([[ $oks == $(($(grep -c . "$PRIVATE/machine-samples.txt") + 1)) && $(grep -c '^census ' "$PRIVATE/vm-census.txt") == "$oks" \
  && $first != *" own"* && $(grep -c '^vm 101 .* own$' "$PRIVATE/vm-census.txt") -ge 2 ]] && echo 1 || echo 0)" \
  "stage-b-created: a census sample before the VM starts, one with every machine sample and one at the end, its own VM found by its disk"
# The helpers' lines and host.txt without its hashes are read outside the check: inside it, the
# quote in "slice's" would leave the sed's {16,} to brace expansion, which split the check in two.
helper_line="census helper ../lib/vm-census.sh (not in the slice's sha256): SHA-256 $(shasum -a 256 "$REPO/lib/vm-census.sh" | cut -c1-64)"
gq_line="shared helper for the guest packages (not in the slice's sha256): SHA-256 $(shasum -a 256 "$REPO/lib/guest-quiet.sh" | cut -c1-64), SHA-256 $(shasum -a 256 "$REPO/lib/guest-quiet.py" | cut -c1-64)"
unhashed=$(sed -E 's/[0-9a-f]{16,}//g' "$host" 2>/dev/null)
# The memory is each VM's footprint (200 MiB), not ps's resident memory (600 MiB).
result "$(grep -qx "$helper_line" "$host" \
  && grep -qx 'slice files, ../lib/vm-census.sh and the shared helper changed, added or untracked: 0 at start, 0 at end' "$host" \
  && grep -qx "$gq_line" "$host" \
  && grep -q '^  at the start: other VM 1 started 2026-11-13 15:51:42, other VM 2 started 2026-11-13 15:51:43$' "$host" \
  && grep -qx '  new since the start (not the own VM): none' "$host" \
  && grep -q '; other VM 1 0\.000 core 200 MiB; other VM 2 0\.000 core 200 MiB; mf-real-app-b 0\.033 core 200 MiB$' "$host" \
  && grep -qx '  census verdict: pass' "$host" && [[ -n $unhashed ]] \
  && ! grep -qE '(^|[^0-9A-Za-z.:-])10[1-4]([^0-9A-Za-z.:]|$)' <<<"$unhashed" && echo 1 || echo 0)" \
  "stage-b-created: host.txt records the census and guest-quiet helpers' SHA-256s, both in the clean-tree count, and the census report (each VM's footprint), which names no process"
rm -rf "$S/results/sample/stage-b"
BVM=$WORK/fake/stage-b-created/vm
KEY1=$(cat "$FAKE/state/setup-neon" 2>/dev/null)
result "$([[ $KEY1 =~ ^[0-9a-f]{16}$ && $(cat "$FAKE/state/stage-neon-key" 2>/dev/null) == "$KEY1" \
  && $(cd "$BVM/var/lib/mf" && echo setup-b-neon-*) == "setup-b-neon-$KEY1" ]] && echo 1 || echo 0)" \
  "stage-b-created: the Neon setup is given a 16-digit key, leaves that key's marker alone, and the stage gets the same key"
rm -f "$BVM"/var/lib/mf/setup-b-neon-*
fullrun stage-b-neon-fails FAKE_VM=running FAKE_VM_DIR="$WORK/fake/stage-b-created/vm" FAKE_SETUP=fail_neon \
  MF_S1_REPO="$S1R" -- --stage b --quick
result "$([[ $RC == 0 && $TERM_OUT == *"the Neon setup failed; stage B reports Neon as unavailable"* \
  && $(cat "$S/results/sample/stage-b/quick/route-windows.txt" 2>/dev/null) == *"setup-neon: window destinations 2"* \
  && $(grep -c 'systemd-run .*--unit=mf-stage-b-stage-b-neon-fails ' "$FAKE/calls.log") == 1 ]] && echo 1 || echo 0)" \
  "stage-b-neon-fails: a failed Neon setup is stated, its window is closed and counted, and the stage still runs"
rm -rf "$S/results/sample/stage-b"
# A crash in the Neon setup's window is tolerated as its failure is: stated, its program
# only through the vocabulary's filter, counted as the window's and not again for the run.
fullrun core-crash-neon FAKE_VM=running FAKE_VM_DIR="$BVM" FAKE_CORE=crash_neon MF_S1_REPO="$S1R" -- --stage b --quick
result "$([[ $RC == 0 && $TERM_OUT == *"[run] a core dump during the setup-neon window: program [line withheld]"* && $TERM_OUT != *chrome* \
  && $(grep -c 'systemd-run .*--unit=mf-stage-b-core-crash-neon ' "$FAKE/calls.log") == 1 ]] \
  && grep -qx 'cores 1' "$PRIVATE/cores-window-setup-neon.txt" \
  && grep -qx 'core dumps during the run outside its windows and the stage (journal): 0' "$PRIVATE/out/host.txt" && echo 1 || echo 0)" \
  "core-crash-neon: a crash in the Neon setup's window is stated, the stage still runs, and the run's count leaves it out"
rm -rf "$S/results/sample/stage-b"
rm -f "$BVM"/var/lib/mf/setup-b-neon-*
fullrun stage-b-quick FAKE_VM=running FAKE_VM_DIR="$WORK/fake/stage-b-created/vm" MF_S1_REPO="$S1R" -- --stage b --quick
result "$([[ $RC == 0 && -s $S/results/sample/stage-b/quick/checks.txt && $VM_END == Running ]] && echo 1 || echo 0)" \
  "stage-b-quick: a quick stage B run is accepted into results/sample/stage-b/quick; the VM it found running stays running"
result "$(grep -qx 'VM memory: 12GiB; host memory at start (vm_stat): 8192 MB free, 8192 MB inactive, 147 MB speculative; needed: 14000 MB free, inactive or speculative, 12000 MB of it free or inactive' \
  "$S/results/sample/stage-b/quick/host.txt" && echo 1 || echo 0)" \
  "stage-b-quick: host.txt records the host's free, inactive and speculative memory at the start and the quick run's floor"
rm -rf "$S/results/sample/stage-b"
# Stage B's memory: a full run needs 14000 MB free or inactive (vz keeps a guest's pages);
# a quick one 14000 MB free, inactive or speculative, 12000 MB of it free or inactive; and
# a VM found running must have its 12 GiB. Each floor's refusal comes before the run makes
# its private folder or touches the VM. The fake's mb: pages are 1 MB, so each case is on
# or one MB under a bound.
floor_refused() {  # label message
  result "$([[ $RC == 1 && $TERM_OUT == *"refusing to run stage B: $2"* && ! -e $PRIVATE \
    && $(grep -c '^limactl' "$FAKE/calls.log") == 0 ]] && echo 1 || echo 0)" "$1: refused (\"$2\") before anything starts"
}
fullrun stage-b-host-memory-fail FAKE_MEM=fail MF_S1_REPO="$S1R" -- --stage b --quick
floor_refused stage-b-host-memory-fail "the host's free memory could not be read"
fullrun stage-b-host-memory-full FAKE_MEM=mb:7000:6999:5000 MF_S1_REPO="$S1R" -- --stage b
floor_refused stage-b-host-memory-full "13999 MB of the host's memory free or inactive, under 14000 MB"
QFLOOR="under 14000 MB free, inactive or speculative, 12000 MB of it free or inactive"
fullrun stage-b-host-memory-quick-free FAKE_MEM=mb:6000:5999:2001 MF_S1_REPO="$S1R" -- --stage b --quick
floor_refused stage-b-host-memory-quick-free "11999 MB of the host's memory free or inactive and 2001 MB speculative, $QFLOOR"
fullrun stage-b-host-memory-quick-total FAKE_MEM=mb:6000:6000:1999 MF_S1_REPO="$S1R" -- --stage b --quick
floor_refused stage-b-host-memory-quick-total "12000 MB of the host's memory free or inactive and 1999 MB speculative, $QFLOOR"
# On each bound the floor passes, and the run goes on to the VM's memory, which a VM found
# running with 8 GiB then refuses, before it touches the VM.
for at in "quick mb:6000:6000:2000 --quick" "full mb:7000:7000:0"; do
  read -r name mem quick <<<"$at"
  fullrun "stage-b-host-memory-at-$name" FAKE_VM=running FAKE_VM_MEM=8589934592 FAKE_VM_DIR="$BVM" FAKE_MEM="$mem" \
    MF_S1_REPO="$S1R" -- --stage b ${quick:+"$quick"}
  result "$([[ $RC == 1 && $TERM_OUT == *"mf-real-app-b runs with memory other than 12GiB"* \
    && $TERM_OUT != *"refusing to run stage B"* ]] && echo 1 || echo 0)" \
    "stage-b-host-memory-at-$name: memory just on the $name run's floor passes it"
done
fullrun stage-b-vm-memory FAKE_VM=running FAKE_VM_MEM=8589934592 FAKE_VM_DIR="$BVM" MF_S1_REPO="$S1R" -- --stage b --quick
result "$([[ $RC == 1 && $TERM_OUT == *"mf-real-app-b runs with memory other than 12GiB"* && $VM_END == Running \
  && $(grep -cE '^limactl (edit|start|stop|shell)' "$FAKE/calls.log") == 0 ]] && echo 1 || echo 0)" \
  "stage-b-vm-memory: a stage B VM found running with other memory is refused and left as found"
# The Neon setup's marker is keyed on what it copies into /opt/mf-neon (neon_key): the
# same files skip it, a marker of any other name (the constant one it once had, or an old
# key's) does not, and a changed setup-neon.sh runs it again under another key.
neon_ran() { [[ -e $FAKE/state/setup-neon ]]; }   # the fake's state is the run's own
fullrun stage-b-neon-same FAKE_VM=running FAKE_VM_DIR="$BVM" MF_S1_REPO="$S1R" -- --stage b --quick
result "$([[ $RC == 0 ]] && ! neon_ran && [[ $(cat "$FAKE/state/stage-neon-key" 2>/dev/null) == "$KEY1" ]] \
  && echo 1 || echo 0)" "stage-b-neon-same: with its key's marker there, the Neon setup is skipped and the stage gets that key"
rm -rf "$S/results/sample/stage-b"
for stale in v1 0000000000000000; do
  rm -f "$BVM"/var/lib/mf/setup-b-neon-*; touch "$BVM/var/lib/mf/setup-b-neon-$stale"
  fullrun "stage-b-neon-stale-$stale" FAKE_VM=running FAKE_VM_DIR="$BVM" MF_S1_REPO="$S1R" -- --stage b --quick
  result "$([[ $RC == 0 ]] && neon_ran && [[ $(cat "$FAKE/state/setup-neon" 2>/dev/null) == "$KEY1" \
    && $(cd "$BVM/var/lib/mf" && echo setup-b-neon-*) == "setup-b-neon-$KEY1" ]] && echo 1 || echo 0)" \
    "stage-b-neon-stale-$stale: a marker of another name does not skip the Neon setup, which replaces it with its key's"
  rm -rf "$S/results/sample/stage-b"
done
echo '# changed' >> "$S/guest/setup-neon.sh"
fullrun stage-b-neon-changed FAKE_VM=running FAKE_VM_DIR="$BVM" MF_S1_REPO="$S1R" -- --stage b --quick
KEY2=$(cat "$FAKE/state/setup-neon" 2>/dev/null)
result "$([[ $RC == 0 ]] && neon_ran && [[ $KEY2 =~ ^[0-9a-f]{16}$ && $KEY2 != "$KEY1" \
  && $(cat "$FAKE/state/stage-neon-key" 2>/dev/null) == "$KEY2" \
  && $(cd "$BVM/var/lib/mf" && echo setup-b-neon-*) == "setup-b-neon-$KEY2" ]] && echo 1 || echo 0)" \
  "stage-b-neon-changed: a changed setup-neon.sh changes the key, and the Neon setup runs again"
git -C "$REPO" checkout -q -- s/guest/setup-neon.sh
rm -rf "$S/results/sample/stage-b"
# neon_key covers slice 1's Neon stack too: a changed or added file there changes it.
NK=$WORK/neon-key; mkdir -p "$NK/neon/sub"; echo a > "$NK/neon/sub/f"
k0=$(neon_key "$NK"); echo b > "$NK/neon/sub/f"; k1=$(neon_key "$NK"); echo c > "$NK/neon/g"; k2=$(neon_key "$NK")
result "$([[ $k0 =~ ^[0-9a-f]{16}$ && $k0 != "$k1" && $k1 != "$k2" && $k0 != "$k2" ]] && echo 1 || echo 0)" \
  "neon-key: a changed or added file in slice 1's Neon stack changes the Neon setup's key"
fullrun stage-b-no-s1 -- --stage b; refused stage-b-no-s1 "slice 1's code could not be read from its commit"
# A quick run, which allows the changed run.sh this needs.
sed -i.bak 's/^S1_SHA=.*/S1_SHA=0000000000000000000000000000000000000000000000000000000000000000/' "$S/run.sh"; rm -f "$S/run.sh.bak"
fullrun stage-b-hash MF_S1_REPO="$S1R" -- --stage b --quick
refused stage-b-hash "refusing to run: slice 1's code does not have the recorded hash"
git -C "$REPO" checkout -q -- s/run.sh
fullrun stage-b-setup-fail FAKE_SETUP=fail_b MF_S1_REPO="$S1R" -- --stage b; refused stage-b-setup-fail "stage B setup failed"
fullrun disk-listed FAKE_VM=absent FAKE_DISK=listed FAKE_SETUP=needed FAKE_INSTALL=needed -- --quick
result "$([[ $RC == 0 && $(grep -c '^limactl disk ' "$FAKE/calls.log") == 1 ]] \
  && grep -q '^limactl create --name mf-real-app ' "$FAKE/calls.log" && echo 1 || echo 0)" \
  "disk-listed: a data disk Lima lists is used, not created again, though a reader that stopped at it would have killed the listing"
rm -rf "$S/results/sample/quick"
fullrun disk-list-fail FAKE_VM=absent FAKE_DISK=list_fail
refused disk-list-fail "refusing to create the VM: limactl disk list failed, so whether mf-real-app-data exists is unknown"
result "$(! grep -qE '^limactl (disk )?create ' "$FAKE/calls.log" && echo 1 || echo 0)" \
  "disk-list-fail: neither the data disk nor the VM is created"
fullrun stage-a-copy-fault MF_FAULT=copy_left; refused stage-a-copy-fault "unknown fault"
# Every run with fc or fc_both but the boot diagnostic needs the handler, with its sha256;
# one with neither needs none. A full run needs fc_both's bound, a well-formed one.
for sv in all fc fc_both; do
  if [[ $sv == all ]]; then a=(); else a=(--servers "cold,$sv"); fi
  fullrun "stage-b-no-handler-$sv" MF_UFFD_HANDLER= -- --stage b --quick ${a[@]+"${a[@]}"}
  refused "stage-b-no-handler-$sv" "stage B's fc and fc_both need MF_UFFD_HANDLER, the handler uffd/build.sh built"
done
fullrun stage-b-handler-sha MF_UFFD_HANDLER="$UF2" -- --stage b --quick
refused stage-b-handler-sha "the uffd handler's sha256 is not the one uffd/handler.sha256 records"
fullrun stage-b-no-microvm FAKE_VM=running MF_S1_REPO="$S1R" MF_UFFD_HANDLER= -- --stage b --quick --servers cold,criu
result "$([[ $RC == 0 && $(grep -c '^uffd handler: none$' "$S/results/sample/stage-b/quick/host.txt" 2>/dev/null) == 1 \
  && ! -e $FAKE/vm/opt/mf-uffd ]] && echo 1 || echo 0)" \
  "stage-b-no-microvm: a quick run of cold and criu needs no handler, and host.txt says so"
rm -rf "$S/results/sample/stage-b"
fullrun stage-b-servers FAKE_VM=running MF_S1_REPO="$S1R" -- --stage b --quick --servers criu,fc_both
result "$([[ $RC == 0 && $(cat "$FAKE/state/stage-servers" 2>/dev/null) == criu,fc_both \
  && $(grep -c '^server methods: criu,fc_both$' "$S/results/sample/stage-b/quick/host.txt" 2>/dev/null) == 1 \
  && $(grep -c '^boot diagnostic: no$' "$S/results/sample/stage-b/quick/host.txt" 2>/dev/null) == 1 \
  && -z $(cat "$FAKE/state/stage-boot-diag" 2>/dev/null) ]] \
  && echo 1 || echo 0)" "stage-b-servers: a quick run's server methods reach the stage and host.txt"
rm -rf "$S/results/sample/stage-b"
# The boot diagnostic: a quick run (--quick implied) that reaches the stage through the
# caffeinated run.sh, recorded in host.txt, and never copied to results/.
fullrun stage-b-boot-diag FAKE_VM=running MF_S1_REPO="$S1R" MF_UFFD_HANDLER= -- --stage b --boot-diag
result "$([[ $RC == 0 && $TERM_OUT == *"accepted; a boot diagnostic stays in its private folder"* \
  && $(cat "$FAKE/state/stage-boot-diag" 2>/dev/null) == 1 && $(cat "$PRIVATE/out/checks.txt") == "PASS run_completed mode=quick" \
  && $(grep -c '^boot diagnostic: yes$' "$PRIVATE/out/host.txt" 2>/dev/null) == 1 \
  && $(grep -c '^run: quick, ' "$PRIVATE/out/host.txt" 2>/dev/null) == 1 && ! -e $S/results/sample/stage-b ]] \
  && echo 1 || echo 0)" "stage-b-boot-diag: a boot diagnostic runs quick, reaches the stage and host.txt, and stays out of results/"
fullrun boot-diag-stage-a -- --boot-diag; refused boot-diag-stage-a "--boot-diag is for stage B only, without --servers"
fullrun boot-diag-servers -- --stage b --quick --servers fc --boot-diag
refused boot-diag-servers "--boot-diag is for stage B only, without --servers"
fullrun boot-diag-fault MF_FAULT=copy_left -- --stage b --boot-diag; refused boot-diag-fault "faults do not run with --boot-diag"
# The restore diagnostic: as the boot diagnostic, with the uffd handler copied into the VM
# beside the sha256 the slice records (the fixture's, the stand-in's).
fullrun stage-b-restore-diag FAKE_VM=running MF_S1_REPO="$S1R" MF_UFFD_HANDLER="$UF" -- --stage b --restore-diag
result "$([[ $RC == 0 && $TERM_OUT == *"accepted; a restore diagnostic stays in its private folder"* \
  && $(cat "$FAKE/state/stage-restore-diag" 2>/dev/null) == 1 && -z $(cat "$FAKE/state/stage-boot-diag" 2>/dev/null) \
  && $(grep -c '^restore diagnostic: yes$' "$PRIVATE/out/host.txt" 2>/dev/null) == 1 \
  && $(grep -c "^uffd handler: SHA-256 $UF_SHA\$" "$PRIVATE/out/host.txt" 2>/dev/null) == 1 \
  && $(grep -c '^run: quick, ' "$PRIVATE/out/host.txt" 2>/dev/null) == 1 && ! -e $S/results/sample/stage-b \
  && -x $FAKE/vm/opt/mf-uffd/mf-uffd-handler && $(cmp -s "$UF" "$FAKE/vm/opt/mf-uffd/mf-uffd-handler" && echo same) == same \
  && $(cmp -s "$S/uffd/handler.sha256" "$FAKE/vm/opt/mf-uffd/mf-uffd-handler.sha256" && echo same) == same ]] \
  && echo 1 || echo 0)" "stage-b-restore-diag: a restore diagnostic runs quick with the handler and its sha256 in the VM, is in host.txt, and stays out of results/"
fullrun restore-diag-sha MF_UFFD_HANDLER="$UF2" -- --stage b --restore-diag
refused restore-diag-sha "the uffd handler's sha256 is not the one uffd/handler.sha256 records"
fullrun restore-diag-fault MF_FAULT=copy_left MF_UFFD_HANDLER="$UF" -- --stage b --restore-diag
refused restore-diag-fault "faults do not run with --boot-diag or --restore-diag"
# The slice's own record, the real handler's, refuses the stand-in.
cp "$SRC/uffd/handler.sha256" "$S/uffd/handler.sha256"
fullrun restore-diag-recorded MF_UFFD_HANDLER="$UF" -- --stage b --restore-diag
refused restore-diag-recorded "the uffd handler's sha256 is not the one uffd/handler.sha256 records"
git -C "$REPO" checkout -q -- s/uffd/handler.sha256
fullrun restore-diag-no-handler MF_UFFD_HANDLER= -- --stage b --restore-diag
refused restore-diag-no-handler "--restore-diag needs MF_UFFD_HANDLER, the handler uffd/build.sh built"
fullrun restore-diag-stage-a MF_UFFD_HANDLER="$UF" -- --restore-diag
refused restore-diag-stage-a "--restore-diag is for stage B only, without --servers"
fullrun restore-diag-servers MF_UFFD_HANDLER="$UF" -- --stage b --quick --servers fc --restore-diag
refused restore-diag-servers "--restore-diag is for stage B only, without --servers"
fullrun restore-diag-and-boot -- --stage b --boot-diag --restore-diag
refused restore-diag-and-boot "--boot-diag and --restore-diag do not run together"
fullrun servers-full -- --stage b --servers fc; refused servers-full "--servers is for a quick run of stage B only"
fullrun servers-stage-a -- --quick --servers fc; refused servers-stage-a "--servers is for a quick run of stage B only"
fullrun servers-bad -- --stage b --quick --servers fc,other
refused servers-bad "--servers lists cold, criu, fc or fc_both, separated by commas"
for f in copy_left copy_route_open microvm_left copy_db_stopped; do
  fullrun "stage-b-${f//_/-}" MF_FAULT=$f MF_S1_REPO="$S1R" -- --stage b
  rejected "stage-b-${f//_/-}" fault_injected
  result "$([[ $(cat "$FAKE/state/stage-fault" 2>/dev/null) == "$f" ]] && echo 1 || echo 0)" "stage-b-${f//_/-}: the fault reaches the stage"
done
fullrun stage-b-route-open MF_FAULT=route_open MF_S1_REPO="$S1R" -- --stage b
rejected stage-b-route-open fault_injected
result "$([[ -e $FAKE/state/stage-fault && -z $(cat "$FAKE/state/stage-fault") ]] && echo 1 || echo 0)" \
  "stage-b-route-open: the harness's own fault is not given to the stage"
# The census of the host's virtual machines (../lib/vm-census.sh) rejects a full stage B
# run by its reasons: other VMs that use more CPU than the limit, one that appears during
# the run, and failed samples (the running VM's disk held by no VM process, or ps
# failing). A quick run is not judged.
for c in busy:other_vm_cpu new:new_vm unfound:census_failed failed:census_failed; do
  fullrun "stage-b-census-${c%%:*}" FAKE_CENSUS="${c%%:*}" MF_S1_REPO="$S1R" -- --stage b
  rejected "stage-b-census-${c%%:*}" "${c#*:}"
done
result "$(grep -c '^  new since the start (not the own VM): other VM 3 started ' \
  "$S/.runs/stage-b-census-new/out/host.txt" 2>/dev/null)" "stage-b-census-new: the census report names the new VM by number"
fullrun stage-b-census-ended FAKE_CENSUS=ended MF_S1_REPO="$S1R" -- --stage b
result "$([[ $RC == 0 && $TERM_OUT == *"accepted;"* \
  && $(grep -c '^  other VM 2 ended between ' "$S/results/sample/stage-b/full/host.txt") == 1 ]] && echo 1 || echo 0)" \
  "stage-b-census-ended: another VM that ends during the run is reported, and neither stops nor rejects it"
# The end of a run lets the sampler finish the pair in progress. A stage that ends while a
# census sample takes 10 s: the run waits for that sample, so there is one census sample
# per machine sample, plus the one taken before the sampler starts, as on a host loaded enough to slow the census
# (where the end once cut the pair after its machine sample). A pair that hangs past
# SAMPLE_PAIR_S (here a ps of 60 s) is ended; a failed census sample stands for it, and
# the full run is rejected. Whatever is left of either is ended, so that it does not
# outlive the test.
census_pairs() {  # 1 when each census line is ok and there is one per machine sample, plus the one before them
  local oks
  oks=$(grep -c '^census [0-9.]* [0-9-]* [0-9:]* ok$' "$PRIVATE/vm-census.txt" 2>/dev/null)
  [[ $oks -ge 3 && $oks == $(($(grep -c . "$PRIVATE/machine-samples.txt") + 1)) \
    && $(grep -c '^census ' "$PRIVATE/vm-census.txt") == "$oks" ]] && echo 1 || echo 0
}
end_left() { local p; for p in $(cat "$FAKE/state/run-pids" 2>/dev/null); do kill -KILL "$p" 2>/dev/null || true; done; }
rm -rf "$S/results/sample/stage-b"
fullrun stage-b-census-slow-end FAKE_CENSUS=slow_end MF_S1_REPO="$S1R" -- --stage b
end_left
result "$([[ $RC == 0 && $TERM_OUT == *"accepted;"* && -e $FAKE/state/slow-done && $(census_pairs) == 1 ]] && echo 1 || echo 0)" \
  "stage-b-census-slow-end: a run that ends during a census sample waits for it; one census sample per machine sample"
rm -rf "$S/results/sample/stage-b"
fullrun stage-b-census-hung-end FAKE_CENSUS=hung_end MF_S1_REPO="$S1R" -- --stage b
end_left
rejected stage-b-census-hung-end census_failed
result "$([[ $(grep -c '^census [0-9]* [0-9-]* [0-9:]* failed sample aborted after 30 s$' "$PRIVATE/vm-census.txt") == 1 \
  && ! -e $FAKE/state/slow-done && $(cat "$PRIVATE/acceptance.txt") == $'rejected:\n  census_failed' ]] && echo 1 || echo 0)" \
  "stage-b-census-hung-end: a census sample still running 30 s after the end is ended and recorded as failed, the only reason"
# A machine sample hung at the end that ignores TERM: end_group's KILL ends it and the
# sampler's shell (a failed census sample stands for the pair, as for hung_end), and
# bash states a job ended by a signal on its own stderr. That notice goes to the private
# sampler.log, never the terminal (fullrun's own check); its presence there shows the KILL ran.
rm -rf "$S/results/sample/stage-b"
fullrun stage-b-census-deaf-end FAKE_CENSUS=deaf_end MF_S1_REPO="$S1R" -- --stage b
end_left
rejected stage-b-census-deaf-end census_failed
result "$([[ $(grep -cE 'line [0-9]+: +[0-9]+ Killed' "$PRIVATE/sampler.log") -ge 1 \
  && $(grep -c 'Killed' "$FAKE/terminal.txt") == 0 ]] && echo 1 || echo 0)" \
  "stage-b-census-deaf-end: the shell's notice of the sampler killed at the end goes to sampler.log, not the terminal"
rm -rf "$S/results/sample/stage-b"
fullrun stage-b-census-quick FAKE_CENSUS=busy FAKE_VM=running MF_S1_REPO="$S1R" -- --stage b --quick
result "$([[ $RC == 0 && $(grep -c '^  census verdict: reject (other-vm-cpu)$' "$S/results/sample/stage-b/quick/host.txt") == 1 ]] \
  && echo 1 || echo 0)" "stage-b-census-quick: a quick run records the others' load but is not rejected for it"
rm -rf "$S/results/sample/stage-b"

# ------------------------------------------------------------------ the route's windows
# net.sh open runs appdata.py's check before every window (its own tests are
# tests/test_appdata.py); these prove run.sh's side: what is on the VM when each window
# opens, and that a failed scrub, a refused open or a failed manifest stops the run.
# at_line LABEL REGEX: the number of the first call in LABEL's calls.log that matches, or 0.
at_line() { local n; n=$(grep -nE -m1 -- "$2" "$WORK/fake/$1/calls.log" | cut -d: -f1); echo "${n:-0}"; }
# guard_order LABEL: in the run's VM calls, each net.sh data comes right after a net.sh
# state (which read the guard loaded) or close (which loaded it), and each scrub right
# after a net.sh data; there is at least one scrub.
guard_order() {
  grep -E 'net\.sh (state|close|data)|py scrub' "$WORK/fake/$1/calls.log" | awk '
    /net\.sh data/ { if (prev != "state" && prev != "close") bad = 1 }
    /py scrub/ { if (prev != "data") bad = 1; n++ }
    { prev = /net\.sh state/ ? "state" : /net\.sh close/ ? "close" : /net\.sh data/ ? "data" : "scrub" }
    END { exit (bad || n == 0) }'
}
# guard_loaded LABEL: the fake VM's guard is loaded at the end as net.sh close leaves it:
# its table there and hashed (counters left out, as net.sh's guard_hash does) as the hash
# the close wrote.
guard_loaded() {
  local v=$WORK/fake/$1/vm
  [[ -e $v/nft-mfguard \
    && $(grep -v -E 'packets [0-9]+ bytes [0-9]+' "$v/nft-mfguard" | shasum -a 256 | cut -c1-64) == "$(cat "$v/var/lib/mf/guard.sha256" 2>/dev/null)" ]]
}
for label in created stage-b-created; do
  plain=$(grep -cE "net\.sh open run $label$" "$WORK/fake/$label/calls.log")
  if [[ $label == created ]]; then want=1; else want=3; fi
  result "$([[ $plain == "$want" && $(grep -cE 'net\.sh open' "$WORK/fake/$label/calls.log") == $((want + 1)) \
    && $(at_line "$label" "net\.sh open run $label install sample$") -gt 0 ]] && echo 1 || echo 0)" \
    "$label: each setup window opens with the plain check, the install window with the install's own, each naming the run (net.sh open run RUN [install sample])"
  # Every scrub before the stage keeps the run's own folder; the cleanup's, after the fetch, does not.
  scrubs=$(grep -E 'py scrub' "$WORK/fake/$label/calls.log")
  result "$([[ $(grep -cE "py scrub $label$" <<<"$scrubs") -ge 2 && $(tail -n 1 <<<"$scrubs") == *"py scrub" \
    && $(grep -cE 'py scrub$' <<<"$scrubs") == 1 ]] && echo 1 || echo 0)" \
    "$label: every scrub before the stage names the run, whose folder it keeps; only the cleanup's names none"
  result "$(guard_order "$label" && echo 1 || echo 0)" \
    "$label: every scrub, the cleanup's included, comes after the guard is read loaded or loaded and then the data disk mounted"
  # The scrub before each setup window and the one before the install (its window's) show
  # their counts; the cleanup's does not.
  shown=$(grep -cE '^[0-9]{2}:[0-9]{2}:[0-9]{2} scrub installs: checked 0, removed with no manifest 0, removed as changed 0, kept 0$' "$WORK/fake/$label/terminal.txt")
  if [[ $label == created ]]; then want=2; else want=4; fi
  result "$([[ $shown == "$want" ]] && echo 1 || echo 0)" \
    "$label: the scrub before each window, the install's included, shows its install counts on the terminal"
  records=$(cd "$S/.runs/$label/vm" 2>/dev/null && echo window-*)
  if [[ $label == created ]]; then want="window-install window-setup"
  else want="window-install window-setup window-setup-b window-setup-neon"; fi
  result "$([[ $records == "$want" && ! -e $WORK/fake/$label/vm/var/lib/mf/run/$label ]] && echo 1 || echo 0)" \
    "$label: each window's record stays in the run's folder through the later windows' scrubs and is fetched; the cleanup removes the folder"
  u=$(at_line "$label" 'mf\.py uninstall /data/profile/sample$') o=$(at_line "$label" "net\.sh open run $label install sample$")
  i=$(at_line "$label" 'unit=mf-netwin-install') w=$(at_line "$label" "install-window\.txt'\"?$")
  m=$(at_line "$label" 'appdata\.py manifest sample$') c=$(at_line "$label" 'net\.sh check$')
  result "$([[ $u -gt 0 && $u -lt $o && $o -lt $i && $i -lt $w && $w -lt $m && $m -lt $c ]] && echo 1 || echo 0)" \
    "$label: the earlier install is removed before the install window opens, and the manifest is recorded after the window's record is kept"
  result "$([[ $(tr '\n' ' ' < "$WORK/fake/$label/state/profile-at-install") == "profile.json source " \
    && $(grep -c '' "$WORK/fake/$label/state/profile-at-stage") -gt 2 ]] && echo 1 || echo 0)" \
    "$label: only profile.json and the source are in the VM during the install window; the rest of the profile comes after the route is closed"
done
fullrun window-scrub-setup FAKE_SETUP=needed FAKE_CLEANUP=window_scrub_fail
refused window-scrub-setup "the scrub before the setup window failed; the route stays closed"
result "$([[ $(at_line window-scrub-setup 'net\.sh open') == 0 && $(at_line window-scrub-setup 'setup\.sh') == 0 ]] && echo 1 || echo 0)" \
  "window-scrub-setup: the route is never opened and the setup never runs"
fullrun window-scrub-b FAKE_SETUP=b_needed FAKE_CLEANUP=window_scrub_fail MF_S1_REPO="$S1R" -- --stage b
refused window-scrub-b "the scrub before the stage B setup window failed; the route stays closed"
result "$([[ $(at_line window-scrub-b 'net\.sh open') == 0 && $(at_line window-scrub-b 'setup-b\.sh') == 0 ]] && echo 1 || echo 0)" \
  "window-scrub-b: the route is never opened and stage B's setup never runs"
fullrun window-scrub-neon FAKE_CLEANUP=window_scrub_fail MF_S1_REPO="$S1R" -- --stage b
refused window-scrub-neon "the scrub before the Neon setup window failed; the route stays closed"
result "$([[ $(at_line window-scrub-neon 'net\.sh open') == 0 && $(at_line window-scrub-neon 'setup-neon\.sh') == 0 ]] && echo 1 || echo 0)" \
  "window-scrub-neon: the route is never opened and the Neon setup never runs"
fullrun leftover-run FAKE_SETUP=needed FAKE_LEFT=run_folder
result "$([[ $RC == 0 && ! -e $WORK/fake/leftover-run/vm/var/lib/mf/run/an-earlier-run \
  && $(at_line leftover-run 'py scrub leftover-run$') -lt $(at_line leftover-run 'net\.sh open') ]] && echo 1 || echo 0)" \
  "leftover-run: an earlier run's folder that its cleanup left is removed by the scrub before the first window, which then opens"
rm -rf "$S/results/sample/full"
fullrun open-refused FAKE_NET=open_refused
refused open-refused "opening the route was refused; it stays closed"
result "$([[ $(at_line open-refused 'unit=mf-netwin-install') == 0 && $(at_line open-refused 'net\.sh check') == 0 ]] && echo 1 || echo 0)" \
  "open-refused: nothing is installed and the run goes no further"
fullrun manifest-fail FAKE_INSTALL=manifest_fail
refused manifest-fail "recording the install's manifest failed"
result "$([[ $(at_line manifest-fail 'unit=mf-stage-') == 0 ]] && echo 1 || echo 0)" "manifest-fail: no stage runs"
fullrun left-open FAKE_NET=left_open
result "$([[ $RC == 0 && $(at_line left-open 'net\.sh close') -gt 0 \
  && $(at_line left-open 'net\.sh close') -lt $(at_line left-open 'net\.sh open') ]] && echo 1 || echo 0)" \
  "left-open: a route found open (a run cut off in a window) is closed before the next window's open, so its check runs"
rm -rf "$S/results/sample/full"
# A VM just made (fake-host.sh: FAKE_GUEST=fresh; every VM the fake's limactl create makes
# is one): no guard has closed it, so its first window is closed first, and that close
# makes the users the guard's rule set names before setup has run.
fullrun fresh-guest FAKE_VM=absent FAKE_SETUP=needed
o=$(at_line fresh-guest 'net\.sh open') c=$(at_line fresh-guest 'net\.sh close') d=$(at_line fresh-guest 'net\.sh data')
result "$([[ $RC == 0 && $(at_line fresh-guest 'net\.sh state') -gt 0 && $c -gt 0 && $c -lt $d \
  && $d -lt $(at_line fresh-guest 'py scrub') && $o -lt $(at_line fresh-guest 'setup\.sh') ]] && guard_order fresh-guest && echo 1 || echo 0)" \
  "fresh-guest: a VM just made is closed (the guard loaded) before the data disk's mount, its first scrub and its first window, setup having not yet made the users the guard names, and the run is accepted"
# A failure after that first close leaves the guard loaded, as the message says.
rm -rf "$S/results/sample/full"
fullrun fresh-scrub-fail FAKE_VM=absent FAKE_SETUP=needed FAKE_CLEANUP=window_scrub_fail
result "$([[ $RC == 1 && $TERM_OUT == *"[run] the scrub before the setup window failed; the route stays closed"* \
  && $(at_line fresh-scrub-fail 'net\.sh close') -gt 0 \
  && $(at_line fresh-scrub-fail 'net\.sh close') -lt $(at_line fresh-scrub-fail 'py scrub') \
  && $(at_line fresh-scrub-fail 'net\.sh open') == 0 && $VM_END != Running ]] && guard_loaded fresh-scrub-fail && echo 1 || echo 0)" \
  "fresh-scrub-fail: a VM just made whose first scrub fails stops with the guard loaded before that scrub, and no window opens"
rm -rf "$S/results/sample/full"
fullrun fresh-users-fail FAKE_SETUP=needed FAKE_GUEST=users_fail
result "$([[ $RC != 0 && $TERM_OUT == *"[run] closing the route failed"* && $(at_line fresh-users-fail 'net\.sh open') == 0 \
  && $(at_line fresh-users-fail 'setup\.sh') == 0 && $VM_END != Running ]] && echo 1 || echo 0)" \
  "fresh-users-fail: when that close cannot make the users, the run stops: the route is not opened and setup does not run"
fullrun fresh-refused FAKE_SETUP=needed FAKE_GUEST=fresh FAKE_NET=open_refused
result "$([[ $RC != 0 && $TERM_OUT == *"opening the route was refused; it stays closed"* \
  && $(at_line fresh-refused 'net\.sh close') -lt $(at_line fresh-refused 'net\.sh open') \
  && $(at_line fresh-refused 'setup\.sh') == 0 && $VM_END != Running ]] && echo 1 || echo 0)" \
  "fresh-refused: a fresh guest's first window opens only through net.sh open's check; refused, setup does not run"
# A data disk an earlier VM left (Lima keeps it when the VM is deleted, and a listed disk
# is used again) is not mounted on a VM just made until its setup, which runs with the
# route open: it is mounted before the first scrub and in every open (fake-host.sh:
# FAKE_DATA; a scrub before a window while it is unmounted fails there).
fullrun kept-data FAKE_VM=absent FAKE_DISK=listed FAKE_SETUP=needed FAKE_DATA=kept
c=$(at_line kept-data 'net\.sh close') d=$(at_line kept-data 'net\.sh data')
result "$([[ $RC != 0 && $TERM_OUT == *"opening the route was refused; it stays closed"* \
  && $c -gt 0 && $c -lt $d && $d -lt $(at_line kept-data 'py scrub') \
  && $(at_line kept-data 'setup\.sh') == 0 && $VM_END != Running ]] \
  && guard_order kept-data && guard_loaded kept-data && echo 1 || echo 0)" \
  "kept-data: a VM just made over a kept data disk that holds a dump is closed, then mounts it, then scrubs; the open's check sees the dump and refuses, the route stays closed and setup does not run"
fullrun kept-empty FAKE_VM=absent FAKE_DISK=listed FAKE_SETUP=needed FAKE_DATA=kept_empty
c=$(at_line kept-empty 'net\.sh close') d=$(at_line kept-empty 'net\.sh data')
result "$([[ $RC == 0 && $c -gt 0 && $c -lt $d && $d -lt $(at_line kept-empty 'py scrub') \
  && $(at_line kept-empty 'setup\.sh') -gt $(at_line kept-empty 'net\.sh open') ]] && guard_order kept-empty && echo 1 || echo 0)" \
  "kept-empty: the same over a kept disk that holds nothing: closed, mounted, scrubbed, the window opens, setup runs and the run is accepted"
rm -rf "$S/results/sample/full"
# The fake's net.sh open mounts the kept disk only through the slice's own net.sh data,
# as the guest's open does: with no guard loaded as close left it (a VM just made), the
# open refuses and the disk stays unmounted; once a close has loaded it, the open mounts.
F=$WORK/fake/open-unguarded; mkdir -p "$F"
fake_net() {
  env PATH="$WORK/bin:$PATH" FAKE="$F" FAKE_SLICE="$S" FAKE_VM=running FAKE_GUEST=fresh FAKE_DATA=kept_empty \
    "$WORK/bin/limactl" shell --workdir / mf-real-app -- sudo bash /opt/mf/net.sh "$@" >/dev/null 2>&1
}
fake_net open run x; r1=$?; u1=0; [[ ! -e $F/state/unmounted ]] || u1=1
fake_net close; fake_net open run x; r2=$?
result "$([[ $r1 == 1 && $u1 == 1 && $r2 == 0 && ! -e $F/state/unmounted ]] && echo 1 || echo 0)" \
  "open-unguarded: the fake's net.sh open refuses with no guard loaded and leaves the kept disk unmounted, and mounts it after a close"
fullrun mount-fail FAKE_VM=absent FAKE_DISK=listed FAKE_SETUP=needed FAKE_DATA=mount_fail
c=$(at_line mount-fail 'net\.sh close')
result "$([[ $RC != 0 && $TERM_OUT == *"[run] mounting the data disk failed; the route stays closed"* \
  && $c -gt 0 && $c -lt $(at_line mount-fail 'net\.sh data') \
  && $(at_line mount-fail 'net\.sh open') == 0 && $(at_line mount-fail 'py scrub [a-z]') == 0 \
  && $(at_line mount-fail 'setup\.sh') == 0 && $VM_END != Running ]] && guard_loaded mount-fail && echo 1 || echo 0)" \
  "mount-fail: a kept data disk that cannot be mounted stops the run before the first scrub, with the guard loaded before the mount: no window opens and setup does not run"
# A stopped VM whose setup has run mounts its kept disk at boot (setup.sh's fstab line),
# under the booted guard: the run reloads the guard before its first net.sh data and
# scrub, and the disk is not mounted again.
fullrun boot-mounted FAKE_DATA=kept_empty
c=$(at_line boot-mounted 'net\.sh close')
result "$([[ $RC == 0 && $(paste -sd ' ' - < "$WORK/fake/boot-mounted/state/mounts") == boot \
  && $c -gt 0 && $c -lt $(at_line boot-mounted 'net\.sh data') ]] && guard_order boot-mounted && guard_loaded boot-mounted \
  && echo 1 || echo 0)" \
  "boot-mounted: a data disk mounted at boot is not mounted again; the guard is reloaded by a close before the first net.sh data and scrub, and the run is accepted"
rm -rf "$S/results/sample/full"
# The cleanup's scrub: a run stopped before its first scrub (here at the upgrades' mask)
# has not mounted the kept disk; the cleanup loads the guard, mounts it, then scrubs.
fullrun cleanup-kept FAKE_VM=absent FAKE_DISK=listed FAKE_DATA=kept FAKE_APT=quiet_fail
result "$([[ $RC == 1 && $TERM_OUT != *"did not complete"* && $(at_line cleanup-kept 'py scrub$') -gt 0 ]] \
  && guard_order cleanup-kept && guard_loaded cleanup-kept && echo 1 || echo 0)" \
  "cleanup-kept: a run stopped before its first scrub has the cleanup load the guard and mount the kept disk before its scrub"
fullrun cleanup-mount-fail FAKE_VM=absent FAKE_DISK=listed FAKE_DATA=mount_fail FAKE_APT=quiet_fail
result "$([[ $RC == 3 && $TERM_OUT == *"[run] mounting the data disk for the scrub failed (exit 1); the subject's data may stay"* \
  && $TERM_OUT == *"the cleanup did not complete"* && $(at_line cleanup-mount-fail 'py scrub$') -gt 0 ]] \
  && guard_loaded cleanup-mount-fail && echo 1 || echo 0)" \
  "cleanup-mount-fail: a kept disk the cleanup cannot mount is stated as unfinished (exit 3); the guard stays loaded and the scrub still runs"
# Only the cleanup's guard fails to load (its net.sh state): that is stated with the
# route's command, the disk is not mounted, and the scrub still runs.
fullrun cleanup-guard-fail FAKE_VM=absent FAKE_DISK=listed FAKE_DATA=kept FAKE_APT=quiet_fail FAKE_CLEANUP=guard_fail
result "$([[ $RC == 3 && $TERM_OUT == *"[run] loading the guard before the scrub failed (exit 1); the VM may still have a route out"*"net.sh close"* \
  && $TERM_OUT == *"the cleanup did not complete"* && $TERM_OUT != *"the data disk was not mounted"* && $(at_line cleanup-guard-fail 'net\.sh data') == 0 \
  && $(at_line cleanup-guard-fail 'py scrub$') -gt 0 ]] && echo 1 || echo 0)" \
  "cleanup-guard-fail: a guard the cleanup cannot load is stated as unfinished (exit 3) with the close's command; the disk is not mounted and the scrub still runs"
# An existing VM's guard as the last close left it (FAKE_GUARD=closed) and as a boot since
# leaves it, with lima.yaml's ssh rule inserted (booted; every limactl start inserts it, so
# a stopped VM has it once started). The class guard: each run on an existing VM is made
# in both, so a path that holds only on a VM just made, whose guard is not yet loaded,
# fails here. On a booted guard, net.sh state reads open and net.sh data refuses until a
# close reloads it, so the run closes before its first mount.
result "$([[ $(grep -c '^ *nft insert rule inet mfguard ' "$S/lima.yaml") -ge 1 ]] && echo 1 || echo 0)" \
  "existing-vm: lima.yaml's boot provision inserts a rule into a loaded guard, as fake-host.sh's FAKE_GUARD=booted models"
for guard in closed booted; do
  for c in "a-full:stopped:full::" "a-quick:running:quick:created:--quick" "b-quick:running:stage-b/quick:stage-b-created:--stage b --quick" \
    "c-quick:running:stage-c/quick:stage-c:--stage c --quick" "d-quick:running:stage-d/quick:stage-c:--stage d --quick"; do
    IFS=: read -r name vm out from args <<<"$c"
    # A stopped VM's guard is booted once the run starts it, whatever FAKE_GUARD says
    # (it acts on running VMs only), so the full run on one is made once.
    [[ $name != a-full || $guard == closed ]] || continue
    label=existing-$name-$guard vars=(FAKE_VM="$vm" FAKE_GUARD="$guard" MF_S1_REPO="$S1R")
    [[ $name != [cd]-quick ]] || vars+=(FAKE_VM_NAME=mf-real-app-cd)
    if [[ -n $from ]]; then rm -rf "$WORK/fake/vm-$label"; cp -R "$WORK/fake/$from/vm" "$WORK/fake/vm-$label"; vars+=(FAKE_VM_DIR="$WORK/fake/vm-$label"); fi
    # shellcheck disable=SC2086  # the stage's arguments, split
    fullrun "$label" "${vars[@]}" -- $args
    c=$(at_line "$label" 'net\.sh close') d=$(at_line "$label" 'net\.sh data')
    result "$([[ $RC == 0 && $TERM_OUT == *"accepted; results in results/sample/$out"* && $d -gt 0 \
      && ( $vm == running && $guard == closed || ( $c -gt 0 && $c -lt $d ) ) ]] && guard_order "$label" && echo 1 || echo 0)" \
      "$label: a run on an existing $vm VM whose guard is $guard is accepted$( [[ $vm == stopped || $guard == booted ]] && echo ", the guard reloaded by a close before the data disk's first mount")"
    rm -rf "$S/results/sample/${out%/*}" "$WORK/fake/vm-$label"
  done
  # The cleanup on such a VM: a run stopped before its first scrub has the cleanup close
  # (reload) the guard, mount the kept disk, then scrub.
  label=existing-cleanup-$guard
  fullrun "$label" FAKE_VM=running FAKE_GUARD="$guard" FAKE_DATA=kept FAKE_APT=quiet_fail
  last() { grep -nE "$1" "$WORK/fake/$label/calls.log" | tail -n 1 | cut -d: -f1; }
  c=$(last 'net\.sh close') d=$(last 'net\.sh data') s=$(last 'py scrub$')
  result "$([[ $RC == 1 && $TERM_OUT != *"did not complete"* && ${s:-0} -gt ${d:-0} && ${d:-0} -gt 0 \
    && ( $guard == closed || ${c:-0} -gt 0 && $c -lt $d ) ]] && guard_order "$label" && echo 1 || echo 0)" \
    "$label: on an existing running VM whose guard is $guard, a run stopped before its first scrub has the cleanup mount the kept disk under the guard as close left it, then scrub"
done
for c in state-fail:state_fail:"reading the route's state failed" state-odd:state_odd:"the route's state is not one net.sh states"; do
  IFS=: read -r label fault msg <<<"$c"
  fullrun "$label" FAKE_SETUP=needed FAKE_NET="$fault"
  result "$([[ $RC != 0 && $TERM_OUT == *"[run] $msg"* && $(at_line "$label" 'net\.sh open') == 0 \
    && $(at_line "$label" 'setup\.sh') == 0 && $VM_END != Running ]] && echo 1 || echo 0)" \
    "$label: a route state that $( [[ $fault == state_fail ]] && echo "cannot be read" || echo "is neither closed nor open") stops the run before any window"
done

# ------------------------------------------------------------------ refusals
fullrun not-ac FAKE_POWER=battery; refused not-ac "not on AC power"
fullrun bad-name -- --profile "$P/badname"; refused bad-name "the profile name must be"
fullrun no-source -- --profile "$P/nosource"; refused no-source "the profile's source does not exist"
fullrun no-dump -- --profile "$P/nodump"; refused no-dump "the profile's dump does not exist"
fullrun no-dump-named -- --profile "$P/nodumpnamed"; refused no-dump-named "names neither dump nor dump_sql"
fullrun no-notes -- --profile "$P/nonotes"; refused no-notes "must name notes_dir"
fullrun unknown-fault MF_FAULT=other; refused unknown-fault "unknown fault"
fullrun fault-not-sample MF_FAULT=route_open -- --profile "$P/notsample"; refused fault-not-sample "faults run with the sample only"
fullrun bad-run-name MF_RUN_NAME=Bad_Run; refused bad-run-name "the run id must be"
touch "$S/untracked"
fullrun dirty; refused dirty "refusing a full run: the slice, ../lib/guest-quiet.sh or ../lib/guest-quiet.py has uncommitted changes"
rm -f "$S/untracked"
# Stages C and D copy the other slices' tools: an edit to one refuses their full run.
echo changed >> "$REPO/browser-determinism/harness/run.js"
fullrun dirty-harness -- --stage d; refused dirty-harness "refusing a full run: the slice, ../lib/guest-quiet.sh or ../lib/guest-quiet.py has uncommitted changes"
git -C "$REPO" checkout -q -- browser-determinism/harness/run.js
touch "$REPO/record-replay/src/untracked"
fullrun dirty-tools -- --stage c; refused dirty-tools "refusing a full run: the slice, ../lib/guest-quiet.sh or ../lib/guest-quiet.py has uncommitted changes"
rm -f "$REPO/record-replay/src/untracked"
# Stage B runs the census helper: an edit to it refuses stage B's full run.
echo '# changed' >> "$REPO/lib/vm-census.sh"
fullrun dirty-census-helper -- --stage b; refused dirty-census-helper "refusing a full run: the slice, ../lib/vm-census.sh, ../lib/guest-quiet.sh or ../lib/guest-quiet.py has uncommitted changes"
git -C "$REPO" checkout -q -- lib/vm-census.sh
# Every stage runs the guest-quiet helper in the guest: an edit to it refuses a full run.
echo '# changed' >> "$REPO/lib/guest-quiet.py"
fullrun dirty-guest-quiet; refused dirty-guest-quiet "refusing a full run: the slice, ../lib/guest-quiet.sh or ../lib/guest-quiet.py has uncommitted changes"
git -C "$REPO" checkout -q -- lib/guest-quiet.py
mkdir -p "$S/.runs/private-exists"
fullrun private-exists; refused private-exists "the run's private folder exists already"
fullrun yq-fail FAKE_LIMA=yq_fail; refused yq-fail "reading lima.yaml failed"
fullrun edit-fail FAKE_LIMA=edit_fail; refused edit-fail "updating the VM's boot provision failed"
fullrun start-fail FAKE_LIMA=start_fail; refused start-fail "the VM did not start"
fullrun setup-fail FAKE_SETUP=fail; refused setup-fail "setup failed"
# Every scrub fails, the cleanup's too: the run stops before the route opens and says that
# its cleanup did not complete.
fullrun setup-scrub-fail FAKE_SETUP=needed FAKE_SCRUB=fail
result "$([[ $RC == 3 && $TERM_OUT == *"the scrub before the setup window failed; the route stays closed"* \
  && $TERM_OUT == *"the cleanup did not complete"* && $VM_END != Running \
  && $(grep -c 'net.sh open' "$FAKE/calls.log") == 0 ]] && echo 1 || echo 0)" \
  "setup-scrub-fail: a failed scrub before the setup stops the run with the route closed, exit 3, the VM stopped"
fullrun install-fail FAKE_INSTALL=fail; refused install-fail "install failed"
fullrun route-open FAKE_NET=open; refused route-open "the route out is not closed"
fullrun busy FAKE_BUSY=yes; refused busy "an earlier stage is still running"
result "$([[ $(at_line busy 'net\.sh') == 0 && $(at_line busy 'py scrub') == 0 && $(at_line busy 'mkdir -p /opt/mf') == 0 ]] && echo 1 || echo 0)" \
  "busy: an earlier stage still running is refused before anything in the VM is touched: no close, no copy, no scrub"
# A list of the stage units that cannot be read is no list of none: refused as busy is.
fullrun busy-unread FAKE_BUSY=fail; refused busy-unread "reading the VM's stage units failed (exit 1)"
result "$([[ $(at_line busy-unread 'list-units') != 0 && $(at_line busy-unread 'net\.sh') == 0 && $(at_line busy-unread 'py scrub') == 0 \
  && $(at_line busy-unread 'mkdir -p /opt/mf') == 0 ]] && echo 1 || echo 0)" \
  "busy-unread: stage units that cannot be listed are refused before anything in the VM is touched: no close, no copy, no scrub"
# Another run's stage started after this run's first look: refused at the stage's start,
# before its unit starts.
fullrun busy-late FAKE_BUSY=late; refused busy-late "an earlier stage is still running"
result "$([[ $(grep -c 'list-units' "$FAKE/calls.log") == 2 && $(at_line busy-late 'systemd-run .*--unit=mf-stage-') == 0 ]] && echo 1 || echo 0)" \
  "busy-late: a stage that starts after the run's first look is refused at the stage's start; no stage unit starts"
# The second look fails: refused, no stage unit starts.
fullrun busy-late-unread FAKE_BUSY=late_fail; refused busy-late-unread "reading the VM's stage units failed (exit 1)"
result "$([[ $(at_line busy-late-unread 'systemd-run .*--unit=mf-stage-') == 0 ]] && echo 1 || echo 0)" \
  "busy-late-unread: stage units that cannot be listed at the stage's start are refused; no stage unit starts"
# In both the stage unit has ended and is gone, so its stop in the cleanup exits 5:
# that is no failed stop, and the exit stays 1.
fullrun no-exit FAKE_STAGE=no_exit; refused no-exit "the stage ended without an exit file"
result "$([[ $TERM_OUT != *"stopping the stage"* && ! -e $PRIVATE/cleanup.log ]] && echo 1 || echo 0)" \
  "no-exit: the stop of the stage unit that has ended and is gone is not stated as failed"
fullrun foreign-exit FAKE_STAGE=foreign_exit; refused foreign-exit "the exit file belongs to another run"
fullrun fetch-after-stage FAKE_CLEANUP=fetch_fail; refused fetch-after-stage "fetching the run's files from the VM failed"
result "$([[ ! -e $PRIVATE/acceptance.txt && ! -e $PRIVATE/cleanup.log ]] && echo 1 || echo 0)" \
  "fetch-after-stage: a failed fetch after the stage stops the run without acceptance; the cleanup does not fetch again"

# cleanup_order LOG [b]: 1 when the log holds, in this order, the stop of the stage unit,
# a scrub of the VM (stage B's own in stage B) and the stop of the VM (the README's order
# for an interrupt).
cleanup_order() {
  local unit="systemctl stop mf-stage-" scrub="/opt/mf/mf.py scrub"
  [[ ${2:-a} != b ]] || unit="systemctl stop mf-stage-b-" scrub="/opt/mf/stage_b.py scrub"
  awk -v unit="$unit" -v scrub="$scrub" \
     'step == 0 && index($0, unit) { step = 1; next }
      step == 1 && index($0, scrub) { step = 2; next }
      step == 2 && /^limactl stop / { step = 3 }
      END { print (step == 3) ? 1 : 0 }' "$1"
}
# A TERM while run.sh waits for the stage (a Ctrl-C, a kill): the cleanup stops the
# stage unit, scrubs the VM and stops it, the run exits 130 and nothing reaches results/.
fullrun interrupt FAKE_STAGE=interrupt
result "$([[ $RC == 130 && $TERM_OUT == *"stopped early"* && $VM_END == Stopped && ! -e $S/results/sample/full \
  && ! -e $PRIVATE/acceptance.txt && $(cleanup_order "$FAKE/calls.log") == 1 ]] && echo 1 || echo 0)" \
  "interrupt: a signal during the stage stops the stage unit, scrubs the VM, then stops it; exits 130 and writes no results"
fullrun interrupt-b FAKE_STAGE=interrupt MF_S1_REPO="$(git -C "$SRC" rev-parse --show-toplevel)" -- --stage b
result "$([[ $RC == 130 && $VM_END == Stopped && ! -e $S/results/sample/stage-b/full \
  && $(cleanup_order "$FAKE/calls.log" b) == 1 ]] && echo 1 || echo 0)" \
  "interrupt-b: a signal during stage B stops its unit, runs stage B's scrub, then stops the VM; exits 130"
# A TERM while the sampler is in a census sample (slow) or in its sleep between two
# samples (slow_sleep): the cleanup ends that sample or sleep rather than waiting for it
# (neither runs its 10 s), and once run.sh has exited no process of the sampler is left,
# neither the sample's helper, its ps (which takes 1 s to end after the TERM, past the
# sampler's shell) nor that ps's sleep, nor the sampler's sleep. They
# take that long because the cleanup after the TERM takes about 3 s here, and a shorter
# one would end by itself before run.sh does. Whatever is left is ended, so that it does
# not outlive the test.
for mode in slow slow-sleep; do
  fullrun "interrupt-b-$mode" FAKE_STAGE=interrupt FAKE_CENSUS=${mode/-/_} MF_S1_REPO="$(git -C "$SRC" rev-parse --show-toplevel)" -- --stage b
  left=0
  for p in $(cat "$FAKE/state/run-pids" 2>/dev/null); do
    if kill -0 "$p" 2>/dev/null; then left=$((left + 1)); kill -KILL "$p" 2>/dev/null || true; fi
  done
  result "$([[ $RC == 130 && $VM_END == Stopped && -s $FAKE/state/run-pids && ! -e $FAKE/state/slow-done && $left == 0 ]] \
    && echo 1 || echo 0)" \
    "interrupt-b-$mode: a signal ends the sampler with its $([[ $mode == slow ]] && echo 'sample' || echo 'sleep') in progress; no process of it outlives run.sh ($left left)"
done
# A second TERM during the cleanup's scrub is ignored: the cleanup still ends with the VM stopped.
fullrun interrupt-twice FAKE_STAGE=interrupt_twice
result "$([[ $RC == 130 && $TERM_OUT == *"stopped early"* && $VM_END == Stopped && ! -e $FAKE/state/second-signal \
  && $(cleanup_order "$FAKE/calls.log") == 1 ]] && echo 1 || echo 0)" \
  "interrupt-twice: a second signal during the cleanup's scrub is ignored; the VM is still stopped and the exit is 130"
# A cleanup command that hangs is ended at the cleanup's time limit: the run goes on to
# stop the VM, long before the hung command would have ended. A cleanup that did not
# complete is stated on the terminal and in the private cleanup.log, and exits 3.
# incomplete WHAT: 1 when WHAT is stated on the terminal and in cleanup.log, and the exit is 3.
incomplete() {
  [[ $RC == 3 && $TERM_OUT == *"[run] $1"* && $TERM_OUT == *"[run] the cleanup did not complete"* ]] \
    && grep -qF "$1" "$PRIVATE/cleanup.log" 2>/dev/null && echo 1 || echo 0
}
t0=$SECONDS
fullrun interrupt-hang FAKE_STAGE=interrupt_hang MF_CLEANUP_LIMIT=2
result "$([[ $(incomplete "the scrub in the VM was ended at the cleanup's time limit") == 1 && $((SECONDS - t0)) -lt 30 \
  && $TERM_OUT == *"stopped early"* && $VM_END == Stopped && $(cleanup_order "$FAKE/calls.log") == 1 ]] && echo 1 || echo 0)" \
  "interrupt-hang: a hung scrub in the cleanup is ended at its time limit and stated; the VM is still stopped and the exit is 3"
# A scrub that fails after an accepted run: the run stays accepted, the failure is stated.
fullrun scrub-fail FAKE_CLEANUP=scrub_fail
result "$([[ $(incomplete "the scrub in the VM failed (exit 1)") == 1 && -s $S/results/sample/full/checks.txt \
  && $(cat "$PRIVATE/acceptance.txt") == accepted && $VM_END == Stopped ]] && echo 1 || echo 0)" \
  "scrub-fail: a failed scrub after an accepted run is stated; the run stays accepted, the VM is stopped and the exit is 3"
rm -rf "$S/results/sample/full"
# Stopping the VM that hangs is ended at the limit: the VM may still run, and that is said.
t0=$SECONDS
fullrun stop-hang FAKE_CLEANUP=stop_hang MF_CLEANUP_LIMIT=2
result "$([[ $(incomplete "stopping the VM was ended at the cleanup's time limit") == 1 && $((SECONDS - t0)) -lt 30 \
  && $TERM_OUT == *"limactl stop mf-real-app"* && -s $S/results/sample/full/checks.txt && $VM_END == Running ]] \
  && echo 1 || echo 0)" "stop-hang: a hung stop of the VM is ended at its time limit and stated with the command to stop it; the exit is 3"
rm -rf "$S/results/sample/full"
# Every other cleanup step that fails is stated too, and counts as an unfinished cleanup;
# a route that may still be open above all.
# A window's close that fails, on a running VM whose guard is as its last close left it,
# so that the first close is the window's; then the first close, the guard's load, on a
# stopped VM, whose boot changed the guard.
fullrun close-fail FAKE_VM=running FAKE_NET=close_fail
result "$([[ $(incomplete "closing the route out failed (exit 1); the VM may still have a route out") == 1 \
  && $TERM_OUT == *"[run] closing the route failed"* && $TERM_OUT == *"net.sh close"* \
  && $TERM_OUT != *"loading the guard before the scrub"* ]] && echo 1 || echo 0)" \
  "close-fail: a window's route that cannot be closed refuses the run, and the cleanup's failed close is stated once, with the command; the exit is 3"
fullrun close-fail-booted FAKE_NET=close_fail
result "$([[ $(incomplete "loading the guard before the scrub failed (exit 1); the VM may still have a route out") == 1 \
  && $TERM_OUT == *"[run] closing the route failed"* && $TERM_OUT == *"net.sh close"* && $VM_END != Running \
  && $TERM_OUT != *"closing the route out"* && $(at_line close-fail-booted 'net\.sh (open|data)') == 0 ]] && echo 1 || echo 0)" \
  "close-fail-booted: a booted guard that cannot be reloaded refuses the run before any mount or window, and the cleanup's failed load is stated once, with the command; the exit is 3"
# The same window close failing on a stopped VM, which the run starts: its first close
# (the guard's reload after the boot) passes, the install window's fails; the cleanup still
# stops the VM.
fullrun close-fail-started FAKE_NET=close_fail_later
result "$([[ $(incomplete "closing the route out failed (exit 1); the VM may still have a route out") == 1 \
  && $TERM_OUT == *"[run] closing the route failed"* && $TERM_OUT != *"loading the guard before the scrub"* \
  && $(at_line close-fail-started 'net\.sh open') -gt 0 && $VM_END != Running ]] && echo 1 || echo 0)" \
  "close-fail-started: a window's close that fails on a VM the run started is stated once, with the command, and the VM is still stopped; the exit is 3"
# The route fault deletes the guard's table (fake-host.sh): every close after it fails, so
# the cleanup neither mounts the data disk on the open route nor states a second failure;
# the scrub still runs and the VM is stopped.
fullrun fault-close-fail MF_FAULT=route_open FAKE_CLEANUP=fault_close_fail
f=$(at_line fault-close-fail 'nft delete table inet mfguard')
result "$([[ $(incomplete "closing the route the fault test left open failed (exit 1); the VM may still have a route out") == 1 \
  && $VM_END == Stopped && $f -gt 0 && $(tail -n +"$f" "$WORK/fake/fault-close-fail/calls.log" | grep -cE 'net\.sh data') == 0 \
  && $(tail -n +"$f" "$WORK/fake/fault-close-fail/calls.log" | grep -cE 'py scrub$') == 1 \
  && $TERM_OUT != *"loading the guard before the scrub"* ]] && ! guard_loaded fault-close-fail && echo 1 || echo 0)" \
  "fault-close-fail: closing the route the fault test left open fails; that is stated once, the data disk is not mounted on the open route, the scrub still runs, and the exit is 3"
fullrun unit-stop-fail FAKE_STAGE=interrupt FAKE_CLEANUP=unit_stop_fail
result "$([[ $(incomplete "stopping the stage in the VM failed (exit 1)") == 1 && $VM_END == Stopped ]] && echo 1 || echo 0)" \
  "unit-stop-fail: a stage unit that cannot be stopped is stated; the VM is still stopped and the exit is 3"
fullrun fetch-fail FAKE_STAGE=no_exit FAKE_CLEANUP=fetch_fail
result "$([[ $(incomplete "fetching the run's files from the VM failed (exit 2)") == 1 \
  && $TERM_OUT == *"the stage ended without an exit file"* && $VM_END == Stopped ]] && echo 1 || echo 0)" \
  "fetch-fail: the cleanup's fetch of the run's files fails; that is stated and the exit is 3"
fullrun rm-fail FAKE_CLEANUP=rm_fail
result "$([[ $(incomplete "removing the run's folder in the VM failed (exit 1)") == 1 && -s $S/results/sample/full/checks.txt \
  && $(cat "$PRIVATE/acceptance.txt") == accepted && $VM_END == Stopped ]] && echo 1 || echo 0)" \
  "rm-fail: the run's folder in the VM cannot be removed; the run stays accepted, that is stated and the exit is 3"
rm -rf "$S/results/sample/full"
# A rejected run whose cleanup does not complete: the rejection is still written and
# printed, and the exit says the cleanup is unfinished.
fullrun rejected-scrub-fail FAKE_STAGE=word FAKE_CLEANUP=scrub_fail
result "$([[ $(incomplete "the scrub in the VM failed (exit 1)") == 1 && $TERM_OUT == *"[run] rejected: vocabulary_check_failed"* \
  && $(cat "$PRIVATE/acceptance.txt") == $'rejected:\n  vocabulary_check_failed' && ! -e $S/results/sample/full ]] && echo 1 || echo 0)" \
  "rejected-scrub-fail: a rejected run whose scrub fails is still rejected and says so; the exit is 3"
# A check for an install that fails (neither answer) stops a quick run before any install.
fullrun install-check-fails FAKE_INSTALL=crash -- --quick
refused install-check-fails "checking whether an install is needed failed (exit 1)"
result "$([[ ! -e $FAKE/state/install-args ]] && echo 1 || echo 0)" "install-check-fails: nothing is installed"

# ------------------------------------------------------------------ rejections
fullrun stage-failed FAKE_STAGE=failed; rejected stage-failed stage_failed
fullrun planted FAKE_STAGE=planted; rejected planted leak_check_failed
fullrun no-names FAKE_STAGE=no_names; rejected no-names leak_check_failed
fullrun word FAKE_STAGE=word; rejected word vocabulary_check_failed
fullrun sample-failed FAKE_SAMPLE=failed; rejected sample-failed machine_sample_failed
fullrun vm-not-running FAKE_SAMPLE=stopped; rejected vm-not-running machine_not_running
fullrun other-machine FAKE_SAMPLE=other; rejected other-machine other_machine_running
fullrun power-end FAKE_POWER_END=battery
rejected power-end not_on_ac_power; rejected power-end not_on_ac_power_during_run
fullrun slept FAKE_SLEEP=yes; rejected slept host_sleep_yes
fullrun changed FAKE_STAGE=stray; rejected changed slice_not_committed
rm -f "$S/stray"
fullrun fault MF_FAULT=route_open; rejected fault fault_injected

# ------------------------------------------------------------------ Ubuntu's own upgrades
# guest/aptquiet.py's own tests are tests/test_aptquiet.py; these prove run.sh's side.
# Every stage masks the upgrades once, before any setup, and reads the guest's state
# right before its stage unit and right after it.
fullrun apt-order FAKE_SETUP=needed
q=$(at_line apt-order 'aptquiet\.py quiet$') s=$(at_line apt-order 'setup\.sh')
g=$(at_line apt-order 'aptquiet\.py guard$') u=$(at_line apt-order 'unit=mf-stage-')
e=$(grep -nE 'aptquiet\.py guard$' "$FAKE/calls.log" | sed -n 2p | cut -d: -f1)
result "$([[ $RC == 0 && $q -gt 0 && $q -lt $s && $s -lt $g && $g -lt $u && ${e:-0} -gt $u ]] && echo 1 || echo 0)" \
  "apt-order: the upgrades are masked before the setup, and the guest's state is read before the stage unit and after it"
result "$(grep -qx 'guest from the stage.s start to its end (boot, packages, database servers): unchanged' \
  "$PRIVATE/out/host.txt" && echo 1 || echo 0)" "apt-order: host.txt says the guest did not change"
# The shared helper (../lib/guest-quiet.sh) runs for real against the stand-in guest:
# its start snapshot after aptquiet.py's guard and before the stage unit, its comparison
# right after the stage, its verdict in host.txt (in the vocabulary) and its record line
# with the reasons in the private folder.
gs=$(at_line apt-order 'python3 -I -B - start real-app-apt-order$')
ge=$(at_line apt-order 'python3 -I -B - end real-app-apt-order$')
result "$([[ $q -lt $g && $g -lt $gs && $gs -lt $u && $ge -gt $u ]] && echo 1 || echo 0)" \
  "apt-order: the shared package-state snapshot is taken after the masking and before the stage unit, and compared after it"
result "$(grep -qx "guest packages from the stage.s start to its end (shared helper): unchanged" "$PRIVATE/out/host.txt" \
  && grep -qx "guest package state from the measurement.s start to its end (.*): unchanged" "$PRIVATE/guest-quiet.txt" \
  && echo 1 || echo 0)" "apt-order: host.txt and the private guest-quiet.txt say the guest's package state did not change"
rm -rf "$S/results/sample/full"
for label in created stage-c stage-d stage-b-created; do
  result "$([[ $(grep -cE 'aptquiet\.py quiet$' "$WORK/fake/$label/calls.log") == 1 \
    && $(grep -cE 'aptquiet\.py guard$' "$WORK/fake/$label/calls.log") == 2 \
    && $(grep -cE 'python3 -I -B - start real-app-' "$WORK/fake/$label/calls.log") == 1 \
    && $(grep -cE 'python3 -I -B - end real-app-' "$WORK/fake/$label/calls.log") == 1 ]] && echo 1 || echo 0)" \
    "$label: the upgrades are masked once, the guest's state read twice and its package state compared once"
done
# A guest whose units were not masked runs no stage; a package change under the stage
# rejects the run, a full or a quick one, in stage A and in stages C and D.
fullrun gq-unmasked FAKE_GQ=unmasked
refused gq-unmasked "the guest is not quiet at the stage's start: not_masked apt-daily.timer not_masked apt-daily-upgrade.timer not_masked unattended-upgrades.service"
result "$([[ $(at_line gq-unmasked 'unit=mf-stage-') == 0 ]] && echo 1 || echo 0)" "gq-unmasked: no stage runs"
fullrun gq-dpkg FAKE_GQ=dpkg; rejected gq-dpkg guest_package_state_changed
result "$(grep -qx "guest packages from the stage.s start to its end (shared helper): changed" "$PRIVATE/out/host.txt" \
  && grep -qx "guest package state from the measurement.s start to its end (.*): changed or not read: packages_changed" \
  "$PRIVATE/guest-quiet.txt" && echo 1 || echo 0)" "gq-dpkg: host.txt says the packages changed, and the private guest-quiet.txt names the change"
fullrun gq-unattended-quick FAKE_GQ=unattended -- --quick; rejected gq-unattended-quick guest_package_state_changed
fullrun gq-stage-c FAKE_GQ=history FAKE_VM_NAME=mf-real-app-cd FAKE_VM_DIR="$WORK/fake/stage-c/vm" -- --stage c --quick
rejected gq-stage-c guest_package_state_changed
fullrun gq-stage-d FAKE_GQ=invocation FAKE_VM_NAME=mf-real-app-cd FAKE_VM_DIR="$WORK/fake/stage-c/vm" -- --stage d --quick
rejected gq-stage-d guest_package_state_changed
result "$(grep -q "changed or not read: .*apt_job_ran apt-daily-upgrade.service" "$PRIVATE/guest-quiet.txt" \
  && echo 1 || echo 0)" "gq-stage-d: the private guest-quiet.txt names the apt job that ran"
fullrun apt-quiet-fail FAKE_APT=quiet_fail
refused apt-quiet-fail "the VM's own upgrades are not quiet: apt_busy"
result "$([[ $(at_line apt-quiet-fail 'net\.sh open') == 0 && $(at_line apt-quiet-fail 'unit=mf-') == 0 ]] && echo 1 || echo 0)" \
  "apt-quiet-fail: no route opens and nothing is installed or run"
fullrun apt-busy-start FAKE_APT=busy_start
refused apt-busy-start "an upgrade is running in the VM at the stage's start (apt_running_at_start)"
result "$([[ $(at_line apt-busy-start 'unit=mf-stage-') == 0 ]] && echo 1 || echo 0)" "apt-busy-start: no stage runs"
fullrun apt-rebooted FAKE_APT=rebooted; rejected apt-rebooted guest_rebooted
fullrun apt-packages FAKE_APT=packages; rejected apt-packages packages_changed
result "$(grep -qx 'guest from the stage.s start to its end (boot, packages, database servers): packages_changed' \
  "$PRIVATE/out/host.txt" && echo 1 || echo 0)" "apt-packages: host.txt names the change"
fullrun apt-postgres FAKE_APT=postgres; rejected apt-postgres postgres_restarted
fullrun apt-unreadable FAKE_APT=unreadable; rejected apt-unreadable guard_unreadable
# A quick run is judged by the guard too.
fullrun apt-packages-quick FAKE_APT=packages -- --quick; rejected apt-packages-quick packages_changed

# ------------------------------------------------------------------ core dumps
# guest/corequiet.py's own tests are tests/test_corequiet.py, and mf.py's removal's are in
# tests/test_stage.py; these prove run.sh's side. Every stage turns core dumps off once,
# after the upgrades are masked and before any window.
# (stage-d opens no window: its VM is set up and its install current.)
for label in created stage-c stage-d stage-b-created; do
  q=$(at_line "$label" 'corequiet\.py quiet$') o=$(at_line "$label" 'net\.sh open')
  result "$([[ $(grep -cE 'corequiet\.py quiet$' "$WORK/fake/$label/calls.log") == 1 \
    && $(at_line "$label" 'aptquiet\.py quiet$') -lt $q && ($o == 0 || $q -lt $o) \
    && $q -lt $(at_line "$label" 'unit=mf-stage-') ]] && echo 1 || echo 0)" \
    "$label: core dumps are turned off once, after the upgrades are masked and before any window and the stage"
done
# Dumps an earlier run left (an apport report of sleep, a systemd-coredump core of node):
# the scrub before the first window removes them unread, the private core-dumps.txt names
# each by its program and time, the output holds only their count, and the window opens.
fullrun core-dump-scrub FAKE_CORE=dump FAKE_SETUP=needed
d=$(at_line core-dump-scrub 'py scrub core-dump-scrub$') o=$(at_line core-dump-scrub 'net\.sh open')
result "$([[ $RC == 0 && $d -gt 0 && $d -lt $o && -z $(ls -A "$FAKE/vm/var/crash") && -z $(ls -A "$FAKE/vm/var/lib/systemd/coredump") ]] \
  && echo 1 || echo 0)" "core-dump-scrub: the scrub before the first window removes the dumps, the window opens and the run is accepted"
result "$([[ $(grep -cE '^[0-9:]{8} core dump removed: program sleep, modified 2025-11-29T10:00:00Z$' "$PRIVATE/core-dumps.txt") == 1 \
  && $(grep -cE '^[0-9:]{8} core dump removed: program node, modified 2025-11-30T11:30:00Z$' "$PRIVATE/core-dumps.txt") == 1 \
  && $(grep -c 'scrub core dumps: removed 2$' "$PRIVATE/core-dumps.txt") == 1 ]] && echo 1 || echo 0)" \
  "core-dump-scrub: the private core-dumps.txt names each dump by its program and time, and counts them"
result "$([[ $TERM_OUT == *"scrub core dumps: removed 2"* && $TERM_OUT != *"core dump removed"* ]] \
  && ! grep -rqE '_usr_bin|\.crash|0123456789abcdef|core\.node|program (sleep|node)' "$FAKE/terminal.txt" "$PRIVATE/out" \
  && grep -qx 'core dumps removed by the scrubs before the stage: 2' "$PRIVATE/out/host.txt" \
  && grep -qx 'core dump probe at the run.s start: logged 1, stored 0' "$PRIVATE/out/host.txt" \
  && grep -qx 'core dumps during the stage (journal): 0' "$PRIVATE/out/host.txt" \
  && grep -qx 'core dumps during the run outside its windows and the stage (journal): 0' "$PRIVATE/out/host.txt" \
  && grep -qx "core dump handler from the stage's start to its end: kept" "$PRIVATE/out/host.txt" && echo 1 || echo 0)" \
  "core-dump-scrub: the terminal and the output hold only the dumps' count, and host.txt the probe's, the scrubs', the stage's and the rest of the run's counts and the handler kept"
rm -rf "$S/results/sample/full"
# The handler is checked again right before the stage's cursor and after its count: still
# the pattern, and no systemd-coredump (corequiet.py check). One changed before the stage
# stops the run; one changed during it rejects the run.
q=$(at_line core-dump-scrub 'corequiet\.py check$') c=$(at_line core-dump-scrub 'corequiet\.py cursor$')
result "$([[ $(grep -cE 'corequiet\.py check$' "$WORK/fake/core-dump-scrub/calls.log") == 2 && $q -gt $(at_line core-dump-scrub 'net\.sh check') \
  && $(grep -nE 'corequiet\.py (check|cursor)$' "$WORK/fake/core-dump-scrub/calls.log" | tail -n 3 | sed 's/^[0-9]*://; s/.*corequiet\.py //' | paste -sd ' ' -) == 'check cursor check' \
  && $(sed -n 1p "$PRIVATE/core-check-start.txt") == 'cores: handler set 1, systemd-coredump absent' ]] && echo 1 || echo 0)" \
  "core-dump-scrub: the handler is checked right before the stage's cursor is taken and again after the stage"
fullrun core-check-start FAKE_CORE=check_start
refused core-check-start "the VM's core dumps are not off at the stage's start: pattern_not_handler"
result "$([[ $(at_line core-check-start 'unit=mf-stage-') == 0 ]] && echo 1 || echo 0)" "core-check-start: no stage runs"
fullrun core-check-end FAKE_CORE=check_end; rejected core-check-end core_handler_not_kept
result "$(grep -qx "core dump handler from the stage's start to its end: not kept" "$PRIVATE/out/host.txt" && echo 1 || echo 0)" \
  "core-check-end: host.txt says the handler was not kept"
# A dump that cannot be removed stops the run before any window; the cleanup's scrub
# fails as well.
fullrun core-remove-fail FAKE_SETUP=needed FAKE_CORE=remove_fail
result "$([[ $RC == 3 && $TERM_OUT == *"the scrub before the setup window failed; the route stays closed"* \
  && $(at_line core-remove-fail 'net\.sh open') == 0 && $VM_END != Running ]] && echo 1 || echo 0)" \
  "core-remove-fail: a core dump that cannot be removed stops the run with the route closed, the VM stopped"
fullrun core-quiet-fail FAKE_CORE=quiet_fail
refused core-quiet-fail "the VM's core dumps are not off: probe_stored"
result "$([[ $(at_line core-quiet-fail 'net\.sh open') == 0 && $(at_line core-quiet-fail 'unit=mf-') == 0 ]] && echo 1 || echo 0)" \
  "core-quiet-fail: no route opens and nothing is installed or run"
# A crash in a window fails that window, naming only the program (through the
# vocabulary's filter); one during the stage rejects the run, as does a journal that
# cannot be read after it. The probe's own crash (the journal's first line, i=0) is before
# every cursor.
fullrun core-crash-window FAKE_CORE=crash_install FAKE_INSTALL=needed
refused core-crash-window "a core dump during the install window: program node"
result "$([[ $(at_line core-crash-window 'unit=mf-stage-') == 0 && $(at_line core-crash-window 'corequiet\.py since s=fake;i=1$') -gt 0 ]] \
  && grep -qx 'cores 1' "$PRIVATE/cores-window-install.txt" && echo 1 || echo 0)" \
  "core-crash-window: the window's crashes are counted from its open's cursor, after the probe's, and no stage runs"
fullrun core-crash-stage FAKE_CORE=crash_stage; rejected core-crash-stage core_dump_during_stage
result "$([[ $TERM_OUT == *"[run] core dumps during the stage: 1, program [line withheld]"* && $TERM_OUT != *chrome* ]] \
  && grep -qx 'core dumps during the stage (journal): 1' "$PRIVATE/out/host.txt" \
  && grep -qx 'core dumps during the run outside its windows and the stage (journal): 0' "$PRIVATE/out/host.txt" \
  && [[ $(grep -c '' "$PRIVATE/acceptance.txt") == 2 ]] && echo 1 || echo 0)" \
  "core-crash-stage: the terminal names the program only through the vocabulary's filter, host.txt holds the count, and the stage's crash is not counted again for the run"
fullrun core-unreadable FAKE_CORE=unreadable; rejected core-unreadable core_journal_unreadable
result "$(grep -qx 'core dumps during the stage (journal): unreadable' "$PRIVATE/out/host.txt" \
  && grep -qx 'core dumps during the run outside its windows and the stage (journal): unreadable' "$PRIVATE/out/host.txt" \
  && [[ $(grep -c '' "$PRIVATE/acceptance.txt") == 2 ]] && echo 1 || echo 0)" \
  "core-unreadable: host.txt says the journal could not be read, and the run is rejected for it once"
# The run's crashes are counted from right after the probe to after the stage's files
# are fetched: one between two windows, or a handler's line logged after the stage's
# count, rejects the run.
fullrun core-crash-gap FAKE_CORE=crash_gap; rejected core-crash-gap core_dump_during_run
result "$([[ $TERM_OUT == *"[run] core dumps during the run outside its windows and the stage: 1"* ]] \
  && grep -qx 'core dumps during the stage (journal): 0' "$PRIVATE/out/host.txt" \
  && grep -qx 'core dumps during the run outside its windows and the stage (journal): 1' "$PRIVATE/out/host.txt" \
  && [[ $(at_line core-crash-gap 'corequiet\.py cursor$') -gt $(at_line core-crash-gap 'corequiet\.py quiet$') \
    && $(at_line core-crash-gap 'corequiet\.py cursor$') -lt $(at_line core-crash-gap 'net\.sh open') \
    && $(grep -c 'corequiet\.py since s=fake;i=1$' "$WORK/fake/core-crash-gap/calls.log") -ge 2 ]] && echo 1 || echo 0)" \
  "core-crash-gap: a crash between the install's close and the stage is counted from the cursor taken right after the probe"
fullrun core-crash-late FAKE_CORE=crash_late; rejected core-crash-late core_dump_during_run
result "$(grep -qx 'core dumps during the stage (journal): 0' "$PRIVATE/out/host.txt" \
  && grep -qx 'core dumps during the run outside its windows and the stage (journal): 1' "$PRIVATE/out/host.txt" && echo 1 || echo 0)" \
  "core-crash-late: a crash logged after the stage's count is counted for the run"
fullrun core-unreadable-run FAKE_CORE=since_fail_run; rejected core-unreadable-run core_journal_unreadable
result "$(grep -qx 'core dumps during the stage (journal): 0' "$PRIVATE/out/host.txt" \
  && grep -qx 'core dumps during the run outside its windows and the stage (journal): unreadable' "$PRIVATE/out/host.txt" && echo 1 || echo 0)" \
  "core-unreadable-run: a journal that cannot be read for the run's count rejects the run"
# A journal that cannot be read at the run's start, at a window's open or close, or
# before the stage stops the run there.
fullrun core-unreadable-start FAKE_CORE=cursor_fail_run
refused core-unreadable-start "reading the VM's journal at the run's start failed"
result "$([[ $(at_line core-unreadable-start 'net\.sh open') == 0 ]] && echo 1 || echo 0)" "core-unreadable-start: no route opens"
fullrun core-unreadable-open FAKE_CORE=cursor_fail_window
refused core-unreadable-open "reading the VM's journal failed; the route stays closed"
result "$([[ $(at_line core-unreadable-open 'net\.sh open') == 0 && $(at_line core-unreadable-open 'unit=mf-') == 0 ]] && echo 1 || echo 0)" \
  "core-unreadable-open: the window does not open and nothing is installed or run"
fullrun core-unreadable-close FAKE_CORE=since_fail_window
refused core-unreadable-close "reading the VM's journal after the install window failed"
result "$([[ $(at_line core-unreadable-close 'unit=mf-stage-') == 0 ]] && echo 1 || echo 0)" "core-unreadable-close: no stage runs"
fullrun core-unreadable-stage FAKE_CORE=cursor_fail_stage
refused core-unreadable-stage "reading the VM's journal before the stage failed"
result "$([[ $(at_line core-unreadable-stage 'unit=mf-stage-') == 0 ]] && echo 1 || echo 0)" "core-unreadable-stage: no stage runs"

# ------------------------------------------------------------------ the sample's names file
# A run of the sample whose names lists differ from sample/profile/leak-names.txt is
# rejected, and says which lists differ and the command that refreshes the file.
fullrun names-changed FAKE_STAGE=new_name; rejected names-changed sample_names_changed
result "$([[ $TERM_OUT == *"differ from sample/profile/leak-names.txt in: catalog "* \
  && $TERM_OUT == *"refresh-sample-names.sh $S/.runs/names-changed"* ]] && echo 1 || echo 0)" \
  "names-changed: the rejection names the list that differs and the refresh command"
CHANGED=$PRIVATE
# The file must be byte for byte what the refresh writes from the run's lists: a line
# outside the four lists rejects the run of the sample too, though every list matches.
echo "other 6b6573" >> "$S/sample/profile/leak-names.txt"
fullrun names-extra-line -- --quick; rejected names-extra-line sample_names_changed
result "$([[ $TERM_OUT == *"differ from sample/profile/leak-names.txt in: lines outside the four lists"* ]] && echo 1 || echo 0)" \
  "names-extra-line: the rejection says the file holds lines outside the four lists"
git -C "$REPO" checkout -q -- s/sample/profile/leak-names.txt
# refreshed LABEL FOLDER MESSAGE: the refresh of FOLDER is refused with MESSAGE and the file is unchanged.
refreshed() {
  local out rc
  out=$("$S/refresh-sample-names.sh" "$2" 2>&1); rc=$?
  result "$([[ $rc == 1 && $out == *"refusing: $3"* && $(slice_dirty) == 0 ]] && echo 1 || echo 0)" \
    "refresh, $1: refused (\"$3\"); leak-names.txt is unchanged"
}
refreshed "a profile with notes_dir" "$NOTES/outside" "not a run of this directory's sample (its folder is not in .runs)"
# A profile inside the slice (such as tests/faults.sh's variants) keeps its runs in .runs too.
V=$S/.runs/variant-profile
mkdir -p "$V"; cp -R "$S/sample/profile/." "$V/"
jq --arg src "$S/sample/app" '.source = $src | .name = "variant"' "$S/sample/profile/profile.json" > "$V/profile.json"
fullrun variant FAKE_STAGE=new_name -- --quick --profile "$V"
result "$([[ $RC == 0 && $(cat "$PRIVATE/acceptance.txt" 2>/dev/null) == accepted ]] && echo 1 || echo 0)" \
  "variant: another profile's names lists are not compared with the sample's file"
rm -rf "$S/results/variant"
refreshed "a run of another profile in .runs" "$PRIVATE" "not a run of this directory's sample (run.sh did not take its profile for the sample's)"
# A byte-identical copy of the whole sample (profile and application) elsewhere in .runs
# is not the sample: run.sh does not compare its names, nor record it as the sample's
# (sample.txt) ...
C=$S/.runs/copy-of-sample
mkdir -p "$C"; cp -R "$S/sample/profile" "$S/sample/app" "$C/"
fullrun sample-copy FAKE_STAGE=new_name -- --quick --profile "$C/profile"
result "$([[ -f $PRIVATE/acceptance.txt && ! -e $PRIVATE/sample.txt && $TERM_OUT != *"differ from sample/profile/leak-names.txt"* ]] \
  && echo 1 || echo 0)" "sample-copy: a copy of the sample is another profile; its names are not compared and it is not recorded as the sample's"
rm -rf "$S/results/sample/quick"
# ... and the refresh takes no run without that record, though everything else in it is
# that of a run of the sample (here, the rejected one above without its sample.txt).
cp -R "$CHANGED" "$S/.runs/unrecorded"; rm "$S/.runs/unrecorded/sample.txt"
refreshed "a run not recorded as the sample's" "$S/.runs/unrecorded" "not a run of this directory's sample (run.sh did not take its profile for the sample's)"
# A run of the sample from before its application changed.
echo changed > "$S/sample/app/qzx-extra.txt"
out=$("$S/refresh-sample-names.sh" "$CHANGED" 2>&1); rc=$?
result "$([[ $rc == 1 && $out == *"refusing: not a run of this directory's sample as it is now (sample/profile and sample/app)"* ]] \
  && git -C "$REPO" diff --quiet -- s/sample/profile/leak-names.txt && echo 1 || echo 0)" \
  "refresh, a run from before sample/app changed: refused; leak-names.txt is unchanged"
rm -f "$S/sample/app/qzx-extra.txt"
refreshed "a run rejected for another reason" "$S/.runs/planted" "the run was not accepted, or was rejected for a reason other"
cp -R "$CHANGED" "$S/.runs/edited"; echo extra >> "$S/.runs/edited/vm/names/profile.txt"
refreshed "a list that does not match its manifest" "$S/.runs/edited" "the run's profile list does not match its manifest"
# The refresh from the rejected run writes a file that decodes to that run's lists, by
# the comparison run.sh makes (names_differ), and prints counts only.
out=$("$S/refresh-sample-names.sh" "$CHANGED" 2>&1); rc=$?
result "$([[ $rc == 0 && $out == "sample/profile/leak-names.txt refreshed: catalog "*", profile "*", private 0, allow 0; commit it"* \
  && $(slice_dirty) == 1 && -z $(names_differ "$CHANGED/vm/names" "$S/sample/profile/leak-names.txt") ]] && echo 1 || echo 0)" \
  "refresh, the rejected run of the sample: the file decodes to the run's lists and only counts are printed"
git -C "$REPO" checkout -q -- s/sample/profile/leak-names.txt

result "$([[ ! -e $S/results/sample/full ]] && echo 1 || echo 0)" "no refused or rejected run wrote results/sample/full"

((failures == 0)) || { echo "$failures failed"; exit 1; }
echo "all passed"
