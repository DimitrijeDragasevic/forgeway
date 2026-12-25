#!/usr/bin/env bash
# Offline test suite for harness/lib.sh, harness/run.sh, and harness/proven.
#   bash harness/lib-test.sh
#
# Exercises every helper in lib.sh (both passing and failing outcomes, under
# `set -euo pipefail` to prove failed checks never abort a stage), check_no_leftovers
# (clean run, leaked background sleep, forgeway-plan-123 in TMPDIR, mock mount
# under $WORK, mock fw-harness-test process and limactl VM), scrub_record_text
# (host, user, HOME, TMPDIR, WORK, and repo root scrubbing), and run.sh end-to-end
# (proven=0 no-op, K>=2 --vm guard, dirty binary worktree refusal, dirty harness
# --record refusal, missing check ID / early-exit detection, --red pass and failure
# modes, env -i hermetic scrubbing of AWS_PROFILE / TF_CLI_ARGS, engine PATH
# isolation, and clean record emission).
set -uo pipefail

HARNESS_DIR="$(cd -P "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
REPO_ROOT="$(cd -P "$HARNESS_DIR/.." && pwd -P)"
LIB_SH="$HARNESS_DIR/lib.sh"
RUN_SH="$HARNESS_DIR/run.sh"
PROVEN_FILE="$HARNESS_DIR/proven"

# shellcheck source=harness/lib.sh
source "$LIB_SH"

W="$(mktemp -d "${TMPDIR:-/tmp}/harness-lib-test.XXXXXX")"
LEAKED_PIDS=()

cleanup() {
  local p
  for p in "${LEAKED_PIDS[@]:-}"; do
    [ -z "$p" ] && continue
    kill -TERM "-$p" 2>/dev/null || true
    kill -KILL "-$p" 2>/dev/null || true
    kill -KILL "$p" 2>/dev/null || true
  done
  rm -rf "$W"
}
trap cleanup EXIT

PASS_COUNT=0
FAIL_COUNT=0

assert_ok() {
  local label="$1"
  shift
  if "$@"; then
    PASS_COUNT=$((PASS_COUNT + 1))
  else
    printf 'FAIL: %s\n' "$label" >&2
    FAIL_COUNT=$((FAIL_COUNT + 1))
  fi
}

assert_Status_in_tsv() {
  local label="$1"
  local tsv="$2"
  local id="$3"
  local expected_status="$4"
  local actual
  actual="$(awk -F'\t' -v id="$id" '$1 == id { print $2 }' "$tsv")"
  if [ "$actual" = "$expected_status" ]; then
    PASS_COUNT=$((PASS_COUNT + 1))
  else
    printf 'FAIL: %s (check %s expected %s, got %s)\n' "$label" "$id" "$expected_status" "${actual:-<missing>}" >&2
    FAIL_COUNT=$((FAIL_COUNT + 1))
  fi
}

# ---------------------------------------------------------------------------
# 1. Verify harness/proven is a valid non-negative integer with matching stages, and run.sh 0 exits 0 cleanly.
# ---------------------------------------------------------------------------
proven_val="$(tr -d '[:space:]' < "$PROVEN_FILE")"
assert_ok "harness/proven is a non-negative integer" bash -c '[[ "$1" =~ ^[0-9]+$ ]]' _ "$proven_val"
if [[ "$proven_val" =~ ^[0-9]+$ ]] && [ "$proven_val" -ge 1 ]; then
  p_idx=1
  while [ "$p_idx" -le "$proven_val" ]; do
    assert_ok "stage s${p_idx}.sh exists for proven=$proven_val" [ -f "$HARNESS_DIR/stages/s${p_idx}.sh" ]
    assert_ok "stage s${p_idx}.coverage.md exists for proven=$proven_val" [ -f "$HARNESS_DIR/stages/s${p_idx}.coverage.md" ]
    p_idx=$((p_idx + 1))
  done
fi

zero_out="$(bash "$RUN_SH" 0 2>&1)"
zero_rc=$?
assert_ok "run.sh 0 exits 0" [ "$zero_rc" -eq 0 ]
assert_ok "run.sh 0 prints proven is 0 message" [ "$zero_out" = "proven is 0; no stages to run" ]

vm_guard_out="$(bash "$RUN_SH" 2 2>&1)"
vm_guard_rc=$?
assert_ok "run.sh 2 without --vm fails" [ "$vm_guard_rc" -ne 0 ]
assert_ok "run.sh 2 mentions --vm" grep -q -- "--vm" <<<"$vm_guard_out"

# ---------------------------------------------------------------------------
# 2. Test every assertion helper in lib.sh (including under set -euo pipefail).
# ---------------------------------------------------------------------------
TSV1="$W/unit-results.tsv"
: > "$TSV1"
mkdir -p "$W/files"
printf 'ok\n' > "$W/files/existing.txt"
ln -s "$W/files/does-not-exist" "$W/files/dangling-link"

(
  set -euo pipefail
  export HARNESS_RESULTS_FILE="$TSV1"

  pass_check "T-PASS" "explicit pass"
  fail_check "T-FAIL" $'explicit fail\nwith newline\tand tab'

  check_eq "T-EQ-OK" "alpha" "alpha" "equal strings pass"
  check_eq "T-EQ-BAD" "alpha" "beta" "unequal strings fail"

  check_ne "T-NE-OK" "alpha" "beta" "distinct strings pass"
  check_ne "T-NE-BAD" "same" "same" "identical strings fail"

  check_contains "T-CONT-OK" $'header\n[iac]\nengine = "tofu"' "[iac]" "literal bracket needle found"
  check_contains "T-CONT-BAD" "plain i a c text" "[iac]" "literal bracket needle missing"
  check_contains "T-CONT-EMPTY" "anything" "" "empty needle rejected"

  check_file_exists "T-FILE-OK" "$W/files/existing.txt" "existing file passes"
  check_file_exists "T-FILE-MISS" "$W/files/missing.txt" "missing file fails"
  check_file_exists "T-FILE-DANGLING" "$W/files/dangling-link" "dangling symlink fails check_file_exists"

  check_not_contains_with_control "T-NC-OK" "only tofu ran" "Terraform v1.17.2" "Terraform v" "absent with valid positive control"
  check_not_contains_with_control "T-NC-NEG-HAS" "Terraform v1.17.2" "Terraform v1.17.2" "Terraform v" "fails when negative contains needle"
  check_not_contains_with_control "T-NC-POS-LACKS" "only tofu ran" "also no engine version" "Terraform v" "fails when positive control lacks needle"
  check_not_contains_with_control "T-NC-EMPTY" "a" "b" "" "fails on empty needle"

  check_path_absent_with_control "T-PA-OK" "$W/files/missing.txt" "$W/files/existing.txt" "absent path with existing control passes"
  check_path_absent_with_control "T-PA-EXISTS" "$W/files/existing.txt" "$W/files/existing.txt" "fails when absent path exists"
  check_path_absent_with_control "T-PA-DANGLING" "$W/files/dangling-link" "$W/files/existing.txt" "fails when absent path is dangling symlink"
  check_path_absent_with_control "T-PA-NO-CTRL" "$W/files/missing.txt" "$W/files/also-missing.txt" "fails when positive control is missing"
  check_path_absent_with_control "T-PA-DANG-CTRL" "$W/files/missing.txt" "$W/files/dangling-link" "fails when positive control is dangling symlink"
)
subshell_rc=$?
assert_ok "all lib.sh checks completed without exiting under set -euo pipefail" [ "$subshell_rc" -eq 0 ]

