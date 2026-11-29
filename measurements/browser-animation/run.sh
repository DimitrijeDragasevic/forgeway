#!/usr/bin/env bash
# Browser animation measurement. Usage: run.sh [--quick]
#   --quick   5 runs per page per variant, output in .quick-results/ (git-ignored)
#   (none)    the full run: 100 runs per page per variant, output in results/ (committed)
# There is no repeat mode: a later series is checked against results/ with harness/compare.js (README).
# A run is accepted only when every step and every check passed, the host did not sleep during it, and its output
# names no host user, host or home directory, and not the host's time zone or its city when the zone names a place
# (the leak check, which must itself run); a full run
# also only when no other mf-* machine was Running at its start, in any sample taken about every 30 s, or at its end,
# and when every one of those listings succeeded; and when the census of the Virtualization.framework virtual
# machines on the host (../lib/vm-census.sh, at the start, with each sample and at the end) found no new one and the
# others within its CPU limit, with no two of its samples from the machine's start on more than 45 s apart, and the
# sampler that takes them still running at the end. Any run, a quick one too, is accepted only when Ubuntu's automatic
# package units were masked before provisioning and the guest's package state was the same at the measurement's end
# as at its start (../lib/guest-quiet.sh). Only an accepted run replaces the destination; any other run is
# kept in .rejected/<time>-<reason>/ (git-ignored) and run.sh exits 3. Refused starts print why and exit 2
# (usage, sources), 4 (power), 5 (not alone, or the machines could not be listed or counted) or 6 (state left by an interrupted
# run, or an acceptance that could not begin or finish). An interrupted run exits 130 (INT), 143 (TERM) or 129 (HUP) at
# once, even during the measure step, which it ends; nothing run.sh starts outlives it, and its machine sampler and
# measure step end themselves when run.sh is gone, also after KILL. A KILL leaves .staging and, if the run started it,
# the machine Running; the next call refuses and says so. Started from a terminal with tostop set, the run is not
# stopped by its own output. Keeps the host from idle sleep while it runs (caffeinate). Creates the Lima VM
# mf-browser-animation if missing, reuses it otherwise, and stops again a VM it had to start. Nothing is installed on
# the host.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
VM=mf-browser-animation
case "${1:-}" in
  --quick)  MODE=quick; DEST=.quick-results ;;
  "")       MODE=full;  DEST=results ;;
  *) echo "usage: run.sh [--quick]" >&2; exit 2 ;;
esac
STAGE="$HERE/.staging" OLD="$HERE/.replaced" JOURNAL="$HERE/.accepting"
SOURCES="site harness test vm"   # vm/sync.sh sends the files git lists under these (vm/sync.sh --list)
CENSUS="$HERE/../lib/vm-census.sh"   # the Virtualization.framework VMs on the host, read-only (../lib/README.md)
# shellcheck source=../lib/guest-quiet.sh
. "$HERE/../lib/guest-quiet.sh"      # Ubuntu's automatic package jobs kept out of the measurement (../lib/README.md)
refuse() { local code=$1; shift; echo "not starting: $*" >&2; exit "$code"; }

# Test only: BA_TEST_SAMPLE_S shortens the machine-sampling interval so test/run-sim.sh can place a sample inside a
# run. It is honoured only under that test's stand-in limactl; with any other limactl the run refuses to start, so a
# variable left in an environment cannot change a real run.
if [ -n "${BA_TEST_SAMPLE_S:-}" ]; then
  [ "$(limactl --version 2>/dev/null || true)" = "limactl stand-in for test/run-sim.sh" ] ||
    refuse 2 "BA_TEST_SAMPLE_S is set but limactl is not the stand-in of test/run-sim.sh; unset it"
  [[ $BA_TEST_SAMPLE_S =~ ^[1-9][0-9]*$ ]] || refuse 2 "BA_TEST_SAMPLE_S must be a whole number of seconds"
fi
SAMPLE_S=${BA_TEST_SAMPLE_S:-30} GAP_S=45

