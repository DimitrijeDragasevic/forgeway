#!/usr/bin/env bash
# Record-replay measurement. Runs everything inside the Lima VM
# mf-record-replay (created on first use, reused after) and brings the raw
# output back. Nothing is installed on the host and no host directory is
# mounted in the VM: sources go in and results come out through limactl shell.
#
#   ./run.sh           full run (about an hour)  -> results/
#   ./run.sh --quick   every method once, 3 replays per cell (a few minutes) -> results-quick/
#
# The VM is stopped when the script ends, whether it succeeds or not.
set -euo pipefail
cd "$(dirname "$0")"

VM=mf-record-replay
QUICK=
DEST=results
if [ "${1:-}" = "--quick" ]; then QUICK=--quick; DEST=results-quick; fi

if ! limactl list -q 2>/dev/null | grep -qx "$VM"; then
  limactl create --name="$VM" --vm-type=vz --cpus=4 --memory=4 --disk=20 \
    --mount-none --plain --tty=false template://ubuntu-26.04
fi
if [ "$(limactl list --format '{{.Status}}' "$VM")" != Running ]; then
  limactl start --tty=false "$VM"
fi
trap 'limactl stop "$VM" >/dev/null 2>&1 || true' EXIT

in_vm() { limactl shell --workdir=/ "$VM" bash -c "$1"; }

COPYFILE_DISABLE=1 tar --no-xattrs -cf - src vm |
  in_vm 'mkdir -p ~/rr && rm -rf ~/rr/src ~/rr/vm && tar -xf - -C ~/rr'
in_vm 'bash ~/rr/vm/provision.sh'

status=0
in_vm "rm -rf ~/rr/out && python3 ~/rr/vm/bench.py --out ~/rr/out $QUICK" || status=$?

rm -rf "$DEST" && mkdir -p "$DEST"
in_vm 'tar -C ~/rr/out -cf - .' | tar -xf - -C "$DEST"
echo "results in $(pwd)/$DEST (bench exit $status)"
exit "$status"
