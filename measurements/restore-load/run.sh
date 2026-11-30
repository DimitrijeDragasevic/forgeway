#!/usr/bin/env bash
# Reproduces the restore-load measurement.
#
#   ./run.sh          full run, raw output to results/ (needs mains power)
#   ./run.sh --quick  every arm and step once with 3 copies and 1 load VM,
#                     output to quick-results/ (not committed)
#
# Machines: the restore VM mf-restore-load (lima.yaml) and the load VMs
# mf-restore-load-1..LOAD_VMS (lima-load.yaml), created when missing. A VM this
# script starts it stops again, and only those: on success, on a failed step
# and on an interrupt (the EXIT trap, cleanup). The load VMs are left in place,
# stopped; the README gives the command that deletes them. Nothing is
# installed on the host: the tracked files of this directory (outside
# results/ and README.md) are copied into each VM, and results are copied back
# into a temporary staging directory.
#
# The run, after BOOT_SETTLE_S of rest and measure.sh prepare (the source
# snapshot):
#   in-VM arm:  for each repeat, each step of INVM_STEPS in an order shuffled
#               for that repeat: the load runs in the restore VM itself; the
#               load VMs are stopped.
#   beside arm: the load VMs are started and left alone BOOT_SETTLE_S, each
#               measures a worker's work rate alone (calibrate,
#               CALIBRATE_SAMPLES times), then for each repeat, each step of
#               BESIDE_STEPS (shuffled): the load runs in the load VMs, 4 busy
#               vCPUs in each VM the step needs; then each load VM calibrates
#               again and they are stopped.
# Each step (step_run): the machine list, the load started, every VM of the
# arm read, read again after LOAD_SETTLE_S of the load running alone, one
# series of COPIES copies (measure.sh series) while one top samples the host's
# CPU busy share every second, the VMs read a third time, the machine list
# again, the load stopped; after a cpu-* step, COOL_S of rest. The readings
# go to load.jsonl; checks.py turns them into achieved figures and judges
# them.
#
# A machine list (machines) holds Lima's mf-* machines and a count of Lima's
# other machines, never their names. The census of the host's
# Virtualization.framework VMs (../lib/vm-census.sh, ../lib/README.md) sees
# the VMs Lima does not list (Docker Desktop's, Colima's, another Lima
# home's); the restore VM and every load VM are its own machines.
#
# A run is refused before anything starts when this slice's restore VM or a
# load VM exists with other CPUs, memory or disk than its yaml file (run.sh
# never edits or deletes a machine). A full run is also refused when Lima's
# machine list cannot be read, when any Lima machine other than this slice's
# restore VM is Running (another measurement's, the owner's, or one of this
# slice's own load VMs), when the census's first sample fails, when the host
# is not on mains power, when this directory, ../lib/vm-census.sh or
# ../lib/guest-quiet.sh or .py has uncommitted changes, or when versions.sh fails in the restore VM. It stops
# at a failed step and is rejected. It is rejected at the end when anything
# made its timings untrustworthy: another Lima machine Running in a sample or
# at the end, a sample whose machine list could not be read, a VM the census
# found new since its first sample, the other VMs over the census's CPU limit
# in a sample interval, a census sample that failed, a census interval longer
# than CENSUS_GAP_MAX seconds outside a start or stop of this run's machines, a
# sampler that died or left a gap of more than SAMPLE_GAP_MAX seconds, a host sleep (or a sleep log that cannot
# be read), a failed measure.sh (one whose page-cache residency is unreadable
# among them), or a failed check in summarize.py (a load that missed its step,
# a VM that was not idle, a machine in a step's list, a copy with the wrong
# state, a cold page cache, a calibration that drifted, a step missing too
# many vCPU waits, a missing record). It is also rejected when an output file
# is missing or the output names the local user or the battery. A rejected run leaves the
# output directory as it was, prints where its output stays, and exits 1. A
# quick run notes the machine and census findings instead of refusing or
# rejecting on them.
#
# In every VM, the restore VM before setup.sh and each load VM as it starts,
# Ubuntu's automatic package jobs are masked, and each VM's package state is
# compared from its part of the measurement's start to its end
# (../lib/guest-quiet.sh). Any run, a quick one too, stops when a VM's units
# cannot be masked or the VM is not quiet then, and is rejected when a VM's
# package state changed or could not be read.
set -euo pipefail
# A sleeping Mac pauses the VMs, and every timing taken across the pause is
# wrong, so the run holds the host awake (caffeinate is part of macOS).
if [[ -z ${MF_AWAKE:-} ]] && command -v caffeinate >/dev/null; then
  MF_AWAKE=1 exec caffeinate -i "$BASH" "$0" "$@"
fi
HERE=$(cd "$(dirname "$0")" && pwd)
VM=mf-restore-load
LOAD_PREFIX=mf-restore-load-
GUEST_SRC=/tmp/mf-restore-load
GUEST_OUT=/tmp/mf-restore-load-out
LOAD_DIR=$(. "$HERE/vm/config.sh" && echo "$LOAD_DIR")
# The sampler writes every 30 s. A gap of up to 75 s tolerates one late
# sample; a longer one means two or more were missing in a row.
SAMPLE_EVERY=30 SAMPLE_GAP_MAX=75
# The census samples every SAMPLE_EVERY s too, and judges the other VMs' CPU
# averaged over each interval, so a longer interval averages a burst away: 0.5
# core for 30 s is over the 0.25-core limit over 30 s or 45 s, under it over
# 75 s. An interval outside a start or stop of this run's machines may last up
# to CENSUS_GAP_MAX s: the period and 15 s for a slow sample. A sample
# (../lib/vm-census.sh) reads the machines once, or up to VM_CENSUS_TRIES (3)
# times VM_CENSUS_RETRY_S (1 s) apart while one of this run's machines is
# Running but held by no VM process, then reads their memory with one
# footprint call. Whole samples took 0.2 to 0.8 s on the host, so one with
# both retries takes about 2 s plus three reads, under 5 s; run.sh waits up to
# CENSUS_LOCK_WAIT_S s, a few times that, for the sampler to finish one before
# it starts or stops a machine.
CENSUS_GAP_MAX=45 CENSUS_LOCK_WAIT_S=20
# Seconds the load runs alone between its start reading and its settled
# reading; checks.py judges the load's achieved figure over that window.
LOAD_SETTLE_S=10
# top's first sample covers the time since boot and is left out, and the next
# comes a second later, so a series shorter than that would get no busy share:
# after the series, run.sh waits up to this many seconds for one counted sample.
WATCH_WAIT_S=5
# lima-load.yaml's cpus: one load VM's step is this many busy vCPUs.
LOAD_VM_CPUS=4
# One calibration is CALIBRATE_S of one worker alone; each load VM takes
# CALIBRATE_SAMPLES of them at each end of the beside arm, and checks.py
# compares the two ends' medians, so one disturbed sample does not fail the run.
CALIBRATE_S=5 CALIBRATE_SAMPLES=3
# Seconds of rest after this run's machines boot, before anything is read or
# calibrated in them, so a fresh boot's own work is not in the first step.
BOOT_SETTLE_S=20
# Seconds of rest after every cpu-* step. Heat and the cores' clock state
# still carry from one step to the next (the README says so); the rest keeps
# a CPU step's tail out of the next step's readings.
COOL_S=15
# The step order of each repeat is drawn from this seed (order records in
# load.jsonl), so a step's neighbours change from repeat to repeat.
ORDER_SEED=${ORDER_SEED:-$(date +%s)}
[[ $ORDER_SEED =~ ^[0-9]+$ ]] || { echo "ORDER_SEED must be a whole number" >&2; exit 2; }