# Acceptance. JOURNAL names the destination (written to a temporary name and renamed, so it is never half written);
# then the destination is moved to .replaced, .staging moved in, and .replaced deleted. Each step is skipped once done,
# so calling this again finishes an interrupted acceptance, and .replaced is deleted only after the accepted output has
# reached the destination. A step that fails stops the acceptance (return 1) with everything still in place.
finish_accept() {
  local name; name=$(cat "$JOURNAL") || return 1
  case "$name" in results|.quick-results) ;; *) echo "cannot finish the acceptance: $JOURNAL names \"$name\", not a destination" >&2; return 1 ;; esac
  local dest="$HERE/$name"
  if [ -e "$STAGE" ]; then
    if [ -e "$dest" ]; then
      [ ! -e "$OLD" ] || { echo "cannot finish the acceptance: $dest, $OLD and $STAGE all exist; sort them out by hand" >&2; return 1; }
      mv "$dest" "$OLD" || return 1
    fi
    mv "$STAGE" "$dest" || return 1
  fi
  rm -rf "$OLD" || return 1
  rm -f "$JOURNAL" || return 1
}
keep_rejected() { mkdir -p "$HERE/.rejected"; local kept; kept="$HERE/.rejected/$(date '+%Y%m%d-%H%M%S')-$1"; mv "$STAGE" "$kept"; echo "$kept"; }

# --- state left by an interrupted run: checked before anything is deleted and before the machine starts. A journal
# still under its temporary name was never in force: the acceptance had not begun.
rm -f "$JOURNAL.tmp"
if [ -e "$JOURNAL" ]; then
  pending=$(cat "$JOURNAL")
  finish_accept || exit 6
  echo "not starting: finished an acceptance that an earlier run left half done; its results are in $HERE/$pending. Run again to start a new run." >&2
  exit 6
fi
[ ! -e "$OLD" ] || refuse 6 "$OLD exists with no acceptance in progress: compare it with the results it replaced, keep one copy, delete $OLD, then run again"
# .staging is left only by a run that did not end (KILL, or a host that stopped): no trap ran, so a machine it started
# may still be Running. The run records in .staging/.started-vm that it started the machine.
if [ -e "$STAGE" ]; then
  if [ -e "$STAGE/.started-vm" ]; then started="it started the machine $VM"; else started="it did not start the machine $VM"; fi
  now=$(limactl list --format '{{.Status}}' "$VM" 2>/dev/null) || now=
  case "$now" in
    Running) now="$VM is Running now; stop it with: limactl stop $VM" ;;
    "") now="the state of $VM could not be read (limactl list)" ;;
    *) now="$VM is $now now" ;;
  esac
  refuse 6 "an earlier run did not end (ended by KILL, or the host stopped): $STAGE holds its output from before its verdict; $started; $now. Move .staging aside (mkdir -p .rejected && mv .staging .rejected/\$(date +%Y%m%d-%H%M%S)-interrupted) or delete it, then run again"
fi

# --- sources: the commit, uncommitted changes, and one hash over the files vm/sync.sh sends and run.sh itself. The
# hash also goes to vm/measure.sh, which records it in summary.json, so harness/compare.js can refuse two series of
# different sources. The census helper judges the host, not the series: it is not in the hash, but a full run needs it
# committed too, and source.txt records its own hash. So does the guest-quiet helper (../lib/guest-quiet.sh and .py),
# which runs in the guest in every run.
COMMIT=$(git -C "$HERE" rev-parse HEAD)
DIRTY=$(cd "$HERE" && git status --porcelain -- $SOURCES run.sh ../lib/vm-census.sh ../lib/guest-quiet.sh ../lib/guest-quiet.py)
SRC_LIST=$("$HERE/vm/sync.sh" --list; echo run.sh)
SRC_HASH=$(cd "$HERE" && tr '\n' '\0' <<<"$SRC_LIST" | xargs -0 shasum -a 256 | shasum -a 256 | cut -d' ' -f1)
SRC_FILES=$(wc -l <<<"$SRC_LIST" | tr -d ' ')
if [ "$MODE" = full ] && [ -n "$DIRTY" ]; then refuse 2 "a full run needs committed sources; uncommitted changes:
$DIRTY"; fi

