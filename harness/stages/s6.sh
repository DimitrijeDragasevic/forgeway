#!/usr/bin/env bash
# Stage S6 — Approval modes, AI Review Council, fail-closed empty proof bundles (SEC-C10),
# and signed Change Log.
#
# CHECK: S6-01 new — forgeway.toml approval modes (ask, propose, auto + overrides) govern merge decisions with real proof evidence and reject self-approval
# CHECK: S6-02 new — forgeway prove emits 3-role AI Review Council findings and persists Ed25519-verifiable Change Log entries
# CHECK: S6-03 new — empty forgeway prove with zero proof inputs fails closed with exit 2 and blocked_failed_checks (SEC-C10)

set -euo pipefail
# shellcheck source=../lib.sh
. "$HARNESS_ROOT/lib.sh"

S6_DIR="$WORK/s6"
mkdir -p "$S6_DIR/repo"

cat > "$S6_DIR/repo/forgeway.toml" <<'TOML'
[project]
name = "s6-approvals"

[approval]
mode = "ask"

[approval.overrides]
staging = "auto"
production = "ask"
experimental = "propose"
TOML

# Real safe SQL migration providing concrete proof evidence to `forgeway prove`.
cat > "$S6_DIR/safe_migration.sql" <<'SQL'
SET lock_timeout = '2s';
ALTER TABLE orders ADD COLUMN IF NOT EXISTS note text;
SQL

run_cmd S6_ASK "$FORGEWAY_BIN" --root "$S6_DIR/repo" --json prove \
  --repo acme/app --pr 10 --environment production --actor alice \
  --migrations "$S6_DIR/safe_migration.sql"
run_cmd S6_SELF "$FORGEWAY_BIN" --root "$S6_DIR/repo" --json prove \
  --repo acme/app --pr 10 --environment production --actor alice --approver alice \
  --migrations "$S6_DIR/safe_migration.sql"
run_cmd S6_AUTO "$FORGEWAY_BIN" --root "$S6_DIR/repo" --json prove \
  --repo acme/app --pr 11 --environment staging --actor alice \
  --migrations "$S6_DIR/safe_migration.sql"
run_cmd S6_PROP "$FORGEWAY_BIN" --root "$S6_DIR/repo" --json prove \
  --repo acme/app --pr 12 --environment experimental --actor alice \
  --migrations "$S6_DIR/safe_migration.sql"

if [ "$S6_ASK_RC" -eq 0 ] && \
   jq -e '.decision.action == "await_human_approval" and .decision.checks_passed == true' <<<"$S6_ASK_OUT" >/dev/null 2>&1 && \
   [ "$S6_SELF_RC" -eq 2 ] && \
   jq -e '.decision.action == "blocked_self_approval" and .decision.distinct_approver_satisfied == false and any(.ai_council.findings[]; .rule_id == "FW-SEC-001")' <<<"$S6_SELF_OUT" >/dev/null 2>&1 && \
   [ "$S6_AUTO_RC" -eq 0 ] && \
   jq -e '.decision.action == "auto_merge_allowed" and .decision.checks_passed == true' <<<"$S6_AUTO_OUT" >/dev/null 2>&1 && \
   [ "$S6_PROP_RC" -eq 0 ] && \
   jq -e '.decision.action == "propose_only" and .decision.checks_passed == true' <<<"$S6_PROP_OUT" >/dev/null 2>&1; then
  pass_check "S6-01" "forgeway.toml enforced ask/propose/auto overrides with real migration proof and rejected self-approval"
else
  fail_check "S6-01" "approval mode check failed (ask=$S6_ASK_RC self=$S6_SELF_RC auto=$S6_AUTO_RC prop=$S6_PROP_RC)"
fi

run_cmd S6_CL_LIST "$FORGEWAY_BIN" --root "$S6_DIR/repo" --json changelog list --limit 10
jq '.[0]' <<<"$S6_CL_LIST_OUT" > "$S6_DIR/entry0.json" 2>/dev/null || printf '{}' > "$S6_DIR/entry0.json"
run_cmd S6_CL_VER "$FORGEWAY_BIN" --root "$S6_DIR/repo" --json changelog verify "$S6_DIR/entry0.json"

if jq -e '(.ai_council.role_verdicts | length) == 3' <<<"$S6_AUTO_OUT" >/dev/null 2>&1 && \
   jq -e 'length >= 3' <<<"$S6_CL_LIST_OUT" >/dev/null 2>&1 && \
   jq -e '.verified == true' <<<"$S6_CL_VER_OUT" >/dev/null 2>&1; then
  pass_check "S6-02" "prove ran 3-role AI Review Council and persisted Ed25519-verified Change Log entries"
else
  fail_check "S6-02" "AI council or Change Log verification failed"
fi

# S6-03: Negative control (SEC-C10) — zero proof inputs must fail closed even in `auto` staging mode.
run_cmd S6_EMPTY "$FORGEWAY_BIN" --root "$S6_DIR/repo" --json prove \
  --repo acme/app --pr 13 --environment staging --actor alice

if [ "$S6_EMPTY_RC" -eq 2 ] && \
   jq -e '.decision.action == "blocked_failed_checks" and .decision.checks_passed == false' <<<"$S6_EMPTY_OUT" >/dev/null 2>&1; then
  pass_check "S6-03" "empty forgeway prove with zero proof inputs failed closed with exit 2 and blocked_failed_checks"
else
  fail_check "S6-03" "empty proof bundle did not fail closed (rc=$S6_EMPTY_RC out=${S6_EMPTY_OUT:0:200})"
fi