QUICK='' QUICK_ARG=()
case ${1:-} in
  "") OUTDIR=$HERE/results ;;
  --quick) QUICK=1 OUTDIR=$HERE/quick-results QUICK_ARG=(--quick) ;;
  *) echo "usage: $0 [--quick]" >&2; exit 2 ;;
esac
(($# <= 1)) || { echo "usage: $0 [--quick]" >&2; exit 2; }
# REPS: series per arm and step. COPIES: copies per series. LOAD_VMS: load
# VMs of the beside arm. A quick run checks the plumbing with 1 load VM, so
# it never oversubscribes the host and slows other quick runs little.
if [[ -n $QUICK ]]; then REPS=1 COPIES=3 LOAD_VMS=1; else REPS=5 COPIES=10 LOAD_VMS=3; fi
# The steps, in busy vCPUs (cpu-N) or in % of the MemAvailable measured just
# before the load starts (mem-P); none is the arm's baseline. They go into
# the plan record, from which checks.py takes them.
INVM_STEPS="none cpu-1 cpu-2 cpu-3 cpu-4 mem-40 mem-60 mem-80"
BESIDE_STEPS=none LOAD_VM_NAMES=''
for ((i = 1; i <= LOAD_VMS; i++)); do
  BESIDE_STEPS="$BESIDE_STEPS cpu-$((i * LOAD_VM_CPUS))"
  LOAD_VM_NAMES="$LOAD_VM_NAMES $LOAD_PREFIX$i"
done
LOAD_VM_NAMES=${LOAD_VM_NAMES# }
# The census helper, read-only, runs on the host and is not copied into the
# VMs, so it is not in the source hash; a full run needs it committed, and
# versions.txt records its SHA-256; so does the guest-quiet helper, which runs
# in the VMs from ../lib. Its own machines are the restore VM and
# this run's load VMs.
CENSUS=$HERE/../lib/vm-census.sh
# shellcheck source=../lib/guest-quiet.sh
. "$HERE/../lib/guest-quiet.sh"
CENSUS_VMS="$VM,${LOAD_VM_NAMES// /,}"

command -v limactl >/dev/null || { echo "limactl not found: install Lima first" >&2; exit 1; }
# A Mac on battery that has idle-slept keeps returning to sleep even while
# caffeinate is held, so a full run starts only on mains power.
power_start=$(pmset -g batt | head -1)
if [[ -z $QUICK && $power_start != *"'AC Power'"* ]]; then
  echo "[run] a full run needs mains power; pmset says: $power_start" >&2
  exit 1
fi
# Which code makes the run: the commit, the number of uncommitted changes
# under this directory and in the census helper (a full run needs 0), and one
# SHA-256 over every tracked file of this directory outside results/ and
# README.md, as they are copied in.
tracked() { git -C "$HERE" ls-files -z -- . ':!results' ':!README.md'; }
src_commit=$(git -C "$HERE" rev-parse HEAD)
src_dirty=$(git -C "$HERE" status --porcelain -- . ../lib/vm-census.sh ../lib/guest-quiet.sh ../lib/guest-quiet.py | wc -l | tr -d ' ')
src_hash=$(cd "$HERE" && tracked | xargs -0 shasum -a 256 | shasum -a 256 | cut -d' ' -f1)
if [[ -z $QUICK && $src_dirty != 0 ]]; then
  echo "[run] a full run needs a clean tree; uncommitted changes under ${HERE##*/}/ or in ../lib/vm-census.sh, ../lib/guest-quiet.sh or ../lib/guest-quiet.py:" >&2
  git -C "$HERE" status --short -- . ../lib/vm-census.sh ../lib/guest-quiet.sh ../lib/guest-quiet.py >&2
  exit 1
fi
vm() { limactl shell --workdir / "$VM" -- "$@"; }
lvm() { limactl shell --workdir / "$1" -- "${@:2}"; }
load_py() { lvm "$1" python3 -I "$GUEST_SRC/vm/load.py" "${@:2}"; }
# Lima's machines: those named mf-* with their state, and only a count of the
# others, so no other machine's name reaches the results. The directory column
# is left out (it holds the home directory, and so the user name).
machines() {
  local out
  out=$(limactl list --format '{{.Name}} {{.Status}} {{.VMType}} {{.Arch}} cpus={{.CPUs}} memory={{.Memory}}') ||
    return 1
  awk '$1 ~ /^mf-/ {print; next} {n++; if ($2 == "Running") r++}
       END {printf "other Lima machines (not named mf-*): %d, of which %d Running\n", n, r}' <<<"$out"
}
# The Running machines that are not this slice's restore VM or one of its
# LOAD_VMS load VMs, in machine lines (the count line when it counts any).
foreign_running() {
  awk -v vm="$VM" -v own=" $LOAD_VM_NAMES " '
    /^other Lima machines/ { if ($(NF - 1) + 0 > 0) print; next }
    $1 ~ /^mf-/ && $2 == "Running" && $1 != vm && index(own, " " $1 " ") == 0' | sort -u
}
# The load VMs that are Running, in machine lines.
load_vms_running() { awk -v own=" $LOAD_VM_NAMES " '$2 == "Running" && index(own, " " $1 " ")'; }
rc=0
# note_or_reject MESSAGE: a full run is rejected; a quick run notes it.
note_or_reject() {
  if [[ -z $QUICK ]]; then echo "[run] $1; the run's timings are not valid" >&2; rc=1
  else echo "[run] note: $1" >&2; fi
}
# refuse_or_note MESSAGE DETAIL: a full run does not start; a quick run notes it.
refuse_or_note() {
  if [[ -z $QUICK ]]; then
    echo "[run] $1:" >&2
    echo "$2" >&2
    exit 1
  fi
  echo "[run] note: $1:" >&2
  echo "$2" >&2
}

if ! machines_start=$(machines); then
  if [[ -z $QUICK ]]; then
    echo "[run] the machine list (limactl list) could not be read, so it cannot be shown that no other machine is running" >&2
    exit 1
  fi
  echo "[run] note: the machine list (limactl list) could not be read at the start" >&2
  machines_start='(machine list failed)'
fi
others=$(foreign_running <<<"$machines_start")
[[ -z $others ]] || refuse_or_note "a full run needs the Mac to itself; other machines are running" "$others"
running_loads=$(load_vms_running <<<"$machines_start")
[[ -z $running_loads ]] ||
  refuse_or_note "load VMs of this slice are already running (the in-VM arm needs them stopped)" "$running_loads"

# yaml_shape FILE: "CPUS MEMORY DISK" (bytes, as limactl list prints them)
# from a Lima yaml's cpus, memory and disk, which this slice gives in GiB.
yaml_shape() {
  awk 'function b(v) { return v ~ /^[0-9]+GiB$/ ? sprintf("%.0f", int(v) * 1073741824) : "unreadable" }
       /^cpus:/ {c = $2} /^memory:/ {m = b($2)} /^disk:/ {d = b($2)} END {print c, m, d}' "$1"
}
# shape_check NAME YAML: a machine NAME that exists must have YAML's CPUs,
# memory and disk, or its figures are not this slice's. run.sh never edits or
# deletes a machine, so it refuses and gives the command that lets the next
# run make it again from YAML.
shape_check() {
  local have want
  have=$(limactl list --format '{{.CPUs}} {{.Memory}} {{.Disk}}' "$1" 2>/dev/null) || return 0
  [[ -n $have ]] || return 0
  want=$(yaml_shape "$2")
  [[ $have != "$want" ]] && {
    echo "[run] $1 has cpus, memory and disk (bytes) $have, but ${2##*/} asks for $want" >&2
    echo "[run] run.sh does not change or delete a machine; to have the next run make it again: limactl delete $1" >&2
    exit 1
  }
  return 0
}
shape_check "$VM" "$HERE/lima.yaml"
for v in $LOAD_VM_NAMES; do shape_check "$v" "$HERE/lima-load.yaml"; done

# --- machines this run starts, and the trap that stops them --------------------------------------
STARTED_VM=0 STARTED_LOAD_VMS='' LOAD_ACTIVE='' sampler='' watcher=''
stop_vm() { ((STARTED_VM)) && { echo "[run] stopping VM $VM"; limactl stop "$VM" >/dev/null 2>&1; }; STARTED_VM=0; true; }
# stop_load VM: stops the load running in VM (idempotent), and forgets it.
stop_load() {
  load_py "$1" stop --dir "$LOAD_DIR" >/dev/null 2>&1 || echo "[run] load.py stop failed in $1" >&2
  LOAD_ACTIVE=$(tr ' ' '\n' <<<"$LOAD_ACTIVE" | awk -v v="$1" 'NF && $0 != v' | tr '\n' ' ')
}
# stop_load_vms [census]: stops the load VMs this run started, and only those;
# with "census", each stop between census samples (census_op).
stop_load_vms() {
  local v
  for v in $STARTED_LOAD_VMS; do
    echo "[run] stopping load VM $v"
    if [[ ${1:-} == census ]]; then census_op limactl stop "$v"; else limactl stop "$v" >/dev/null 2>&1; fi ||
      echo "[run] limactl stop $v failed" >&2
  done
  STARTED_LOAD_VMS=''
}
# Runs on every exit: success, a failed step (set -e or fail) and an interrupt
# (the signal traps below turn INT, TERM and HUP into an exit). A load still
# running is stopped first, so none is left spinning in a VM this run did not
# start; then the machines this run started are stopped. INT, TERM and HUP
# are ignored from here on, so a second one (an impatient ^C, a TERM sent
# twice) cannot cut the cleanup short and leave a VM running.
cleanup() {
  trap '' INT TERM HUP
  set +e
  [[ -z $sampler ]] || kill "$sampler" 2>/dev/null
  [[ -z $watcher ]] || kill "$watcher" 2>/dev/null
  local v
  for v in $LOAD_ACTIVE; do echo "[run] stopping the load in $v"; stop_load "$v"; done
  stop_load_vms
  stop_vm
  [[ -z $census_samples ]] || rm -rf "$census_samples" "$census_samples.ops" "$census_samples.lock"
}
STAGE='' census_samples=''
# What the sampler and the step's top watcher are started through. A TERM that was ignored when run.sh started is
# ignored by every child of it, and bash cannot reset that in a subshell (trap - TERM does nothing), so the kill that
# ends them would not, and the wait for them would never return. perl sets TERM to its default and execs the command,
# so $! is still that command's process.
TERM_DEFAULT=(perl -e '$SIG{TERM} = "DEFAULT"; exec @ARGV')
# interrupted SIGNAL CODE: says where the output stays and exits; the EXIT trap then cleans up.
interrupted() {
  echo "[run] interrupted by SIG$1; ${OUTDIR#"$HERE"/}/ is unchanged${STAGE:+; output stays in $STAGE}" >&2
  exit "$2"
}
trap cleanup EXIT
trap 'interrupted HUP 129' HUP
trap 'interrupted INT 130' INT
trap 'interrupted TERM 143' TERM

# The census of the host's Virtualization.framework VMs (../lib/README.md):
# its first sample now, before this run starts any machine; one just before
# and one just after each start or stop of this run's machines (census_op);
# one with each machine sample; and one at the end. The samples hold process
# ids, so they stay in a file of their own outside the output, deleted at
# exit; their anonymous report goes to versions.txt. The sampler and run.sh
# both append to it, and the lock keeps the samples whole and in the order
# they were taken. run.sh holds it from the sample before a start or stop to
# the sample after it, and the sampler skips its census sample then, so no
# sample is read while one of this run's machines is half up or half down,
# and the sample that first sees a started machine finds it holding its disk.
census_samples=$(mktemp "${TMPDIR:-/tmp}/mf-restore-load-census.XXXXXX")
# census_samples.ops: the census times ("BEFORE AFTER") of each start or stop's two samples, for the gap check.
: >"$census_samples.ops"
census_now() { perl -MTime::HiRes=time -e 'printf "%.3f\n", time'; }
# census_add: appends one census sample, whole, and prints the times on its
# first and last census lines. A helper that exits non-zero without printing
# its own "failed" line (killed, or aborted before it printed) leaves a blank
# or partial line that the judge would skip, joining the intervals either
# side of it; a failed line in the helper's format is appended then, as the
# other census slices do. Its time comes from the helper's clock (census_now),
# since the gap check compares it with the helper's own times.
census_add() {
  local c rc=0 t
  c=$("$CENSUS" sample "$CENSUS_VMS" 2>&1) || rc=$?
  if ((rc != 0)) && ! grep -q '^census [^ ]* [^ ]* [^ ]* failed' <<<"$c"; then
    t=$(census_now)
    c+="${c:+$'\n'}census $t $(date -r "${t%.*}" '+%Y-%m-%d %H:%M:%S') failed sample aborted, exit $rc"
  fi
  printf '%s\n' "$c" >>"$census_samples"
  awk '$1 == "census" { if (!f) f = $2; l = $2 } END { print f, l }' <<<"$c"
}
# census_lock: waits for the sampler to finish its census sample; a lock left
# by a sampler that died is let go, and one held longer than
# CENSUS_LOCK_WAIT_S s is stuck. SECONDS counts whole seconds, so the wait
# ends between CENSUS_LOCK_WAIT_S and CENSUS_LOCK_WAIT_S + 1 s.
census_lock() {
  local t0=$SECONDS
  until mkdir "$census_samples.lock" 2>/dev/null; do
    [[ -n $sampler ]] && kill -0 "$sampler" 2>/dev/null || census_unlock
    ((SECONDS - t0 <= CENSUS_LOCK_WAIT_S)) ||
      fail "the census lock was held for more than $CENSUS_LOCK_WAIT_S s, so no machine could be started or stopped"
    sleep 0.2
  done
}
census_unlock() { rmdir "$census_samples.lock" 2>/dev/null || true; }
# census_op CMD...: runs CMD, a start or stop of one of this run's machines,
# between two census samples with the lock held, so the census interval that
# spans it spans only it; exits as CMD did.
census_op() {
  local b a rc=0
  census_lock
  b=$(census_add)
  "$@" >/dev/null 2>&1 || rc=$?
  a=$(census_add)
  echo "${b##* } ${a%% *}" >>"$census_samples.ops"
  census_unlock
  return "$rc"
}
census_add >/dev/null
if ! grep -q '^census [^ ]* [^ ]* [^ ]* ok$' "$census_samples"; then
  if [[ -z $QUICK ]]; then
    why=$(sed -n 's/^census [^ ]* [^ ]* [^ ]* failed //p' "$census_samples")
    echo "[run] the census of the host's virtual machines failed (${why:-no census line}), so it cannot show what runs beside this run" >&2
    # The helper's other output (a usage error, say), which would go with the samples file at exit.
    grep -v '^census \|^vm ' "$census_samples" | sed 's/^/[run] the census helper printed: /' >&2 || true
    exit 1
  fi
  echo "[run] note: the census of the host's virtual machines failed at the start" >&2
fi
STAGE=$(mktemp -d "${TMPDIR:-/tmp}/mf-restore-load.XXXXXX")
# fail MESSAGE: stops the run here; the EXIT trap stops the load and the VMs.
fail() {
  echo "[run] $1" >&2
  echo "[run] the run is not clean, so ${OUTDIR#"$HERE"/}/ is unchanged; output stays in $STAGE" >&2
  exit 1
}

# copy_in VM [sudo]: the tracked files into VM's GUEST_SRC, checked against the source hash.
copy_in() {
  local v=$1 h
  lvm "$v" ${2:+"$2"} rm -rf "$GUEST_SRC"
  lvm "$v" mkdir -p "$GUEST_SRC"
  # No extended attributes, macOS metadata or host owner names go in.
  (cd "$HERE" && tracked | COPYFILE_DISABLE=1 tar --null -T - --no-xattrs --no-mac-metadata --no-acls \
    --uid 0 --gid 0 --uname root --gname root -cf -) | lvm "$v" tar -xf - -C "$GUEST_SRC"
  h=$(tracked | lvm "$v" bash -c "cd $GUEST_SRC && xargs -0 sha256sum | sha256sum | cut -d' ' -f1")
  [[ $h == "$src_hash" ]] || fail "the files in $v do not match the source hash ($h against $src_hash)"
}

status=$(limactl list --format '{{.Status}}' "$VM" 2>/dev/null || true)
if [[ -z $status ]]; then
  echo "[run] creating VM $VM"
  limactl create --name "$VM" --tty=false "$HERE/lima.yaml" >/dev/null 2>&1
  status=Stopped
fi
if [[ $status != Running ]]; then
  echo "[run] starting VM $VM"
  STARTED_VM=1
  census_op limactl start --tty=false "$VM" || fail "limactl start $VM failed"
fi
vm sudo rm -rf "$GUEST_OUT"
copy_in "$VM" sudo
# Ubuntu's automatic package jobs are masked in each VM before it is used, and
# each VM's package state is compared from its part of the measurement's start
# to the end (../lib/README.md, "guest-quiet"); each VM keeps its start under
# its own id. gq_quiet VM: masks VM's units and takes its start; fails the run otherwise.
GQ_ID=restore-load-$$ gq_reasons=''
gq_quiet() {
  local out
  out=$(gq_run quiet -- lvm "$1" sudo) ||
    fail "the automatic package jobs of $1 could not be masked, so it was not used:"$'\n'"$out"
}
gq_start() {
  local out
  out=$(gq_run start "$GQ_ID-$1" -- lvm "$1" sudo) ||
    fail "$1 is not quiet at its measurement's start, so it was not used:"$'\n'"$out"
}
# gq_end VM: adds VM's reasons, each after its name, to gq_reasons.
gq_end() {
  local out
  out=$(gq_run end "$GQ_ID-$1" -- lvm "$1" sudo) || gq_reasons+="${gq_reasons:+$'\n'}$(sed "s/^/$1: /" <<<"$out")"
}
gq_quiet "$VM"
echo "[run] setup inside the VM"
vm sudo bash "$GUEST_SRC/vm/setup.sh"
# versions.sh checks that KVM runs in the VM, Go's version and the pressure
# files; the measurement does not start without them.
if ! vm sudo bash "$GUEST_SRC/vm/versions.sh" >"$STAGE/versions-vm.txt"; then
  fail "versions.sh failed, so nothing was measured; its output is in $STAGE/versions-vm.txt"
fi

# The host's cores, read now and again at every step, not assumed: checks.py
# sets the measured demand against them. perflevel0 is the performance cores,
# perflevel1 the efficiency cores (absent on a Mac with one kind).
sysint() { local v; v=$(sysctl -n "$1" 2>/dev/null) && [[ $v =~ ^[0-9]+$ ]] && echo "$v" || echo null; }
host_cores() {
  jq -cn --argjson ncpu "$(sysint hw.ncpu)" --argjson perf "$(sysint hw.perflevel0.logicalcpu)" \
    --argjson eff "$(sysint hw.perflevel1.logicalcpu)" \
    '{ncpu: $ncpu, perflevel0_logicalcpu: $perf, perflevel1_logicalcpu: $eff}'
}
cores_start=$(host_cores)
LOADS=$STAGE/load.jsonl
lrec() { jq -cn "$@" >>"$LOADS"; }
lrec --argjson quick "$([[ -n $QUICK ]] && echo true || echo false)" --argjson reps "$REPS" --argjson copies "$COPIES" \
  --argjson lvms "$LOAD_VMS" --argjson lcpus "$LOAD_VM_CPUS" --argjson settle "$LOAD_SETTLE_S" \
  --arg invm "$INVM_STEPS" --arg beside "$BESIDE_STEPS" --arg vm "$VM" --arg lnames "$LOAD_VM_NAMES" \
  --argjson host "$cores_start" --argjson seed "$ORDER_SEED" --argjson cool "$COOL_S" --argjson boot "$BOOT_SETTLE_S" \
  --argjson cals "$CALIBRATE_SAMPLES" \
  '{kind: "plan", quick: $quick, reps: $reps, copies: $copies, load_vms: $lvms, load_vm_cpus: $lcpus,
    load_settle_s: $settle, cool_s: $cool, boot_settle_s: $boot, order_seed: $seed, calibrate_samples: $cals,
    restore_vm: $vm, load_vm_names: ($lnames | split(" ")), steps: {invm: ($invm | split(" ")), beside: ($beside | split(" "))},
    host: $host}'

# machines_rec ARM STEP REP AT: Lima's machine list into load.jsonl (null when it failed).
machines_rec() {
  local m
  m=$(machines | jq -Rsc 'split("\n") | map(select(length > 0))') || m=null
  lrec --arg arm "$1" --arg step "$2" --argjson rep "$3" --arg at "$4" --argjson m "$m" \
    '{kind: "machines", arm: $arm, step: $step, rep: $rep, at: $at, lines: $m}'
}
# read_all ARM STEP REP AT VM...: one load.py reading of each VM into load.jsonl.
read_all() {
  local arm=$1 step=$2 rep=$3 at=$4 v out
  shift 4
  for v in "$@"; do
    out=$(load_py "$v" read --dir "$LOAD_DIR") || fail "load.py read failed in $v at $arm $step rep $rep"
    lrec --arg arm "$arm" --arg step "$step" --argjson rep "$rep" --arg at "$at" --arg vm "$v" --argjson o "$out" \
      '{kind: "load_read", arm: $arm, step: $step, rep: $rep, at: $at, vm: $vm, out: $o}'
  done
}
# shuffle SEED WORD...: the words, one per line, in an order drawn from SEED.
# awk's srand gives correlated first draws for consecutive seeds, and the
# repeats' seeds are consecutive, so awk is seeded with a hash of SEED: each
# repeat's order is independent of the one before.
shuffle() {
  local h
  h=$(printf '%s' "$1" | shasum -a 256 | cut -c1-7)
  [[ $h =~ ^[0-9a-f]{7}$ ]] || return 1
  shift
  printf '%s\n' "$@" | awk -v s="$((16#$h))" 'BEGIN {srand(s)} {printf "%.12f %s\n", rand(), $0}' | sort -n |
    cut -d' ' -f2-
}
# top_busy: top's output on stdin as the host's CPU busy share in %, one figure
# per "CPU usage" sample, leaving out the first (it covers the time since boot).
top_busy() {
  awk '/^CPU usage/ && n++ {i = $(NF - 1); sub("%", "", i); if (i ~ /^[0-9.]+$/) printf "%.1f\n", 100 - i}'
}
# host_busy: the host's CPU busy share in %, over one second. Fails when top gives none.
host_busy() {
  local b
  b=$(top -l 2 -n 0 -s 1 2>/dev/null | top_busy)
  [[ -n $b ]] || return 1
  echo "$b"
}
# loadavg_json TEXT: sysctl vm.loadavg's "{ 1.00 2.00 3.00 }" as [1.00,2.00,3.00], or null.
loadavg_json() {
  awk '{gsub(/[{}]/, "")} NF == 3 && $1 $2 $3 ~ /^[0-9.]+$/ {printf "[%s,%s,%s]\n", $1, $2, $3; ok = 1}
       END {if (!ok) print "null"}' <<<"$1"
}
# step_run ARM STEP REP: one step of one repeat, as the header says.
step_run() {
  local arm=$1 step=$2 rep=$3 kind n targets='' readers cpu=0 mem=0 v out i la0 la1 busy hw=$STAGE/host-busy
  kind=${step%%-*} n=${step#*-}
  if [[ $arm == invm ]]; then
    readers=$VM
    [[ $kind == cpu ]] && targets=$VM cpu=$n
    [[ $kind == mem ]] && targets=$VM mem=$n
  else
    # The restore VM is read too: checks.py needs it idle but for the copies.
    readers="$VM $LOAD_VM_NAMES"
    if [[ $kind == cpu ]]; then
      cpu=$LOAD_VM_CPUS
      for ((i = 1; i <= n / LOAD_VM_CPUS; i++)); do targets="$targets $LOAD_PREFIX$i"; done
    fi
  fi
  echo "[run] step: arm=$arm step=$step rep=$rep"
  machines_rec "$arm" "$step" "$rep" before
  for v in $targets; do
    LOAD_ACTIVE="$LOAD_ACTIVE $v"
    out=$(load_py "$v" start --dir "$LOAD_DIR" --cpu "$cpu" --mem-pct "$mem") ||
      fail "load.py start failed in $v at $arm $step rep $rep"
    lrec --arg arm "$arm" --arg step "$step" --argjson rep "$rep" --arg vm "$v" --argjson o "$out" \
      '{kind: "load_start", arm: $arm, step: $step, rep: $rep, vm: $vm, out: $o}'
  done
  # shellcheck disable=SC2086 # readers is a list of VM names
  read_all "$arm" "$step" "$rep" start $readers
  sleep "$LOAD_SETTLE_S"
  # shellcheck disable=SC2086
  read_all "$arm" "$step" "$rep" settled $readers
  # The host's own figures over the series: the guest cannot see host
  # contention (a vCPU thread descheduled on the host is not waiting in the
  # guest's run queue), so these are the beside arm's contention measure.
  # One top samples the busy share each second for the whole series (about
  # 0.05 of a core; a top started per sample costs about five times that).
  rm -f "$hw"
  la0=$(sysctl -n vm.loadavg 2>/dev/null) || la0=''
  "${TERM_DEFAULT[@]}" top -l 0 -s 1 -n 0 >"$hw" 2>/dev/null &
  watcher=$!
  vm sudo bash "$GUEST_SRC/vm/measure.sh" series --out "$GUEST_OUT" --arm "$arm" --step "$step" --rep "$rep" \
    --copies "$COPIES" 2>&1 | tee -a "$STAGE/measure.log" ||
    fail "measure.sh series failed at $arm $step rep $rep (log: $STAGE/measure.log)"
  # The step's load runs until after the end reading, so a sample that ends
  # just after the series still measures this step. If none comes (top
  # failed), busy_pct is empty and checks.py counts it missing.
  for ((i = 0; i < WATCH_WAIT_S * 10; i++)); do
    [[ $(grep -c '^CPU usage' "$hw" 2>/dev/null) -lt 2 ]] || break
    kill -0 "$watcher" 2>/dev/null || break
    sleep 0.1
  done
  kill "$watcher" 2>/dev/null || true
  wait "$watcher" 2>/dev/null || true
  watcher=''
  la1=$(sysctl -n vm.loadavg 2>/dev/null) || la1=''
  busy=$(top_busy 2>/dev/null <"$hw" | jq -sc . 2>/dev/null) || busy=null
  lrec --arg arm "$arm" --arg step "$step" --argjson rep "$rep" --argjson cores "$(host_cores)" \
    --argjson la0 "$(loadavg_json "$la0")" --argjson la1 "$(loadavg_json "$la1")" --argjson busy "$busy" \
    '{kind: "host_cpu", arm: $arm, step: $step, rep: $rep, cores: $cores, loadavg_before: $la0,
      loadavg_after: $la1, busy_pct: $busy}'
  rm -f "$hw"
  # shellcheck disable=SC2086
  read_all "$arm" "$step" "$rep" end $readers
  machines_rec "$arm" "$step" "$rep" after
  for v in $targets; do
    out=$(load_py "$v" stop --dir "$LOAD_DIR") || fail "load.py stop failed in $v at $arm $step rep $rep"
    LOAD_ACTIVE=$(tr ' ' '\n' <<<"$LOAD_ACTIVE" | awk -v v="$v" 'NF && $0 != v' | tr '\n' ' ')
    lrec --arg arm "$arm" --arg step "$step" --argjson rep "$rep" --arg vm "$v" --argjson o "$out" \
      '{kind: "load_stop", arm: $arm, step: $step, rep: $rep, vm: $vm, out: $o}'
  done
}
# start_load_vms: creates the load VMs that are missing, starts them, copies
# the files in and checks their CPU count. A load VM that is already Running
# was not started here: a full run stops (it refused such a VM at the start,
# so something started it since); a quick run notes it and uses it, and never
# stops it.
start_load_vms() {
  local v st out
  for v in $LOAD_VM_NAMES; do
    st=$(limactl list --format '{{.Status}}' "$v" 2>/dev/null || true)
    if [[ -z $st ]]; then
      echo "[run] creating load VM $v"
      limactl create --name "$v" --tty=false "$HERE/lima-load.yaml" >/dev/null 2>&1 || fail "limactl create $v failed"
      st=Stopped
    fi
    if [[ $st == Running ]]; then
      [[ -n $QUICK ]] || fail "load VM $v was started by something else during the run"
      echo "[run] note: load VM $v is already running; it is used and left running" >&2
    else
      echo "[run] starting load VM $v"
      STARTED_LOAD_VMS="$STARTED_LOAD_VMS $v"
      census_op limactl start --tty=false "$v" || fail "limactl start $v failed"
    fi
    copy_in "$v"
    gq_quiet "$v"
    gq_start "$v"
    out=$(load_py "$v" versions) || fail "load.py versions failed in $v"
    [[ $(jq -r .nproc <<<"$out") == "$LOAD_VM_CPUS" ]] ||
      fail "load VM $v has $(jq -r .nproc <<<"$out") CPUs, not lima-load.yaml's $LOAD_VM_CPUS"
    lrec --arg vm "$v" --argjson o "$out" --argjson here "$([[ $STARTED_LOAD_VMS == *" $v"* ]] && echo true || echo false)" \
      '{kind: "load_vm", vm: $vm, versions: $o, started_by_run: $here}'
  done
}
# calibrate_all AT: each load VM in turn measures one worker's work rate alone
# (the others idle), in CALIBRATE_SAMPLES rounds, at the start of the beside
# arm and again at its end; checks.py fails a drift between the two ends'
# medians beyond its bound.
calibrate_all() {
  local v k out
  for ((k = 1; k <= CALIBRATE_SAMPLES; k++)); do
    for v in $LOAD_VM_NAMES; do
      out=$(load_py "$v" calibrate --seconds "$CALIBRATE_S") || fail "load.py calibrate failed in $v"
      lrec --arg vm "$v" --arg at "$1" --argjson k "$k" --argjson o "$out" \
        '{kind: "calibration", vm: $vm, at: $at, sample: $k, out: $o}'
    done
  done
}
# run_arm ARM STEP...: every repeat of the arm's steps, each repeat in its own
# shuffled order (recorded), with COOL_S of rest after each cpu-* step.
run_arm() {
  local arm=$1 rep seed off=0 order step
  shift
  [[ $arm == beside ]] && off=1000
  for ((rep = 1; rep <= REPS; rep++)); do
    seed=$((ORDER_SEED + off + rep))
    order=$(shuffle "$seed" "$@") || fail "the step order could not be drawn (shasum failed)"
    lrec --arg arm "$arm" --argjson rep "$rep" --argjson seed "$seed" --arg order "$order" \
      '{kind: "order", arm: $arm, rep: $rep, seed: $seed, steps: ($order | split("\n"))}'
    for step in $order; do
      step_run "$arm" "$step" "$rep"
      [[ $step != cpu-* ]] || sleep "$COOL_S"
    done
  done
}

# Every SAMPLE_EVERY s while the measurement runs: the host's clock, load
# averages and CPU busy share, and the machine list, so the results show
# whether another machine ran beside it, and when; and a census sample, unless
# run.sh holds the census lock. A machine list that cannot be read is written
# as such; the sampler goes on.
SAMPLES_TXT=$STAGE/lima-machines-during-run.txt
sample_machines() {
  while :; do
    if mkdir "$census_samples.lock" 2>/dev/null; then census_add >/dev/null; census_unlock; fi
    {
      echo "sample $(date +%s) $(date '+%Y-%m-%d %H:%M:%S') load averages $(sysctl -n vm.loadavg)"
      echo "  host CPU busy: $(host_busy || echo unreadable)%"
      machines | sed 's/^/  /' || echo "  listing failed"
    } >>"$SAMPLES_TXT"
    sleep "$SAMPLE_EVERY"
  done
}
gq_start "$VM"
echo "[run] measuring (log: $STAGE/measure.log)"
t_start=$(date '+%Y-%m-%d %H:%M:%S') e_start=$(date +%s)
# The census samples so far: the gap check starts at the sampler's first.
census_from=$(grep -c '^census ' "$census_samples" || true)
"${TERM_DEFAULT[@]}" "$BASH" -c "set -euo pipefail
$(declare -f census_now census_add census_unlock host_busy top_busy machines sample_machines)
$(declare -p CENSUS CENSUS_VMS census_samples SAMPLES_TXT SAMPLE_EVERY)
sample_machines" &
sampler=$!
mrc=0
echo "[run] letting the restore VM settle for $BOOT_SETTLE_S s"
sleep "$BOOT_SETTLE_S"
vm sudo bash "$GUEST_SRC/vm/measure.sh" prepare --out "$GUEST_OUT" --copies "$COPIES" ${QUICK_ARG[@]+"${QUICK_ARG[@]}"} \
  2>&1 | tee -a "$STAGE/measure.log" || fail "measure.sh prepare failed (log: $STAGE/measure.log)"

echo "[run] in-VM arm: the load runs in $VM"
# shellcheck disable=SC2086 # the step lists are words
run_arm invm $INVM_STEPS

echo "[run] beside arm: the load runs in $LOAD_VM_NAMES"
start_load_vms
echo "[run] letting the load VMs settle for $BOOT_SETTLE_S s"
sleep "$BOOT_SETTLE_S"
calibrate_all start
# shellcheck disable=SC2086
run_arm beside $BESIDE_STEPS
calibrate_all end
for v in $LOAD_VM_NAMES; do gq_end "$v"; done
stop_load_vms census

vm sudo bash "$GUEST_SRC/vm/measure.sh" finish --out "$GUEST_OUT" 2>&1 | tee -a "$STAGE/measure.log" || mrc=$?
gq_end "$VM"
t_end=$(date '+%Y-%m-%d %H:%M:%S') e_end=$(date +%s)
sampler_alive=1
kill -0 "$sampler" 2>/dev/null || sampler_alive=0
kill "$sampler" 2>/dev/null || true
wait "$sampler" 2>/dev/null || true
sampler=''
# The sampler may have been ended while it held the census lock; nothing else takes a sample now.
census_unlock
census_add >/dev/null
if ((mrc != 0)); then
  echo "[run] measure.sh exited $mrc (an error stopped the measurement)" >&2
  rc=1
fi
# A quick run too: an upgrade under the measurement makes every timing in it suspect.
if [[ -n $gq_reasons ]]; then
  echo "[run] a VM's package state changed during the measurement or could not be read; the run's timings are not valid:" >&2
  printf '%s\n' "$gq_reasons" >&2
  rc=1
fi
end_listing_ok=1
machines_end=$(machines) || { end_listing_ok=0 machines_end='(machine list failed)'; }
{ echo "end $e_end $t_end (end of the measurement)"; sed 's/^/  /' <<<"$machines_end"; } >>"$SAMPLES_TXT"

((end_listing_ok)) || note_or_reject "the machine list (limactl list) could not be read at the end of the measurement"
others=$(sed -n 's/^  //p' "$SAMPLES_TXT" | foreign_running)
if [[ -n $others ]]; then
  note_or_reject "other machines were running during the measurement"
  echo "$others" >&2
fi
failed_samples=$(grep -c '^  listing failed$' "$SAMPLES_TXT" || true)
((failed_samples == 0)) || note_or_reject "$failed_samples samples could not read the machine list"
((sampler_alive)) || note_or_reject "the machine sampler died during the measurement"
# Gaps from the start to the first sample, between samples, and from the last to the end.
gap=$( { echo "$e_start"; awk '$1 == "sample" {print $2}' "$SAMPLES_TXT"; echo "$e_end"; } |
  awk 'NR > 1 && $1 - p > m {m = $1 - p} {p = $1} END {print m + 0}')
((gap <= SAMPLE_GAP_MAX)) ||
  note_or_reject "the machine samples left a gap of $gap s (more than $SAMPLE_GAP_MAX s), so a machine could have run unseen"
# The census: a VM new since its first sample, the other VMs over its CPU limit, a census sample that failed.
for reason in $("$CENSUS" reasons "$CENSUS_VMS" "$census_samples" || echo census-failed); do
  case $reason in
    new-vm) note_or_reject "the census found a virtual machine that was not running at the start" ;;
    other-vm-cpu) note_or_reject "the census found the other virtual machines together over $("$CENSUS" limit) core in a sample interval" ;;
    *) note_or_reject "a census sample of the host's virtual machines failed" ;;
  esac