line_count="$(wc -l < "$TSV1" | tr -d ' ')"
assert_ok "multiline failure message stayed single TSV line (21 checks = 21 lines)" [ "$line_count" -eq 21 ]

assert_Status_in_tsv "pass_check PASS" "$TSV1" "T-PASS" "PASS"
assert_Status_in_tsv "fail_check FAIL" "$TSV1" "T-FAIL" "FAIL"
assert_Status_in_tsv "check_eq pass" "$TSV1" "T-EQ-OK" "PASS"
assert_Status_in_tsv "check_eq fail" "$TSV1" "T-EQ-BAD" "FAIL"
assert_Status_in_tsv "check_ne pass" "$TSV1" "T-NE-OK" "PASS"
assert_Status_in_tsv "check_ne fail" "$TSV1" "T-NE-BAD" "FAIL"
assert_Status_in_tsv "check_contains pass" "$TSV1" "T-CONT-OK" "PASS"
assert_Status_in_tsv "check_contains fail" "$TSV1" "T-CONT-BAD" "FAIL"
assert_Status_in_tsv "check_contains empty needle fail" "$TSV1" "T-CONT-EMPTY" "FAIL"
assert_Status_in_tsv "check_file_exists pass" "$TSV1" "T-FILE-OK" "PASS"
assert_Status_in_tsv "check_file_exists missing fail" "$TSV1" "T-FILE-MISS" "FAIL"
assert_Status_in_tsv "check_file_exists dangling fail" "$TSV1" "T-FILE-DANGLING" "FAIL"
assert_Status_in_tsv "check_not_contains_with_control pass" "$TSV1" "T-NC-OK" "PASS"
assert_Status_in_tsv "check_not_contains_with_control neg fail" "$TSV1" "T-NC-NEG-HAS" "FAIL"
assert_Status_in_tsv "check_not_contains_with_control pos control fail" "$TSV1" "T-NC-POS-LACKS" "FAIL"
assert_Status_in_tsv "check_not_contains_with_control empty needle fail" "$TSV1" "T-NC-EMPTY" "FAIL"
assert_Status_in_tsv "check_path_absent_with_control pass" "$TSV1" "T-PA-OK" "PASS"
assert_Status_in_tsv "check_path_absent_with_control present fail" "$TSV1" "T-PA-EXISTS" "FAIL"
assert_Status_in_tsv "check_path_absent_with_control dangling fail" "$TSV1" "T-PA-DANGLING" "FAIL"
assert_Status_in_tsv "check_path_absent_with_control missing control fail" "$TSV1" "T-PA-NO-CTRL" "FAIL"
assert_Status_in_tsv "check_path_absent_with_control dangling control fail" "$TSV1" "T-PA-DANG-CTRL" "FAIL"

# ---------------------------------------------------------------------------
# 3. Test run_cmd capturing stdout, stderr, combined, and non-zero RC safely.
# ---------------------------------------------------------------------------
(
  set -euo pipefail
  run_cmd CMD_OK bash -c 'printf "out-ok\n"; printf "err-ok\n" >&2; exit 0'
  [ "$CMD_OK_RC" = "0" ]
  [ "$CMD_OK_OUT" = "out-ok" ]
  [ "$CMD_OK_ERR" = "err-ok" ]
  [[ "$CMD_OK_ALL" == *"out-ok"* ]]
  [[ "$CMD_OK_ALL" == *"err-ok"* ]]

  run_cmd CMD_FAIL bash -c 'printf "partial-out\n"; printf "boom-err\n" >&2; exit 42'
  [ "$CMD_FAIL_RC" = "42" ]
  [ "$CMD_FAIL_OUT" = "partial-out" ]
  [ "$CMD_FAIL_ERR" = "boom-err" ]
  [[ "$CMD_FAIL_ALL" == *"partial-out"* ]]
  [[ "$CMD_FAIL_ALL" == *"boom-err"* ]]
)
assert_ok "run_cmd captures OUT/ERR/ALL/RC without aborting on non-zero exit" [ "$?" -eq 0 ]

# ---------------------------------------------------------------------------
# 4. Test check_no_leftovers (clean, leaked sleep, forgeway-plan-123, mount, VM).
# ---------------------------------------------------------------------------
LO_WORK="$W/lo-work"
LO_TMP="$W/lo-tmp"
LO_MOCK="$W/lo-mock-bin"
mkdir -p "$LO_WORK" "$LO_TMP" "$LO_MOCK"

# Stand-in ps / mount / limactl controlled via $W/lo-state, so tests are 100%
# deterministic offline and inside sandboxes.
LO_STATE="$W/lo-state"
mkdir -p "$LO_STATE"
: > "$LO_STATE/ps"
: > "$LO_STATE/mount"
: > "$LO_STATE/lima"

cat > "$LO_MOCK/ps" <<EOF
#!/usr/bin/env bash
prev=""
target_pid=""
for arg in "\$@"; do
  if [ "\$prev" = "-p" ]; then
    target_pid="\$arg"
    break
  fi
  prev="\$arg"
done
if [ -n "\$target_pid" ]; then
  if /bin/ps "\$@" 2>/dev/null; then
    exit 0
  fi
  if command -v perl >/dev/null 2>&1; then
    perl -e 'my \$s = syscall(310, 0 + \$ARGV[0]); exit 1 if \$s <= 0; print "\$s\n";' "\$target_pid"
    exit \$?
  fi
  exit 1
fi
echo "    1     0     1     1 /sbin/launchd"
if /bin/ps -A -o pid= -o ppid= -o pgid= -o sess= -o args= 2>/dev/null | cut -c 1-512; then
  :
elif command -v perl >/dev/null 2>&1 && [ "\$(uname -s 2>/dev/null || true)" = "Darwin" ]; then
  perl -e '
    for (my \$p = 2; \$p <= 99999; \$p++) {
      next unless kill(0, \$p);
      my \$pg = syscall(151, \$p);
      my \$sd = syscall(310, \$p);
      next if \$pg < 0 || \$sd < 0;
      printf "%5d %5d %5d %5d live-proc-%d\n", \$p, 1, \$pg, \$sd, \$p;
    }
  ' 2>/dev/null || true
fi
cat "$LO_STATE/ps"
EOF
cat > "$LO_MOCK/mount" <<EOF
#!/usr/bin/env bash
echo "/dev/disk1 on / (apfs, local)"
cat "$LO_STATE/mount"
EOF
cat > "$LO_MOCK/limactl" <<EOF
#!/usr/bin/env bash
cat "$LO_STATE/lima"
EOF
chmod +x "$LO_MOCK/ps" "$LO_MOCK/mount" "$LO_MOCK/limactl"

# 4a. Clean state passes.
clean_diag="$(PATH="$LO_MOCK:$PATH" check_no_leftovers "$LO_WORK" "$LO_TMP" "999991")"
assert_ok "check_no_leftovers passes when clean" [ "$?" -eq 0 ]
assert_ok "check_no_leftovers emits empty output when clean" [ -z "$clean_diag" ]

# 4b. Real leaked background `sleep` in runner process group is caught!
if command -v setsid >/dev/null 2>&1; then
  setsid bash -c 'sleep 30 >/dev/null 2>&1 & exit 0' &
  sleep_runner_pid=$!
else
  perl -e 'setpgrp(0, 0) or die $!; exec @ARGV' -- bash -c 'sleep 30 >/dev/null 2>&1 & exit 0' &
  sleep_runner_pid=$!
fi
LEAKED_PIDS+=("$sleep_runner_pid")
wait "$sleep_runner_pid" 2>/dev/null || true

