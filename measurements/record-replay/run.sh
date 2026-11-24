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

# Keep the host awake: while the host sleeps the VM is paused, and a run that
# straddles a sleep mixes a pause into its timings.
if [ -z "${RR_AWAKE:-}" ] && command -v caffeinate >/dev/null; then
  RR_AWAKE=1 exec caffeinate -i "$0" "$@"
fi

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

START=$(date '+%Y-%m-%d %H:%M:%S')
BATT_START=$(pmset -g batt 2>/dev/null || true)

COPYFILE_DISABLE=1 tar --no-xattrs -cf - src vm |
  in_vm 'mkdir -p ~/rr && rm -rf ~/rr/src ~/rr/vm && tar -xf - -C ~/rr'
in_vm 'bash ~/rr/vm/provision.sh'

# The bench runs detached inside the VM and the host only polls for its exit
# status, so a dropped SSH session (the host sleeping, for one) does not end
# the run. The VM's clock stops while the host sleeps, so timings taken inside
# it do not include the pause.
in_vm "rm -rf ~/rr/out && mkdir -p ~/rr/out && setsid nohup bash -c 'python3 ~/rr/vm/bench.py --out ~/rr/out $QUICK > ~/rr/out/console.log 2>&1; echo \$? > ~/rr/out/exit-status' >/dev/null 2>&1 < /dev/null &"
shown=0
until in_vm 'test -f ~/rr/out/exit-status' 2>/dev/null; do
  sleep 15
  n=$(in_vm "wc -l < ~/rr/out/console.log" 2>/dev/null || echo "$shown")
  if [ "$n" -gt "$shown" ]; then in_vm "sed -n '$((shown + 1)),${n}p' ~/rr/out/console.log" 2>/dev/null && shown=$n; fi
done
in_vm "sed -n '$((shown + 1)),\$p' ~/rr/out/console.log" || true
status=$(in_vm 'cat ~/rr/out/exit-status')

END=$(date '+%Y-%m-%d %H:%M:%S')

rm -rf "$DEST" && mkdir -p "$DEST"
in_vm 'tar -C ~/rr/out -cf - .' | tar -xf - -C "$DEST"

# The host's power source and every host sleep during the run. A run that
# overlaps a sleep is not accepted: exit 3.
slept=
{
  echo "run start $START"; echo "run end   $END"
  echo "power at start:"; echo "$BATT_START"
  echo "power at end:"; pmset -g batt 2>/dev/null || true
  echo "host sleep entries between start and end (pmset -g log):"
  if command -v pmset >/dev/null; then
    slept=$(pmset -g log | awk -v s="$START" -v e="$END" \
      '{t = $1 " " $2} t >= s && t <= e && $4 == "Sleep" {print}')
  fi
  echo "${slept:-none}"
} > "$DEST/host.txt"
echo "results in $(pwd)/$DEST (bench exit $status)"
if [ -n "$slept" ]; then echo "the host slept during the run; see $DEST/host.txt" >&2; exit 3; fi
exit "$status"
