#!/usr/bin/env bash
# Browser determinism measurement. Usage: run.sh [--quick]
#   --quick  5 runs per page per mode, output in .quick-results/ (not committed)
#   (none)   100 runs per page per mode, output in results/ (committed)
# Creates the Lima VM mf-browser-determinism if missing, reuses it otherwise, and leaves it in the state
# it was found in (a VM that run.sh had to start is stopped again). Nothing is installed on the host.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
VM=mf-browser-determinism
MODE=full; DEST="$HERE/results"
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

"$HERE/vm/sync.sh"
limactl shell "$VM" -- bash bd/vm/provision.sh
limactl shell "$VM" -- bash bd/vm/exec.sh bash vm/measure.sh "$MODE"

rm -rf "$DEST"; mkdir -p "$DEST"
limactl shell "$VM" -- bash -c "tar -C \$HOME/bd/res/$MODE -cf - ." | tar -C "$DEST" -xf - 2>/dev/null
echo "results in $DEST"
cat "$DEST/table.md"
