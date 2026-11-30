#!/usr/bin/env bash
# The real-app measurement. Stage A: restore an application's database, start the
# application with no route out of the VM, and time a scripted logged-in session.
# Stage B: copies of that running application, its server and its database, each timed
# to the signed-in page. Stage C: record that session at the boundary and replay it
# against a fresh copy and against the recording alone. Stage D: the session's pages
# under each browser mode.
#
#   ./run.sh [--stage a|b|c|d] [--quick] [--servers LIST] [--boot-diag | --restore-diag] [--profile DIR]
#
# --stage picks the stage (default a); stage A runs in the VM mf-real-app, stage B in
# mf-real-app-b, stages C and D in mf-real-app-cd. --profile names a profile directory
# (default: sample/profile, the sample application in this directory). --quick makes two
# of every loop a full run repeats; without it, stage B repeats every timing 5 times and
# runs 20 pairs of its sameness check. --servers, for a quick run of stage B only, limits
# it to the server methods listed (comma-separated from cold, criu, fc, fc_both), so that
# a quick run can be split in two steps; a full run always makes every pair.
# --boot-diag, for stage B only and without --servers, makes the run a quick run of
# stage B's boot diagnostic in place of its measurement (README.md, Stage B's boot
# diagnostic); an accepted one stays in its private folder, never in results/.
# --restore-diag does the same for stage B's restore diagnostic (README.md, Stage B's
# restore diagnostic). The restore diagnostic and every stage B run with fc or fc_both
# but the boot diagnostic need the uffd handler uffd/build.sh built at MF_UFFD_HANDLER;
# the handler is refused unless its sha256 is the one uffd/handler.sha256 records. See
# README.md.
#
# Each run has an id and a private folder: <notes_dir>/<run id> for a profile that
# names one (required outside this directory; for stages C and D, outside the
# repository), .runs/<run id> (git-ignored) for the sample. Everything the run produces
# stays there; recordings, screenshots and page dumps of stages C and D stay in the VM
# and are removed by its scrub. An accepted full run is copied to
# results/<profile name>/full (stage A) or results/<profile name>/stage-<b|c|d>/full; an
# accepted quick run of the sample to the same place under quick, which git ignores.
# Only fixed messages and numbers reach the terminal.
#
# Environment: MF_RUN_NAME names the run (default: date, time and process id); MF_FAULT,
# for tests/faults.sh only (sample only; the run is never accepted): route_open leaves the
# route open; in stage B, copy_left leaves a copy running, copy_route_open gives a copy
# a route, microvm_left leaves a copy's microVM running and copy_db_stopped stops a
# copy's own database server before its write; MF_CLEANUP_LIMIT, the seconds after which a command of the cleanup is
# ended (default 300); MF_S1_REPO, for tests/fullrun.sh only, the repository stage B
# reads slice 1's code from (default: this one).
set -euo pipefail

SLICE=$(cd "$(dirname "$0")" && pwd -P)
REPO=$(git -C "$SLICE" rev-parse --show-toplevel)
# shellcheck source=lib.sh
. "$SLICE/lib.sh"
# The guest's package state from the stage's start to its end, beside guest/aptquiet.py's
# guard (README.md, "Ubuntu's own upgrades").
# shellcheck source=../lib/guest-quiet.sh
. "$SLICE/../lib/guest-quiet.sh"
MODE=full
STAGE=a
PROFILE=$SLICE/sample/profile
SERVERS=''
BOOT_DIAG=''
RESTORE_DIAG=''
USAGE="usage: $0 [--stage a|b|c|d] [--quick] [--servers LIST] [--boot-diag | --restore-diag] [--profile DIR]"

while (($#)); do
  case $1 in
    --quick) MODE=quick ;;
    --profile) PROFILE=${2:?--profile needs a directory}; shift ;;
    --stage) STAGE=${2:?--stage needs a, b, c or d}; shift ;;
    --servers) SERVERS=${2:?--servers needs a list}; shift ;;
    --boot-diag) BOOT_DIAG=1 ;;
    --restore-diag) RESTORE_DIAG=1 ;;
    *) echo "$USAGE" >&2; exit 2 ;;
  esac
  shift
done
case $STAGE in
  a) VM=mf-real-app DATA_DISK=mf-real-app-data ;;
  b) VM=mf-real-app-b DATA_DISK=mf-real-app-b-data ;;
  c|d) VM=mf-real-app-cd DATA_DISK=mf-real-app-cd-data ;;
  *) echo "$USAGE" >&2; exit 2 ;;
esac
STAGE_UC=$(tr '[:lower:]' '[:upper:]' <<<"$STAGE")
PROFILE=$(cd "$PROFILE" && pwd -P)
# Stage B's database methods are slice 1's code (measurements/database-fork/guest), read
# from this commit; a copy whose files do not have this hash is refused.
S1_COMMIT=ab724ebcb928eade56d0dc796dfd79fd0a22a417
S1_SHA=82cdc85348c2bafca1d97e9dd74a8f5bff91df00cc0bfdc9c678caca31dfffc5

say() { echo "[run] $*"; }
die() { echo "[run] $*" >&2; exit 1; }

# A full run's results cover every pair, so only a quick run of stage B is split.
if [[ -n $SERVERS ]]; then
  [[ $STAGE == b && $MODE == quick ]] || die "--servers is for a quick run of stage B only"
  [[ $SERVERS =~ ^(cold|criu|fc|fc_both)(,(cold|criu|fc|fc_both))*$ ]] \
    || die "--servers lists cold, criu, fc or fc_both, separated by commas"
fi
# The boot diagnostic is never a measured run: always quick, always every microVM arm.
if [[ -n $BOOT_DIAG ]]; then
  [[ $STAGE == b && -z $SERVERS ]] || die "--boot-diag is for stage B only, without --servers"
  [[ -z $RESTORE_DIAG ]] || die "--boot-diag and --restore-diag do not run together"
  MODE=quick
fi
UFFD=''
if [[ -n $RESTORE_DIAG ]]; then
  [[ $STAGE == b && -z $SERVERS ]] || die "--restore-diag is for stage B only, without --servers"
  MODE=quick
  UFFD=${MF_UFFD_HANDLER:-}
  [[ -n $UFFD && -f $UFFD ]] || die "--restore-diag needs MF_UFFD_HANDLER, the handler uffd/build.sh built"
elif [[ $STAGE == b && -z $BOOT_DIAG && ( -z $SERVERS || ,$SERVERS, == *,fc,* || ,$SERVERS, == *,fc_both,* ) ]]; then
  # The measured microVM copies restore by Uffd, each with a handler of its own.
  UFFD=${MF_UFFD_HANDLER:-}
  [[ -n $UFFD && -f $UFFD ]] || die "stage B's fc and fc_both need MF_UFFD_HANDLER, the handler uffd/build.sh built"
fi
if [[ -n $UFFD ]]; then
  [[ $(shasum -a 256 "$UFFD" | cut -c1-64) == $(cut -c1-64 "$SLICE/uffd/handler.sha256") ]] \
    || die "the uffd handler's sha256 is not the one uffd/handler.sha256 records"
fi

# Keep the Mac from idle-sleeping while the run lasts; a sleep pauses the VM.
if [[ -z ${MF_CAFFEINATED:-} ]]; then
  again=(--stage "$STAGE" --profile "$PROFILE")
  [[ $MODE != quick ]] || again+=(--quick)
  [[ -z $SERVERS ]] || again+=(--servers "$SERVERS")
  [[ -z $BOOT_DIAG ]] || again+=(--boot-diag)
  [[ -z $RESTORE_DIAG ]] || again+=(--restore-diag)
  MF_CAFFEINATED=1 exec caffeinate -i "$0" "${again[@]}"
fi