# --- power
batt=$(pmset -g batt)
if grep -q "'Battery Power'" <<<"$batt"; then
  pct=$(grep -Eo '[0-9]+%' <<<"$batt" | head -1 | tr -d %)
  [ "${pct:-0}" -gt 50 ] || refuse 4 "on battery power at ${pct:-?}%"
fi
# A full run starts only on mains power: a Mac on battery that has idle-slept keeps returning to sleep.
if [ "$MODE" = full ] && ! grep -q "'AC Power'" <<<"$batt"; then refuse 4 "a full run needs mains power"; fi

# --- alone: another measurement machine running would share the host's CPU and disk
command -v limactl >/dev/null || refuse 2 "limactl not found"
# Returns 1 when the machines cannot be listed: a listing that failed shows nothing about the others.
others_running() { local l; l=$(limactl list --format '{{.Name}} {{.Status}}') || return 1; awk -v me="$VM" '$1 ~ /^mf-/ && $1 != me && $2 == "Running" {print $1}' <<<"$l" | paste -sd' ' -; }
if others=$(others_running); then
  if [ "$MODE" = full ] && [ -n "$others" ]; then refuse 5 "other measurement machines running: $others"; fi
elif [ "$MODE" = full ]; then refuse 5 "could not list the machines (limactl list failed)"; fi
# The census's first sample, before the machine starts: a virtual machine a later sample finds and this one did not is
# new. A full run that cannot take it would be rejected at its end; it refuses now instead.
census0=$("$CENSUS" sample "$VM") || { [ "$MODE" != full ] || refuse 5 "could not take the census of the virtual machines (${census0##* failed })"; }

