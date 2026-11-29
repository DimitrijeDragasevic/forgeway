#!/usr/bin/env bash
# Browser determinism measurement. Usage: run.sh [--quick | --repeat]
#   --quick   5 runs per page per mode, output in .quick-results/ (git-ignored)
#   (none)    the full run: 100 runs per page per mode, output in results/ (committed)
#   --repeat  a second full run of the same sources that replays the recordings of results/har/ and records none of
#             its own, compared with results/: output in results/repeat/
# A run is accepted only when every step and every check passed, the host did not sleep during it, and its output
# names no host user, host or home directory, and not the host's time zone or its city when the zone names a place
# (the leak check, which must itself run); a full run or
# a repeat also only when no other mf-* machine was Running at its start, in any sample taken about every 30 s, or at
# its end, and when every one of those listings succeeded. Any run is accepted only when Ubuntu's automatic package
# units were masked before provisioning and the guest's package state was the same at the measurement's end as at its
# start (../lib/guest-quiet.sh). Only an accepted run replaces the destination; any other
# run is kept in .rejected/<time>-<reason>/ (git-ignored) and run.sh exits 3. Refused starts print why and exit 2
# (usage, sources), 4 (power), 5 (not alone, or the machines could not be listed) or 6 (state left by an interrupted
# run, or an acceptance that could not begin or finish). An interrupted run exits 130 (INT), 143 (TERM) or 129 (HUP) at
# once, even during the measure step, which it ends; nothing run.sh starts outlives it, and its machine sampler and
# measure step end themselves when run.sh is gone, also after KILL. A KILL leaves .staging and, if the run started it,
# the machine Running; the next call refuses and says so. Started from a terminal with tostop set, the run is not
# stopped by its own output. Keeps the host from idle sleep while it runs (caffeinate). Creates the Lima VM
# mf-browser-determinism if missing, reuses it otherwise, and stops again a VM it had to start. Nothing is installed on
# the host.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
VM=mf-browser-determinism
REPEAT=
case "${1:-}" in
  --quick)  MODE=quick; DEST=.quick-results ;;
  "")       MODE=full;  DEST=results ;;
  --repeat) MODE=full;  DEST=results/repeat; REPEAT=1 ;;
  *) echo "usage: run.sh [--quick | --repeat]" >&2; exit 2 ;;
esac
STAGE="$HERE/.staging" OLD="$HERE/.replaced" JOURNAL="$HERE/.accepting"
SOURCES="site harness test vm"   # vm/sync.sh sends the files git lists under these (vm/sync.sh --list)
# shellcheck source=../lib/guest-quiet.sh
. "$HERE/../lib/guest-quiet.sh"  # Ubuntu's automatic package jobs kept out of the measurement (../lib/README.md)
refuse() { local code=$1; shift; echo "not starting: $*" >&2; exit "$code"; }

# Test only: BD_TEST_SAMPLE_S shortens the machine-sampling interval so test/run-sim.sh can place a sample inside a
# run. It is honoured only under that test's stand-in limactl; with any other limactl the run refuses to start, so the
# variable left in an environment cannot change a real run.
SAMPLE_S=30
if [ -n "${BD_TEST_SAMPLE_S:-}" ]; then
  [ "$(limactl --version 2>/dev/null || true)" = "limactl stand-in for test/run-sim.sh" ] ||
    refuse 2 "BD_TEST_SAMPLE_S is set but limactl is not the stand-in of test/run-sim.sh; unset it"
  [[ "$BD_TEST_SAMPLE_S" =~ ^[1-9][0-9]*$ ]] || refuse 2 "BD_TEST_SAMPLE_S must be a whole number of seconds"
  SAMPLE_S=$BD_TEST_SAMPLE_S
fi