sleep_diag="$(PATH="$LO_MOCK:$PATH" check_no_leftovers "$LO_WORK" "$LO_TMP" "$sleep_runner_pid")"
sleep_rc=$?
kill -TERM "-$sleep_runner_pid" 2>/dev/null || true
kill -KILL "-$sleep_runner_pid" 2>/dev/null || true
sleep 0.1
assert_ok "check_no_leftovers catches real leaked background sleep" [ "$sleep_rc" -ne 0 ]
assert_ok "check_no_leftovers diagnostic mentions lingering process/pgid" grep -Eq "lingering (process|runner)" <<<"$sleep_diag"

# 4c. forgeway-plan-123 file in TMPDIR is caught!
touch "$LO_TMP/forgeway-plan-123"
plan_diag="$(PATH="$LO_MOCK:$PATH" check_no_leftovers "$LO_WORK" "$LO_TMP" "999991")"
plan_rc=$?
rm -f "$LO_TMP/forgeway-plan-123"
assert_ok "check_no_leftovers catches forgeway-plan-123 in TMPDIR" [ "$plan_rc" -ne 0 ]
assert_ok "check_no_leftovers names forgeway-plan-123" grep -q "forgeway-plan-123" <<<"$plan_diag"

# 4d. Mock mount output under $WORK (and ensuring sibling $WORK-other is NOT falsely flagged).
printf 'overlay on %s-other type overlay (rw)\n' "$LO_WORK" > "$LO_STATE/mount"
sibling_rc=0
PATH="$LO_MOCK:$PATH" check_no_leftovers "$LO_WORK" "$LO_TMP" "999991" >/dev/null || sibling_rc=$?
assert_ok "check_no_leftovers ignores sibling prefix path $LO_WORK-other" [ "$sibling_rc" -eq 0 ]

printf '/dev/disk9 on %s/mnt/fork (apfs, local)\n' "$LO_WORK" > "$LO_STATE/mount"
mnt_diag="$(PATH="$LO_MOCK:$PATH" check_no_leftovers "$LO_WORK" "$LO_TMP" "999991")"
mnt_rc=$?
: > "$LO_STATE/mount"
assert_ok "check_no_leftovers catches mount under WORK" [ "$mnt_rc" -ne 0 ]
assert_ok "check_no_leftovers diagnostic mentions mount" grep -q "lingering mount" <<<"$mnt_diag"

# 4e. Mock fw-harness-test process in ps AND limactl list.
printf '42424     1 42424 42424 /usr/local/bin/qemu-system-aarch64 -name fw-harness-test\n' > "$LO_STATE/ps"
vm_ps_diag="$(PATH="$LO_MOCK:$PATH" check_no_leftovers "$LO_WORK" "$LO_TMP" "999991")"
vm_ps_rc=$?
: > "$LO_STATE/ps"
assert_ok "check_no_leftovers catches fw-harness-test process in ps" [ "$vm_ps_rc" -ne 0 ]
assert_ok "check_no_leftovers diagnostic mentions fw-harness-test" grep -q "fw-harness-test" <<<"$vm_ps_diag"

printf 'fw-harness-s2|Running\nother-vm|Running\n' > "$LO_STATE/lima"
vm_lima_diag="$(PATH="$LO_MOCK:$PATH" check_no_leftovers "$LO_WORK" "$LO_TMP" "999991")"
vm_lima_rc=$?
: > "$LO_STATE/lima"
assert_ok "check_no_leftovers catches fw-harness-* VM in limactl" [ "$vm_lima_rc" -ne 0 ]
assert_ok "check_no_leftovers diagnostic mentions fw-harness-s2" grep -q "fw-harness-s2" <<<"$vm_lima_diag"

# 4f. F10: Leaked process in its OWN new process group (`setpgrp(0,0)`) spawned inside a
#     new session is STILL caught by check_no_leftovers via session matching!
F10_CHILD_PID_FILE="$W/f10-newpg-child.pid"
rm -f "$F10_CHILD_PID_FILE" "$LO_WORK/.runner_sess"
set +m
if command -v setsid >/dev/null 2>&1; then
  PATH="$LO_MOCK:$PATH" setsid bash -c '
    s="$(ps -o sess= -p "$$" 2>/dev/null || ps -o sid= -p "$$" 2>/dev/null || true)"
    s="${s//[[:space:]]/}"
    [ -n "$s" ] && printf "%s\n" "$s" > "$1/.runner_sess"
    perl -e '\''
      my $pid = fork();
      die $! unless defined $pid;
      if ($pid == 0) {
        setpgrp(0, 0) or die $!;
        open my $fh, ">", $ARGV[0] or die $!;
        print $fh "$$\n";
        close $fh;
        exec "sleep", "30";
      }
      select(undef, undef, undef, 0.02) while !-s $ARGV[0];
    '\'' "$2" >/dev/null 2>&1 </dev/null
    exit 0
  ' _ "$LO_WORK" "$F10_CHILD_PID_FILE" &
  f10_runner_pid=$!
else
  PATH="$LO_MOCK:$PATH" perl -MPOSIX=setsid -e 'POSIX::setsid() != -1 or die $!; exec @ARGV' -- bash -c '
    s="$(ps -o sess= -p "$$" 2>/dev/null || ps -o sid= -p "$$" 2>/dev/null || true)"
    s="${s//[[:space:]]/}"
    [ -n "$s" ] && printf "%s\n" "$s" > "$1/.runner_sess"
    perl -e '\''
      my $pid = fork();
      die $! unless defined $pid;
      if ($pid == 0) {
        setpgrp(0, 0) or die $!;
        open my $fh, ">", $ARGV[0] or die $!;
        print $fh "$$\n";
        close $fh;
        exec "sleep", "30";
      }
      select(undef, undef, undef, 0.02) while !-s $ARGV[0];
    '\'' "$2" >/dev/null 2>&1 </dev/null
    exit 0
  ' _ "$LO_WORK" "$F10_CHILD_PID_FILE" &
  f10_runner_pid=$!
fi
wait "$f10_runner_pid" 2>/dev/null || true
f10_child_pid="$(tr -d '[:space:]' < "$F10_CHILD_PID_FILE" 2>/dev/null || true)"
LEAKED_PIDS+=("$f10_runner_pid" "$f10_child_pid")

f10_pg_dead=0
if ! kill -0 "-$f10_runner_pid" 2>/dev/null; then
  f10_pg_dead=1
fi
assert_ok "F10 setup: runner process group is gone while child has its own pgid" [ "$f10_pg_dead" -eq 1 ]
assert_ok "F10 setup: leaked setpgrp child is alive" kill -0 "$f10_child_pid"

f10_sess_diag="$(PATH="$LO_MOCK:$PATH" check_no_leftovers "$LO_WORK" "$LO_TMP" "$f10_runner_pid")"
f10_sess_rc=$?
assert_ok "F10: check_no_leftovers catches setpgrp(0,0) child via .runner_sess" [ "$f10_sess_rc" -ne 0 ]
assert_ok "F10: check_no_leftovers diagnostic names leaked child pid" grep -q "pid=${f10_child_pid}" <<<"$f10_sess_diag"

rm -f "$LO_WORK/.runner_sess"
f10_nosessfile_diag="$(PATH="$LO_MOCK:$PATH" check_no_leftovers "$LO_WORK" "$LO_TMP" "$f10_runner_pid")"
f10_nosessfile_rc=$?
kill -KILL "-$f10_child_pid" 2>/dev/null || true
kill -KILL "$f10_child_pid" 2>/dev/null || true
sleep 0.1
assert_ok "F10: check_no_leftovers also catches setpgrp(0,0) child via numeric/getsid session match" [ "$f10_nosessfile_rc" -ne 0 ]
assert_ok "F10: getsid/sid match diagnostic names leaked child pid" grep -q "pid=${f10_child_pid}" <<<"$f10_nosessfile_diag"

