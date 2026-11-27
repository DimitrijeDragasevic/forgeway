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
#          touched (control: the arms above, which set RR_TEST_VM).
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
export PATH="$tmp/bin:$PATH" RR_AWAKE=1
failed=0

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
  vm="$tmp/vm-$arm"; mkdir "$vm"; : > "$tmp/pmset-$arm"
  if [ "$arm" = sleep ]; then bench="$(sleep_entry "$tmp/pmset-$arm"); sleep 2; echo fake bench"
  else bench="sleep 2; echo fake bench"; fi
  RR_TEST_VM="$vm" RR_TEST_BENCH="$bench" RR_TEST_PMSET_LOG="$tmp/pmset-$arm" \
    "$here/run.sh" --quick > "$tmp/out-$arm" 2>&1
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
  vm="$tmp/vm-$arm"; mkdir "$vm"; : > "$tmp/pmset-$arm"
  bench="sleep 20"; limit=3
  [ "$arm" = within ] && limit=3600
  [ "$arm" = over-slept ] && bench="$(sleep_entry "$tmp/pmset-$arm"); sleep 20"
  RR_TEST_VM="$vm" RR_TEST_BENCH="$bench" RR_TEST_LIMIT_S=$limit RR_TEST_PMSET_LOG="$tmp/pmset-$arm" \
    "$here/run.sh" --quick > "$tmp/out-$arm" 2>&1
  s=$?
  case $arm in
    over)
      [ ! -e "$vm/results-quick" ] && [ -e "$vm/results-quick.incoming/host.txt" ] &&
        grep -q "did not finish within 3s" "$tmp/out-$arm" && group_gone "$vm"
      expect "bench past the time limit stopped, its processes gone, output only in staging" 4 "$s" $? ;;
    within)
      [ -e "$vm/results-quick/exit-status" ]
      expect "control: bench within the limit accepted" 0 "$s" $? ;;
    over-slept)
      [ ! -e "$vm/results-quick" ] && grep -q "the host slept" "$tmp/out-$arm" && group_gone "$vm"
      expect "limit passed during a host sleep reported as the sleep" 3 "$s" $? ;;
  esac
done

# exit 2: a test variable without RR_TEST_VM. limactl is replaced by a stand-in
# that leaves a mark, which proves the refusal comes before any VM is touched.
printf '#!/bin/sh\ntouch "%s/limactl-called"\nexit 1\n' "$tmp" > "$tmp/bin/limactl"
chmod +x "$tmp/bin/limactl"
RR_TEST_PMSET_LOG=/dev/null "$here/run.sh" --quick > "$tmp/out-stray" 2>&1
s=$?
grep -q "refusing to run: RR_TEST_PMSET_LOG set without RR_TEST_VM" "$tmp/out-stray" && [ ! -e "$tmp/limactl-called" ]
expect "test variable without RR_TEST_VM refused before the VM" 2 "$s" $?
exit $failed
