#!/usr/bin/env bash
# The real-app measurement. Stage A: restore an application's database, start the
# application with no route out of the VM, and time a scripted logged-in session.
# Stage C: record that session at the boundary and replay it against a fresh copy and
# against the recording alone. Stage D: the session's pages under each browser mode.
#
#   ./run.sh [--stage a|c|d] [--quick] [--profile DIR]
#
# --stage picks the stage (default a); stage A runs in the VM mf-real-app, stages C and
# D in mf-real-app-cd. --profile names a profile directory (default: sample/profile,
# the sample application in this directory). --quick makes two of every loop a full run
# repeats. See README.md.
#
# Each run has an id and a private folder: <notes_dir>/<run id> for a profile that
# names one (required outside this directory; for stages C and D, outside the
# repository), .runs/<run id> (git-ignored) for the sample. Everything the run produces
# stays there; recordings, screenshots and page dumps of stages C and D stay in the VM
# and are removed by its scrub. An accepted full run is copied to
# results/<profile name>/full (stage A) or results/<profile name>/stage-<c|d>/full; an
# accepted quick run of the sample to the same place under quick, which git ignores.
# Only fixed messages and numbers reach the terminal.
#
# Environment: MF_RUN_NAME names the run (default: date, time and process id); MF_FAULT=route_open,
# for tests/faults.sh only, leaves the route open (sample only; the run is never accepted);
# MF_CLEANUP_LIMIT, the seconds after which a command of the cleanup is ended (default 300).
set -euo pipefail

SLICE=$(cd "$(dirname "$0")" && pwd -P)
REPO=$(git -C "$SLICE" rev-parse --show-toplevel)
# shellcheck source=lib.sh
. "$SLICE/lib.sh"
MODE=full
STAGE=a
PROFILE=$SLICE/sample/profile

while (($#)); do
  case $1 in
    --quick) MODE=quick ;;
    --profile) PROFILE=${2:?--profile needs a directory}; shift ;;
    --stage) STAGE=${2:?--stage needs a, c or d}; shift ;;
    *) echo "usage: $0 [--stage a|c|d] [--quick] [--profile DIR]" >&2; exit 2 ;;
  esac
  shift
done
case $STAGE in
  a) VM=mf-real-app DATA_DISK=mf-real-app-data ;;
  c|d) VM=mf-real-app-cd DATA_DISK=mf-real-app-cd-data ;;
  *) echo "usage: $0 [--stage a|c|d] [--quick] [--profile DIR]" >&2; exit 2 ;;
esac
STAGE_UC=$(tr '[:lower:]' '[:upper:]' <<<"$STAGE")
PROFILE=$(cd "$PROFILE" && pwd -P)

say() { echo "[run] $*"; }
die() { echo "[run] $*" >&2; exit 1; }

# Keep the Mac from idle-sleeping while the run lasts; a sleep pauses the VM.
if [[ -z ${MF_CAFFEINATED:-} ]]; then
  again=(--stage "$STAGE" --profile "$PROFILE")
  [[ $MODE != quick ]] || again+=(--quick)
  MF_CAFFEINATED=1 exec caffeinate -i "$0" "${again[@]}"
fi