# 4g. F10: Broken `ps` fails check_no_leftovers with a diagnostic instead of silently returning 0!
BROKEN_PS_BIN="$W/broken-ps-bin"
mkdir -p "$BROKEN_PS_BIN"
cat > "$BROKEN_PS_BIN/ps" <<'EOF'
#!/usr/bin/env bash
exit 1
EOF
chmod +x "$BROKEN_PS_BIN/ps"
broken_ps_diag="$(PATH="$BROKEN_PS_BIN:$LO_MOCK:$PATH" check_no_leftovers "$LO_WORK" "$LO_TMP" "999991")"
broken_ps_rc=$?
assert_ok "F10: check_no_leftovers fails when ps fails completely" [ "$broken_ps_rc" -ne 0 ]
assert_ok "F10: broken ps diagnostic mentions ps" grep -qi "ps" <<<"$broken_ps_diag"

# ---------------------------------------------------------------------------
# 5. Test scrub_record_text strips WORK, HOME, TMPDIR, repo root, USER, hostname.
# ---------------------------------------------------------------------------
FAKE_USER="privatesomeone"
FAKE_HOST="secret-macbook.local"
FAKE_HOME="/Users/privatesomeone"
FAKE_TMP="/var/folders/ab/cd+ef/T"
FAKE_WORK="$FAKE_TMP/forgeway-harness.12345"
FAKE_REPO="$FAKE_HOME/Desktop/projects/forgeway"

raw_sample="user=${FAKE_USER} host=${FAKE_HOST} short=secret-macbook work=${FAKE_WORK}/repo/forgeway.toml tmp=${FAKE_TMP}/x repo=${FAKE_REPO}/harness home=${FAKE_HOME}/.aws tool_git: git version 2.50.1 os_arch: darwin/arm64"
scrubbed_sample="$(
  WORK="$FAKE_WORK" \
  TMPDIR="$FAKE_TMP" \
  HOME="$FAKE_HOME" \
  REPO_ROOT="$FAKE_REPO" \
  HARNESS_ROOT="$FAKE_REPO/harness" \
  USER="$FAKE_USER" \
  HOSTNAME="$FAKE_HOST" \
  HARNESS_CALLER_HOST="$FAKE_HOST" \
  scrub_record_text "$raw_sample"
)"
assert_ok "scrub_record_text removes USER" test "${scrubbed_sample#*"$FAKE_USER"}" = "$scrubbed_sample"
assert_ok "scrub_record_text removes full HOST" test "${scrubbed_sample#*"$FAKE_HOST"}" = "$scrubbed_sample"
assert_ok "scrub_record_text removes short HOST" test "${scrubbed_sample#*secret-macbook}" = "$scrubbed_sample"
assert_ok "scrub_record_text removes WORK path" test "${scrubbed_sample#*"$FAKE_WORK"}" = "$scrubbed_sample"
assert_ok "scrub_record_text removes TMPDIR with '+' metachar" test "${scrubbed_sample#*"$FAKE_TMP"}" = "$scrubbed_sample"
assert_ok "scrub_record_text removes REPO_ROOT" test "${scrubbed_sample#*"$FAKE_REPO"}" = "$scrubbed_sample"
assert_ok "scrub_record_text removes HOME" test "${scrubbed_sample#*"$FAKE_HOME"}" = "$scrubbed_sample"
assert_ok "scrub_record_text preserves git version and darwin/arm64" grep -q "tool_git: git version 2.50.1 os_arch: darwin/arm64" <<<"$scrubbed_sample"

# 5b. F02 regression checks: no literal \2 on /tmp or /private, and common CI/VM words
#     (HOSTNAME=vm, USER=runner, USER=ci) never mangle structured tokens or workflow paths.
f02_tmp="$(scrub_record_text "before /tmp after and /private end")"
assert_ok "F02: scrub_record_text has no literal \\2" test "${f02_tmp#*'\2'}" = "$f02_tmp"
assert_ok "F02: scrub_record_text scrubs bare /tmp and /private cleanly" [ "$f02_tmp" = "before <PATH> after and <PATH> end" ]

f02_vm="$(HOSTNAME="vm" HARNESS_CALLER_HOST="vm" scrub_record_text "vm: 0")"
assert_ok "F02: HOSTNAME=vm does not mangle vm: 0" [ "$f02_vm" = "vm: 0" ]

f02_runner="$(USER="runner" LOGNAME="runner" HARNESS_CALLER_USER="runner" HOME="/home/runner" scrub_record_text "stage runner checked .github/workflows/ci.yml in /home/runner/work")"
assert_ok "F02: USER=runner preserves 'stage runner' and '.github/workflows/ci.yml' while scrubbing /home/runner" \
  [ "$f02_runner" = "stage runner checked .github/workflows/ci.yml in <HOME>/work" ]

f02_ci="$(USER="ci" LOGNAME="ci" HARNESS_CALLER_USER="ci" scrub_record_text ".github/workflows/ci.yml stage runner")"
assert_ok "F02: USER=ci does not mangle .github/workflows/ci.yml or stage runner" \
  [ "$f02_ci" = ".github/workflows/ci.yml stage runner" ]

# 5c. F01 regression check: eval "$(FORGEWAY_ENGINE_CACHE=... bash scripts/fetch-engines.sh)"
#     exports FORGEWAY_TEST_TOFU and FORGEWAY_TEST_TERRAFORM to child processes!
F01_CACHE="$W/f01-engine-cache"
f01_os="$(uname -s | tr '[:upper:]' '[:lower:]')"
f01_raw_arch="$(uname -m)"
case "$f01_raw_arch" in
  arm64|aarch64) f01_arch="arm64" ;;
  *) f01_arch="amd64" ;;
esac
mkdir -p \
  "$F01_CACHE/tofu-1.13.11-${f01_os}-${f01_arch}" \
  "$F01_CACHE/terraform-1.17.2-${f01_os}-${f01_arch}"
cat > "$F01_CACHE/tofu-1.13.11-${f01_os}-${f01_arch}/tofu" <<'EOF'
#!/usr/bin/env bash
if [ "${1:-}" = "version" ]; then echo "OpenTofu v1.13.11"; exit 0; fi
exit 0
EOF
cat > "$F01_CACHE/terraform-1.17.2-${f01_os}-${f01_arch}/terraform" <<'EOF'
#!/usr/bin/env bash
if [ "${1:-}" = "version" ]; then echo "Terraform v1.17.2"; exit 0; fi
exit 0
EOF
chmod +x \
  "$F01_CACHE/tofu-1.13.11-${f01_os}-${f01_arch}/tofu" \
  "$F01_CACHE/terraform-1.17.2-${f01_os}-${f01_arch}/terraform"

f01_export_ok=0
(
  set -euo pipefail
  unset FORGEWAY_TEST_TOFU FORGEWAY_TEST_TERRAFORM
  eval "$(FORGEWAY_ENGINE_CACHE="$F01_CACHE" bash "$REPO_ROOT/scripts/fetch-engines.sh")"
  child_pair="$(bash -c 'printf "%s|%s" "${FORGEWAY_TEST_TOFU:-}" "${FORGEWAY_TEST_TERRAFORM:-}"')"
  [ -n "${FORGEWAY_TEST_TOFU:-}" ] && [ -x "$FORGEWAY_TEST_TOFU" ]
  [ -n "${FORGEWAY_TEST_TERRAFORM:-}" ] && [ -x "$FORGEWAY_TEST_TERRAFORM" ]
  [ "$child_pair" = "${FORGEWAY_TEST_TOFU}|${FORGEWAY_TEST_TERRAFORM}" ]
) && f01_export_ok=1
assert_ok "F01: eval of scripts/fetch-engines.sh exports FORGEWAY_TEST_TOFU and FORGEWAY_TEST_TERRAFORM to child processes" [ "$f01_export_ok" -eq 1 ]

