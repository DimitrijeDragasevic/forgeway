#!/usr/bin/env bash
# Reproduces the compute-fork measurement.
#
#   ./run.sh          full run, raw output to results/ (needs mains power)
#   ./run.sh --quick  every method once, output to quick-results/ (not committed)
#   ./run.sh --hunt N [MS [BUILD]]  test of the per-copy diagnostics:
#                     Firecracker copies probed during the restore, every one
#                     traced, until N have taken MS ms or more (default 1,000),
#                     of both builds or only BUILD (go or python); output to
#                     hunt-results/ (not committed)
#
# Creates the Lima VM mf-compute-fork from lima.yaml when it is missing,
# reuses it when it exists, and leaves it in the state it found it (a VM that
# was stopped is stopped again). Nothing is installed on the host: scripts are
# copied into the VM, and results are copied back out into a temporary staging
# directory. The staging directory replaces the output directory only when the
# run is clean: every check passed, every output file arrived, the host did not
# sleep (and its sleep log could be read), and the output names neither the
# local user nor the battery. Otherwise the output stays in staging, the
# output directory is left as it was, and the exit status is 1.
set -euo pipefail
# A sleeping Mac pauses the VM, and every timing taken across the pause is
# wrong, so the run holds the host awake (caffeinate is part of macOS).
if [[ -z ${MF_AWAKE:-} ]] && command -v caffeinate >/dev/null; then
  MF_AWAKE=1 exec caffeinate -i bash "$0" "$@"
fi
HERE=$(cd "$(dirname "$0")" && pwd)
VM=mf-compute-fork
GUEST_SRC=/tmp/mf-compute-fork
GUEST_OUT=/tmp/mf-compute-fork-out

