#!/usr/bin/env bash
# Record-replay measurement. Runs everything inside the Lima VM
# mf-record-replay (created on first use, reused after) and brings the raw
# output back. Nothing is installed on the host and no host directory is
# mounted in the VM: sources go in and results come out through limactl shell.
#
#   run.sh           full run (about 25 minutes)  -> results/
#   run.sh --quick   every method once, 3 replays per cell (a few minutes) -> results-quick/
#
# Either form works from any directory. The VM is stopped when the script
# ends, whether it succeeds or not.
set -euo pipefail
SELF="$(cd "$(dirname "$0")" && pwd)/$(basename "$0")"
cd "$(dirname "$SELF")"

# Keep the host awake: while the host sleeps the VM is paused, and a run that
# straddles a sleep mixes a pause into its timings.
if [ -z "${RR_AWAKE:-}" ] && command -v caffeinate >/dev/null; then
  RR_AWAKE=1 exec caffeinate -i "$SELF" "$@"
fi

VM=mf-record-replay
QUICK=
DEST=results
LIMIT_S=5400 # the bench is abandoned after this long (a full run takes about 25 minutes)
if [ "${1:-}" = "--quick" ]; then QUICK=--quick; DEST=results-quick; LIMIT_S=1200; fi
DEST="$PWD/$DEST"

# For test/exits.sh only, which runs the host side without a VM: RR_TEST_VM is
# a directory that stands in for the VM's home (and holds the results),
# RR_TEST_BENCH replaces the bench command (no single quotes), RR_TEST_PMSET_LOG
# replaces the output of pmset -g log, RR_TEST_LIMIT_S the time limit.
FAKE=${RR_TEST_VM:-}
LIMIT_S=${RR_TEST_LIMIT_S:-$LIMIT_S}
BENCH=${RR_TEST_BENCH:-"python3 ~/rr/vm/bench.py --out ~/rr/out $QUICK"}

if [ -n "$FAKE" ]; then
  in_vm() { HOME="$FAKE" bash -c "$1"; }
  DEST="$FAKE/$(basename "$DEST")"
else
  vms=$(limactl list -q 2>/dev/null || true)
  if ! printf '%s\n' "$vms" | grep -qx "$VM"; then
    limactl create --name="$VM" --vm-type=vz --cpus=4 --memory=4 --disk=20 \
      --mount-none --plain --tty=false template://ubuntu-26.04
  fi
  if [ "$(limactl list --format '{{.Status}}' "$VM")" != Running ]; then
    limactl start --tty=false "$VM"
  fi
  trap 'limactl stop "$VM" >/dev/null 2>&1 || true' EXIT
  in_vm() { limactl shell --workdir=/ "$VM" bash -c "$1"; }
fi

START=$(date '+%Y-%m-%d %H:%M:%S')
BATT_START=$(pmset -g batt 2>/dev/null || true)

COPYFILE_DISABLE=1 tar --no-xattrs -cf - src vm |
  in_vm 'mkdir -p ~/rr && rm -rf ~/rr/src ~/rr/vm && tar -xf - -C ~/rr'
[ -n "$FAKE" ] || in_vm 'bash ~/rr/vm/provision.sh'

# The bench runs detached inside the VM and the host only polls for its exit
# status, so a dropped SSH session (the host sleeping, for one) does not end
# the run. The VM's clock stops while the host sleeps, so timings taken inside
# it do not include the pause.
# Only the setsid command goes in the background (the braces): backgrounding
# the whole && list would leave a shell holding the session open until the
# bench ends.
in_vm "rm -rf ~/rr/out && mkdir -p ~/rr/out && { setsid nohup bash -c '{ $BENCH; } > ~/rr/out/console.log 2>&1; echo \$? > ~/rr/out/exit-status' >/dev/null 2>&1 < /dev/null & }"
shown=0
began=$SECONDS
until in_vm 'test -f ~/rr/out/exit-status' 2>/dev/null; do
  if [ $((SECONDS - began)) -gt "$LIMIT_S" ]; then
    echo "the bench did not finish within ${LIMIT_S}s; stopping it" >&2
    in_vm 'pkill -f "rr/vm/bench.py" || true' || true
    exit 4
  fi
  sleep 15
  n=$(in_vm "wc -l < ~/rr/out/console.log" 2>/dev/null || echo "$shown")
  if [ "$n" -gt "$shown" ]; then in_vm "sed -n '$((shown + 1)),${n}p' ~/rr/out/console.log" 2>/dev/null && shown=$n; fi
done
in_vm "sed -n '$((shown + 1)),\$p' ~/rr/out/console.log" || true
status=$(in_vm 'cat ~/rr/out/exit-status')

END=$(date '+%Y-%m-%d %H:%M:%S')

# The output lands in a staging directory and replaces $DEST only once the
# sleep check has accepted it, so a rejected run never sits in results/.
STAGE="$DEST.incoming"
rm -rf "$STAGE" && mkdir -p "$STAGE"
in_vm 'tar -C ~/rr/out -cf - .' | tar -xf - -C "$STAGE"

# The host, its power source and every host sleep during the run. A run that
# overlaps a sleep is not accepted: exit 3.
slept=
{
  echo "host model: $(sysctl -n machdep.cpu.brand_string 2>/dev/null || echo unknown), $(sysctl -n hw.ncpu 2>/dev/null) cores, $(( $(sysctl -n hw.memsize 2>/dev/null || echo 0) / 1073741824 )) GiB"
  echo "host OS: $(sw_vers -productName 2>/dev/null) $(sw_vers -productVersion 2>/dev/null) ($(uname -sr))"
  echo "lima: $(limactl --version 2>/dev/null)"
  echo "run start $START"; echo "run end   $END"
  echo "power at start:"; echo "$BATT_START"
  echo "power at end:"; pmset -g batt 2>/dev/null || true
  echo "host sleep entries between start and end (pmset -g log):"
  if [ -n "${RR_TEST_PMSET_LOG:-}" ] || command -v pmset >/dev/null; then
    slept=$({ if [ -n "${RR_TEST_PMSET_LOG:-}" ]; then cat "$RR_TEST_PMSET_LOG"; else pmset -g log; fi; } |
      awk -v s="$START" -v e="$END" '{t = $1 " " $2} t >= s && t <= e && $4 == "Sleep" {print}')
  fi
  echo "${slept:-none}"
} > "$STAGE/host.txt"
if [ -n "$slept" ]; then
  echo "the host slept during the run; output kept in $STAGE, not in $DEST" >&2
  exit 3
fi
rm -rf "$DEST" && mv "$STAGE" "$DEST"
echo "results in $DEST (bench exit $status)"
exit "$status"