# Acceptance. JOURNAL names the destination (written to a temporary name and renamed, so it is never half written);
# then the destination is moved to .replaced, .staging moved in, and .replaced deleted. Each step is skipped once done,
# so calling this again finishes an interrupted acceptance, and .replaced is deleted only after the accepted output has
# reached the destination. A step that fails stops the acceptance (return 1) with everything still in place.
finish_accept() {
  local name; name=$(cat "$JOURNAL") || return 1
  case "$name" in results|results/repeat|.quick-results) ;; *) echo "cannot finish the acceptance: $JOURNAL names \"$name\", not a destination" >&2; return 1 ;; esac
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
# guest-quiet helper (../lib/guest-quiet.sh and .py) runs in the guest in every run but is not sent by vm/sync.sh: it
# is not in the hash, but a full run needs it committed too, and source.txt records its own hashes.
COMMIT=$(git -C "$HERE" rev-parse HEAD)
DIRTY=$(cd "$HERE" && git status --porcelain -- $SOURCES run.sh ../lib/guest-quiet.sh ../lib/guest-quiet.py)
SRC_LIST=$("$HERE/vm/sync.sh" --list; echo run.sh)
SRC_HASH=$(cd "$HERE" && tr '\n' '\0' <<<"$SRC_LIST" | xargs -0 shasum -a 256 | shasum -a 256 | cut -d' ' -f1)
SRC_FILES=$(wc -l <<<"$SRC_LIST" | tr -d ' ')
if [ "$MODE" = full ] && [ -n "$DIRTY" ]; then refuse 2 "a full run needs committed sources; uncommitted changes:
$DIRTY"; fi
if [ -n "$REPEAT" ]; then
  [ -f "$HERE/results/summary.json" ] || refuse 2 "a repeat needs an accepted full run in results/"
  [ -f "$HERE/results/har/recordings.json" ] || refuse 2 "a repeat replays the recordings of the full run, and results/har/recordings.json is missing"
  [ -f "$HERE/results/har-hash.json" ] || refuse 2 "a repeat checks the recordings against the full run's record of them, and results/har-hash.json is missing"
  [ -f "$HERE/results/tryout.json" ] || refuse 2 "a repeat compares its left-out cells with the full run's, and results/tryout.json is missing"
  first_hash=$(sed -n 's/^sources hash[^:]*: //p' "$HERE/results/source.txt" 2>/dev/null)
  [ "$first_hash" = "$SRC_HASH" ] || refuse 2 "the sources differ from those of the full run in results/ (${first_hash:-no hash} against $SRC_HASH); a repeat runs the same sources"
fi

# --- power
batt=$(pmset -g batt)
if grep -q "'Battery Power'" <<<"$batt"; then
  pct=$(grep -Eo '[0-9]+%' <<<"$batt" | head -1 | tr -d %)  # pipe-ok: one match at most, so grep writes once and finishes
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

# --- the run. From here on, an exit before the verdict keeps the output in .rejected/<time>-interrupted.
power() { pmset -g batt | head -2 | sed 's/ (id=[0-9]*)//'; }  # pipe-ok: pmset prints two lines, head -2 reads them all
START_TS=$(date '+%Y-%m-%d %H:%M:%S'); START_BATT=$(power); START_VMS=$(limactl list || echo "(limactl list failed)")
mkdir -p "$STAGE"
SAMPLER='' STARTED_VM='' MEASURE=''
cleanup() {
  [ -z "$SAMPLER" ] || kill "$SAMPLER" 2>/dev/null || true
  # the measure step runs in a process group of its own: end all of it, and wait until it has ended
  # (CONT: a group stopped by a signal acts on TERM only once continued)
  if [ -n "$MEASURE" ]; then kill -TERM -- "-$MEASURE" 2>/dev/null || true; kill -CONT -- "-$MEASURE" 2>/dev/null || true; wait "$MEASURE" 2>/dev/null || true; fi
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
  echo "uncommitted changes in $SOURCES run.sh ../lib/guest-quiet.sh ../lib/guest-quiet.py: ${DIRTY:-none}"
  echo "sources hash (SHA-256 of the SHA-256 list of the $SRC_FILES files git lists in $SOURCES, and run.sh): $SRC_HASH"
  echo "guest-quiet helper (../lib/guest-quiet.sh and ../lib/guest-quiet.py, not in the sources hash): $(gq_hashes)"
} > "$STAGE/source.txt"
# Running machines, sampled every SAMPLE_S seconds from here to the end of the run; a listing that failed is a failed
# sample, which rejects a full run. The sampler looks every second whether run.sh ($$, in the subshell too) still
# exists and ends itself when it does not, so a run.sh ended by KILL, which no trap sees, leaves no sampler behind.
( while kill -0 $$ 2>/dev/null; do
    if l=$(limactl list --format '{{.Name}} {{.Status}}'); then echo "$(date '+%H:%M:%S') running: $(awk '$2 == "Running" {print $1}' <<<"$l" | paste -sd' ' -)"
    else echo "$(date '+%H:%M:%S') sample failed"; fi
    i=0; while [ $i -lt "$SAMPLE_S" ] && kill -0 $$ 2>/dev/null; do sleep 1; i=$((i + 1)); done
  done ) > "$STAGE/.samples" 2>&1 &
