#!/usr/bin/env bash
# Reproduces the compute-fork measurement.
#
#   ./run.sh          full run, raw output to results/
#   ./run.sh --quick  every method once, output to quick-results/ (not committed)
#
# Creates the Lima VM mf-compute-fork from lima.yaml when it is missing,
# reuses it when it exists, and leaves it in the state it found it (a VM that
# was stopped is stopped again). Nothing is installed on the host: scripts are
# copied into the VM, and results are copied back out, first into a temporary
# directory, which replaces the output directory only when the host did not
# sleep during the measurement.
set -euo pipefail
# A sleeping Mac pauses the VM, and every timing taken across the pause is
# wrong, so the run holds the host awake (caffeinate is part of macOS).
if [[ -z ${MF_AWAKE:-} ]] && command -v caffeinate >/dev/null; then
  MF_AWAKE=1 exec caffeinate -i "$0" "$@"
fi
HERE=$(cd "$(dirname "$0")" && pwd)
VM=mf-compute-fork
GUEST_SRC=/tmp/mf-compute-fork
GUEST_OUT=/tmp/mf-compute-fork-out

QUICK=
case ${1:-} in
  "") OUTDIR=$HERE/results ;;
  --quick) QUICK=--quick OUTDIR=$HERE/quick-results ;;
  *) echo "usage: $0 [--quick]" >&2; exit 2 ;;
esac

command -v limactl >/dev/null || { echo "limactl not found: install Lima first" >&2; exit 1; }
vm() { limactl shell --workdir / "$VM" -- "$@"; }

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

echo "[run] setup inside the VM"
vm sudo bash "$GUEST_SRC/vm/setup.sh"

STAGE=$(mktemp -d "${TMPDIR:-/tmp}/mf-compute-fork.XXXXXX")
echo "[run] measuring (log: $STAGE/measure.log)"
rc=0
t_start=$(date '+%Y-%m-%d %H:%M:%S')
power_start=$(pmset -g batt | head -1)
vm sudo bash "$GUEST_SRC/vm/measure.sh" --out "$GUEST_OUT" $QUICK 2>&1 | tee "$STAGE/measure.log" || rc=$?
t_end=$(date '+%Y-%m-%d %H:%M:%S')

# Any host sleep between start and end paused the VM in the middle of timings.
slept=$(pmset -g log | awk -v s="$t_start" -v e="$t_end" \
  'substr($0,1,19) >= s && substr($0,1,19) <= e && $4 == "Sleep"' || true)
{
  echo "host: $(sysctl -n hw.model), $(sysctl -n machdep.cpu.brand_string), $(sysctl -n hw.ncpu) CPUs, $(($(sysctl -n hw.memsize) / 1073741824)) GiB"
  echo "host OS: macOS $(sw_vers -productVersion) ($(sw_vers -buildVersion))"
  echo "host Lima: $(limactl --version)"
  echo "host power at start: $power_start"
  echo "host power at end: $(pmset -g batt | head -1) ($(pmset -g batt | sed -n 2p | cut -f2))"
  echo "measurement ran: $t_start to $t_end (host local time)"
  echo "host Sleep entries in pmset -g log during the measurement: ${slept:-none}"
  vm sudo bash "$GUEST_SRC/vm/versions.sh"
} >"$STAGE/versions.txt"
vm sudo python3 "$GUEST_SRC/vm/summarize.py" "$GUEST_OUT" >/dev/null || rc=1
for f in samples.jsonl summary.json summary.md conntrack-events.txt; do
  limactl copy "$VM:$GUEST_OUT/$f" "$STAGE/$f" || { echo "[run] $f is missing in the VM" >&2; rc=1; }
done
# The output is committed, so it must not name the local user (Lima names the
# VM's user after the host's).
if grep -rqiF "$(id -un)" "$STAGE"; then
  echo "[run] the output contains the local user name:" >&2
  grep -rliF "$(id -un)" "$STAGE" >&2
  rc=1
fi
if [[ -n $slept ]]; then
  echo "[run] the host slept during the measurement; its timings are not valid, so the output stays in $STAGE:" >&2
  echo "$slept" >&2
  exit 1
fi
# Notes kept from earlier runs (earlier-run-*) are not output of this run; carry them over.
for f in "$OUTDIR"/earlier-run-*; do [[ -e $f ]] && mv "$f" "$STAGE/"; done
rm -rf "$OUTDIR"
mv "$STAGE" "$OUTDIR"
echo "[run] results in ${OUTDIR#$HERE/}/ (summary.md); exit $rc"
exit "$rc"
