#!/usr/bin/env bash
# Runs run.sh's host side without a VM (RR_TEST_* variables, see run.sh) to
# prove its rejections, each against a control that differs only in the
# condition:
#   exit 3 when pmset shows a host sleep inside the run, and the output is
#          then kept out of the results directory (control: no sleep -> exit 0);
#   exit 4 when the bench outlives the time limit, with the bench's processes
#          gone and the output kept out of the results directory (control: the
#          same bench inside a longer limit -> exit 0);
#   exit 3, not 4, when the limit is passed and the host also slept;
#   exit 2 when a test variable is set without RR_TEST_VM, before any VM is
#          touched (control: the arms above, which set RR_TEST_VM);
#   exit 2 for a full run with uncommitted changes in this directory or in
#          ../lib/guest-quiet.py, with no bench run (control: the full runs
#          above, from a committed tree, whose host.txt names the commit and
#          the hashes; a quick run with the same change is not refused);
#   exit 11 when the guest's automatic package units cannot be masked, with no
#          bench run (control: every other arm, whose units are masked first);
#   exit 12 when the guest's packages change under the bench, a full or a
#          quick run, with the output kept out of the results directory
#          (control: the guest's state taken before the bench and compared
#          after it, unchanged -> exit 0).
# Each arm's guest is a stand-in (../lib/guest-quiet-standins) in its own
# directory, its units not yet masked. run.sh runs from a committed copy of this
# directory and ../lib in a scratch repository, so the clean-tree check of a
# full run sees only what an arm changes.
# The fake sleep entry is written by the fake bench itself, so it falls inside
# the run however long the host takes. macOS only, like run.sh. About two minutes.
set -uo pipefail
if [ -z "${EXITS_AWAKE:-}" ] && command -v caffeinate >/dev/null; then
  EXITS_AWAKE=1 exec caffeinate -i "$0" "$@"