SAMPLER=$!

state=$(limactl list --format '{{.Status}}' "$VM" 2>/dev/null || true)
if [ -z "$state" ]; then
  echo "creating VM $VM"
  limactl create --name="$VM" --vm-type=vz --arch=aarch64 --cpus=4 --memory=4 --disk=30 \
    --mount-none --containerd=none --tty=false template:ubuntu-24.04
  state=Stopped
fi
if [ "$state" != Running ]; then echo "starting VM $VM"; STARTED_VM=1; : > "$STAGE/.started-vm"; limactl start "$VM" --tty=false; fi

# Guest-quiet (../lib/README.md, "guest-quiet"): before provisioning, Ubuntu's automatic package units are masked and a
# running package job waited out; just before the measurement (vm/measure.sh, and in a repeat the copy of the first
# run's recordings), the guest's package state is taken; just after the measure step, compared. A guest that cannot be
# quieted, or is not quiet at the start, is not measured (guest-not-quiet); a state that changed or could not be read
# rejects the run, a quick one too (guest-changed). .gq-not-quiet holds the reasons of the first, and .gq-started marks
# a start snapshot taken.
GQ_ID=browser-determinism-$$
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
  limactl shell "$VM" -- bash -c "rm -rf \"\$HOME/bd/res/$MODE\"" &&
  "$HERE/vm/sync.sh" &&
  gq_quiet &&
  limactl shell "$VM" -- bash -c 'bash "$HOME/bd/vm/provision.sh"' &&
  gq_start &&
  if [ -n "$REPEAT" ]; then
    # the first run's summary, recordings, record of the recordings' hashes and tryout; measure.sh checks the recordings
    # against that record, replays them instead of recording its own, and stops if its left-out cells differ
    COPYFILE_DISABLE=1 tar --no-xattrs --no-mac-metadata -C "$HERE/results" -cf - summary.json har har-hash.json tryout.json |
      limactl shell "$VM" -- bash -c 'rm -rf "$HOME/bd/first" && mkdir -p "$HOME/bd/first" && tar -C "$HOME/bd/first" -xf -' &&
    limactl shell "$VM" -- bash -c "bash \"\$HOME/bd/vm/exec.sh\" bash vm/measure.sh $MODE first/har" &&
    limactl shell "$VM" -- bash -c "bash \"\$HOME/bd/vm/exec.sh\" node harness/compare.js --first first --repeat res/$MODE --out res/$MODE/comparison.md"
  else
    limactl shell "$VM" -- bash -c "bash \"\$HOME/bd/vm/exec.sh\" bash vm/measure.sh $MODE"
  fi
} 2>&1 | tee "$STAGE/measure.log" ) < /dev/null &   # pipefail: the status is the step's, unless tee failed
MEASURE=$!
set +m
wait "$MEASURE"; status=$?
kill -TERM -- "-$MEASURE" 2>/dev/null; MEASURE=   # the watcher
gq_reasons='' gq_line="guest package state: not compared, the measurement did not start"
if [ -e "$STAGE/.gq-started" ]; then
  gq_reasons=$(gq_run end "$GQ_ID" -- as_root_in_vm) || true
  gq_line=$(gq_record "$gq_reasons")
