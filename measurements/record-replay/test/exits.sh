#!/usr/bin/env bash
# Runs run.sh's host side without a VM (RR_TEST_* variables, see run.sh) to
# prove its two rejections, each against a control that differs only in the
# condition:
#   exit 3 when pmset shows a host sleep inside the run, and the output is
#          then kept out of the results directory (control: no sleep -> exit 0);
#   exit 4 when the bench outlives the time limit (control: the same bench
#          inside a longer limit -> exit 0).
# macOS only, like run.sh. Takes about a minute.
set -uo pipefail
here=$(cd "$(dirname "$0")/.." && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
# The launch uses Linux setsid, which macOS lacks; a stand-in that just runs the command.
mkdir "$tmp/bin"
printf '#!/bin/sh\nexec "$@"\n' > "$tmp/bin/setsid"
chmod +x "$tmp/bin/setsid"
export PATH="$tmp/bin:$PATH" RR_AWAKE=1
failed=0

expect() { # name, wanted exit, got exit, extra condition (0 = holds)
  if [ "$3" = "$2" ] && [ "$4" = 0 ]; then echo "ok   $1 (exit $3)"; else echo "FAIL $1: exit $3, wanted $2, condition $4"; failed=1; fi
}

# A pmset log with one Sleep entry two seconds after now, so inside a run that lasts four.
sleep_log() {
  printf '%s +0100 Sleep               \tEntering Sleep state due to test\n' "$(date -v+2S '+%Y-%m-%d %H:%M:%S')" > "$1"
}

# exit 3, and the control without the sleep entry
for arm in sleep none; do
  vm="$tmp/vm-$arm"; mkdir "$vm"
  if [ "$arm" = sleep ]; then sleep_log "$tmp/pmset-$arm"; else : > "$tmp/pmset-$arm"; fi
  RR_TEST_VM="$vm" RR_TEST_BENCH="sleep 4; echo fake bench" RR_TEST_PMSET_LOG="$tmp/pmset-$arm" \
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

# exit 4, and the control with a limit the bench fits in
for arm in over within; do
  vm="$tmp/vm-$arm"; mkdir "$vm"; : > "$tmp/pmset-$arm"
  if [ "$arm" = over ]; then limit=3; else limit=60; fi
  RR_TEST_VM="$vm" RR_TEST_BENCH="sleep 20" RR_TEST_LIMIT_S=$limit RR_TEST_PMSET_LOG="$tmp/pmset-$arm" \
    "$here/run.sh" --quick > "$tmp/out-$arm" 2>&1
  s=$?
  if [ "$arm" = over ]; then
    [ ! -e "$vm/results-quick" ] && grep -q "did not finish within 3s" "$tmp/out-$arm"
    expect "bench past the time limit stopped" 4 "$s" $?
  else
    [ -e "$vm/results-quick/exit-status" ]
    expect "control: bench within the limit accepted" 0 "$s" $?
  fi
done
exit $failed