# --- the run. From here on, an exit before the verdict keeps the output in .rejected/<time>-interrupted.
power() { pmset -g batt | head -2 | sed 's/ (id=[0-9]*)//'; }
START_TS=$(date '+%Y-%m-%d %H:%M:%S'); START_BATT=$(power); START_VMS=$(limactl list || echo "(limactl list failed)")
mkdir -p "$STAGE"
# The census samples hold process ids: .census stays in .staging only until the verdict; its report goes to
# host-power.txt.
echo "$census0" > "$STAGE/.census"
SAMPLER="" STARTED_VM="" MEASURE=""
# end_group PID: ends the process group that the background job PID leads (started under set -m) and waits until no
# process of it is left: TERM to the whole group, CONT (a group stopped by a signal acts on TERM only once continued),
# wait for its leader, then for the rest of the group; what is still there after 5 s is killed.
end_group() {
  kill -TERM -- "-$1" 2>/dev/null || true; kill -CONT -- "-$1" 2>/dev/null || true
  wait "$1" 2>/dev/null || true
  local i=0
  while kill -0 -- "-$1" 2>/dev/null && [ $i -lt 60 ]; do
    [ $i -ne 50 ] || kill -KILL -- "-$1" 2>/dev/null || true
    sleep 0.1; i=$((i + 1))
  done
}
cleanup() {
  # the sampler and the measure step each run in a process group of its own: end all of each
  [ -z "$SAMPLER" ] || end_group "$SAMPLER"
  [ -z "$MEASURE" ] || end_group "$MEASURE"
  if [ -n "$STARTED_VM" ]; then echo "stopping VM $VM"; limactl stop "$VM" || true; fi
  if [ -e "$STAGE" ] && [ ! -e "$JOURNAL" ]; then echo "run interrupted: output kept in $(keep_rejected interrupted)" >&2; fi
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
trap 'exit 129' HUP
caffeinate -i -w $$ &
{
  echo "commit: $COMMIT"
  echo "uncommitted changes in $SOURCES run.sh ../lib/vm-census.sh ../lib/guest-quiet.sh ../lib/guest-quiet.py: ${DIRTY:-none}"
  echo "sources hash (SHA-256 of the SHA-256 list of the $SRC_FILES files git lists in $SOURCES, and run.sh): $SRC_HASH"
  echo "vm census helper (../lib/vm-census.sh, not in the sources hash): SHA-256 $(shasum -a 256 "$CENSUS" | cut -d' ' -f1)"
  echo "guest-quiet helper (../lib/guest-quiet.sh and ../lib/guest-quiet.py, not in the sources hash): $(gq_hashes)"
} > "$STAGE/source.txt"

state=$(limactl list --format '{{.Status}}' "$VM" 2>/dev/null || true)
if [ -z "$state" ]; then
  echo "creating VM $VM"
  limactl create --name="$VM" --vm-type=vz --arch=aarch64 --cpus=4 --memory=4 --disk=30 \
    --mount-none --containerd=none --tty=false template:ubuntu-24.04
  state=Stopped
fi
if [ "$state" != Running ]; then echo "starting VM $VM"; STARTED_VM=1; : > "$STAGE/.started-vm"; limactl start "$VM" --tty=false; fi

# Running machines, sampled every SAMPLE_S seconds from the machine's start to the end of the run; a listing that failed is
# a failed sample, which rejects a full run. The sampler starts once the machine runs, where the measurement starts, so
# no census sample is read while the machine's process appears. The first census sample, taken before the create and
# start, stays the baseline: a VM that appeared during the create and start and is still there at the sampler's first
# sample is new. One that both appeared and ended within that window is seen by no sample, of the census or of the
# mf-* listing. Each sample also takes a census sample, appended to .census whole once complete,
# so a sampler ended during one appends nothing. The sampler looks every second whether run.sh ($$, in the subshell
# too) still exists and ends itself when it does not, so a run.sh ended by KILL, which no trap sees, leaves no sampler
# behind.
# Appends one census sample to the file $1, whole. A helper that exits non-zero without printing its own "failed" line
# (killed, or aborted before it printed) leaves a blank or partial line that the judge would skip, joining the intervals
# either side of it; a failed line in the helper's format is appended then, so the judge counts a failed sample.
census_sample() {
  local c rc=0
  c=$("$CENSUS" sample "$VM" 2>&1) || rc=$?
  if [ "$rc" -ne 0 ] && ! grep -q '^census [^ ]* [^ ]* [^ ]* failed' <<<"$c"; then
    c+="${c:+$'\n'}census $(date +%s) $(date '+%Y-%m-%d %H:%M:%S') failed sample aborted, exit $rc"
  fi
  printf '%s\n' "$c" >> "$1"
}
# The sampler runs in a process group of its own (set -m), so that end_group ends it together with a sample in
# progress (the census helper and what it runs): killing the sampler's shell alone would leave that sample running
# until it returned. Its stdin is /dev/null and its output goes to a file, so it never reads or writes the terminal.
set -m
( while kill -0 $$ 2>/dev/null; do
    if l=$(limactl list --format '{{.Name}} {{.Status}}'); then echo "$(date '+%H:%M:%S') running: $(awk '$2 == "Running" {print $1}' <<<"$l" | paste -sd' ' -)"
    else echo "$(date '+%H:%M:%S') sample failed"; fi
    census_sample "$STAGE/.census"
    i=0; while [ $i -lt "$SAMPLE_S" ] && kill -0 $$ 2>/dev/null; do sleep 1; i=$((i + 1)); done
  done ) < /dev/null > "$STAGE/.samples" 2>&1 &
SAMPLER=$!
set +m

# Guest-quiet (../lib/README.md, "guest-quiet"): before provisioning, Ubuntu's automatic package units are masked and a
# running package job waited out; just before vm/measure.sh, the guest's package state is taken; just after it, compared.
# A guest that cannot be quieted, or is not quiet at the start, is not measured (guest-not-quiet); a state that changed
# or could not be read rejects the run, a quick one too (guest-changed). .gq-not-quiet holds the reasons of the first,
# and .gq-started marks a start snapshot taken.
GQ_ID=browser-animation-$$
as_root_in_vm() { limactl shell --workdir=/ "$VM" sudo -n "$@"; }   # standard input passed through
gq_not_quiet() { echo "the guest is not quiet, so it is not measured:"; printf '%s\n' "$1" | tee "$STAGE/.gq-not-quiet"; return 1; }
gq_quiet() { local out; out=$(gq_run quiet -- as_root_in_vm) || gq_not_quiet "$out"; }
gq_start() { local out; out=$(gq_run start "$GQ_ID" -- as_root_in_vm) || gq_not_quiet "$out" || return 1; : > "$STAGE/.gq-started"; }
set +e
# The measure step runs in the background, in a process group of its own (set -m), and run.sh waits for it: bash acts
# on a trapped INT, TERM or HUP during wait at once, and cleanup then ends the whole group. A watcher in the group ends it
# once run.sh is gone, which covers KILL. Its stdin is /dev/null, so that a step started from a terminal never stops
# to read it. TTOU is ignored in the group: from a terminal with tostop set, tee's writes to it would otherwise stop
# the whole group, as it is not the terminal's foreground group; an ignored TTOU lets the write through, and the tee
# and the limactl processes the group's subshell starts inherit it.
set -m
( trap '' TTOU
  ( while kill -0 $$ 2>/dev/null; do sleep 1; done; kill -TERM 0 ) &
  {
  limactl shell "$VM" -- bash -c "rm -rf \"\$HOME/ba/res/$MODE\"" &&
  "$HERE/vm/sync.sh" &&
  gq_quiet &&
  limactl shell "$VM" -- bash -c 'bash "$HOME/ba/vm/provision.sh"' &&
  gq_start &&
  limactl shell "$VM" -- bash -c "bash \"\$HOME/ba/vm/exec.sh\" bash vm/measure.sh $MODE $SRC_HASH"
} 2>&1 | tee "$STAGE/measure.log" ) < /dev/null &   # pipefail: the status is the step's, unless tee failed
MEASURE=$!
set +m
wait "$MEASURE"; status=$?
end_group "$MEASURE"; MEASURE=   # the watcher
gq_reasons='' gq_line="guest package state: not compared, the measurement did not start"
if [ -e "$STAGE/.gq-started" ]; then
  gq_reasons=$(gq_run end "$GQ_ID" -- as_root_in_vm) || true
  gq_line=$(gq_record "$gq_reasons")
fi
# Everything the VM produced is copied out whatever the outcome, so a rejected run can be examined.
limactl shell "$VM" -- bash -c "tar -C \"\$HOME/ba/res/$MODE\" -cf - ." | tar -C "$STAGE" -xf -
copied=$?
set -e

# Host record. The VM is paused while the host sleeps, which changes timing-dependent results.
# The sampler runs until it is ended here: one already gone took no sample since it ended, of the machines or of the
# census, and a full run is rejected (sampler-died).
sampler_alive=1; kill -0 "$SAMPLER" 2>/dev/null || sampler_alive=
end_group "$SAMPLER"; SAMPLER=
END_TS=$(date '+%Y-%m-%d %H:%M:%S'); END_VMS=$(limactl list || echo "(limactl list failed)")
end_listed=1; others_end=$(others_running) || { end_listed=; others_end=; }
census_sample "$STAGE/.census"
{
  echo "run window: $START_TS .. $END_TS"
  echo "power at start:"; echo "$START_BATT"; echo "power at end:"; power
  echo "machines at start (limactl list):"; echo "$START_VMS"; echo "machines at end (limactl list):"; echo "$END_VMS"
  echo "machines running, sampled about every $SAMPLE_S s:"; cat "$STAGE/.samples"
  "$CENSUS" report "$VM" "$STAGE/.census" || true
  echo "host Sleep entries in the window (pmset -g log):"
  pmset -g log | awk -v s="$START_TS" -v e="$END_TS" '$3 ~ /^[+-][0-9]+$/ && $4 == "Sleep" && ($1 " " $2) >= s && ($1 " " $2) <= e' | cut -c1-200
  echo "(end of list)"
  echo "$gq_line"
} > "$STAGE/host-power.txt"
{
  echo "host model: $(sysctl -n hw.model), $(sysctl -n machdep.cpu.brand_string), $(( $(sysctl -n hw.memsize) / 1073741824 )) GB memory"
  echo "host macOS: $(sw_vers -productVersion) (build $(sw_vers -buildVersion))"
  echo "lima: $(limactl --version)"
  echo "vm: $VM, vz, $(limactl list --format '{{.CPUs}} CPUs, {{.Memory}} bytes memory' "$VM")"
} > "$STAGE/host-info.txt"

reasons=()
if [ "$status" -ne 0 ]; then
  # a guest not quiet, a failed check, or any other failed step (a failed offline test among them: vm/measure.sh runs
  # them first)
  if [ -s "$STAGE/.gq-not-quiet" ]; then reasons+=(guest-not-quiet)
  elif grep -qs '^CHECK FAILED' "$STAGE/checks.txt"; then reasons+=(checks-failed); else reasons+=(step-failed); fi
fi
if [ -n "$gq_reasons" ]; then
  echo "guest-changed: the guest's package state changed during the measurement or could not be read:" >&2
  printf '%s\n' "$gq_reasons" >&2; reasons+=(guest-changed)
fi
[ "$copied" -eq 0 ] || reasons+=(copy-failed)
# Read whole, not piped into grep -q: under pipefail, grep -q leaving at its first line can kill awk with SIGPIPE while
# it writes the rest, and the failed pipeline would then drop host-slept. A file that cannot be read counts as slept.
slept=$(awk '/Sleep entries/{f=1;next} /end of list/{f=0} f' "$STAGE/host-power.txt") || slept="(host-power.txt not read)"
[ -z "$slept" ] || reasons+=(host-slept)
if [ "$MODE" = full ]; then
  seen=$(awk -v me="$VM" '{for (i = 3; i <= NF; i++) if ($i ~ /^mf-/ && $i != me) print $i}' "$STAGE/.samples" | sort -u | paste -sd' ' -)
  [ -z "$seen$others_end" ] || reasons+=(not-alone)
  ! grep -q ' sample failed$' "$STAGE/.samples" && [ -n "$end_listed" ] || reasons+=(sample-failed)
  [ -n "$sampler_alive" ] || reasons+=(sampler-died)
  # the census: new-vm, other-vm-cpu, census-failed
  for r in $("$CENSUS" reasons "$VM" "$STAGE/.census" || echo census-failed); do reasons+=("$r"); done
  # sample-gap: from the sampler's first census sample to the end one, no two samples more than GAP_S apart, or a
  # virtual machine could start, load the host and end between two samples, unseen. The first sample, the baseline,
  # is left out: the machine's create and start, which can take minutes, lie between it and the sampler's first.
  gap=$(awk -v max="$GAP_S" '$1 == "census" && $2 ~ /^[0-9]+(\.[0-9]+)?$/ {
      n++; if (n > 2 && $2 - t > max) { printf "%.1f s between the census samples of %s and %s", $2 - t, w, $4; exit }
      t = $2; w = $4 }' "$STAGE/.census") || gap="(.census not read)"
  [ -z "$gap" ] || { echo "sample-gap: $gap, over $GAP_S s" >&2; reasons+=(sample-gap); }
fi
rm -f "$STAGE/.samples" "$STAGE/.census" "$STAGE/.started-vm" "$STAGE/.gq-not-quiet" "$STAGE/.gq-started"
# Leaks: results are committed, and must not name the host's user, machine or place, or a home directory (the VM's home
# is /home/<host user>.guest). Every staged file but a PNG image is searched, as text, for fixed strings: 1 the host
# user name, 2 the host's LocalHostName, 3 "/Users/", 4 "/home/", 5 the host's time zone name (readlink /etc/localtime,
# after zoneinfo/) and its city on its own, also with spaces for underscores; 1, 2 and 5 ignoring case. A zone that
# names no place (no "/", or under Etc/, such as UTC) gives no pattern 5: the outputs say UTC on purpose. A hit rejects
# the run (leak) and is listed by file and pattern number only, never by the text it matched. A pattern that cannot be
# read, a file list that cannot be made, or a search that fails, rejects it as leak-check-failed: a check that did not
# run shows nothing.
# Files are searched as text (grep -a): grep -I takes a file holding a NUL for binary and skips it, so text in it would
# go unsearched. They are searched byte by byte (LC_ALL=C): in a UTF-8 locale grep finds no match on a line after a
# byte that is not valid UTF-8. Every pattern is ASCII, and under C, -i ignores ASCII case. PNG images, known by their 8-byte signature rather than their name, are not searched: they are the
# screenshots, the output's only binary files, and their compressed pixels could spell a short pattern by chance.
leak_found='' leak_failed='' leak_hits='' pats=() scan=()
if files=$(cd "$STAGE" && find . -type f); then
  while IFS= read -r f; do
    [ -z "$f" ] || [ "$(head -c 8 "$STAGE/$f" | od -An -tx1 | tr -d ' \n')" = 89504e470d0a1a0a ] || scan+=("$f")
  done <<<"$files"
else
  echo "leak check: the output's files could not be listed" >&2; leak_failed=1
fi
leak_add() { if [ -n "$2" ]; then pats+=("$1 $2"); else echo "leak check: pattern $1 could not be read" >&2; leak_failed=1; fi; }
leak_add 1 "$(id -un 2>/dev/null)"
leak_add 2 "$(scutil --get LocalHostName 2>/dev/null)"
leak_add 3 /Users/
leak_add 4 /home/
zone=$(readlink /etc/localtime 2>/dev/null) && zone=${zone#*zoneinfo/} || zone=''
case "$zone" in
  '') leak_add 5 '' ;;                    # unreadable
  Etc/*) ;;                               # no place
  */*) city=${zone##*/}; leak_add 5 "$zone"; leak_add 5 "$city"; [ "${city//_/ }" = "$city" ] || leak_add 5 "${city//_/ }" ;;
  *) ;;                                   # UTC, GMT: no place