fi
# Everything the VM produced is copied out whatever the outcome, so a rejected run can be examined.
limactl shell "$VM" -- bash -c "tar -C \"\$HOME/bd/res/$MODE\" -cf - ." | tar -C "$STAGE" -xf -
copied=$?
# The guest's time zone, never by its name, which would place the host: the guest's UTC offset, and whether its zone
# (/etc/timezone, or /etc/localtime after zoneinfo/) is the host's (/etc/localtime after zoneinfo/). Every browser
# context sets UTC (harness/lib.js), so the zone takes no part in what is measured.
host_zone=$(readlink /etc/localtime 2>/dev/null) && host_zone=${host_zone#*zoneinfo/} || host_zone=''
guest_tz=$(limactl shell "$VM" -- sh -c 'date +%z; cat /etc/timezone 2>/dev/null || readlink /etc/localtime' 2>/dev/null) || guest_tz=''
guest_offset=$(sed -n 1p <<<"$guest_tz"); guest_zone=$(sed -n 2p <<<"$guest_tz"); guest_zone=${guest_zone#*zoneinfo/}
[[ $guest_offset =~ ^[+-][0-9]{4}$ ]] || guest_offset="not read"
if [ -z "$host_zone" ] || [ -z "$guest_zone" ]; then zone_vs_host="not read"
elif [ "$host_zone" = "$guest_zone" ]; then zone_vs_host=same; else zone_vs_host=different; fi
echo "guest UTC offset: $guest_offset; guest time zone against the host's: $zone_vs_host (every browser context sets UTC)" >> "$STAGE/versions.txt"
set -e

# Host record. The VM is paused while the host sleeps, which changes timing-dependent results.
kill "$SAMPLER" 2>/dev/null || true; SAMPLER=
END_TS=$(date '+%Y-%m-%d %H:%M:%S'); END_VMS=$(limactl list || echo "(limactl list failed)")
end_listed=1; others_end=$(others_running) || { end_listed=; others_end=; }
{
  echo "run window: $START_TS .. $END_TS"
  echo "power at start:"; echo "$START_BATT"; echo "power at end:"; power
  echo "machines at start (limactl list):"; echo "$START_VMS"; echo "machines at end (limactl list):"; echo "$END_VMS"
  echo "machines running, sampled about every $SAMPLE_S s:"; cat "$STAGE/.samples"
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
  # a guest not quiet, the tryout's stop (vm/measure.sh writes tryout-stopped.txt with its reason), a failed check, or
  # any other failed step
  if [ -s "$STAGE/.gq-not-quiet" ]; then reasons+=(guest-not-quiet)
  elif [ -e "$STAGE/tryout-stopped.txt" ]; then reasons+=(tryout-stopped)
  elif grep -qs '^CHECK FAILED' "$STAGE/checks.txt" "$STAGE/controls-checks.txt"; then reasons+=(checks-failed); else reasons+=(step-failed); fi
fi
if [ -n "$gq_reasons" ]; then
  echo "guest-changed: the guest's package state changed during the measurement or could not be read:" >&2
  printf '%s\n' "$gq_reasons" >&2; reasons+=(guest-changed)
fi
[ "$copied" -eq 0 ] || reasons+=(copy-failed)
# the awk's own status counts: a failed awk is no sleep entry
slept_lines=$(awk '/Sleep entries/{f=1;next} /end of list/{f=0} f' "$STAGE/host-power.txt") && grep -q . <<<"$slept_lines" && reasons+=(host-slept)
if [ "$MODE" = full ]; then
  seen=$(awk -v me="$VM" '{for (i = 3; i <= NF; i++) if ($i ~ /^mf-/ && $i != me) print $i}' "$STAGE/.samples" | sort -u | paste -sd' ' -)
  [ -z "$seen$others_end" ] || reasons+=(not-alone)
  ! grep -q ' sample failed$' "$STAGE/.samples" && [ -n "$end_listed" ] || reasons+=(sample-failed)
fi
rm -f "$STAGE/.samples" "$STAGE/.started-vm" "$STAGE/.gq-not-quiet" "$STAGE/.gq-started"
# Leaks: results are committed, and must not name the host's user, machine or place, or a home directory (the VM's home
# is /home/<host user>.guest). Every staged file but a PNG image is searched, as text, for fixed strings: 1 the host
# user name, 2 the host's LocalHostName, 3 "/Users/", 4 "/home/", 5 the host's time zone name (readlink /etc/localtime,
# after zoneinfo/) and its city on its own, also with spaces for underscores; 1, 2 and 5 ignoring case. A zone that
# names no place (no "/", or under Etc/, such as UTC) gives no pattern 5: the outputs say UTC on purpose. A hit rejects
# the run (leak) and is listed by file and pattern number only, never by the text it matched. A pattern that cannot be
# read, a file list that cannot be made, or a search that fails, rejects it as leak-check-failed: a check that did not
# run shows nothing.
# Nothing here is compressed (no step writes a .gz or other archive), so every file is searched as written. The HAR
# recordings hold two response bodies in base64, the site's own bg.png and inter-400.woff2 from site/ (binary, as the
# screenshots are): they are searched as the text they are stored as, not decoded.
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