command -v limactl >/dev/null || die "limactl not found"
command -v jq >/dev/null || die "jq not found"
POWER_START=$(power_state)
[[ $POWER_START == ac ]] || die "refusing to run: not on AC power"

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
if [[ $STAGE != a && -n $NOTES ]]; then
  # The folder's physical path, from its nearest existing parent: nothing is made
  # before the refusal.
  have=$NOTES rest=''
  while [[ ! -d $have ]]; do rest=/$(basename "$have")$rest; have=$(dirname "$have"); done
  [[ $(cd "$have" && pwd -P)$rest/ != "$REPO"/* ]] || die "for stages C and D, notes_dir must be outside the repository"
  mkdir -p "$NOTES"
fi

FAULT=${MF_FAULT:-}
if [[ -n $FAULT ]]; then
  [[ $FAULT == route_open ]] || die "unknown fault"
  [[ $NAME == sample ]] || die "faults run with the sample only"
fi
RUN_NAME=${MF_RUN_NAME:-$(date '+%Y%m%d-%H%M%S')-$$}
[[ $RUN_NAME =~ ^[0-9a-z-]+$ ]] || die "the run id must be lower-case letters, digits and dashes"
CLEANUP_LIMIT=${MF_CLEANUP_LIMIT:-300}
[[ $CLEANUP_LIMIT =~ ^[1-9][0-9]*$ ]] || die "MF_CLEANUP_LIMIT must be a number of seconds"

# Stages C and D count the other slices' tools they copy with the slice's files.
dirty() { if [[ $STAGE == a ]]; then slice_dirty; else echo $(($(slice_dirty) + $(tools_dirty))); fi; }
DIRTY_START=$(dirty)
[[ $MODE == quick || $DIRTY_START == 0 ]] || die "refusing a full run: the slice has uncommitted changes"

if [[ -n $NOTES ]]; then PRIV=$NOTES/$RUN_NAME; else PRIV=$SLICE/.runs/$RUN_NAME; fi
[[ ! -e $PRIV ]] || die "the run's private folder exists already"
mkdir -p "$PRIV"; chmod 700 "$PRIV"
OUT=$PRIV/out
mkdir "$OUT"
say "profile $NAME, $MODE run $RUN_NAME"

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
# LIMIT is set during the cleanup only.
LIMIT=''
vm() {
  if [[ -n $LIMIT ]]; then limited "$LIMIT" limactl shell --workdir / "$VM" -- "$@" 2>>"$PRIV/vm-stderr.log"
  else limactl shell --workdir / "$VM" -- "$@" 2>>"$PRIV/vm-stderr.log"; fi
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
if [[ -z $status ]]; then
  if ! limactl disk list --format '{{.Name}}' 2>/dev/null | grep -qx "$DATA_DISK"; then
    limactl disk create "$DATA_DISK" --size 60GiB --format raw >>"$PRIV/limactl.log" 2>&1
  fi
  say "creating the VM"
  # lima.yaml names stage A's data disk; stages C and D attach their own.
  limactl create --name "$VM" --tty=false --set ".additionalDisks[0].name = \"$DATA_DISK\"" "$SLICE/lima.yaml" \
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

# Closes the route; with a label, keeps what the window contacted in the private folder
# and its count in the output.
close_route() {
  local label=${1:-} line
  if [[ -n $label ]]; then
    line=$(vm sudo bash /opt/mf/net.sh close "$VR/window-$label") || die "closing the route failed"
    echo "$label: ${line:-window destinations unknown}" >> "$OUT/route-windows.txt"
  else
    vm sudo bash /opt/mf/net.sh close >/dev/null || die "closing the route failed"
  fi
  OPEN=0
}

open_route() {
  vm sudo mkdir -p "$VR"
  if [[ $(vm sudo bash /opt/mf/net.sh state 2>/dev/null || echo open) == closed ]]; then
    vm sudo bash /opt/mf/net.sh open || die "opening the route was refused"
  fi
  OPEN=1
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
  local rc=$? r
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
    ((r == 0)) || unfinished "closing the route the fault test left open" "$r" "$route"
  fi
  if ((OPEN)); then
    r=0; vm sudo bash /opt/mf/net.sh close >/dev/null 2>&1 || r=$?
    ((r == 0)) || unfinished "closing the route out" "$r" "$route"
  fi
  if ((TOUCHED)); then
    if ((!FETCHED)); then
      r=0; fetch_outputs 2>>"$PRIV/vm-stderr.log" || r=$?
      ((r == 0)) || unfinished "fetching the run's files from the VM" "$r" "some of them may be missing from its private folder"
    fi
    r=0; vm sudo python3 -I /opt/mf/mf.py scrub >/dev/null || r=$?
    ((r == 0)) || unfinished "the scrub in the VM" "$r" \
      "the subject's data may stay on the VM's disks until the next run's first scrub"
    r=0; vm sudo rm -rf "$VR" || r=$?
    ((r == 0)) || unfinished "removing the run's folder in the VM" "$r" "its files stay in the VM; remove them with: limactl shell $VM sudo rm -rf $VR"
  fi
  # Waited for, so that the shell prints no job notice for it.
  if [[ -n $SAMPLER ]]; then kill "$SAMPLER" 2>/dev/null || true; wait "$SAMPLER" 2>/dev/null || true; fi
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
  # A VM created from an earlier lima.yaml gets the current boot provision (see lima.yaml).
  prov=$(limactl yq -o json -I0 '.provision' "$SLICE/lima.yaml") || die "reading lima.yaml failed"
  limactl edit --tty=false "$VM" --set ".provision = $prov" \
    >>"$PRIV/limactl.log" 2>&1 || die "updating the VM's boot provision failed"
  STARTED_HERE=1
  limactl start --tty=false --timeout 5m "$VM" >>"$PRIV/limactl.log" 2>&1 || die "the VM did not start"
fi
# Which machines run, every 30 s from here to the end of the run.
(while :; do machine_sample; sleep 30; done) > "$PRIV/machine-samples.txt" &
SAMPLER=$!

TOUCHED=1
say "copying the harness"
vm sudo mkdir -p /opt/mf
tar -C "$SLICE/guest" --exclude __pycache__ -cf - . | untar /opt/mf
if ! vm sudo test -e /var/lib/mf/setup-v2; then
  say "setup, with the route open"
  vm sudo python3 -I /opt/mf/mf.py scrub >/dev/null 2>&1 || die "the scrub before the setup failed; the route stays closed"
  open_route
  vm sudo bash -c 'bash /opt/mf/setup.sh > /var/log/mf-setup.log 2>&1' || die "setup failed; its log is in the VM"
  close_route setup
fi
if [[ $STAGE != a ]]; then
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
    vm sudo python3 -I /opt/mf/mf.py scrub >/dev/null 2>&1 || die "the scrub before the setup failed; the route stays closed"
    open_route
    vm sudo bash -c "bash /opt/mf/setup-cd.sh $CD_KEY > /var/log/mf-setup-cd.log 2>&1" \
      || die "setup of stages C and D failed; its log is in the VM"
    close_route setup-cd
  fi
fi
vm sudo python3 -I /opt/mf/mf.py scrub
vm sudo mkdir -p "$GP" "$VR"
tar -C "$PROFILE" -cf - . | untar "$GP"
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
  open_route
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
else
  w=$(vm sudo cat "/data/app/$NAME/install-window.txt" 2>/dev/null) || w=""
  w=${w#install: }
  echo "install, earlier run: ${w:-window destinations unknown}" >> "$OUT/route-windows.txt"
fi
close_route
if ! vm sudo bash /opt/mf/net.sh check > "$OUT/net-before-dump.txt"; then
  die "the route out is not closed; refusing to copy the dump or start anything"
fi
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

# ------------------------------------------------------------------ stage A, detached from this ssh session
if [[ -n $(vm systemctl list-units --no-legend --plain --state=active,activating 'mf-stage-*') ]]; then
  die "an earlier stage is still running in the VM"
fi
UNIT=mf-stage-$STAGE-$RUN_NAME
if [[ $STAGE == a ]]; then STAGE_PY=/opt/mf/mf.py; else STAGE_PY=/opt/mf/stage_cd.py; fi
vm sudo systemd-run --quiet --collect --unit="$UNIT" -p "StandardOutput=file:$VR/stdout" -p "StandardError=file:$VR/stderr" \
  bash -c "python3 -I $STAGE_PY stage-$STAGE $GP $MODE $RUN_NAME; echo $RUN_NAME \$? > $VR/exit"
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
fetch_outputs 2>>"$PRIV/vm-stderr.log" || die "fetching the run's files from the VM failed"
T_END=$(date '+%Y-%m-%d %H:%M:%S')
kill "$SAMPLER" 2>/dev/null || true
wait "$SAMPLER" 2>/dev/null || true
SAMPLER=''
machine_sample >> "$PRIV/machine-samples.txt"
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
{
  echo "host: $(sysctl -n hw.model), $(sysctl -n machdep.cpu.brand_string), $(sysctl -n hw.ncpu) CPUs, $(($(sysctl -n hw.memsize) / 1073741824)) GiB"
  echo "host OS: macOS $(sw_vers -productVersion) ($(sw_vers -buildVersion)); limactl $(limactl --version | grep -oE '[0-9]+(\.[0-9]+)+' | head -1)"
  echo "run: $MODE, $T_START to $T_END (host local time)"
  echo "commit: $COMMIT"
  echo "slice files changed, added or untracked: $DIRTY_START at start, $DIRTY_END at end"
  echo "sha256 over the slice's tracked files except results and the README: $SLICE_SHA"
  echo "sha256 over the profile's files: $PROFILE_SHA"
  if [[ $STAGE != a ]]; then
    echo "stage: $STAGE_UC"
    echo "sha256 over slice 3's tools as copied: $RR_SHA"
    echo "sha256 over slice 4's harness as copied: $HARNESS_SHA"
  fi
  echo "power: $POWER_START at start, $POWER_END at end"
  echo "sleep entries in the power log during the run: $n_sleep"
  echo "machine samples: $(judge_samples "$SAMPLES" "$VM")"
  echo "machine samples (host local time; the slices' machines by name, others counted):"
  awk -v slice=" $SLICE_VMS " '{
      line = "  " $1 " " $2 " " $3; others = 0
      for (i = 4; i <= NF; i++) { split($i, kv, "="); if (index(slice, " " kv[1] " ")) line = line " " $i; else if (kv[2] == "Running") others++ }
      print line " other machines running=" others }' "$SAMPLES"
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
  reject_reasons)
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
if [[ $MODE == full || -z $NOTES ]]; then
  if [[ $STAGE == a ]]; then REL=results/$NAME/$MODE; else REL=results/$NAME/stage-$STAGE/$MODE; fi
  DEST=$SLICE/$REL
  rm -rf "$DEST"; mkdir -p "$DEST"
  cp -R "$OUT"/. "$DEST"/
  say "accepted; results in $REL"
else
  say "accepted; a quick run of this profile stays in its private folder"
fi
gate