fi
here=$(cd "$(dirname "$0")/.." && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
# The launch uses Linux setsid, which macOS lacks; a stand-in that does the
# same: a new session, so the bench leads its own process group.
mkdir "$tmp/bin"
printf '#!/bin/sh\nexec perl -MPOSIX -e '"'"'POSIX::setsid() or die "setsid: $!"; exec @ARGV or die "exec: $!"'"'"' "$@"\n' > "$tmp/bin/setsid"
chmod +x "$tmp/bin/setsid"
STANDINS="$here/../lib/guest-quiet-standins"
export PATH="$STANDINS:$tmp/bin:$PATH" RR_AWAKE=1
failed=0
repo="$tmp/repo"; mkdir -p "$repo"
cp -R "$here" "$repo/record-replay"; cp -R "$here/../lib" "$repo/lib"
rm -rf "$repo/record-replay/results-quick" "$repo/record-replay/results.incoming" "$repo/record-replay/results-quick.incoming"
git -C "$repo" init -q && git -C "$repo" add -A && git -C "$repo" -c user.name=t -c user.email=t@t commit -qm x || exit 1
rr="$repo/record-replay"
# guest NAME: makes the arm's stand-in guest and points the guest-quiet steps at it
guest() {
  export MF_GUEST_QUIET_ROOT="$tmp/guest-$1"
  python3 -I "$STANDINS/standin.py" make-guest
}

# No pipeline in the slice's shell ends in a reader that stops early (pipefail would turn a match into 141).
if python3 -I "$here/test/pipe_guard.py" > "$tmp/pipe-guard.out" 2>&1; then echo "ok   $(tail -1 "$tmp/pipe-guard.out")"; else echo "FAIL pipe_guard"; cat "$tmp/pipe-guard.out"; failed=1; fi

expect() { # name, wanted exit, got exit, extra condition (0 = holds)
  if [ "$3" = "$2" ] && [ "$4" = 0 ]; then echo "ok   $1 (exit $3)"; else echo "FAIL $1: exit $3, wanted $2, condition $4"; failed=1; fi
}
# A bench command that appends a pmset-style Sleep entry dated now to $1.
sleep_entry() {
  echo "printf \"%s +0100 Sleep               \\tEntering Sleep state due to test\\n\" \"\$(date \"+%Y-%m-%d %H:%M:%S\")\" >> $1"
}
# True when no process of the bench's process group is left (allowing it 5 s to exit).
group_gone() {
  local pg; pg=$(cat "$1/rr/bench.pid" 2>/dev/null) || return 1
  [ -n "$pg" ] || return 1
  for _ in 1 2 3 4 5 6 7 8 9 10; do kill -0 -- "-$pg" 2>/dev/null || return 0; sleep 0.5; done
  return 1
}

# exit 3, and the control without the sleep entry
for arm in sleep none; do
  vm="$tmp/vm-$arm"; mkdir "$vm"; : > "$tmp/pmset-$arm"; guest "$arm"
  if [ "$arm" = sleep ]; then bench="$(sleep_entry "$tmp/pmset-$arm"); sleep 2; echo fake bench"
  else bench="sleep 2; echo fake bench"; fi
  RR_TEST_VM="$vm" RR_TEST_BENCH="$bench" RR_TEST_PMSET_LOG="$tmp/pmset-$arm" \
    "$rr/run.sh" --quick > "$tmp/out-$arm" 2>&1
  s=$?
  if [ "$arm" = sleep ]; then
    [ ! -e "$vm/results-quick" ] && grep -q "Entering Sleep state due to test" "$vm/results-quick.incoming/host.txt"
    expect "host sleep during the run rejected, output only in staging" 3 "$s" $?
  else
    grep -q "fake bench" "$vm/results-quick/console.log" && [ ! -e "$vm/results-quick.incoming" ]
    expect "control: no sleep, output accepted" 0 "$s" $?
  fi
done

# exit 4, its control with a limit the bench fits in, and exit 3 when a sleep
# accompanies the passed limit
for arm in over within over-slept; do
  vm="$tmp/vm-$arm"; mkdir "$vm"; : > "$tmp/pmset-$arm"; guest "$arm"
  bench="sleep 20"; limit=3
  [ "$arm" = within ] && limit=3600
  [ "$arm" = over-slept ] && bench="$(sleep_entry "$tmp/pmset-$arm"); sleep 20"
  RR_TEST_VM="$vm" RR_TEST_BENCH="$bench" RR_TEST_LIMIT_S=$limit RR_TEST_PMSET_LOG="$tmp/pmset-$arm" \
    "$rr/run.sh" --quick > "$tmp/out-$arm" 2>&1
  s=$?
  case $arm in
    over)
      [ ! -e "$vm/results-quick" ] && [ -e "$vm/results-quick.incoming/host.txt" ] &&
        grep -q "did not finish within 3s" "$tmp/out-$arm" && group_gone "$vm"
      expect "bench past the time limit stopped, its processes gone, output only in staging" 4 "$s" $? ;;
    within)
      grep -q . "$vm/results-quick/exit-status"
      expect "control: bench within the limit accepted" 0 "$s" $? ;;
    over-slept)
      [ ! -e "$vm/results-quick" ] && grep -q "the host slept" "$tmp/out-$arm" && group_gone "$vm"
      expect "limit passed during a host sleep reported as the sleep" 3 "$s" $? ;;
  esac
done

# control: the units masked first, the guest's state taken before the bench and compared after it; one event log
# holds the guest's calls and the bench's line, in order
guest order; events="$tmp/events-order"; vm="$tmp/vm-order"; mkdir "$vm"
GQ_STANDIN_EVENTS="$events" RR_TEST_VM="$vm" RR_TEST_BENCH="echo bench >> $events; echo fake bench" RR_TEST_PMSET_LOG=/dev/null \
  "$rr/run.sh" > "$tmp/out-order" 2>&1
s=$?
mask=$(grep -n -x "systemctl mask apt-daily.timer apt-daily-upgrade.timer unattended-upgrades.service" "$events" | cut -d: -f1)
bench_at=$(grep -n -x bench "$events" | cut -d: -f1)
[ -n "$mask" ] && [ -n "$bench_at" ] && [ "$mask" -lt "$bench_at" ] && [ "$(wc -l < "$events")" -gt "$bench_at" ] &&
  grep -q "^guest package state from the measurement.s start to its end (.*): unchanged$" "$vm/results/host.txt" &&
  grep -qx "source commit: $(git -C "$repo" rev-parse HEAD)" "$vm/results/host.txt" &&
  grep -q "^uncommitted changes under measurements/record-replay and in .*guest-quiet.py at start: 0$" "$vm/results/host.txt" &&
  grep -q "^source hash (.*): [0-9a-f]\{64\}$" "$vm/results/host.txt" &&
  grep -qx "guest-quiet helper .* (not in the source hash): SHA-256 $(shasum -a 256 "$repo/lib/guest-quiet.sh" | cut -c1-64), SHA-256 $(shasum -a 256 "$repo/lib/guest-quiet.py" | cut -c1-64)" "$vm/results/host.txt"
