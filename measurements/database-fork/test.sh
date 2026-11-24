#!/bin/bash
# Proofs for run.sh and the guest checks that need no measurement.
#   1. check.py: every rule fails on its bad case (check.py --selftest, on the host)
#   2. the full-run path of run.sh, under /bin/bash (3.2 on macOS), on a committed copy of this directory in a scratch
#      git repository, against stand-ins for limactl and pmset (test-host/): every refusal before the VM is touched,
#      every rejection, and acceptance of all three subjects. No VM; about 3 minutes.
#   3. with the VM: both sizes of --sizes "1gb 10gb" and the dump subject reach the real guest with their arguments
#      intact, and a failed guest run (MF_TEST_GUEST_FAIL=1) leaves the accepted results in place. Skipped with --no-vm.
set -u -o pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
NOVM=0; [ "${1:-}" = --no-vm ] && NOVM=1
FAIL=0
ok() { echo "ok   $*"; }
bad() { echo "FAIL $*"; FAIL=1; }

# ---- 1
python3 "$HERE/guest/check.py" --selftest >/dev/null && ok "check.py: every rule fails on its bad case" || bad "check.py --selftest"

# ---- 2
FP=$(mktemp -d "${TMPDIR:-/tmp}/mf-dbfork-fullpath.XXXXXX")
REPO=$FP/repo/measurements/database-fork
mkdir -p "$REPO/results/pgbench-1gb" "$FP/tmp"
cp "$HERE/run.sh" "$HERE/.gitignore" "$REPO/"
(cd "$HERE" && COPYFILE_DISABLE=1 tar --exclude __pycache__ -cf - guest) | tar -xf - -C "$REPO"
echo "accepted before the test" > "$REPO/results/pgbench-1gb/sentinel"
git -C "$FP/repo" init -q && git -C "$FP/repo" add -A &&
  git -C "$FP/repo" -c user.name=test -c user.email=test@invalid commit -qm base || bad "scratch repository"
