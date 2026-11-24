#!/usr/bin/env bash
# Proofs for run.sh and the guest checks that need no measurement. Starts the VM for a few minutes.
#   1. check.py: every rule fails on a bad case (check.py --selftest, on the host)
#   2. a full run refuses to start on battery (MF_TEST_FORCE_BATTERY=1)
#   3. both sizes of --sizes "1gb 10gb" and the dump subject reach the guest with their arguments intact, and a
#      failed guest run (MF_TEST_GUEST_FAIL=1) leaves the accepted results in place
#   4. a Sleep entry in the host's log after the start, the user name or the battery id in a result file, or another mf-* machine
#      running during a run that must be made alone rejects the run
set -u -o pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
FAIL=0
ok() { echo "ok   $*"; }
bad() { echo "FAIL $*"; FAIL=1; }

python3 "$HERE/guest/check.py" --selftest >/dev/null && ok "check.py: every rule fails on its bad case" || bad "check.py --selftest"

OUT=$(MF_TEST_FORCE_BATTERY=1 "$HERE/run.sh" 2>&1); RC=$?
[ $RC = 4 ] && grep -q "refusing a full run: the host draws from 'Battery Power'" <<<"$OUT" && ok "full run refused on battery (exit 4)" || bad "battery refusal: exit $RC: $OUT"

T=$(mktemp -d "${TMPDIR:-/tmp}/mf-dbfork-test.XXXXXX")
printf 'not a real dump\n' > "$T/a dump with spaces.dump"
mkdir -p "$HERE/results-quick/pgbench-1gb"
SENT="$HERE/results-quick/pgbench-1gb/test-sentinel"
[ -e "$SENT" ] || echo "accepted before the test" > "$SENT"
BEFORE=$(cat "$SENT")
STAMP=$(date +%Y%m%d-%H%M%S)
MF_TEST_GUEST_FAIL=1 "$HERE/run.sh" --quick --sizes "1gb 10gb" --dump "$T/a dump with spaces.dump" --no-neon > "$T/run.out" 2>&1; RC=$?
[ $RC = 3 ] && ok "a failed guest run exits 3" || bad "failed guest run: exit $RC, expected 3 ($(tail -3 "$T/run.out"))"
[ "$(cat "$SENT" 2>/dev/null)" = "$BEFORE" ] && ok "accepted results-quick/pgbench-1gb left in place" || bad "accepted results changed"
for want in "pgbench:pgbench-1gb:68" "pgbench:pgbench-10gb:680" "dump:dump:/var/tmp/mf-dump/subject.dump"; do
  name=$(cut -d: -f2 <<<"$want")
  d=$(ls -d "$HERE"/rejected/*-"$name" 2>/dev/null | awk -v s="$HERE/rejected/$STAMP" '$0 >= s' | tail -1)
  [ -n "$d" ] && grep -qxF -- "$want" "$d/argv.txt" && grep -qxF -- "--quick" "$d/argv.txt" &&
    ok "guest received $want intact (rejected/$(basename "$d"))" || bad "guest arguments for $name: $(cat "$d/argv.txt" 2>/dev/null | tr '\n' ' ')"
done
# 4. a run during which the host slept, whose output holds the user name or battery id, or that did not run alone, is rejected
MF_TEST_GUEST_FAIL=1 MF_TEST_SLEEP_SINCE="2000-01-01 00:00:00" MF_TEST_PLANT_USER=1 MF_TEST_REQUIRE_ALONE=1 MF_TEST_FAKE_RUNNING=mf-test-other "$HERE/run.sh" --quick --sizes q1 --no-dump --no-neon > "$T/run2.out" 2>&1; RC=$?
grep -q "REJECTED (.*the host slept during the run" "$T/run2.out" && ok "a Sleep entry after the start rejects the run" || bad "sleep: exit $RC: $(tail -2 "$T/run2.out")"
grep -q "REJECTED (.*a result file contains a user name" "$T/run2.out" && ok "a user name in a result file rejects the run" || bad "user name: $(tail -2 "$T/run2.out")"
if pmset -g batt | grep -q 'id=[0-9]'; then
  grep -q "REJECTED (.*a result file contains the battery id" "$T/run2.out" && ok "the battery id in a result file rejects the run" || bad "battery id: $(tail -2 "$T/run2.out")"
else
  bad "this host reports no battery id, so the battery-id rejection is not proven here"
fi
grep -q "REJECTED (.*other machines ran during the run: [^;]*mf-test-other" "$T/run2.out" && ok "another mf-* machine running in a sample rejects a full run" || bad "made alone: $(tail -2 "$T/run2.out")"
d=$(ls -d "$HERE"/rejected/*-pgbench-q1 2>/dev/null | tail -1)
[ "$(grep -c 'mf-test-other' "$d/vm-samples.txt" 2>/dev/null)" -ge 1 ] && ok "machine samples recorded in vm-samples.txt" || bad "no machine samples in $d"
[ -n "$d" ] && ! grep -rq 'id=[0-9]' "$d/run-info.txt" && grep -q 'power source at start: .*; .*%' "$d/run-info.txt" && ok "power line recorded without the battery id" || bad "power line: $(grep power "$d/run-info.txt" 2>/dev/null)"
rm -f "$SENT"; rmdir "$HERE/results-quick/pgbench-1gb" 2>/dev/null
rm -rf "$T"
exit $FAIL