# ---------------------------------------------------------------------------
# 6. End-to-end tests of harness/run.sh in an isolated scratch harness repo.
# ---------------------------------------------------------------------------
E2E="$W/e2e"
HREPO="$E2E/harness-repo"
BREPO="$E2E/bin-repo"
ENG_DIR="$E2E/engines"
CALLER_SNEAK_BIN="$E2E/sneak-bin"
mkdir -p \
  "$HREPO/harness/stages" \
  "$HREPO/harness/fixtures/sample-repo/.github/workflows" \
  "$HREPO/harness/fixtures/sample-repo/infra" \
  "$HREPO/measurements/real-app/sample/app" \
  "$HREPO/scripts" \
  "$BREPO/bin" \
  "$ENG_DIR" \
  "$CALLER_SNEAK_BIN"

cp "$LIB_SH" "$HREPO/harness/lib.sh"
cp "$RUN_SH" "$HREPO/harness/run.sh"
cp "$PROVEN_FILE" "$HREPO/harness/proven"
chmod +x "$HREPO/harness/run.sh"

printf 'name: sample\n' > "$HREPO/harness/fixtures/sample-repo/.github/workflows/ci.yml"
printf 'services:\n  app:\n    build: .\n' > "$HREPO/harness/fixtures/sample-repo/compose.yaml"
printf 'terraform {}\n' > "$HREPO/harness/fixtures/sample-repo/infra/main.tf"
printf 'console.log("sample");\n' > "$HREPO/measurements/real-app/sample/app/server.js"

# Pinned stand-in engines and fetch-engines.sh.
cat > "$ENG_DIR/tofu" <<'EOF'
#!/usr/bin/env bash
if [ "${1:-}" = "version" ]; then echo "OpenTofu v1.13.11"; exit 0; fi
echo "pinned-tofu-ran $*"
EOF
cat > "$ENG_DIR/terraform" <<'EOF'
#!/usr/bin/env bash
if [ "${1:-}" = "version" ]; then echo "Terraform v1.17.2"; exit 0; fi
echo "pinned-terraform-ran $*"
EOF
chmod +x "$ENG_DIR/tofu" "$ENG_DIR/terraform"

cat > "$HREPO/scripts/fetch-engines.sh" <<EOF
#!/usr/bin/env bash
printf 'export FORGEWAY_TEST_TOFU=%s/tofu\n' "$ENG_DIR"
printf 'export FORGEWAY_TEST_TERRAFORM=%s/terraform\n' "$ENG_DIR"
EOF
chmod +x "$HREPO/scripts/fetch-engines.sh"

# Sneaky host terraform/tofu on caller PATH that MUST NOT leak into TOFU_ONLY_DIR / TERRAFORM_ONLY_DIR!
cat > "$CALLER_SNEAK_BIN/terraform" <<'EOF'
#!/usr/bin/env bash
echo "SNEAKY_HOST_TERRAFORM"
exit 0
EOF
cat > "$CALLER_SNEAK_BIN/tofu" <<'EOF'
#!/usr/bin/env bash
echo "SNEAKY_HOST_TOFU"
exit 0
EOF
chmod +x "$CALLER_SNEAK_BIN/terraform" "$CALLER_SNEAK_BIN/tofu"

# Stand-in forgeway binary inside its own git repository ($BREPO), controlled by
# a file outside the git repo ($E2E/bin-mode) so changing behavior keeps $BREPO clean!
BIN_MODE_FILE="$E2E/bin-mode"
printf 'baseline\n' > "$BIN_MODE_FILE"
cat > "$BREPO/bin/forgeway" <<EOF
#!/usr/bin/env bash
mode="\$(cat "$BIN_MODE_FILE" 2>/dev/null || echo baseline)"
if [ "\$mode" = "green" ]; then
  echo "forgeway-green-feature"
  exit 0
else
  echo "forgeway-baseline-only"
  exit 1
fi
EOF
chmod +x "$BREPO/bin/forgeway"

init_clean_git_repo() {
  local dir="$1"
  git init -q -b main "$dir" 2>/dev/null || {
    git init -q "$dir"
    git -C "$dir" symbolic-ref HEAD refs/heads/main
  }
  git -C "$dir" config user.name "Test"
  git -C "$dir" config user.email "test@example.invalid"
  git -C "$dir" config commit.gpgsign false
  git -C "$dir" add -A
  git -C "$dir" commit -q -m "initial"
}

commit_all() {
  local dir="$1"
  git -C "$dir" add -A
  git -C "$dir" commit -q -m "update" --allow-empty
}

init_clean_git_repo "$BREPO"

# Stage 1 checks:
# - S1-HERMETIC (baseline): verifies AWS_PROFILE and TF_CLI_ARGS were scrubbed by env -i,
#   sample repo + app + .github were copied, git repo has no origin, and sneaky host
#   engines did NOT enter TOFU_ONLY_DIR or TERRAFORM_ONLY_DIR!
# - S1-FEATURE (new): passes only when binary outputs forgeway-green-feature.
cat > "$HREPO/harness/stages/s1.sh" <<'EOF'
#!/usr/bin/env bash
# CHECK: S1-HERMETIC baseline — hermetic env, sample repo git setup, and engine PATH isolation
# CHECK: S1-FEATURE new — slice 1 new feature behaviour
set -euo pipefail
source "$HARNESS_ROOT/lib.sh"

# Check hermetic env scrubbing, sample repo layout, git setup, and engine isolation.
hermetic_ok="yes"
[ -z "${AWS_PROFILE:-}" ] || hermetic_ok="leaked-aws:${AWS_PROFILE}"
[ -z "${TF_CLI_ARGS:-}" ] || hermetic_ok="leaked-tf:${TF_CLI_ARGS}"
[ -f "$WORK/repo/.github/workflows/ci.yml" ] || hermetic_ok="missing-workflow"
[ -f "$WORK/repo/app/server.js" ] || hermetic_ok="missing-sample-app"
if git -C "$WORK/repo" remote | grep -q .; then
  hermetic_ok="unexpected-git-remote"
fi
if PATH="$TOFU_ONLY_DIR:$SYS_BIN_DIR" command -v terraform >/dev/null 2>&1; then
  hermetic_ok="terraform-leaked-into-tofu-only"
fi
if PATH="$TERRAFORM_ONLY_DIR:$SYS_BIN_DIR" command -v tofu >/dev/null 2>&1; then
  hermetic_ok="tofu-leaked-into-terraform-only"
fi
if ! PATH="$ENGINE_BOTH_DIR:$SYS_BIN_DIR" command -v forgeway >/dev/null 2>&1; then
  hermetic_ok="forgeway-missing-under-both"
fi
if ! PATH="$TOFU_ONLY_DIR:$SYS_BIN_DIR" command -v forgeway >/dev/null 2>&1; then
  hermetic_ok="forgeway-missing-under-tofu-only"
fi
if ! PATH="$TERRAFORM_ONLY_DIR:$SYS_BIN_DIR" command -v forgeway >/dev/null 2>&1; then
  hermetic_ok="forgeway-missing-under-terraform-only"