esac
for e in "${pats[@]}"; do
  [ ${#scan[@]} -gt 0 ] || break   # no file to search (grep given none would read its stdin)
  n=${e%% *} p=${e#* }
  case $n in 3|4) opt=-alF ;; *) opt=-aliF ;; esac
  r=0; hits=$(cd "$STAGE" && LC_ALL=C grep "$opt" -e "$p" -- "${scan[@]}") || r=$?
  if [ "$r" -gt 1 ]; then echo "leak check: the search for pattern $n failed" >&2; leak_failed=1; continue; fi
  while IFS= read -r f; do [ -z "$f" ] || leak_hits+="leak: ${f#./} holds pattern $n"$'\n'; done <<<"$hits"
done
# one line per file and pattern: the zone name and its city may both hit one file
if [ -n "$leak_hits" ]; then sort -u <<<"${leak_hits%$'\n'}" >&2; leak_found=1; fi
[ -z "$leak_found" ] || reasons+=(leak)
[ -z "$leak_failed" ] || reasons+=(leak-check-failed)
# An acceptance or replacement started by someone else during this run: this run is not accepted over it.
[ ! -e "$JOURNAL" ] && [ ! -e "$OLD" ] || reasons+=(replacement-in-progress)
if [ ${#reasons[@]} -gt 0 ]; then
  reason=$(IFS=+; echo "${reasons[*]}")
  echo "RUN REJECTED ($reason): output kept in $(keep_rejected "$reason"); $HERE/$DEST is unchanged" >&2
  exit 3
fi
# A journal that cannot be written: the acceptance has not begun, the destination is untouched, and the output is kept
# as a rejected run.
if ! { echo "$DEST" > "$JOURNAL.tmp" && mv "$JOURNAL.tmp" "$JOURNAL"; }; then
  rm -f "$JOURNAL.tmp"
  echo "RUN NOT ACCEPTED (journal-failed): the acceptance journal could not be written; output kept in $(keep_rejected journal-failed); $HERE/$DEST is unchanged" >&2
  exit 6
fi
finish_accept || { echo "the acceptance did not finish; nothing was deleted; run again to finish it" >&2; exit 6; }
echo "results in $HERE/$DEST"
cat "$HERE/$DEST/table.md" "$HERE/$DEST/checks.txt"