command -v limactl >/dev/null || die "limactl not found"
command -v jq >/dev/null || die "jq not found"
POWER_START=$(power_state)
[[ $POWER_START == ac ]] || die "refusing to run: not on AC power"
LOAD_START=$(host_load)
# Stage B's VM gets 12 GiB. A full run's worst case in it is about 13.1 GiB; its real peak
# has not been measured yet (README.md, Stage B's sizes). vz does not hand
# a guest's pages back to the host, so a full run starts only with 14 GB of the host's
# memory free or inactive. A quick run may count speculative pages (clean read-ahead,
# reclaimed first) toward the 14 GB, with 12 GB of it free or inactive (README.md, Stage
# B's sizes). host.txt records the three values and the floor.
VM_MEM=''
if [[ $STAGE == b ]]; then
  VM_MEM=12GiB
  read -r MEM_FREE MEM_INACTIVE MEM_SPEC <<<"$(host_memory_bytes)" || true
  [[ ${MEM_FREE:-} =~ ^[0-9]+$ && ${MEM_INACTIVE:-} =~ ^[0-9]+$ && ${MEM_SPEC:-} =~ ^[0-9]+$ ]] \
    || die "refusing to run stage B: the host's free memory could not be read"
  HOST_FREE=$((MEM_FREE + MEM_INACTIVE))
  if [[ $MODE == quick ]]; then
    HOST_FLOOR="14000 MB free, inactive or speculative, 12000 MB of it free or inactive"
    ((HOST_FREE + MEM_SPEC >= 14000000000 && HOST_FREE >= 12000000000)) \
      || die "refusing to run stage B: $((HOST_FREE / 1000000)) MB of the host's memory free or inactive and $((MEM_SPEC / 1000000)) MB speculative, under $HOST_FLOOR"
  else
    HOST_FLOOR="14000 MB free or inactive"
    ((HOST_FREE >= 14000000000)) \
      || die "refusing to run stage B: $((HOST_FREE / 1000000)) MB of the host's memory free or inactive, under 14000 MB"
  fi
fi