fi
check_eq "S1-HERMETIC" "$hermetic_ok" "yes" "environment is hermetic and paths isolated"

run_cmd MF forgeway plan
if [ "$FW_RC" -eq 0 ] && [[ "$FW_OUT" == *"forgeway-green-feature"* ]]; then
  pass_check "S1-FEATURE" "new feature present"
else
  fail_check "S1-FEATURE" "new feature absent on baseline ($HOME / $WORK)"
fi
EOF
chmod +x "$HREPO/harness/stages/s1.sh"
init_clean_git_repo "$HREPO"

# 6a. Dirty binary git worktree MUST be refused!
printf 'untracked\n' > "$BREPO/dirty.txt"
dirty_bin_out="$(PATH="$LO_MOCK:$CALLER_SNEAK_BIN:$PATH" bash "$HREPO/harness/run.sh" 1 --red --binary "$BREPO/bin/forgeway" 2>&1)"
dirty_bin_rc=$?
rm -f "$BREPO/dirty.txt"
assert_ok "run.sh refuses binary from dirty git worktree" [ "$dirty_bin_rc" -ne 0 ]
assert_ok "dirty binary error mentions dirty" grep -qi "dirty" <<<"$dirty_bin_out"

# 6b. Red run against baseline binary MUST PASS when baseline check passes and new check fails,
#     even when caller env tries to leak AWS_PROFILE=leak and TF_CLI_ARGS=-destroy!
printf 'baseline\n' > "$BIN_MODE_FILE"
red_ok_out="$(
  AWS_PROFILE="leak" \
  TF_CLI_ARGS="-destroy" \
  PATH="$LO_MOCK:$CALLER_SNEAK_BIN:$PATH" \
  bash "$HREPO/harness/run.sh" 1 --red --binary "$BREPO/bin/forgeway" 2>&1
)"
red_ok_rc=$?
assert_ok "run.sh 1 --red passes on baseline binary (baseline=PASS, new=FAIL) with AWS_PROFILE/TF_CLI_ARGS scrubbed" [ "$red_ok_rc" -eq 0 ]
assert_ok "red run record verdict is PASS" grep -q "^verdict: PASS$" <<<"$red_ok_out"

# 6c. Normal run against baseline binary MUST FAIL (because S1-FEATURE fails).
norm_fail_out="$(
  PATH="$LO_MOCK:$CALLER_SNEAK_BIN:$PATH" \
  bash "$HREPO/harness/run.sh" 1 --binary "$BREPO/bin/forgeway" 2>&1
)"
norm_fail_rc=$?
assert_ok "normal run fails when S1-FEATURE fails" [ "$norm_fail_rc" -ne 0 ]
assert_ok "normal fail record verdict is FAIL" grep -q "^verdict: FAIL$" <<<"$norm_fail_out"

# 6d. Red run MUST FAIL if a 'new' check accidentally passes on the baseline!
printf 'green\n' > "$BIN_MODE_FILE"
PATH="$LO_MOCK:$CALLER_SNEAK_BIN:$PATH" \
  bash "$HREPO/harness/run.sh" 1 --red --binary "$BREPO/bin/forgeway" >/dev/null 2>&1
red_accidental_pass_rc=$?
assert_ok "run.sh --red fails when a 'new' check passes on baseline" [ "$red_accidental_pass_rc" -ne 0 ]

# 6e. Normal run against green binary MUST PASS, write clean --record with zero host/user/local paths!
RECORD_FILE="$E2E/proof-s1.record"
AWS_PROFILE="leak" \
TF_CLI_ARGS="-destroy" \
PATH="$LO_MOCK:$CALLER_SNEAK_BIN:$PATH" \
  bash "$HREPO/harness/run.sh" 1 --binary "$BREPO/bin/forgeway" --record "$RECORD_FILE" >/dev/null 2>&1
green_rc=$?
assert_ok "normal run passes on green binary" [ "$green_rc" -eq 0 ]
assert_ok "--record file was written" [ -f "$RECORD_FILE" ]
rec_text="$(cat "$RECORD_FILE")"
cur_u="$(id -un 2>/dev/null || true)"
cur_h="$(hostname 2>/dev/null || true)"
assert_ok "record contains harness_commit" grep -q "^harness_commit: [0-9a-f]\{40\}$" <<<"$rec_text"
assert_ok "record contains binary_commit" grep -q "^binary_commit: [0-9a-f]\{40\}$" <<<"$rec_text"
assert_ok "record contains binary_sha256" grep -q "^binary_sha256: [0-9a-f]\{64\}$" <<<"$rec_text"
assert_ok "record contains leftovers: PASS" grep -q "^leftovers: PASS$" <<<"$rec_text"
assert_ok "record contains verdict: PASS" grep -q "^verdict: PASS$" <<<"$rec_text"
assert_ok "record strips HREPO path" test "${rec_text#*"$HREPO"}" = "$rec_text"
assert_ok "record strips BREPO path" test "${rec_text#*"$BREPO"}" = "$rec_text"
if [ -n "$cur_u" ] && [ "${#cur_u}" -ge 3 ]; then
  case "$cur_u" in
    runner|git|tofu|terraform|dev|app|ask|auto|propose|plan|init|fork|stage|check|main|new|red|pass|fail|test|user|host|work|path|linux|darwin) ;;
    *) assert_ok "record strips host username" test "${rec_text#*"$cur_u"}" = "$rec_text" ;;
  esac
fi
if [ -n "$cur_h" ] && [ "${#cur_h}" -ge 3 ]; then
  case "$cur_h" in
    runner|git|tofu|terraform|dev|app|ask|auto|propose|plan|init|fork|stage|check|main|new|red|pass|fail|test|user|host|work|path|linux|darwin) ;;
    *) assert_ok "record strips hostname" test "${rec_text#*"$cur_h"}" = "$rec_text" ;;
  esac
fi

# 6f. Dirty harness tree MUST be refused when --record is passed!
printf '# dirty\n' >> "$HREPO/harness/stages/s1.sh"
PATH="$LO_MOCK:$CALLER_SNEAK_BIN:$PATH" \
  bash "$HREPO/harness/run.sh" 1 --binary "$BREPO/bin/forgeway" --record "$E2E/bad.record" >/dev/null 2>&1
dirty_rec_rc=$?
git -C "$HREPO" checkout -- harness/stages/s1.sh
assert_ok "run.sh refuses --record on dirty harness tree" [ "$dirty_rec_rc" -ne 0 ]

# 6g. Red run MUST FAIL if a 'baseline' check fails!
cat > "$HREPO/harness/stages/s2.sh" <<'EOF'
#!/usr/bin/env bash
# CHECK: S2-BASE baseline — baseline invariant that unexpectedly fails
# CHECK: S2-NEW new — slice 2 new check
set -euo pipefail
source "$HARNESS_ROOT/lib.sh"
fail_check "S2-BASE" "broken baseline invariant"
fail_check "S2-NEW" "not implemented yet"
EOF
chmod +x "$HREPO/harness/stages/s2.sh"
commit_all "$HREPO"

# S1 passes (green mode), S2 baseline check fails -> --red for K=2 --vm MUST fail!
PATH="$LO_MOCK:$CALLER_SNEAK_BIN:$PATH" \
  bash "$HREPO/harness/run.sh" 2 --vm --red --binary "$BREPO/bin/forgeway" >/dev/null 2>&1
red_base_fail_rc=$?
assert_ok "run.sh --red fails when a 'baseline' check fails" [ "$red_base_fail_rc" -ne 0 ]

