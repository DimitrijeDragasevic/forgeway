#!/usr/bin/env bash
# Stage S6 — Approval modes, AI Review Council, and signed Change Log.
#
# CHECK: S6-01 new — makefast.toml approval modes (ask, propose, auto + overrides) govern merge decisions and reject self-approval
# CHECK: S6-02 new — makefast prove emits 3-role AI Review Council findings and persists Ed25519-verifiable Change Log entries

set -euo pipefail
# shellcheck source=../lib.sh
. "$HARNESS_ROOT/lib.sh"

S6_DIR="$WORK/s6"
mkdir -p "$S6_DIR/repo"

cat > "$S6_DIR/repo/makefast.toml" <<'TOML'
[project]
name = "s6-approvals"

[approval]
mode = "ask"

[approval.overrides]
staging = "auto"
production = "ask"
experimental = "propose"
TOML

run_cmd S6_ASK "$MAKEFAST_BIN" --root "$S6_DIR/repo" --json prove \
  --repo acme/app --pr 10 --environment production --actor alice
run_cmd S6_SELF "$MAKEFAST_BIN" --root "$S6_DIR/repo" --json prove \
  --repo acme/app --pr 10 --environment production --actor alice --approver alice
run_cmd S6_AUTO "$MAKEFAST_BIN" --root "$S6_DIR/repo" --json prove \
  --repo acme/app --pr 11 --environment staging --actor alice
run_cmd S6_PROP "$MAKEFAST_BIN" --root "$S6_DIR/repo" --json prove \
  --repo acme/app --pr 12 --environment experimental --actor alice

if jq -e '.decision.action == "await_human_approval"' <<<"$S6_ASK_OUT" >/dev/null 2>&1 && \
   [ "$S6_SELF_RC" -eq 2 ] && \
   jq -e '.decision.action == "blocked_failed_checks" and .decision.distinct_approver_satisfied == false and any(.ai_council.findings[]; .rule_id == "MF-SEC-001")' <<<"$S6_SELF_OUT" >/dev/null 2>&1 && \
   jq -e '.decision.action == "auto_merge_allowed"' <<<"$S6_AUTO_OUT" >/dev/null 2>&1 && \
   jq -e '.decision.action == "propose_only"' <<<"$S6_PROP_OUT" >/dev/null 2>&1; then
  pass_check "S6-01" "makefast.toml enforced ask/propose/auto overrides and rejected self-approval"
else
  fail_check "S6-01" "approval mode check failed"
fi

run_cmd S6_CL_LIST "$MAKEFAST_BIN" --root "$S6_DIR/repo" --json changelog list --limit 10
jq '.[0]' <<<"$S6_CL_LIST_OUT" > "$S6_DIR/entry0.json"
run_cmd S6_CL_VER "$MAKEFAST_BIN" --root "$S6_DIR/repo" --json changelog verify "$S6_DIR/entry0.json"

if jq -e '(.ai_council.role_verdicts | length) == 3' <<<"$S6_AUTO_OUT" >/dev/null 2>&1 && \
   jq -e 'length >= 3' <<<"$S6_CL_LIST_OUT" >/dev/null 2>&1 && \
   jq -e '.verified == true' <<<"$S6_CL_VER_OUT" >/dev/null 2>&1; then
  pass_check "S6-02" "prove ran 3-role AI Review Council and persisted Ed25519-verified Change Log entries"
else
  fail_check "S6-02" "AI council or Change Log verification failed"
fi
