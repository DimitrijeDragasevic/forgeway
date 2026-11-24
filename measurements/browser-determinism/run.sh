#!/usr/bin/env bash
# Browser determinism measurement. Usage: run.sh [--quick]
#   --quick  5 runs per page per mode, output in .quick-results/ (not committed)
#   (none)   100 runs per page per mode, output in results/ (committed), or in $RESULTS_DIR if set
# Creates the Lima VM mf-browser-determinism if missing, reuses it otherwise, and leaves it in the state
# it was found in (a VM that run.sh had to start is stopped again). Nothing is installed on the host.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
VM=mf-browser-determinism
MODE=full; DEST="$HERE/${RESULTS_DIR:-results}"  # RESULTS_DIR: repeat runs go to their own folder
if [ "${1:-}" = "--quick" ]; then MODE=quick; DEST="$HERE/.quick-results"; fi

command -v limactl >/dev/null || { echo "limactl not found" >&2; exit 1; }
state=$(limactl list --format '{{.Status}}' "$VM" 2>/dev/null || true)
if [ -z "$state" ]; then
  echo "creating VM $VM"
  limactl create --name="$VM" --vm-type=vz --arch=aarch64 --cpus=4 --memory=4 --disk=30 \
    --mount-none --containerd=none --tty=false template:ubuntu-24.04
  state=Stopped
fi
if [ "$state" != Running ]; then
  echo "starting VM $VM"
  limactl start "$VM" --tty=false
  trap 'echo "stopping VM $VM"; limactl stop "$VM"' EXIT
fi

START_TS=$(date '+%Y-%m-%d %H:%M:%S')
"$HERE/vm/sync.sh"
limactl shell "$VM" -- bash bd/vm/provision.sh
limactl shell "$VM" -- bash bd/vm/exec.sh bash vm/measure.sh "$MODE"

# Output is staged in an untracked folder and moved into place only after the host-sleep check accepts the run.
STAGE="$HERE/.staging"; rm -rf "$STAGE"; mkdir -p "$STAGE"
limactl shell "$VM" -- bash -c "tar -C \$HOME/bd/res/$MODE -cf - ." | tar -C "$STAGE" -xf - 2>/dev/null
# Host power record: a VM is paused while the host sleeps, which would change timing-dependent results.
END_TS=$(date '+%Y-%m-%d %H:%M:%S')
{
  echo "run window: $START_TS .. $END_TS"; pmset -g batt | head -2
  echo "host Sleep entries in the window (pmset -g log):"
  pmset -g log | awk -v s="$START_TS" -v e="$END_TS" '$3 ~ /^[+-][0-9]+$/ && $4 == "Sleep" && ($1 " " $2) >= s && ($1 " " $2) <= e' | cut -c1-200
  echo "(end of list)"
} > "$STAGE/host-power.txt"
{
  echo "host model: $(sysctl -n hw.model), $(sysctl -n machdep.cpu.brand_string), $(( $(sysctl -n hw.memsize) / 1073741824 )) GB memory"
  echo "host macOS: $(sw_vers -productVersion) (build $(sw_vers -buildVersion))"
  echo "lima: $(limactl --version)"
  echo "vm: $VM, vz, $(limactl list --format '{{.CPUs}} CPUs, {{.Memory}} bytes memory' "$VM")"
} > "$STAGE/host-info.txt"
if awk '/Sleep entries/{f=1;next} /end of list/{f=0} f' "$STAGE/host-power.txt" | grep -q .; then
  echo "HOST SLEPT during the run (see $STAGE/host-power.txt): results are not valid, repeat the run" >&2; exit 3
fi
rm -rf "$DEST"; mv "$STAGE" "$DEST"
echo "results in $DEST"
cat "$DEST/table.md"