done
# The census intervals from the sampler's first sample to the end: none
# longer than CENSUS_GAP_MAX s but those spanning a start or stop (the ops).
census_gap=$(awk -v ops="$census_samples.ops" -v from="$census_from" -v max="$CENSUS_GAP_MAX" '
  FILENAME == ops { op[$1 " " $2] = 1; next }
  $1 == "census" { k++; if (k > from + 1 && $2 - p > max && !((p " " $2) in op) && $2 - p > m) m = $2 - p; p = $2 }
  END { if (m) printf "%.0f\n", m }' "$census_samples.ops" "$census_samples")
[[ -z $census_gap ]] || note_or_reject "the census samples left a gap of $census_gap s outside a start or stop of this run's machines (more than $CENSUS_GAP_MAX s), so another VM's burst could be averaged away"

# Any host sleep between start and end paused the VMs in the middle of timings.
slept='' sleeplog_ok=1
if pmlog=$(pmset -g log); then
  slept=$(awk -v s="$t_start" -v e="$t_end" \
    'substr($0,1,19) >= s && substr($0,1,19) <= e && $4 == "Sleep"' <<<"$pmlog")
else
  sleeplog_ok=0
  echo "[run] pmset -g log failed, so a host sleep during the run cannot be ruled out" >&2
  rc=1
fi
if [[ -n $slept ]]; then
  echo "[run] the host slept during the measurement; its timings are not valid:" >&2
  echo "$slept" >&2
  rc=1
fi
{
  echo "host: $(sysctl -n hw.model), $(sysctl -n machdep.cpu.brand_string), $(($(sysctl -n hw.memsize) / 1073741824)) GiB"
  jq -r '"host cores at start: hw.ncpu=\(.ncpu) hw.perflevel0.logicalcpu=\(.perflevel0_logicalcpu) (performance)" +
    " hw.perflevel1.logicalcpu=\(.perflevel1_logicalcpu) (efficiency)"' <<<"$cores_start"
  echo "host OS: macOS $(sw_vers -productVersion) ($(sw_vers -buildVersion))"
  echo "host Lima: $(limactl --version)"
  echo "host power at start: $power_start"
  echo "host power at end: $(pmset -g batt | head -1) ($(pmset -g batt | sed -n 2p | cut -f2))"
  echo "measurement ran: $t_start to $t_end (host local time)"
  echo "source commit: $src_commit"
  echo "uncommitted changes under measurements/restore-load and in measurements/lib/vm-census.sh, measurements/lib/guest-quiet.sh and measurements/lib/guest-quiet.py at start: $src_dirty"
  echo "source hash (SHA-256 over the sha256sum lines of the tracked files outside results/ and README.md): $src_hash"
  echo "census helper measurements/lib/vm-census.sh (not in the source hash): SHA-256 $(shasum -a 256 "$CENSUS" | cut -d' ' -f1)"
  echo "guest-quiet helper measurements/lib/guest-quiet.sh and measurements/lib/guest-quiet.py (not in the source hash): $(gq_hashes)"
  gq_record "$gq_reasons"
  if ((sleeplog_ok)); then
    echo "host Sleep entries in pmset -g log during the measurement: ${slept:-none}"
  else
    echo "host Sleep entries in pmset -g log during the measurement: unknown (pmset -g log failed)"
  fi
  echo "Lima machines at start:"
  sed 's/^/  /' <<<"$machines_start"
  echo "Lima machines at end:"
  sed 's/^/  /' <<<"$machines_end"
  "$CENSUS" report "$CENSUS_VMS" "$census_samples" || true
  cat "$STAGE/versions-vm.txt"
} >"$STAGE/versions.txt"
rm "$STAGE/versions-vm.txt"
vm sudo journalctl -b --no-pager -o short-iso-precise -u chrony.service -u systemd-timesyncd.service \
  >"$STAGE/timesync-journal.txt" 2>&1 || true
# summarize.py runs checks.py over samples.jsonl and load.jsonl and exits 1 on a failed check.
# The output directory in the VM is root's (measure.sh makes it under sudo), so load.jsonl goes in through sudo.
vm sudo tee "$GUEST_OUT/load.jsonl" <"$LOADS" >/dev/null || { echo "[run] could not copy load.jsonl into the VM" >&2; rc=1; }
src=0
vm sudo python3 -I "$GUEST_SRC/vm/summarize.py" "$GUEST_OUT" >/dev/null || src=$?
if ((src != 0)); then
  echo "[run] summarize.py exited $src (a failed check, listed in summary.md, or an error)" >&2
  rc=1
fi
for f in samples.jsonl summary.json summary.md first-answer-vs-load.svg vcpu-wait-vs-load.svg; do
  limactl copy "$VM:$GUEST_OUT/$f" "$STAGE/$f" || { echo "[run] $f is missing in the VM" >&2; rc=1; }
done
# The output is committed, so it must not name the host or its place: the local
# user (Lima names the VM's user after the host's), the host's name, a home path,
# the host's time zone or any part of it after the region (the city, and a
# three-part zone's middle part) as a whole word, or the battery. A match is listed by file and
# pattern number, never by the text found, and a name that cannot be read fails
# the scan. The greps run in the C locale: the host's grep finds no match after a
# byte that is not UTF-8 in a UTF-8 locale.
leak() { # N WHAT GREP-ARGS...
  local n=$1 what=$2 files r=0
  shift 2
  files=$(LC_ALL=C grep -rl "$@" "$STAGE") || r=$?
  ((r != 1)) || return 0
  rc=1
  if ((r != 0)); then
    echo "[run] the output could not be checked for pattern $n ($what): grep exited $r" >&2
  else
    echo "[run] the output contains pattern $n ($what), in:" >&2
    printf '%s\n' "${files//"$STAGE"\//}" | sed 's/^/  /' >&2
  fi
}
unread() { # PATTERNS WHAT
  echo "[run] the output could not be checked for $1 ($2): it could not be read" >&2
  rc=1
}
word() { # TEXT: an ERE that matches TEXT only between non-alphanumerics or the ends of a line
  local t
  t=$(LC_ALL=C sed 's/[].+*?^$(){}|[\\]/\\&/g' <<<"$1")
  printf '(^|[^[:alnum:]])%s($|[^[:alnum:]])' "$t"
}
if name=$(id -un 2>/dev/null) && [[ -n $name ]]; then leak 1 "the local user name" -iF -- "$name"
else unread "pattern 1" "the local user name"; fi
if name=$(scutil --get LocalHostName 2>/dev/null) && [[ -n $name ]]; then leak 2 "the host name" -iF -- "$name"
else unread "pattern 2" "the host name"; fi
leak 3 "a path under /Users/" -F -- /Users/
leak 4 "a path under /home/" -F -- /home/
tz=$(readlink /etc/localtime 2>/dev/null) || tz=''
tz=${tz##*zoneinfo/}
case $tz in
  '' | /*) unread "patterns 5 and 6" "the host's time zone" ;;
  Etc/*) ;; # no place
  */*)
    leak 5 "the host's time zone" -iF -- "$tz"
    places=() parts=()
    IFS=/ read -r -a parts <<<"${tz#*/}" || true
    for p in ${parts[@]+"${parts[@]}"}; do
      [[ -z $p ]] || places+=(-e "$(word "$p")" -e "$(word "${p//_/ }")")
    done
    if ((${#places[@]})); then leak 6 "the host's time zone places" -iE "${places[@]}"
    else unread "pattern 6" "the host's time zone places"; fi
    ;;
  *) ;; # UTC, GMT: no place
esac
leak 7 "the battery's name or id" -E -- 'InternalBattery|\(id=[0-9]+\)'
# What summarize.py counted. It is the last line printed, after the VM is stopped.
counts=$(jq -r '.counts | "\(.failed_checks) failed checks, \(.failed_copies) failed copies (no answer), \(.slow_copies) slow copies, \(.off_target) off-target load readings during series, \(.missing_readings) missing readings"' \
  "$STAGE/summary.json" 2>/dev/null || true)
counts="[run] summarize.py counted ${counts:-nothing (no summary.json)}"
stop_vm
if ((rc != 0)); then
  echo "[run] the run is not clean, so ${OUTDIR#"$HERE"/}/ is unchanged; output stays in $STAGE" >&2
  echo "$counts" >&2
  exit 1
fi
rm -rf "$OUTDIR"
mv "$STAGE" "$OUTDIR"
echo "[run] results in ${OUTDIR#"$HERE"/}/ (summary.md, first-answer-vs-load.svg, vcpu-wait-vs-load.svg)"
echo "$counts"