# 6h. Missing check ID / early exit in a stage MUST be caught and fail the run (Rule 7)!
cat > "$HREPO/harness/stages/s2.sh" <<'EOF'
#!/usr/bin/env bash
# CHECK: S2-FIRST baseline — runs before early exit
# CHECK: S2-NEVER baseline — skipped due to early exit 0
set -euo pipefail
source "$HARNESS_ROOT/lib.sh"
pass_check "S2-FIRST" "ran first"
# Simulate buggy `exit 0` before S2-NEVER is reached!
exit 0
EOF
chmod +x "$HREPO/harness/stages/s2.sh"
commit_all "$HREPO"

early_exit_out="$(
  PATH="$LO_MOCK:$CALLER_SNEAK_BIN:$PATH" \
  bash "$HREPO/harness/run.sh" 2 --vm --binary "$BREPO/bin/forgeway" 2>&1
)"
early_exit_rc=$?
assert_ok "run.sh fails when stage exits 0 early leaving declared check unreported" [ "$early_exit_rc" -ne 0 ]
assert_ok "early exit report marks S2-NEVER as MISSING" grep -q "check S2-NEVER .* MISSING" <<<"$early_exit_out"

# 6i. F02 E2E: HOSTNAME=vm and USER=runner do NOT corrupt structured record headers/prefixes!
f02_e2e_rec="$E2E/f02-ci-vm.record"
f02_e2e_out="$(
  USER="runner" \
  LOGNAME="runner" \
  HOSTNAME="vm" \
  PATH="$LO_MOCK:$CALLER_SNEAK_BIN:$PATH" \
  bash "$HREPO/harness/run.sh" 1 --binary "$BREPO/bin/forgeway" --record "$f02_e2e_rec" 2>&1
)"
f02_e2e_rc=$?
assert_ok "F02 E2E: run.sh 1 succeeds under USER=runner HOSTNAME=vm" [ "$f02_e2e_rc" -eq 0 ]
assert_ok "F02 E2E: stdout matches record verdict: PASS" grep -q "^verdict: PASS$" <<<"$f02_e2e_out"
assert_ok "F02 E2E: vm: 0 header is preserved" grep -q "^vm: 0$" "$f02_e2e_rec"
assert_ok "F02 E2E: check prefix is preserved" grep -q "^check S1-HERMETIC \[stage=1 kind=baseline\] PASS — " "$f02_e2e_rec"
assert_ok "F02 E2E: verdict: PASS is preserved" grep -q "^verdict: PASS$" "$f02_e2e_rec"

# 6j. F08 E2E: Out-of-tree --binary requires clean FORGEWAY_BINARY_TREE (and optional matching FORGEWAY_BINARY_COMMIT)!
OOT_DIR="$E2E/out-of-tree"
mkdir -p "$OOT_DIR"
cp "$BREPO/bin/forgeway" "$OOT_DIR/forgeway"
chmod +x "$OOT_DIR/forgeway"
ln -sf "$OOT_DIR/forgeway" "$OOT_DIR/forgeway-symlink"
brepo_head="$(git -C "$BREPO" rev-parse HEAD)"

oot_notree_out="$(
  unset FORGEWAY_BINARY_TREE
  FORGEWAY_BINARY_COMMIT="$brepo_head" \
  PATH="$LO_MOCK:$CALLER_SNEAK_BIN:$PATH" \
  bash "$HREPO/harness/run.sh" 1 --binary "$OOT_DIR/forgeway" 2>&1
)"
oot_notree_rc=$?
assert_ok "F08: out-of-tree binary without FORGEWAY_BINARY_TREE is refused" [ "$oot_notree_rc" -ne 0 ]
assert_ok "F08: missing FORGEWAY_BINARY_TREE error mentions FORGEWAY_BINARY_TREE" grep -q "FORGEWAY_BINARY_TREE" <<<"$oot_notree_out"

printf 'untracked-dirty\n' > "$BREPO/oot-dirty.txt"
oot_dirty_out="$(
  FORGEWAY_BINARY_TREE="$BREPO" \
  FORGEWAY_BINARY_COMMIT="$brepo_head" \
  PATH="$LO_MOCK:$CALLER_SNEAK_BIN:$PATH" \
  bash "$HREPO/harness/run.sh" 1 --binary "$OOT_DIR/forgeway" 2>&1
)"
oot_dirty_rc=$?
rm -f "$BREPO/oot-dirty.txt"
assert_ok "F08: out-of-tree binary with dirty FORGEWAY_BINARY_TREE is refused" [ "$oot_dirty_rc" -ne 0 ]
assert_ok "F08: dirty FORGEWAY_BINARY_TREE error mentions dirty" grep -qi "dirty" <<<"$oot_dirty_out"

oot_badcommit_out="$(
  FORGEWAY_BINARY_TREE="$BREPO" \
  FORGEWAY_BINARY_COMMIT="0000000000000000000000000000000000000000" \
  PATH="$LO_MOCK:$CALLER_SNEAK_BIN:$PATH" \
  bash "$HREPO/harness/run.sh" 1 --binary "$OOT_DIR/forgeway" 2>&1
)"
oot_badcommit_rc=$?
assert_ok "F08: out-of-tree binary with mismatched FORGEWAY_BINARY_COMMIT is refused" [ "$oot_badcommit_rc" -ne 0 ]
assert_ok "F08: mismatched FORGEWAY_BINARY_COMMIT error mentions FORGEWAY_BINARY_COMMIT" \
  grep -q "FORGEWAY_BINARY_COMMIT" <<<"$oot_badcommit_out"

oot_clean_out="$(
  FORGEWAY_BINARY_TREE="$BREPO" \
  PATH="$LO_MOCK:$CALLER_SNEAK_BIN:$PATH" \
  bash "$HREPO/harness/run.sh" 1 --binary "$OOT_DIR/forgeway-symlink" 2>&1
)"
oot_clean_rc=$?
assert_ok "F08: out-of-tree symlinked binary with clean FORGEWAY_BINARY_TREE passes" [ "$oot_clean_rc" -eq 0 ]
assert_ok "F08: out-of-tree record resolves binary_commit from FORGEWAY_BINARY_TREE" \
  grep -q "^binary_commit: ${brepo_head}$" <<<"$oot_clean_out"

# 6k. F09 E2E: Stage stderr diagnostic surfaces on run.sh stderr (scrubbed) when run fails,
#     keeping stdout strictly structured!
cat > "$HREPO/harness/stages/s2.sh" <<'EOF'
#!/usr/bin/env bash
# CHECK: S2-DIAG baseline — fails after writing diagnostic to stderr
set -euo pipefail
source "$HARNESS_ROOT/lib.sh"
printf 'F09_STDERR_DIAG: crash in %s/repo/app\n' "$WORK" >&2
fail_check "S2-DIAG" "intentional diagnostic failure"
exit 1
EOF
chmod +x "$HREPO/harness/stages/s2.sh"
commit_all "$HREPO"

f09_stdout_file="$E2E/f09.stdout"
f09_stderr_file="$E2E/f09.stderr"
f09_rc=0
PATH="$LO_MOCK:$CALLER_SNEAK_BIN:$PATH" \
  bash "$HREPO/harness/run.sh" 2 --vm --binary "$BREPO/bin/forgeway" \
  >"$f09_stdout_file" 2>"$f09_stderr_file" || f09_rc=$?
assert_ok "F09: failing stage run exits non-zero" [ "$f09_rc" -ne 0 ]
assert_ok "F09: stage stderr diagnostic surfaces on run.sh stderr (scrubbed)" \
  grep -q "F09_STDERR_DIAG: crash in <WORK>/repo/app" "$f09_stderr_file"