expect "control: units masked before the bench, the guest's state compared after it, unchanged" 0 "$s" $?
# exit 11: the units cannot be masked; nothing runs
guest unmaskable; vm="$tmp/vm-unmaskable"; mkdir "$vm"
GQ_STANDIN_MASK_FAILS=1 RR_TEST_VM="$vm" RR_TEST_BENCH="touch $vm/bench-ran" RR_TEST_PMSET_LOG=/dev/null \
  "$rr/run.sh" --quick > "$tmp/out-unmaskable" 2>&1
s=$?
[ ! -e "$vm/bench-ran" ] && [ ! -e "$vm/results-quick" ] && grep -qx "not_masked apt-daily.timer" "$tmp/out-unmaskable"
expect "guest whose package units cannot be masked runs no bench" 11 "$s" $?
# exit 12: the guest's packages change under a full run, and an unattended upgrade under a quick one
for arm in dpkg unattended; do
  guest "changed-$arm"; vm="$tmp/vm-changed-$arm"; mkdir "$vm"; q=; [ $arm = unattended ] && q=--quick
  RR_TEST_VM="$vm" RR_TEST_BENCH="python3 -I $STANDINS/standin.py change $arm; echo fake bench" RR_TEST_PMSET_LOG=/dev/null \
    "$rr/run.sh" $q > "$tmp/out-changed-$arm" 2>&1
  s=$?
  d=results; [ $arm = unattended ] && d=results-quick
  [ ! -e "$vm/$d" ] && grep -q "changed or not read: " "$vm/$d.incoming/host.txt" && grep -q "package state changed during the bench" "$tmp/out-changed-$arm"
  expect "guest packages changed under the bench ($arm${q:+, quick}) rejected, output only in staging" 12 "$s" $?
done
# exit 2: a full run with an uncommitted change in this directory, or in the guest-quiet helper, runs no bench; the
# same change does not stop a quick run
for arm in slice helper quick; do
  f="$rr/vm/bench.py"; [ $arm = helper ] && f="$repo/lib/guest-quiet.py"
  cp "$f" "$tmp/keep"; echo "# changed" >> "$f"
  guest "dirty-$arm"; vm="$tmp/vm-dirty-$arm"; mkdir "$vm"; q=; [ $arm = quick ] && q=--quick
  RR_TEST_VM="$vm" RR_TEST_BENCH="touch $vm/bench-ran; echo fake bench" RR_TEST_PMSET_LOG=/dev/null \
    "$rr/run.sh" $q > "$tmp/out-dirty-$arm" 2>&1
  s=$?
  cp "$tmp/keep" "$f"
  case $arm in
    slice) [ ! -e "$vm/bench-ran" ] && grep -q "needs a clean tree" "$tmp/out-dirty-$arm" && grep -q " M vm/bench.py" "$tmp/out-dirty-$arm"
      expect "full run with an uncommitted change in the slice refused, no bench" 2 "$s" $? ;;
    helper) [ ! -e "$vm/bench-ran" ] && grep -q "needs a clean tree" "$tmp/out-dirty-$arm" && grep -q " M ../lib/guest-quiet.py" "$tmp/out-dirty-$arm"
      expect "full run with an uncommitted change in lib/guest-quiet.py refused, no bench" 2 "$s" $? ;;
    quick) [ -e "$vm/bench-ran" ] && grep -q "at start: 1$" "$vm/results-quick/host.txt"
      expect "control: a quick run with the same change runs, and records it" 0 "$s" $? ;;
  esac
done
unset MF_GUEST_QUIET_ROOT

# exit 2: a test variable without RR_TEST_VM. limactl is replaced by a stand-in
# that leaves a mark, which proves the refusal comes before any VM is touched.
printf '#!/bin/sh\ntouch "%s/limactl-called"\nexit 1\n' "$tmp" > "$tmp/bin/limactl"
chmod +x "$tmp/bin/limactl"
RR_TEST_PMSET_LOG=/dev/null "$rr/run.sh" --quick > "$tmp/out-stray" 2>&1
s=$?
grep -q "refusing to run: RR_TEST_PMSET_LOG set without RR_TEST_VM" "$tmp/out-stray" && [ ! -e "$tmp/limactl-called" ]
expect "test variable without RR_TEST_VM refused before the VM" 2 "$s" $?
exit $failed