printf 'not a real dump\n' > "$FP/a dump.dump"
CASE=
# full NAME WANT_RC [VAR=value...] -- [run.sh args...]: one full run under /bin/bash against the stand-ins
full() {
  CASE=$1; local want=$2; shift 2
  local vars=(); while [ "$1" != -- ]; do vars+=("$1"); shift; done; shift
  rm -rf "$FP/stub"; mkdir -p "$FP/stub"
  env MF_STUB_DIR="$FP/stub" TMPDIR="$FP/tmp" PATH="$HERE/test-host/bin:$PATH" ${vars[@]+"${vars[@]}"} \
    /bin/bash "$REPO/run.sh" "$@" > "$FP/$CASE.out" 2>&1
  RC=$?
  # each case starts from the committed copy: an accepted subject leaves results/ changed, which refuses the next full run
  RES=$FP/results-$CASE; cp -R "$REPO/results" "$RES" 2>/dev/null
  git -C "$FP/repo" checkout -q -- . && git -C "$FP/repo" clean -fdq || bad "$CASE: could not reset the scratch repository"
  [ "$RC" = "$want" ] || { bad "$CASE: exit $RC, expected $want: $(tail -2 "$FP/$CASE.out" | tr '\n' ' ')"; return 1; }
}
has() { grep -q -- "$1" "$FP/$CASE.out" && ok "$CASE${2:+: $2}" || bad "$CASE: no '$1' in: $(tail -2 "$FP/$CASE.out" | tr '\n' ' ')"; }
vm_untouched() { ! grep -qE '^(create|start|shell)' "$FP/stub/limactl-calls.txt" 2>/dev/null && ok "$CASE: refused before the VM was created, started or used" || bad "$CASE: the VM was touched"; }
last_rejected() { ls -d "$REPO"/rejected/*-"$1" 2>/dev/null | tail -1; }
sentinel() { [ "$(cat "$RES/pgbench-1gb/sentinel" 2>/dev/null)" = "accepted before the test" ] && ok "$CASE: accepted results left in place" || bad "$CASE: accepted results changed"; }

full refuse-battery 4 "MF_STUB_POWER=Battery Power" -- --sizes 1gb --no-dump && { has "refusing a full run: the host draws from 'Battery Power'"; vm_untouched; }
touch "$REPO/guest/uncommitted.py"
full refuse-uncommitted 4 -- --sizes 1gb --no-dump && { has "refusing a full run: 1 uncommitted change"; vm_untouched; }
full refuse-running-at-start 4 MF_STUB_RUNNING_AT=1 -- --sizes 1gb --no-dump && { has "refusing a full run: other machines are running: mf-other$"; vm_untouched; }
full refuse-listing-failed-at-start 4 MF_STUB_LIST_FAIL_AT=1 -- --sizes 1gb --no-dump && { has "refusing a full run: limactl list failed"; vm_untouched; }

# listing calls: 1 at the start, then one sample about every 30 s during the run, then one at the end
full reject-running-at-sample 3 MF_STUB_GUEST_S=40 MF_STUB_RUNNING_AT=2 -- --sizes 1gb --no-dump &&
  { has "REJECTED (other machines ran during the run: mf-other)"; sentinel
    grep -qE '^[0-9:]+ mf-other$' "$(last_rejected pgbench-1gb)/vm-samples.txt" && ok "$CASE: the sample during the run is in vm-samples.txt" || bad "$CASE: vm-samples.txt"; }
full reject-running-at-end 3 MF_STUB_RUNNING_AT=2 -- --sizes 1gb --no-dump &&
  { has "REJECTED (other machines ran during the run: mf-other)"; sentinel
    grep -qE '^[0-9:]+ mf-other \(end\)$' "$(last_rejected pgbench-1gb)/vm-samples.txt" && ok "$CASE: the end sample is in vm-samples.txt" || bad "$CASE: vm-samples.txt"; }
full reject-listing-failed 3 MF_STUB_LIST_FAIL_AT=2 -- --sizes 1gb --no-dump &&
  { has "REJECTED (a machine listing failed during the run)"; sentinel; }
full reject-sleep 3 MF_STUB_SLEEP=1 -- --sizes "1gb 10gb" --no-dump &&
  { has "REJECTED (the host slept during the run)"; sentinel
    ! grep -q "== pgbench-10gb" "$FP/$CASE.out" && ok "$CASE: no further subject runs after a sleep" || bad "$CASE: ran on after a sleep"; }
full reject-sleep-log-unreadable 3 MF_STUB_LOG_FAIL=1 -- --sizes 1gb --no-dump && { has "REJECTED (the sleep log could not be read)"; sentinel; }
full reject-user-name-and-battery-id 3 MF_STUB_PLANT=1 -- --sizes 1gb --no-dump &&
  { has "REJECTED (a result file contains a user name; a result file contains the battery id)"; sentinel; }
full reject-guest-failed-and-sleep 3 MF_STUB_GUEST_RC=1 MF_STUB_SLEEP=1 -- --sizes 1gb --no-dump &&
  { has "REJECTED (guest exit status 1 (checks: 1 failures); the host slept during the run)" "every reason is kept"; sentinel; }

full accept-all-subjects 0 -- --dump "$FP/a dump.dump" && {
  [ "$(grep -c '^accepted: ' "$FP/$CASE.out")" = 3 ] && ok "$CASE: pgbench-1gb, pgbench-10gb and dump accepted" || bad "$CASE: $(grep -E 'accepted|REJECTED' "$FP/$CASE.out" | tr '\n' ' ')"
  [ ! -e "$RES/pgbench-1gb/sentinel" ] && ok "$CASE: the accepted subject replaced the earlier one" || bad "$CASE: results/pgbench-1gb not replaced"
  for want in "pgbench-1gb pgbench:pgbench-1gb:68" "pgbench-10gb pgbench:pgbench-10gb:680" "dump dump:dump:/var/tmp/mf-dump/subject.dump"; do
    d=$RES/${want%% *}
    grep -qxF -- "${want#* }" "$d/argv.txt" && ! grep -q -- --quick "$d/argv.txt" && ok "$CASE: guest received ${want#* } without --quick" || bad "$CASE: argv of ${want%% *}: $(tr '\n' ' ' < "$d/argv.txt")"
  done
  I=$RES/pgbench-1gb/run-info.txt
  grep -q '^power source at start: AC Power; .*%' "$I" && ! grep -q 'id=' "$I" && ok "$CASE: power line recorded without the battery id" || bad "$CASE: power line: $(grep power "$I")"
  grep -qE '^[0-9:]+ none \(end\)$' "$RES/pgbench-1gb/vm-samples.txt" && ok "$CASE: vm-samples.txt recorded" || bad "$CASE: vm-samples.txt"
  grep -q '^dump file: 16 bytes, sha256 ' "$RES/dump/run-info.txt" && ok "$CASE: dump size and hash recorded" || bad "$CASE: dump line"
  grep -qx 'guest clock steps by the Lima time sync during the run: 2' "$I" && ok "$CASE: guest clock steps counted" || bad "$CASE: $(grep 'clock steps' "$I")"
  grep -qx 'shell mf-database-fork -- sudo timedatectl set-ntp false' "$FP/stub/limactl-calls.txt" && ok "$CASE: NTP turned off in the guest" || bad "$CASE: no set-ntp false call"
}
rm -rf "$FP"

# ---- 3
[ $NOVM = 1 ] && { echo "skip step 3 (--no-vm)"; exit $FAIL; }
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
rm -f "$SENT"; rmdir "$HERE/results-quick/pgbench-1gb" 2>/dev/null
rm -rf "$T"
exit $FAIL