pj() { jq -r "$1" "$PROFILE/profile.json"; }
NAME=$(pj .name)
[[ $NAME =~ ^[a-z0-9-]+$ ]] || die "the profile name must be lower-case letters, digits and dashes"
SOURCE=$(pj .source); [[ $SOURCE == /* ]] || SOURCE=$PROFILE/$SOURCE
DUMP=$(pj '.dump // empty'); [[ -z $DUMP || $DUMP == /* ]] || DUMP=$PROFILE/$DUMP
NOTES=$(pj '.notes_dir // empty'); [[ -z $NOTES || $NOTES == /* ]] || NOTES=$PROFILE/$NOTES
[[ -e $SOURCE ]] || die "the profile's source does not exist"
SOURCE=$(cd "$(dirname "$SOURCE")" && pwd -P)/$(basename "$SOURCE")
[[ -z $DUMP || -f $DUMP ]] || die "the profile's dump does not exist"
[[ -n $DUMP || -n $(pj '.dump_sql // empty') ]] || die "the profile names neither dump nor dump_sql"
[[ -n $NOTES || $PROFILE == "$SLICE"/* ]] || die "a profile outside this directory must name notes_dir"
if [[ ($STAGE == c || $STAGE == d) && -n $NOTES ]]; then
  # The folder's physical path, from its nearest existing parent: nothing is made
  # before the refusal.
  have=$NOTES rest=''
  while [[ ! -d $have ]]; do rest=/$(basename "$have")$rest; have=$(dirname "$have"); done
  [[ $(cd "$have" && pwd -P)$rest/ != "$REPO"/* ]] || die "for stages C and D, notes_dir must be outside the repository"
  mkdir -p "$NOTES"
fi

FAULT=${MF_FAULT:-}
if [[ -n $FAULT ]]; then
  [[ $FAULT == route_open || ($STAGE == b && $FAULT =~ ^(copy_left|copy_route_open|microvm_left|copy_db_stopped)$) ]] \
    || die "unknown fault"
  [[ $NAME == sample ]] || die "faults run with the sample only"
  [[ -z $BOOT_DIAG && -z $RESTORE_DIAG ]] || die "faults do not run with --boot-diag or --restore-diag"
fi
RUN_NAME=${MF_RUN_NAME:-$(date '+%Y%m%d-%H%M%S')-$$}
[[ $RUN_NAME =~ ^[0-9a-z-]+$ ]] || die "the run id must be lower-case letters, digits and dashes"
CLEANUP_LIMIT=${MF_CLEANUP_LIMIT:-300}
[[ $CLEANUP_LIMIT =~ ^[1-9][0-9]*$ ]] || die "MF_CLEANUP_LIMIT must be a number of seconds"

# Every stage counts the shared guest-quiet helper it runs with the slice's files, stages C
# and D also the other slices' tools they copy, and stage B the census helper it runs.
dirty() {
  case $STAGE in
    c | d) echo $(($(slice_dirty) + $(gq_files_dirty) + $(tools_dirty))) ;;
    b) echo $(($(slice_dirty) + $(gq_files_dirty) + $(helper_dirty))) ;;
    *) echo $(($(slice_dirty) + $(gq_files_dirty))) ;;
  esac
}
DIRTY_START=$(dirty)
if [[ $MODE != quick && $DIRTY_START != 0 ]]; then
  [[ $STAGE != b ]] || die "refusing a full run: the slice, ../lib/vm-census.sh, ../lib/guest-quiet.sh or ../lib/guest-quiet.py has uncommitted changes"
  die "refusing a full run: the slice, ../lib/guest-quiet.sh or ../lib/guest-quiet.py has uncommitted changes"
fi

if [[ -n $NOTES ]]; then PRIV=$NOTES/$RUN_NAME; else PRIV=$SLICE/.runs/$RUN_NAME; fi
[[ ! -e $PRIV ]] || die "the run's private folder exists already"
mkdir -p "$PRIV"; chmod 700 "$PRIV"
OUT=$PRIV/out
mkdir "$OUT"
say "profile $NAME, $MODE run $RUN_NAME"
SCRUB=(python3 -I /opt/mf/mf.py scrub)
if [[ $STAGE == b ]]; then
  SCRUB=(python3 -I /opt/mf/stage_b.py scrub)
  S1=$PRIV/s1
  mkdir "$S1"
  git -C "${MF_S1_REPO:-$REPO}" archive "$S1_COMMIT" measurements/database-fork/guest 2>>"$PRIV/git.log" \
    | tar -C "$S1" -xf - 2>>"$PRIV/git.log" || die "slice 1's code could not be read from its commit"
  S1=$S1/measurements/database-fork/guest
  [[ $(tree_hash "$S1") == "$S1_SHA" ]] || die "refusing to run: slice 1's code does not have the recorded hash"
  NEON_KEY=$(neon_key "$S1")
fi

# limited SECONDS COMMAND...: runs COMMAND in a process group of its own, with no input,
# and kills that group after SECONDS. The cleanup ignores INT and TERM, and so do its
# commands; this limit is what ends a hung one.
limited() {
  perl -e '
    my $t = shift;
    defined(my $pid = fork) or exit 127;
    if (!$pid) { setpgrp(0, 0); exec { $ARGV[0] } @ARGV; exit 127 }
    $SIG{ALRM} = sub { kill "KILL", -$pid };
    alarm $t;
    1 while waitpid($pid, 0) == -1 && $!{EINTR};
    exit($? & 127 ? 128 + ($? & 127) : $? >> 8);' "$@" </dev/null
}
# end_group PID: ends the process group that PID leads (the sampler's), with the sample in
# progress and whatever that sample runs, and waits until no process of it is left: a
# kill of PID alone would leave the sample's commands running past run.sh, or keep the
# shell waiting for them. PID is signalled by itself too, in case it leads no group. What
# is still there after 5 s is killed, and the wait for PID comes only once it is gone, so
# that nothing in the group can keep it waiting. The shell states a job ended by a signal
# (its "Killed: 9") on its own stderr, after whichever command reaped it, so that no
# redirection of a single command catches it: the whole function's stderr goes to the
# private sampler.log, never the terminal.
end_group() {
  kill -TERM -- "-$1" "$1" 2>/dev/null || true
  kill -CONT -- "-$1" 2>/dev/null || true
  local i=0
  while { kill -0 "$1" || kill -0 -- "-$1"; } 2>/dev/null && ((i < 60)); do
    ((i != 50)) || kill -KILL -- "-$1" "$1" 2>/dev/null || true
    sleep 0.1
    i=$((i + 1))
  done
  wait "$1" 2>/dev/null || true
} 2>>"$PRIV/sampler.log"
# The sampler: a machine sample and, for stage B, a census sample every 30 s. A TERM to
# its shell alone ends it after the pair in progress, never between the two samples: bash
# runs the trap once the command in progress has ended, and the trap ends the sleep
# between two pairs at once. (A TERM to the whole group, end_group's, ends the sample in
# progress too.)
sampler() {
  local stop=0 s=''
  trap 'stop=1; [[ -z $s ]] || kill "$s" 2>/dev/null || true' TERM
  while ((!stop)); do
    machine_sample; census_sample
    ((!stop)) || break
    sleep 30 & s=$!
    ((!stop)) || kill "$s" 2>/dev/null || true
    wait "$s" 2>/dev/null || true
  done
}
# end_sampler PID: the end of a run that went to the end. The sampler finishes the pair in
# progress, so that each machine sample has its census sample; a pair still unfinished
# after SAMPLE_PAIR_S is hung, and end_group ends it, with a failed census sample in its
# place, which rejects a full run. end_group also ends what is left of the group. Its
# stderr goes to sampler.log, as end_group's does, for the same notice.
SAMPLE_PAIR_S=30
end_sampler() {
  kill -TERM "$1" 2>/dev/null || true
  local until=$((SECONDS + SAMPLE_PAIR_S))
  while kill -0 "$1" 2>/dev/null && ((SECONDS < until)); do sleep 0.1; done
  if kill -0 "$1" 2>/dev/null; then
    end_group "$1"
    [[ -z $CENSUS ]] \
      || echo "census $(date +%s) $(date '+%Y-%m-%d %H:%M:%S') failed sample aborted after $SAMPLE_PAIR_S s" >> "$CENSUS"
  else
    end_group "$1"
  fi
} 2>>"$PRIV/sampler.log"
# LIMIT is set during the cleanup only.
LIMIT=''
vm() {
  if [[ -n $LIMIT ]]; then limited "$LIMIT" limactl shell --workdir / "$VM" -- "$@" 2>>"$PRIV/vm-stderr.log"
  else limactl shell --workdir / "$VM" -- "$@" 2>>"$PRIV/vm-stderr.log"; fi
}
# refuse_busy: an earlier stage still running is another run's, and is refused; so is a
# list of the stage units that cannot be read, since a failed call (ssh, the bus) is no
# list of none.
refuse_busy() {
  local units r=0
  units=$(vm systemctl list-units --no-legend --plain --state=active,activating 'mf-stage-*') || r=$?
  ((r == 0)) || die "reading the VM's stage units failed (exit $r)"
  [[ -z $units ]] || die "an earlier stage is still running in the VM"
}
export COPYFILE_DISABLE=1
untar() { vm sudo tar --no-same-owner --warning=no-unknown-keyword -C "$1" -xf -; }
# Lines from the VM reach the terminal only through the vocabulary filter.
show() { "$SLICE/vocab-check.sh" filter; }

T_START=$(date '+%Y-%m-%d %H:%M:%S')
COMMIT=$(git -C "$REPO" rev-parse HEAD)
SLICE_SHA=$(slice_hash)
PROFILE_SHA=$(tree_hash "$PROFILE")
# A run of the sample (this directory's sample/profile, by path) records the sample as
# it is now; refresh-sample-names.sh takes only such a run, of the sample as it is then.
[[ $PROFILE != "$SLICE/sample/profile" ]] || sample_identity > "$PRIV/sample.txt"

# ------------------------------------------------------------------ the VM
status=$(limactl list --format '{{.Status}}' "$VM" 2>/dev/null || true)
# Stage B's memory (VM_MEM) is set on the VM when it is created and each time the run
# starts it; a VM found running must have it already.
MEM_SET=''
if [[ -n $VM_MEM ]]; then
  MEM_SET=" | .memory = \"$VM_MEM\""
  if [[ $status == Running ]]; then
    [[ $(limactl list --format '{{.Memory}}' "$VM" 2>/dev/null) == $((${VM_MEM%GiB} * 1073741824)) ]] \
      || die "refusing to run: $VM runs with memory other than $VM_MEM; stop it, and the run sets it"
  fi
fi
# Stage B's census of every virtual machine on the host (../lib/vm-census.sh): a sample
# here, before the run starts its VM, one with each machine sample and one at the end
# (lib.sh census_sample). A failed sample is in the file, where it rejects a full run,
# and the run goes on.
CENSUS=''
[[ $STAGE != b ]] || CENSUS=$PRIV/vm-census.txt
census_sample
if [[ -z $status ]]; then
  listed=0; data_disk_listed || listed=$?
  ((listed != 2)) || die "refusing to create the VM: limactl disk list failed, so whether $DATA_DISK exists is unknown"
  ((listed == 0)) || limactl disk create "$DATA_DISK" --size 60GiB --format raw >>"$PRIV/limactl.log" 2>&1
  say "creating the VM"
  # lima.yaml names stage A's data disk; stages B, C and D attach their own.
  limactl create --name "$VM" --tty=false --set ".additionalDisks[0].name = \"$DATA_DISK\"$MEM_SET" "$SLICE/lima.yaml" \
    >>"$PRIV/limactl.log" 2>&1
  status=Stopped
fi
# Slice 4's commit, for its browser harness while that slice is not on this branch.
SLICE4_COMMIT=5dfca3e
RR_SHA='' HARNESS_SHA=''
STARTED_HERE=0 TOUCHED=0 SAMPLER='' UNIT='' OPEN=0 ROUTE_FAULT=0 FETCHED=0 DONE=0 GATE_MSG=''
GP=/data/profile/$NAME
VR=/var/lib/mf/run/$RUN_NAME

# fetch_one VM_DIR HOST_DIR: VM_DIR's files into HOST_DIR, when VM_DIR exists; fails when
# the VM cannot say whether it does (test's exit 1 is "no") or the copy fails.
fetch_one() {
  local r=0
  vm sudo test -d "$1" || r=$?
  ((r != 1)) || return 0
  ((r == 0)) || return "$r"
  vm sudo tar -C "$1" -cf - . | tar -C "$2" -xf -
}
# Every one is tried; the exit is that of the last that failed.
fetch_outputs() {
  local r=0
  FETCHED=1
  mkdir -p "$PRIV/vm"
  fetch_one "/data/out/$NAME/$RUN_NAME" "$OUT" || r=$?
  fetch_one "/data/private/$NAME/$RUN_NAME" "$PRIV/vm" || r=$?
  fetch_one "$VR" "$PRIV/vm" || r=$?
  return "$r"
}

# close_route [LABEL [tolerate]]: closes the route; with a label, keeps what the window
# contacted in the private folder and its count in the output, and stops the run when
# the journal logged a crash since the window opened (open_route's cursor), naming its
# program through the vocabulary's filter, or cannot be read. With tolerate (the Neon
# setup's window, whose failure stage B tolerates too), a crash is stated and counted in
# CORES_WINDOWS instead.
close_route() {
  local label=${1:-} line n
  if [[ -n $label ]]; then
    line=$(vm sudo bash /opt/mf/net.sh close "$VR/window-$label") || die "closing the route failed"
    echo "$label: ${line:-window destinations unknown}" >> "$OUT/route-windows.txt"
  else
    vm sudo bash /opt/mf/net.sh close >/dev/null || die "closing the route failed"
  fi
  OPEN=0
  if [[ -n $label ]]; then
    core_since "$CORE_CURSOR" "$PRIV/cores-window-$label.txt" \
      || die "reading the VM's journal after the $label window failed"
    n=$(awk '$1 == "cores" { print $2 }' "$PRIV/cores-window-$label.txt")
    [[ $n =~ ^[0-9]+$ ]] || die "reading the VM's journal after the $label window failed"
    if ((n > 0)); then
      line="a core dump during the $label window: program $(core_programs "$PRIV/cores-window-$label.txt" | show)"
      [[ ${2:-} == tolerate ]] || die "$line"
      say "$line; this window tolerates it, as stage B does a failed Neon setup"
      CORES_WINDOWS=$((CORES_WINDOWS + n))
    fi
  fi
}

# open_route [install NAME]: net.sh open refuses while anything of a subject application
# but its unchanged installs is on disk or running, or any run's folder but this run's
# with its earlier windows' records (guest/appdata.py); the install window's form also
# allows profile NAME's profile.json and source. The guard is loaded first (guard), so
# that the check runs before every window; net.sh open mounts the data disk before its
# checks. The journal's cursor is taken before the open, for close_route's count of the
# window's crashes.
open_route() {
  guard
  CORE_CURSOR=$(core_cursor) || die "reading the VM's journal failed; the route stays closed"
  vm sudo mkdir -p "$VR"
  vm sudo bash /opt/mf/net.sh open run "$RUN_NAME" "$@" || die "opening the route was refused; it stays closed"
  OPEN=1
}
# The scrub before a window: one that fails stops the run, with the route closed. It keeps
# this run's folder and removes every other run's, which that run's own cleanup may have
# left (the VM stopped under it), and every install not exactly as its manifest recorded
# it; it prints the installs' counts. The guard is loaded and the data disk mounted
# before it (data_disk).
window_scrub() {
  data_disk
  vm sudo "${SCRUB[@]}" "$RUN_NAME" 2>>"$PRIV/vm-stderr.log" | scrub_out \
    || die "the scrub before the $1 window failed; the route stays closed"
}
# The scrub's output on its way to the terminal: the line of each core dump it removed
# (its program and time, mf.py remove_core_dumps) goes only to core-dumps.txt in the
# private folder, their count to both.
scrub_out() {
  awk -v f="$PRIV/core-dumps.txt" '
    / core dump removed: / { print >> f; next }
    / scrub core dumps: / { print >> f }
    { print }' | show
}
# The VM's journal (corequiet.py, README "Core dumps"): core_cursor prints its cursor now,
# checked to hold only a cursor's characters (it is passed to the VM as an argument);
# core_since CURSOR FILE writes the crashes the journal logged after it ("cores N", then
# "program NAME" for each) and fails when the journal cannot be read; core_programs FILE
# prints their programs, each once.
core_cursor() {
  local c re='^[A-Za-z0-9=;_-]+$'
  c=$(vm sudo python3 -I /opt/mf/corequiet.py cursor 2>>"$PRIV/vm-stderr.log") || return 1
  [[ $c =~ $re ]] || return 1
  printf '%s\n' "$c"
}
core_since() {
  vm sudo python3 -I /opt/mf/corequiet.py since "$1" > "$2" 2>>"$PRIV/vm-stderr.log"
}
core_programs() {
  awk '$1 == "program" { print $2 }' "$1" | sort -u | paste -sd ' ' -
}
# core_check WHEN: corequiet.py check, its output in core-check-WHEN.txt in the private
# folder: the handler's pattern still set and no systemd-coredump installed. Fails
# printing its reasons.
core_check() {
  local f=$PRIV/core-check-$1.txt
  vm sudo python3 -I /opt/mf/corequiet.py check > "$f" 2>>"$PRIV/vm-stderr.log" && return 0
  awk 'NR > 1 && /^(pattern_not_handler|coredump_installed|coredump_state_unreadable)$/' "$f" | paste -sd ' ' -
  return 1
}
# The guard loaded: net.sh state reads it, and a route it reads open (a run cut off in a
# window, a VM just made, which no guard has closed yet, or any VM booted since its last
# close, whose guard lima.yaml's boot rules changed) is closed (net.sh close, which
# makes the users the guard names where they are missing, so a VM just made closes too).
# A state that cannot be read, or reads as anything else, stops the run. It runs before
# every mount of the data disk, scrub and window, so that anything that fails after it
# leaves the guard loaded.
guard() {
  local state
  state=$(vm sudo bash /opt/mf/net.sh state 2>/dev/null) || die "reading the route's state failed"
  case $state in
    closed) ;;
    open) vm sudo bash /opt/mf/net.sh close >/dev/null || die "closing the route failed" ;;
    *) die "the route's state is not one net.sh states" ;;
  esac
}
# The data disk a VM keeps (Lima keeps it when the VM is deleted, and a listed disk is
# used again) holds what earlier runs left on /data, which a VM just made mounts only in
# its setup. So before every scrub, the guard is loaded and then the disk mounted (net.sh
# data; net.sh open does the same before its checks); one that cannot be mounted stops
# the run, with the guard loaded.
data_disk() {
  guard
  vm sudo bash /opt/mf/net.sh data 2>>"$PRIV/vm-stderr.log" \
    || die "mounting the data disk failed; the route stays closed"
}
# guard for the cleanup, which states a failure instead of stopping: its exit is the
# failed step's, or 1 for a state net.sh does not state.
cleanup_guard() {
  local state
  state=$(vm sudo bash /opt/mf/net.sh state 2>/dev/null) || return
  case $state in
    closed) ;;
    open) vm sudo bash /opt/mf/net.sh close >/dev/null 2>&1 || return ;;
    *) return 1 ;;
  esac
}

# unfinished STEP EXIT AFTERMATH: a step of the cleanup that did not complete (EXIT 137 is
# the time limit's kill), stated on stderr and in the private cleanup.log.
unfinished() {
  local how="failed (exit $2)" line
  [[ $2 != 137 ]] || how="was ended at the cleanup's time limit"
  line="$1 $how; $3"
  echo "[run] $line" >&2
  echo "$(date '+%Y-%m-%d %H:%M:%S') $line" >> "$PRIV/cleanup.log"
  INCOMPLETE=1
}
INCOMPLETE=0
finish() {
  local rc=$? r unclosed=0
  # A second Ctrl-C or kill during the cleanup is ignored: it must not leave the
  # subject's data or a running VM behind. Each command is ended after CLEANUP_LIMIT
  # seconds instead, so that a hung one cannot keep the VM from being stopped.
  trap - EXIT
  trap '' INT TERM
  LIMIT=$CLEANUP_LIMIT
  local route="the VM may still have a route out to the internet; nothing may run in it until it is closed: limactl shell $VM sudo bash /opt/mf/net.sh close"
  if [[ -n $UNIT ]]; then
    # The unit runs with --collect: once it has ended it is gone, and its stop exits 5
    # (not loaded). So a failed stop is decided by the unit's state: it is stated only
    # when the unit may still run, or its state cannot be read.
    r=0; vm sudo systemctl stop "$UNIT" >/dev/null 2>&1 || r=$?
    if ((r != 0)); then
      case $(vm sudo systemctl show -p ActiveState --value "$UNIT" 2>/dev/null || true) in
        inactive|failed) ;;
        *) unfinished "stopping the stage in the VM" "$r" "the stage and the subject's application may still run in the VM" ;;
      esac
    fi
  fi
  if ((ROUTE_FAULT)); then
    r=0; vm sudo bash -c 'bash /opt/mf/net.sh close && networkctl reconfigure eth0' >/dev/null 2>&1 || r=$?
    ((r == 0)) || { unclosed=1; unfinished "closing the route the fault test left open" "$r" "$route"; }
  fi
  if ((OPEN)); then
    r=0; vm sudo bash /opt/mf/net.sh close >/dev/null 2>&1 || r=$?
    ((r == 0)) || { unclosed=1; unfinished "closing the route out" "$r" "$route"; }
  fi
  if ((TOUCHED)); then
    if ((!FETCHED)); then
      r=0; fetch_outputs 2>>"$PRIV/vm-stderr.log" || r=$?
      ((r == 0)) || unfinished "fetching the run's files from the VM" "$r" "some of them may be missing from its private folder"
    fi
    # A run stopped before its first scrub has not mounted a kept data disk: the guard is
    # loaded and the disk mounted first, as before every other scrub (data_disk), so that
    # the scrub reaches what it holds. The scrub runs either way. A guard that cannot be
    # loaded after a close above failed is that failure, already stated.
    r=0; cleanup_guard || r=$?
    if ((r != 0)); then
      ((unclosed)) || unfinished "loading the guard before the scrub" "$r" "$route"
    else
      r=0; vm sudo bash /opt/mf/net.sh data >/dev/null 2>>"$PRIV/vm-stderr.log" || r=$?
      ((r == 0)) || unfinished "mounting the data disk for the scrub" "$r" \
        "the subject's data may stay on the data disk until the next run's first scrub"
    fi
    # Without a run to keep, the scrub removes every run's folder, this one's included.
    # Its output stays in the private folder, the core dumps' lines with the others'.
    r=0; vm sudo "${SCRUB[@]}" > "$PRIV/cleanup-scrub.txt" || r=$?
    ((r == 0)) || unfinished "the scrub in the VM" "$r" \
      "the subject's data may stay on the VM's disks until the next run's first scrub"
    grep -E ' (core dump removed|scrub core dumps): ' "$PRIV/cleanup-scrub.txt" >> "$PRIV/core-dumps.txt" || true
    r=0; vm sudo rm -rf "$VR" || r=$?
    ((r == 0)) || unfinished "removing the run's folder in the VM" "$r" "its files stay in the VM; remove them with: limactl shell $VM sudo rm -rf $VR"
  fi
  [[ -z $SAMPLER ]] || end_group "$SAMPLER"
  if ((STARTED_HERE)); then
    say "stopping the VM"
    r=0; limited "$LIMIT" limactl stop "$VM" >>"$PRIV/limactl.log" 2>&1 || r=$?
    ((r == 0)) || unfinished "stopping the VM" "$r" "the VM may still be running; stop it with: limactl stop $VM"
  fi
  ((DONE)) || echo "[run] stopped early; the run's files are in its private folder" >&2
  [[ -z $GATE_MSG ]] || say "$GATE_MSG"
  if ((INCOMPLETE)); then
    echo "[run] the cleanup did not complete (see cleanup.log in the run's private folder); exit 3" >&2
    exit 3
  fi
  exit "$rc"
}
trap finish EXIT
# An interrupt exits 130 through finish, whatever the signal (bash would otherwise exit
# 143 on a TERM).
trap 'exit 130' INT TERM

if [[ $status != Running ]]; then
  say "starting the VM"
  # A VM created from an earlier lima.yaml gets the current boot provision (see lima.yaml),
  # and stage B's VM its memory.
  prov=$(limactl yq -o json -I0 '.provision' "$SLICE/lima.yaml") || die "reading lima.yaml failed"
  limactl edit --tty=false "$VM" --set ".provision = $prov$MEM_SET" \
    >>"$PRIV/limactl.log" 2>&1 || die "updating the VM's boot provision failed"
  STARTED_HERE=1
  limactl start --tty=false --timeout 5m "$VM" >>"$PRIV/limactl.log" 2>&1 || die "the VM did not start"
fi
# Which machines run, every 30 s from here to the end of the run, and for stage B the
# census with each sample. The sampler runs in a process group of its own (set -m), so
# that the cleanup's end_group can end it together with the sample in progress, and the
# end of the run (end_sampler) can end what is left after its last pair; job control
# gives a background job no /dev/null input of its own, hence the redirection, and its
# stderr (the shell's notice of a command ended by the signal) goes to the private folder.
set -m
sampler < /dev/null > "$PRIV/machine-samples.txt" 2>>"$PRIV/sampler.log" &
SAMPLER=$!
set +m

# An earlier stage still running is another run's: refused before anything in the VM is
# touched, the cleanup's scrub included, since the first close already kills the
# application's processes. The stage's start looks again (below).
refuse_busy
TOUCHED=1
say "copying the harness"
vm sudo mkdir -p /opt/mf
tar -C "$SLICE/guest" --exclude __pycache__ -cf - . | untar /opt/mf
if [[ $STAGE == b ]]; then
  vm sudo rm -rf /opt/mf/s1
  vm sudo mkdir /opt/mf/s1
  tar -C "$S1" --exclude __pycache__ -cf - . | untar /opt/mf/s1
fi
if [[ -n $UFFD ]]; then
  # The uffd handler (the measured copies' and the restore diagnostic's), beside the
  # sha256 stage_b.py checks it against.
  vm sudo rm -rf /opt/mf-uffd
  vm sudo mkdir -p /opt/mf-uffd
  vm sudo tee /opt/mf-uffd/mf-uffd-handler < "$UFFD" > /dev/null
  vm sudo tee /opt/mf-uffd/mf-uffd-handler.sha256 < "$SLICE/uffd/handler.sha256" > /dev/null
  vm sudo chmod 755 /opt/mf-uffd/mf-uffd-handler
fi
# Before anything else runs in the VM: Ubuntu's own upgrades masked, one that runs waited
# for, a package change that was cut off finished (README, "Ubuntu's own upgrades").
say "masking the VM's own upgrades"
if ! vm sudo python3 -I /opt/mf/aptquiet.py quiet > "$PRIV/apt-quiet.txt" 2>>"$PRIV/vm-stderr.log"; then
  r=$(awk 'NR > 1 && /^(not_masked|apt_busy|dpkg_unfinished)$/' "$PRIV/apt-quiet.txt" | paste -sd ' ' -)
  die "the VM's own upgrades are not quiet: ${r:-for a reason not stated}"
fi
# Then the VM's core dumps off: apport masked, each crash one journal line naming its
# program and no file, proved by a crash of sleep (README, "Core dumps"). A dump stored
# before this goes in the scrub before the first window.
say "turning the VM's core dumps off"
if ! vm sudo python3 -I /opt/mf/corequiet.py quiet > "$PRIV/core-quiet.txt" 2>>"$PRIV/vm-stderr.log"; then
  r=$(awk 'NR > 1 && /^(apport_not_masked|pattern_not_handler|journal_unreadable|probe_not_logged_once|probe_stored)$/' "$PRIV/core-quiet.txt" | paste -sd ' ' -)
  die "the VM's core dumps are not off: ${r:-for a reason not stated}"
fi
# The run's crashes are counted from here, right after the probe's, to the end of the
# stage's fetch; CORES_WINDOWS holds those a window tolerated (close_route).
RUN_CURSOR=$(core_cursor) || die "reading the VM's journal at the run's start failed"
CORES_WINDOWS=0
if ! vm sudo test -e /var/lib/mf/setup-v2; then
  say "setup, with the route open"
  window_scrub setup   # on a VM just made, this loads the guard first
  open_route
  vm sudo bash -c 'bash /opt/mf/setup.sh > /var/log/mf-setup.log 2>&1' || die "setup failed; its log is in the VM"
  close_route setup
fi
if [[ $STAGE == b ]] && ! vm sudo test -e /var/lib/mf/setup-b-v4; then
  say "stage B setup, with the route open"
  window_scrub "stage B setup"
  open_route
  vm sudo bash -c "bash /opt/mf/setup-b.sh $RUN_NAME > /var/log/mf-setup-b.log 2>&1" || die "stage B setup failed; its log is in the VM"
  close_route setup-b
fi
if [[ $STAGE == b ]] && ! vm sudo test -e "/var/lib/mf/setup-b-neon-$NEON_KEY"; then
  say "stage B Neon setup, with the route open"
  window_scrub "Neon setup"
  open_route
  vm sudo bash -c "bash /opt/mf/setup-neon.sh $NEON_KEY > /var/log/mf-setup-neon.log 2>&1" \
    || say "the Neon setup failed; stage B reports Neon as unavailable"
  close_route setup-neon tolerate
fi
if [[ $STAGE == c || $STAGE == d ]]; then
  # Stages C and D use slice 3's boundary, clock and random control and its comparison
  # of database messages (measurements/record-replay), and slice 4's browser harness
  # (measurements/browser-determinism/harness), as those slices have them. The
  # browser harness is read from slice 4's commit while that slice is not on this
  # branch; the fallback goes once it is.
  say "copying the tools of slices 3 and 4"
  TOOLS=$PRIV/tools
  mkdir -p "$TOOLS/record-replay" "$TOOLS/harness"
  tar -C "$SLICE/../record-replay" --exclude src/go/boundary --exclude __pycache__ -cf - src vm/bench.py \
    | tar -C "$TOOLS/record-replay" -xf -
  if [[ -d $SLICE/../browser-determinism/harness ]]; then
    tar -C "$SLICE/../browser-determinism/harness" -cf - . | tar -C "$TOOLS/harness" -xf -
  else
    git -C "$REPO" archive "$SLICE4_COMMIT" measurements/browser-determinism/harness \
      | tar -C "$TOOLS/harness" --strip-components 3 -xf -
  fi
  RR_SHA=$(tree_hash "$TOOLS/record-replay")
  HARNESS_SHA=$(tree_hash "$TOOLS/harness")
  vm sudo mkdir -p /opt/mf-cd
  vm sudo rm -rf /opt/mf-cd/record-replay /opt/mf-cd/harness
  vm sudo mkdir -p /opt/mf-cd/record-replay /opt/mf-cd/harness
  tar -C "$TOOLS/record-replay" -cf - . | untar /opt/mf-cd/record-replay
  tar -C "$TOOLS/harness" -cf - . | untar /opt/mf-cd/harness
  rm -rf "$TOOLS"
  # The setup is redone whenever it or the tools change; its marker names their hashes.
  CD_KEY=$(cat "$SLICE/guest/setup-cd.sh" <(echo "$RR_SHA") | shasum -a 256 | cut -c1-16)
  if ! vm sudo test -e "/var/lib/mf/setup-cd-$CD_KEY"; then
    say "setup of stages C and D, with the route open"
    window_scrub "setup of stages C and D"
    open_route
    vm sudo bash -c "bash /opt/mf/setup-cd.sh $CD_KEY > /var/log/mf-setup-cd.log 2>&1" \
      || die "setup of stages C and D failed; its log is in the VM"
    close_route setup-cd
  fi
fi
data_disk
vm sudo "${SCRUB[@]}" "$RUN_NAME" 2>>"$PRIV/vm-stderr.log" | scrub_out \
  || die "the scrub before the install failed; the route stays closed"
vm sudo mkdir -p "$GP" "$VR"
# Only what the install needs is in the VM before its window: profile.json and the
# source. The rest of the profile comes in once the route is closed and checked.
tar -C "$PROFILE" -cf - ./profile.json | untar "$GP"
if [[ -d $SOURCE ]]; then
  vm sudo mkdir -p "$GP/source"
  tar -C "$SOURCE" --exclude ./node_modules -cf - . | untar "$GP/source"
else
  vm sudo sh -c "cat > '$GP/source.tar.gz'" < "$SOURCE"
fi
vm sudo chmod -R a+rX /data/profile

# ------------------------------------------------------------------ install, then close the route
# A full run always makes its own install and build, in its own window; a quick run
# reuses a current one. install-needed answers 10 (needed) or 11 (current); any other
# exit is a failed check, and its error is in vm-stderr.log in the private folder.
if [[ $MODE == full ]]; then
  fresh=fresh
else
  need_rc=0
  vm sudo python3 -I /opt/mf/mf.py install-needed "$GP" >/dev/null || need_rc=$?
  case $need_rc in
    10) fresh=reuse ;;
    11) fresh='' ;;
    *) die "checking whether an install is needed failed (exit $need_rc); the error is in the run's private folder" ;;
  esac
fi
if [[ -n $fresh ]]; then
  say "install, with the route open"
  # The earlier install goes first, with the route closed: the window's check allows
  # nothing of this profile's install but what the window makes.
  vm sudo python3 -I /opt/mf/mf.py uninstall "$GP" >/dev/null 2>>"$PRIV/vm-stderr.log" \
    || die "removing the earlier install failed"
  open_route install "$NAME"
  install_rc=0
  vm sudo systemd-run --quiet --wait --collect --unit=mf-netwin-install -p "StandardOutput=file:$VR/install.out" \
    -p "StandardError=file:$VR/install.err" python3 -I /opt/mf/mf.py install "$GP" "$RUN_NAME" "$COMMIT" "$fresh" \
    || install_rc=$?
  # A unit that never started has no output file; the failure is reported below.
  { vm sudo cat "$VR/install.out" 2>/dev/null || true; } | show
  close_route install
  ((install_rc == 0)) || die "install failed"
  # Kept beside the install, so that a later run that reuses it reports the same window.
  tail -n 1 "$OUT/route-windows.txt" | vm sudo sh -c "cat > '/data/app/$NAME/install-window.txt'"
  # The install as its window left it: every later window, and every later run's reuse,
  # refuses it unless it is still exactly this (appdata.py).
  vm sudo python3 -I /opt/mf/appdata.py manifest "$NAME" || die "recording the install's manifest failed"
else
  w=$(vm sudo cat "/data/app/$NAME/install-window.txt" 2>/dev/null) || w=""
  w=${w#install: }
  echo "install, earlier run: ${w:-window destinations unknown}" >> "$OUT/route-windows.txt"
fi
close_route
if ! vm sudo bash /opt/mf/net.sh check > "$OUT/net-before-dump.txt"; then
  die "the route out is not closed; refusing to copy the dump or start anything"
fi
tar -C "$PROFILE" --exclude ./profile.json -cf - . | untar "$GP"
vm sudo chmod -R a+rX /data/profile
if [[ -n $DUMP ]]; then
  say "copying the dump in, with the route closed"
  vm sudo sh -c "umask 077; mkdir -p /data/dumps; cat > /data/dumps/$NAME.dump" < "$DUMP"
fi
if [[ $FAULT == route_open ]]; then
  # The guard goes, and so do the default routes, so nothing can leave while it is open.
  say "fault: the route is left open"
  ROUTE_FAULT=1
  vm sudo bash -c 'ip route del default; ip -6 route del default; nft delete table inet mfguard' >/dev/null 2>&1 || true
fi

# ------------------------------------------------------------------ the stage, detached from this ssh session
# A stage another run started after this run's first look is refused before this one's
# unit starts.
refuse_busy
# The guest's state at the stage's start, compared with its end's (guard_reasons). An
# upgrade running now refuses the run.
GUARD_START=$PRIV/guard-start.txt GUARD_END=$PRIV/guard-end.txt
vm sudo python3 -I /opt/mf/aptquiet.py guard > "$GUARD_START" 2>>"$PRIV/vm-stderr.log" || true
case $(awk '$1 == "apt" { print $2 }' "$GUARD_START") in
  0) ;;
  '') die "reading the guest's state before the stage failed" ;;
  *) die "an upgrade is running in the VM at the stage's start (apt_running_at_start)" ;;
esac
# The handler is checked again (a pattern changed or systemd-coredump installed since
# quiet stops the run), and the journal's crashes during the stage are counted from here
# (README, "Core dumps").
r=$(core_check start) || die "the VM's core dumps are not off at the stage's start: ${r:-for a reason not stated}"
STAGE_CURSOR=$(core_cursor) || die "reading the VM's journal before the stage failed"
# The shared helper's snapshot (../lib/guest-quiet.sh), kept in the guest: the units masked,
# no package job running, dpkg's status, apt's, dpkg's and unattended-upgrades' logs, apt's
# periodic stamps and the apt services' runs. A guest it finds not quiet runs no stage.
GQ_ID=real-app-$RUN_NAME
gq=$(gq_run start "$GQ_ID" -- vm sudo) || die "the guest is not quiet at the stage's start: $(paste -sd ' ' - <<<"$gq")"
UNIT=mf-stage-$STAGE-$RUN_NAME
if [[ $STAGE == b ]]; then
  # The stage's own faults go in through its environment; route_open is the harness's.
  sfault=$FAULT; [[ $sfault != route_open ]] || sfault=''
  vm sudo systemd-run --quiet --collect --unit="$UNIT" -p "StandardOutput=file:$VR/stdout" -p "StandardError=file:$VR/stderr" \
    -E "MF_FAULT=$sfault" -E "MF_SERVERS=$SERVERS" -E "MF_BOOT_DIAG=$BOOT_DIAG" -E "MF_RESTORE_DIAG=$RESTORE_DIAG" -E "MF_NEON_KEY=$NEON_KEY" bash -c "python3 -I /opt/mf/stage_b.py stage-b $GP $MODE $RUN_NAME; echo $RUN_NAME \$? > $VR/exit"
else
  if [[ $STAGE == a ]]; then STAGE_PY=/opt/mf/mf.py; else STAGE_PY=/opt/mf/stage_cd.py; fi
  vm sudo systemd-run --quiet --collect --unit="$UNIT" -p "StandardOutput=file:$VR/stdout" -p "StandardError=file:$VR/stderr" \
    bash -c "python3 -I $STAGE_PY stage-$STAGE $GP $MODE $RUN_NAME; echo $RUN_NAME \$? > $VR/exit"
fi
say "stage $STAGE_UC running in the VM"
shown=0
while :; do
  sleep 10
  lines=$(vm sudo tail -n "+$((shown + 1))" "$VR/stdout" || true)
  if [[ -n $lines ]]; then
    show <<<"$lines"
    shown=$((shown + $(grep -c '' <<<"$lines")))
  fi
  if vm sudo test -e "$VR/exit"; then break; fi
  vm sudo systemctl is-active --quiet "$UNIT" || vm sudo test -e "$VR/exit" || die "the stage ended without an exit file"
done
read -r exit_id STAGE_RC < <(vm sudo cat "$VR/exit")
[[ $exit_id == "$RUN_NAME" ]] || die "the exit file belongs to another run"
UNIT=''
say "stage $STAGE_UC exited $STAGE_RC"
vm sudo python3 -I /opt/mf/aptquiet.py guard > "$GUARD_END" 2>>"$PRIV/vm-stderr.log" || true
GUARD=$(guard_reasons "$GUARD_START" "$GUARD_END")
GQ=$(gq_run end "$GQ_ID" -- vm sudo) || true
gq_record "$GQ" > "$PRIV/guest-quiet.txt"
CORES_STAGE=unreadable
if core_since "$STAGE_CURSOR" "$PRIV/cores-stage.txt"; then
  CORES_STAGE=$(awk '$1 == "cores" { print $2 }' "$PRIV/cores-stage.txt")
  [[ $CORES_STAGE =~ ^[0-9]+$ ]] || CORES_STAGE=unreadable
fi
if [[ $CORES_STAGE == unreadable ]]; then
  say "core dumps during the stage: the journal could not be read"
elif ((CORES_STAGE > 0)); then
  say "core dumps during the stage: $CORES_STAGE, program $(core_programs "$PRIV/cores-stage.txt" | show)"
fi
CORE_HANDLER_END=kept
if ! r=$(core_check end); then
  CORE_HANDLER_END=not_kept
  say "the VM's core dumps are not off at the stage's end: ${r:-for a reason not stated}"
fi
fetch_outputs 2>>"$PRIV/vm-stderr.log" || die "fetching the run's files from the VM failed"
# The run's crashes from RUN_CURSOR to here, less the stage's and those a window
# tolerated: a crash between two windows, or one whose line was logged after its
# window's or the stage's count.
CORES_OUTSIDE=unreadable
if [[ $CORES_STAGE != unreadable ]] && core_since "$RUN_CURSOR" "$PRIV/cores-run.txt"; then
  n=$(awk '$1 == "cores" { print $2 }' "$PRIV/cores-run.txt")
  if [[ $n =~ ^[0-9]+$ ]] && ((n >= CORES_STAGE + CORES_WINDOWS)); then CORES_OUTSIDE=$((n - CORES_STAGE - CORES_WINDOWS)); fi
fi
if [[ $CORES_OUTSIDE == unreadable ]]; then
  say "core dumps during the run outside its windows and the stage: the journal could not be read"
elif ((CORES_OUTSIDE > 0)); then
  say "core dumps during the run outside its windows and the stage: $CORES_OUTSIDE"
fi
T_END=$(date '+%Y-%m-%d %H:%M:%S')
end_sampler "$SAMPLER"
SAMPLER=''
machine_sample >> "$PRIV/machine-samples.txt"
census_sample
SAMPLES=$PRIV/machine-samples.txt
DIRTY_END=$(dirty)

# ------------------------------------------------------------------ host record
if pmlog=$(pmset -g log 2>/dev/null); then
  n_sleep=$(awk -v s="$T_START" -v e="$T_END" 'substr($0,1,19) >= s && substr($0,1,19) <= e && $4 == "Sleep"' <<<"$pmlog" | grep -c . || true)
  if ((n_sleep == 0)); then SLEPT=none; else SLEPT=yes; fi
else
  n_sleep=unknown SLEPT=unknown
fi
POWER_END=$(power_state)
LOAD_END=$(host_load)
{
  echo "host: $(sysctl -n hw.model), $(sysctl -n machdep.cpu.brand_string), $(sysctl -n hw.ncpu) CPUs, $(($(sysctl -n hw.memsize) / 1073741824)) GiB"
  echo "host OS: macOS $(sw_vers -productVersion) ($(sw_vers -buildVersion)); limactl $(limactl --version | grep -oE '[0-9]+(\.[0-9]+)+' | sed -n 1p)"
  echo "run: $MODE, $T_START to $T_END (host local time)"
  echo "commit: $COMMIT"
  if [[ $STAGE == b ]]; then
    echo "slice files, ../lib/vm-census.sh and the shared helper changed, added or untracked: $DIRTY_START at start, $DIRTY_END at end"
  else
    echo "slice files and the shared helper changed, added or untracked: $DIRTY_START at start, $DIRTY_END at end"
  fi
  echo "sha256 over the slice's tracked files except results and the README: $SLICE_SHA"
  echo "sha256 over the profile's files: $PROFILE_SHA"
  if [[ $STAGE == c || $STAGE == d ]]; then
    echo "stage: $STAGE_UC"
    echo "sha256 over slice 3's tools as copied: $RR_SHA"
    echo "sha256 over slice 4's harness as copied: $HARNESS_SHA"
  fi
  if [[ $STAGE == b ]]; then
    echo "slice 1's code: commit $S1_COMMIT, sha256 over its guest files $S1_SHA"
    echo "server methods: ${SERVERS:-all}"
    echo "boot diagnostic: $(if [[ -n $BOOT_DIAG ]]; then echo yes; else echo no; fi)"
    echo "restore diagnostic: $(if [[ -n $RESTORE_DIAG ]]; then echo yes; else echo no; fi)"
    echo "uffd handler: $(if [[ -n $UFFD ]]; then echo "SHA-256 $(cut -c1-64 "$SLICE/uffd/handler.sha256")"; else echo none; fi)"
    echo "VM memory: $VM_MEM; host memory at start (vm_stat): $((MEM_FREE / 1000000)) MB free, $((MEM_INACTIVE / 1000000)) MB inactive, $((MEM_SPEC / 1000000)) MB speculative; needed: $HOST_FLOOR"
  fi
  echo "guest from the stage's start to its end (boot, packages, database servers): $(if [[ -z $GUARD ]]; then echo unchanged; else paste -sd ' ' - <<<"$GUARD"; fi)"
  # In the vocabulary; the helper's record line and reasons are in guest-quiet.txt.
  echo "guest packages from the stage's start to its end (shared helper): $(if [[ -z $GQ ]]; then echo unchanged; else echo changed; fi)"
  # Counts only: the programs are in the private folder (core-quiet.txt, core-dumps.txt,
  # cores-stage.txt, cores-run.txt).
  echo "core dump probe at the run's start: $(sed -n '1s/.*, probe logged \([0-9]*\), probe stored \([0-9]*\)$/logged \1, stored \2/p' "$PRIV/core-quiet.txt")"
  echo "core dumps removed by the scrubs before the stage: $(awk '/ scrub core dumps: removed / { n += $NF } END { print n + 0 }' "$PRIV/core-dumps.txt" 2>/dev/null || echo 0)"
  echo "core dumps during the stage (journal): $CORES_STAGE"
  echo "core dumps during the run outside its windows and the stage (journal): $CORES_OUTSIDE"
  echo "core dump handler from the stage's start to its end: $(if [[ $CORE_HANDLER_END == kept ]]; then echo kept; else echo not kept; fi)"
  # ../lib/guest-quiet.sh and .py, in the vocabulary's words
  echo "shared helper for the guest packages (not in the slice's sha256): $(gq_hashes)"
  echo "power: $POWER_START at start, $POWER_END at end"
  echo "host load averages (1, 5 and 15 minutes): $LOAD_START at start, $LOAD_END at end"
  echo "sleep entries in the power log during the run: $n_sleep"
  echo "machine samples: $(judge_samples "$SAMPLES" "$VM")"
  echo "machine samples (host local time; the slices' machines by name, others counted):"
  awk -v slice=" $SLICE_VMS " '{
      line = "  " $1 " " $2 " " $3; others = 0
      for (i = 4; i <= NF; i++) { split($i, kv, "="); if (index(slice, " " kv[1] " ")) line = line " " $i; else if (kv[2] == "Running") others++ }
      print line " other machines running=" others }' "$SAMPLES"
  if [[ -n $CENSUS ]]; then
    echo "census helper ../lib/vm-census.sh (not in the slice's sha256): SHA-256 $(shasum -a 256 "$VM_CENSUS" | cut -c1-64)"
    bash "$VM_CENSUS" report "$VM" "$CENSUS" 2>/dev/null || true
  fi
} > "$OUT/host.txt"

# ------------------------------------------------------------------ leak and vocabulary checks
LEAK_RC=0
excl=()
[[ $PROFILE != "$SLICE"/* ]] || excl+=(--exclude "$PROFILE")
[[ ! -d $SOURCE || $SOURCE != "$SLICE"/* ]] || excl+=(--exclude "$SOURCE")
if [[ -d $PRIV/vm/names ]]; then
  "$SLICE/leak-check.sh" "${excl[@]+"${excl[@]}"}" "$PRIV/vm/names" tree "$OUT" > "$PRIV/leak-check.txt" 2> "$PRIV/leak-hits.txt" || LEAK_RC=$?
  grep -v '^unreadable' "$PRIV/leak-check.txt" > "$OUT/leak-check.txt" || true
else
  LEAK_RC=1
  echo "names lists: none, the stage ended before writing them" > "$OUT/leak-check.txt"
fi
VOCAB_RC=0
"$SLICE/vocab-check.sh" files "$OUT" > "$PRIV/vocab-check.txt" 2> "$PRIV/vocab-places.txt" || VOCAB_RC=$?
# A run of the sample compares sample/profile/leak-names.txt, which the offline leak test
# scans the slice with, byte for byte with what the refresh would write from the names
# lists the run wrote; any difference rejects the run.
NAMES_CHANGED=0 changed=''
if [[ $PROFILE == "$SLICE/sample/profile" && -d $PRIV/vm/names ]]; then
  changed=$(names_differ "$PRIV/vm/names" "$PROFILE/leak-names.txt")
  [[ -z $changed ]] || NAMES_CHANGED=1
fi

# ------------------------------------------------------------------ accept or reject
reasons=$(MODE=$MODE STAGE_RC=$STAGE_RC LEAK_RC=$LEAK_RC VOCAB_RC=$VOCAB_RC SLEPT=$SLEPT POWER_END=$POWER_END \
  SAMPLES=$SAMPLES VM=$VM DIRTY_START=$DIRTY_START DIRTY_END=$DIRTY_END FAULT=$FAULT NAMES_CHANGED=$NAMES_CHANGED \
  CENSUS=$CENSUS GUARD_START=$GUARD_START GUARD_END=$GUARD_END GQ=$GQ CORES_STAGE=$CORES_STAGE CORES_OUTSIDE=$CORES_OUTSIDE CORE_HANDLER_END=$CORE_HANDLER_END reject_reasons)
DONE=1
# After a real profile's run: the gate before every commit of the slice, with this
# run's names lists; finish prints it as the run's last message.
gate() {
  [[ -n $NOTES && -d $PRIV/vm/names ]] || return 0
  GATE_MSG="before every commit of the slice: $SLICE/commit-check.sh $PRIV/vm/names"
}
if [[ -n $reasons ]]; then
  { echo "rejected:"; sed 's/^/  /' <<<"$reasons"; } > "$PRIV/acceptance.txt"
  say "rejected: $(tr '\n' ' ' <<<"$reasons")"
  if ((NAMES_CHANGED)); then
    say "the sample's names lists differ from sample/profile/leak-names.txt in: $(tr '\n' ' ' <<<"$changed")"
    say "if the sample changed, refresh that file from this run: $SLICE/refresh-sample-names.sh $PRIV"
  fi
  say "earlier results are kept; this run's files are in its private folder"
  gate
  exit 1
fi
echo "accepted" > "$PRIV/acceptance.txt"
if [[ -n $BOOT_DIAG ]]; then
  say "accepted; a boot diagnostic stays in its private folder"
elif [[ -n $RESTORE_DIAG ]]; then
  say "accepted; a restore diagnostic stays in its private folder"
elif [[ $MODE == full || -z $NOTES ]]; then
  if [[ $STAGE == a ]]; then REL=results/$NAME/$MODE; else REL=results/$NAME/stage-$STAGE/$MODE; fi
  DEST=$SLICE/$REL
  rm -rf "$DEST"; mkdir -p "$DEST"
  cp -R "$OUT"/. "$DEST"/
  say "accepted; results in $REL"
else
  say "accepted; a quick run of this profile stays in its private folder"
fi
gate