# QUICK is set for every run that is not the full one (--quick and --hunt).
QUICK='' HUNT='' MEASURE_ARGS=()
case ${1:-} in
  "") OUTDIR=$HERE/results ;;
  --quick) QUICK=1 OUTDIR=$HERE/quick-results MEASURE_ARGS=(--quick) ;;
  --hunt)
    [[ ${2:-} =~ ^[1-9][0-9]*$ && ${3:-1} =~ ^[1-9][0-9]*$ && ${4:-go} =~ ^(go|python)$ && $# -le 4 ]] \
      || { echo "usage: $0 [--quick | --hunt N [MS [BUILD]]]" >&2; exit 2; }
    QUICK=1 HUNT=$2 OUTDIR=$HERE/hunt-results
    MEASURE_ARGS=(--hunt "$2" ${3:+"$3"} ${4:+--build "$4"}) ;;
  *) echo "usage: $0 [--quick | --hunt N [MS [BUILD]]]" >&2; exit 2 ;;
esac

command -v limactl >/dev/null || { echo "limactl not found: install Lima first" >&2; exit 1; }
# A Mac on battery that has idle-slept keeps returning to sleep even while
# caffeinate is held, so a full run starts only on mains power.
power_start=$(pmset -g batt | head -1)
if [[ -z $QUICK && $power_start != *"'AC Power'"* ]]; then
  echo "[run] a full run needs mains power; pmset says: $power_start" >&2
  exit 1
fi
# Which code makes the run: the commit, the number of uncommitted changes
# under this directory (a full run needs 0, so its results name a commit), and
# one SHA-256 over the tracked files of vm/ and src/ as they are copied in.
src_commit=$(git -C "$HERE" rev-parse HEAD)
src_dirty=$(git -C "$HERE" status --porcelain -- . | wc -l | tr -d ' ')
src_hash=$(cd "$HERE" && git ls-files -z -- vm src | xargs -0 shasum -a 256 | shasum -a 256 | cut -d' ' -f1)
if [[ -z $QUICK && $src_dirty != 0 ]]; then
  echo "[run] a full run needs a clean tree; uncommitted changes under ${HERE##*/}/:" >&2
  git -C "$HERE" status --short -- . >&2
  exit 1
fi
vm() { limactl shell --workdir / "$VM" -- "$@"; }
# Every Lima machine and its state, without the directory column (which holds
# the home directory, and so the user name).
machines() { limactl list --format '{{.Name}} {{.Status}} {{.VMType}} {{.Arch}} cpus={{.CPUs}} memory={{.Memory}}'; }

machines_start=$(machines)
status=$(limactl list --format '{{.Status}}' "$VM" 2>/dev/null || true)
if [[ -z $status ]]; then
  echo "[run] creating VM $VM"
  limactl create --name "$VM" --tty=false "$HERE/lima.yaml"
  status=Stopped
fi
started_here=0
if [[ $status != Running ]]; then
  echo "[run] starting VM $VM"
  limactl start --tty=false "$VM" >/dev/null 2>&1
  started_here=1
fi
stop_vm() { ((started_here)) && { echo "[run] stopping VM $VM"; limactl stop "$VM" >/dev/null 2>&1; }; true; }
trap stop_vm EXIT

vm sudo rm -rf "$GUEST_SRC" "$GUEST_OUT"
vm mkdir -p "$GUEST_SRC" "$GUEST_OUT"
limactl copy -r "$HERE/vm" "$HERE/src" "$VM:$GUEST_SRC/"
# The same hash taken over the copies inside the VM: what runs is what was hashed.
guest_hash=$( (cd "$HERE" && git ls-files -- vm src) |
  vm bash -c "cd $GUEST_SRC && xargs sha256sum | sha256sum | cut -d' ' -f1")
if [[ $guest_hash != "$src_hash" ]]; then
  echo "[run] the files in the VM do not match the source hash ($guest_hash against $src_hash)" >&2
  exit 1
fi

echo "[run] setup inside the VM"
vm sudo bash "$GUEST_SRC/vm/setup.sh"

STAGE=$(mktemp -d "${TMPDIR:-/tmp}/mf-compute-fork.XXXXXX")
# Every Lima machine's state every 30 s while the measurement runs, so the
# results show whether another machine ran beside it, and when.
sample_machines() {
  while :; do
    { date '+%Y-%m-%d %H:%M:%S'; machines | sed 's/^/  /'; } >>"$STAGE/lima-machines-during-run.txt"
    sleep 30
  done
}
sample_machines &
sampler=$!
# (The sampler is already gone after a normal end; under set -e a failed kill
# here would turn the exit status into 1.)
trap 'kill $sampler 2>/dev/null || true; stop_vm' EXIT
echo "[run] measuring (log: $STAGE/measure.log)"
rc=0
t_start=$(date '+%Y-%m-%d %H:%M:%S')
vm sudo bash "$GUEST_SRC/vm/measure.sh" --out "$GUEST_OUT" "${MEASURE_ARGS[@]}" 2>&1 | tee "$STAGE/measure.log" || rc=$?
t_end=$(date '+%Y-%m-%d %H:%M:%S')
kill $sampler 2>/dev/null || true
wait $sampler 2>/dev/null || true
((rc == 0)) || echo "[run] measure.sh exited $rc (failed checks or an error)" >&2
machines_end=$(machines)
{ echo "$t_end (end of the measurement)"; sed 's/^/  /' <<<"$machines_end"; } >>"$STAGE/lima-machines-during-run.txt"
# A full run is valid only with the Mac to itself: no other measurement
# machine (mf-*) may be Running in any sample or at the end.
others=$(awk -v vm="$VM" '$1 ~ /^mf-/ && $1 != vm && $2 == "Running"' "$STAGE/lima-machines-during-run.txt" | sort -u)
if [[ -n $others ]]; then
  if [[ -z $QUICK ]]; then
    echo "[run] other measurement machines were running during the run, so its timings are not valid:" >&2
    rc=1
  else
    echo "[run] note: other measurement machines were running during this test run:" >&2
  fi
  echo "$others" >&2
fi

# Any host sleep between start and end paused the VM in the middle of timings.
# A sleep log that cannot be read cannot show there was none.
slept='' sleeplog_ok=1
if pmlog=$(pmset -g log); then
  slept=$(awk -v s="$t_start" -v e="$t_end" \
    'substr($0,1,19) >= s && substr($0,1,19) <= e && $4 == "Sleep"' <<<"$pmlog")
else
  sleeplog_ok=0
  echo "[run] pmset -g log failed, so a host sleep during the run cannot be ruled out" >&2
fi
{
  echo "host: $(sysctl -n hw.model), $(sysctl -n machdep.cpu.brand_string), $(sysctl -n hw.ncpu) CPUs, $(($(sysctl -n hw.memsize) / 1073741824)) GiB"
  echo "host OS: macOS $(sw_vers -productVersion) ($(sw_vers -buildVersion))"
  echo "host Lima: $(limactl --version)"
  echo "host power at start: $power_start"
  echo "host power at end: $(pmset -g batt | head -1) ($(pmset -g batt | sed -n 2p | cut -f2))"
  echo "measurement ran: $t_start to $t_end (host local time)"
  echo "source commit: $src_commit"
  echo "uncommitted changes under measurements/compute-fork at start: $src_dirty"
  echo "source hash (SHA-256 over the sha256sum lines of the tracked files in vm/ and src/): $src_hash"
  if ((sleeplog_ok)); then
    echo "host Sleep entries in pmset -g log during the measurement: ${slept:-none}"
  else
    echo "host Sleep entries in pmset -g log during the measurement: unknown (pmset -g log failed)"
  fi
  echo "Lima machines at start:"
  sed 's/^/  /' <<<"$machines_start"
  echo "Lima machines at end:"
  sed 's/^/  /' <<<"$machines_end"
} >"$STAGE/versions.txt"
vm sudo bash "$GUEST_SRC/vm/versions.sh" >>"$STAGE/versions.txt" || { echo "[run] versions.sh failed" >&2; rc=1; }
# The VM's clock services, to show whether and when its wall clock was set
# during the run (durations use the monotonic clock; the wall clock places
# conntrack events and packet captures).
vm sudo journalctl -b --no-pager -o short-iso-precise -u chrony.service -u systemd-timesyncd.service \
  >"$STAGE/timesync-journal.txt" 2>&1 || true
vm sudo journalctl -b --no-pager -o short-iso-precise -u lima-guestagent.service --grep '(?i)time|clock' \
  >>"$STAGE/timesync-journal.txt" 2>&1 || true
if [[ -n $HUNT ]]; then
  # A hunt has only Firecracker copies: the trace report stands in for the summary.
  vm sudo python3 "$GUEST_SRC/vm/neigh_trace.py" report "$GUEST_OUT/samples.jsonl" >"$STAGE/trace-report.md" ||
    { echo "[run] neigh_trace.py report failed" >&2; rc=1; }
  outputs=(samples.jsonl)
else
  vm sudo python3 "$GUEST_SRC/vm/summarize.py" "$GUEST_OUT" >/dev/null || { echo "[run] summarize.py failed" >&2; rc=1; }
  outputs=(samples.jsonl summary.json summary.md conntrack-events.txt)
fi
for f in "${outputs[@]}"; do
  limactl copy "$VM:$GUEST_OUT/$f" "$STAGE/$f" || { echo "[run] $f is missing in the VM" >&2; rc=1; }
done
for d in pcap console; do
  limactl copy -r "$VM:$GUEST_OUT/$d" "$STAGE/" || { echo "[run] $d/ is missing in the VM" >&2; rc=1; }
done
# The output is committed, so it must not name the local user (Lima names the
# VM's user after the host's) nor carry the battery's id.
if grep -rqiF "$(id -un)" "$STAGE"; then
  echo "[run] the output contains the local user name:" >&2
  grep -rliF "$(id -un)" "$STAGE" >&2
  rc=1
fi
if grep -rqE 'InternalBattery|\(id=[0-9]+\)' "$STAGE"; then
  echo "[run] the output contains the battery's id" >&2
  rc=1
fi
if [[ -n $slept ]]; then
  echo "[run] the host slept during the measurement; its timings are not valid:" >&2
  echo "$slept" >&2
  rc=1
fi
((sleeplog_ok)) || rc=1
if ((rc != 0)); then
  echo "[run] the run is not clean, so ${OUTDIR#$HERE/}/ is unchanged; output stays in $STAGE" >&2
  exit 1
fi
# Notes kept from earlier runs (earlier-run-*) are not output of this run; carry them over.
for f in "$OUTDIR"/earlier-run-*; do [[ -e $f ]] && mv "$f" "$STAGE/"; done
rm -rf "$OUTDIR"
mv "$STAGE" "$OUTDIR"
echo "[run] results in ${OUTDIR#$HERE/}/ (summary.md)"