assert_ok "F09: stage stderr diagnostic does not leak into structured stdout" \
  bash -c '! grep -q "F09_STDERR_DIAG" "$1"' _ "$f09_stdout_file"
assert_ok "F09: structured stdout still ends with verdict: FAIL" \
  grep -q "^verdict: FAIL$" "$f09_stdout_file"

# 6l. F10 E2E: Leaked process in its OWN new process group (`setpgrp(0,0)`) inside a stage
#     is caught by run.sh leftovers check AND killed by run.sh session cleanup!
F10_E2E_PID_FILE="$E2E/f10-e2e-leaked.pid"
rm -f "$F10_E2E_PID_FILE"
cat > "$HREPO/harness/stages/s2.sh" <<EOF
#!/usr/bin/env bash
# CHECK: S2-LEAK-PG baseline — spawns detached new-pgid sleep inside runner session
set -euo pipefail
source "\$HARNESS_ROOT/lib.sh"
perl -e '
  my \$pid = fork();
  die \$! unless defined \$pid;
  if (\$pid == 0) {
    setpgrp(0, 0) or die \$!;
    open my \$fh, ">", \$ARGV[0] or die \$!;
    print \$fh "\$\$\n";
    close \$fh;
    exec "sleep", "30";
  }
  select(undef, undef, undef, 0.02) while !-s \$ARGV[0];
' "$F10_E2E_PID_FILE" >/dev/null 2>&1 </dev/null
pass_check "S2-LEAK-PG" "stage checks passed but leaked new-pgid child"
EOF
chmod +x "$HREPO/harness/stages/s2.sh"
commit_all "$HREPO"

f10_e2e_out="$(
  PATH="$LO_MOCK:$CALLER_SNEAK_BIN:$PATH" \
  bash "$HREPO/harness/run.sh" 2 --vm --binary "$BREPO/bin/forgeway" 2>&1
)"
f10_e2e_rc=$?
f10_e2e_pid="$(tr -d '[:space:]' < "$F10_E2E_PID_FILE" 2>/dev/null || true)"
[ -n "$f10_e2e_pid" ] && LEAKED_PIDS+=("$f10_e2e_pid")
sleep 0.1
f10_e2e_killed=0
if [ -n "$f10_e2e_pid" ] && ! kill -0 "$f10_e2e_pid" 2>/dev/null; then
  f10_e2e_killed=1
fi
assert_ok "F10 E2E: run.sh fails when stage leaks child in its own process group" [ "$f10_e2e_rc" -ne 0 ]
assert_ok "F10 E2E: record reports leftovers: FAIL with lingering process" \
  grep -q "^leftovers: FAIL — .*lingering process" <<<"$f10_e2e_out"
assert_ok "F10 E2E: run.sh session cleanup killed the leaked new-pgid child" [ "$f10_e2e_killed" -eq 1 ]

# ---------------------------------------------------------------------------
# 7. Test validate_iac_module and iac_has_no_forgeway_org_default helpers.
# ---------------------------------------------------------------------------
IAC_TEST_DIR="$W/iac-helper-test"
mkdir -p "$IAC_TEST_DIR/good-mod" "$IAC_TEST_DIR/bad-fmt" "$IAC_TEST_DIR/bad-val" "$IAC_TEST_DIR/cache"

cat > "$IAC_TEST_DIR/mock-engine" <<'EOF'
#!/usr/bin/env bash
cmd="${1:-}"
case "$cmd" in
  fmt)
    if grep -q "BAD_FMT" main.tf 2>/dev/null; then
      echo "main.tf"
      exit 3
    fi
    exit 0
    ;;
  init)
    exit 0
    ;;
  validate)
    if grep -q "BAD_VAL" main.tf 2>/dev/null; then
      echo '{"valid":false,"error_count":1,"diagnostics":[{"summary":"syntax error"}]}'
      exit 1
    fi
    echo '{"valid":true,"error_count":0,"warning_count":0}'
    exit 0
    ;;
  *)
    exit 1
    ;;
esac
EOF
chmod +x "$IAC_TEST_DIR/mock-engine"

printf 'resource "terraform_data" "ok" {}\n' > "$IAC_TEST_DIR/good-mod/main.tf"
printf 'BAD_FMT\n' > "$IAC_TEST_DIR/bad-fmt/main.tf"
printf 'BAD_VAL\n' > "$IAC_TEST_DIR/bad-val/main.tf"

validate_iac_module opentofu "$IAC_TEST_DIR/mock-engine" "$IAC_TEST_DIR/good-mod" "$IAC_TEST_DIR/cache" V_GOOD
assert_ok "validate_iac_module passes on formatted valid module" [ "$V_GOOD_RC" -eq 0 ]

validate_iac_module opentofu "$IAC_TEST_DIR/mock-engine" "$IAC_TEST_DIR/bad-fmt" "$IAC_TEST_DIR/cache" V_BFMT
assert_ok "validate_iac_module fails on fmt -check failure" [ "$V_BFMT_RC" -ne 0 ]
assert_ok "validate_iac_module reports fmt failure detail" grep -q "fmt -check failed" <<<"$V_BFMT_DETAIL"

validate_iac_module terraform "$IAC_TEST_DIR/mock-engine" "$IAC_TEST_DIR/bad-val" "$IAC_TEST_DIR/cache" V_BVAL
assert_ok "validate_iac_module fails on validate failure" [ "$V_BVAL_RC" -ne 0 ]
assert_ok "validate_iac_module reports validate failure detail" grep -q "validate failed" <<<"$V_BVAL_DETAIL"

cat > "$IAC_TEST_DIR/vars-good.tf" <<'EOF'
variable "github_repository" {
  type = string
  validation {
    condition     = !startswith(lower(var.github_repository), "forgeway-org/")
    error_message = "must not use forgeway-org placeholder"
  }
}
EOF
cat > "$IAC_TEST_DIR/vars-bad-default.tf" <<'EOF'
variable "github_repository" {
  type    = string
  default = "forgeway-org/demo"
  validation {
    condition     = !startswith(lower(var.github_repository), "forgeway-org/")
    error_message = "must not use forgeway-org placeholder"
  }
}
EOF
cat > "$IAC_TEST_DIR/vars-no-guard.tf" <<'EOF'
variable "github_repository" {
  type = string
}
EOF

assert_ok "iac_has_no_forgeway_org_default accepts required var with guard" \
  iac_has_no_forgeway_org_default "$IAC_TEST_DIR/vars-good.tf"
assert_ok "iac_has_no_forgeway_org_default rejects hardcoded forgeway-org/ default" \
  bash -c 'source "$1"; ! iac_has_no_forgeway_org_default "$2"' _ "$LIB_SH" "$IAC_TEST_DIR/vars-bad-default.tf"
assert_ok "iac_has_no_forgeway_org_default rejects missing forgeway-org/ guard" \
  bash -c 'source "$1"; ! iac_has_no_forgeway_org_default "$2"' _ "$LIB_SH" "$IAC_TEST_DIR/vars-no-guard.tf"

# ---------------------------------------------------------------------------
# Summary
# ---------------------------------------------------------------------------
if [ "$FAIL_COUNT" -ne 0 ]; then
  printf 'lib-test.sh: FAILED (%d failed, %d passed)\n' "$FAIL_COUNT" "$PASS_COUNT" >&2
  exit 1
fi

printf 'lib-test.sh: ok (%d assertions passed)\n' "$PASS_COUNT"
exit 0
