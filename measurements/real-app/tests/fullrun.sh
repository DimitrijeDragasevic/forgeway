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
for t in limactl caffeinate pmset sleep; do ln -s "$SRC/tests/fake-host.sh" "$WORK/bin/$t"; done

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
  env PATH="$WORK/bin:$PATH" FAKE="$FAKE" FAKE_SLICE="$S" MF_RUN_NAME="$label" ${vars[@]+"${vars[@]}"} \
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
fullrun dirty; refused dirty "refusing a full run: the slice has uncommitted changes"
rm -f "$S/untracked"
# Stages C and D copy the other slices' tools: an edit to one refuses their full run.
echo changed >> "$REPO/browser-determinism/harness/run.js"
fullrun dirty-harness -- --stage d; refused dirty-harness "refusing a full run: the slice has uncommitted changes"
git -C "$REPO" checkout -q -- browser-determinism/harness/run.js
touch "$REPO/record-replay/src/untracked"
fullrun dirty-tools -- --stage c; refused dirty-tools "refusing a full run: the slice has uncommitted changes"
rm -f "$REPO/record-replay/src/untracked"
mkdir -p "$S/.runs/private-exists"
fullrun private-exists; refused private-exists "the run's private folder exists already"
fullrun yq-fail FAKE_LIMA=yq_fail; refused yq-fail "reading lima.yaml failed"
fullrun edit-fail FAKE_LIMA=edit_fail; refused edit-fail "updating the VM's boot provision failed"
fullrun start-fail FAKE_LIMA=start_fail; refused start-fail "the VM did not start"
fullrun setup-fail FAKE_SETUP=fail; refused setup-fail "setup failed"
# Every scrub fails, the cleanup's too: the run stops before the route opens and says that
# its cleanup did not complete.
fullrun setup-scrub-fail FAKE_SETUP=needed FAKE_SCRUB=fail
result "$([[ $RC == 3 && $TERM_OUT == *"the scrub before the setup failed; the route stays closed"* \
  && $TERM_OUT == *"the cleanup did not complete"* && $VM_END != Running \
  && $(grep -c 'net.sh open' "$FAKE/calls.log") == 0 ]] && echo 1 || echo 0)" \
  "setup-scrub-fail: a failed scrub before the setup stops the run with the route closed, exit 3, the VM stopped"
fullrun install-fail FAKE_INSTALL=fail; refused install-fail "install failed"
fullrun route-open FAKE_NET=open; refused route-open "the route out is not closed"
fullrun busy FAKE_BUSY=yes; refused busy "an earlier stage is still running"
# In both the stage unit has ended and is gone, so its stop in the cleanup exits 5:
# that is no failed stop, and the exit stays 1.
fullrun no-exit FAKE_STAGE=no_exit; refused no-exit "the stage ended without an exit file"
result "$([[ $TERM_OUT != *"stopping the stage"* && ! -e $PRIVATE/cleanup.log ]] && echo 1 || echo 0)" \
  "no-exit: the stop of the stage unit that has ended and is gone is not stated as failed"
fullrun foreign-exit FAKE_STAGE=foreign_exit; refused foreign-exit "the exit file belongs to another run"
fullrun fetch-after-stage FAKE_CLEANUP=fetch_fail; refused fetch-after-stage "fetching the run's files from the VM failed"
result "$([[ ! -e $PRIVATE/acceptance.txt && ! -e $PRIVATE/cleanup.log ]] && echo 1 || echo 0)" \
  "fetch-after-stage: a failed fetch after the stage stops the run without acceptance; the cleanup does not fetch again"

# cleanup_order LOG: 1 when the log holds, in this order, the stop of the stage unit, a
# scrub of the VM and the stop of the VM (the README's order for an interrupt).
cleanup_order() {
  awk 'step == 0 && /systemctl stop mf-stage-/ { step = 1; next }
       step == 1 && /mf\.py scrub/ { step = 2; next }
       step == 2 && /^limactl stop / { step = 3 }
       END { print (step == 3) ? 1 : 0 }' "$1"
}
# A TERM while run.sh waits for the stage (a Ctrl-C, a kill): the cleanup stops the
# stage unit, scrubs the VM and stops it, the run exits 130 and nothing reaches results/.
fullrun interrupt FAKE_STAGE=interrupt
result "$([[ $RC == 130 && $TERM_OUT == *"stopped early"* && $VM_END == Stopped && ! -e $S/results/sample/full \
  && ! -e $PRIVATE/acceptance.txt && $(cleanup_order "$FAKE/calls.log") == 1 ]] && echo 1 || echo 0)" \
  "interrupt: a signal during the stage stops the stage unit, scrubs the VM, then stops it; exits 130 and writes no results"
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
fullrun close-fail FAKE_NET=close_fail
result "$([[ $(incomplete "closing the route out failed (exit 1); the VM may still have a route out") == 1 \
  && $TERM_OUT == *"[run] closing the route failed"* && $TERM_OUT == *"net.sh close"* && $VM_END != Running ]] && echo 1 || echo 0)" \
  "close-fail: a route that cannot be closed refuses the run, and the cleanup's failed close is stated with the command; the exit is 3"
fullrun fault-close-fail MF_FAULT=route_open FAKE_CLEANUP=fault_close_fail
result "$([[ $(incomplete "closing the route the fault test left open failed (exit 1); the VM may still have a route out") == 1 \
  && $VM_END == Stopped ]] && echo 1 || echo 0)" \
  "fault-close-fail: closing the route the fault test left open fails; that is stated and the exit is 3"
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
