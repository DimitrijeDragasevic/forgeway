#!/usr/bin/env bash
# Stage S10 — Canary SLO & Feedback Loop, Speculative Bisecting Merge Queue,
# FOCUS 1.2 FinOps, Brownfield Drift, Migration Governance, and Stack License Audit.
#
# CHECK: S10-01 new — canary-eval promotes/rolls back, feedback-record links rollback to PR, and speculative merge queue bisects & evicts failing PR
# CHECK: S10-02 new — FOCUS 1.2 cost reconciliation, brownfield drift import HCL, expand-contract migration-gov, and stack --audit all pass

set -euo pipefail
# shellcheck source=../lib.sh
. "$HARNESS_ROOT/lib.sh"

S10_DIR="$WORK/s10"
mkdir -p "$S10_DIR/repo" "$S10_DIR/migrations"
printf '[project]\nname = "s10-ops"\n\n[approval]\nmode = "ask"\n' > "$S10_DIR/repo/makefast.toml"

cat > "$S10_DIR/canary-good.json" <<'JSON'
{
  "service": "checkout",
  "step_weight_pct": 25,
  "sample_count": 500,
  "min_required_samples": 100,
  "baseline_error_rate": 0.002,
  "canary_error_rate": 0.0025,
  "max_error_rate_delta": 0.01,
  "baseline_p99_ms": 120.0,
  "canary_p99_ms": 130.0,
  "max_p99_ratio": 1.5
}
JSON

cat > "$S10_DIR/canary-bad.json" <<'JSON'
{
  "service": "checkout",
  "step_weight_pct": 25,
  "sample_count": 500,
  "min_required_samples": 100,
  "baseline_error_rate": 0.002,
  "canary_error_rate": 0.085,
  "max_error_rate_delta": 0.01,
  "baseline_p99_ms": 120.0,
  "canary_p99_ms": 480.0,
  "max_p99_ratio": 1.5
}
JSON

run_cmd S10_GOOD "$MAKEFAST_BIN" --root "$S10_DIR/repo" --json rollout canary-eval "$S10_DIR/canary-good.json"
run_cmd S10_BAD "$MAKEFAST_BIN" --root "$S10_DIR/repo" --json rollout canary-eval "$S10_DIR/canary-bad.json"
run_cmd S10_FB "$MAKEFAST_BIN" --root "$S10_DIR/repo" --json rollout feedback-record \
  --pr 99 --commit abcdef99 --service checkout --reason "canary 5xx spike" --files "src/checkout.rs,src/pay.rs"

run_cmd S10_MQ1 "$MAKEFAST_BIN" --root "$S10_DIR/repo" --json rollout merge-queue enqueue --pr 101 --commit c101 --author alice
run_cmd S10_MQ2 "$MAKEFAST_BIN" --root "$S10_DIR/repo" --json rollout merge-queue enqueue --pr 102 --commit c102 --author bob
run_cmd S10_MQ3 "$MAKEFAST_BIN" --root "$S10_DIR/repo" --json rollout merge-queue enqueue --pr 103 --commit c103 --author carol
run_cmd S10_MQ_RUN "$MAKEFAST_BIN" --root "$S10_DIR/repo" --json rollout merge-queue run --failing-prs 102

if [ "$S10_GOOD_RC" -eq 0 ] && jq -e '.decision == "promote"' <<<"$S10_GOOD_OUT" >/dev/null 2>&1 && \
   [ "$S10_BAD_RC" -eq 2 ] && jq -e '.decision == "rollback"' <<<"$S10_BAD_OUT" >/dev/null 2>&1 && \
   [ "$S10_FB_RC" -eq 0 ] && \
   [ "$S10_MQ_RUN_RC" -eq 0 ] && \
   jq -e '(.merged_prs | sort) == [101, 103] and .evicted_prs == [102]' <<<"$S10_MQ_RUN_OUT" >/dev/null 2>&1; then
  pass_check "S10-01" "canary-eval promoted/rolled back, feedback linked PR #99, and speculative merge queue evicted PR #102 while merging #101 & #103"
else
  fail_check "S10-01" "rollout/merge-queue check failed (good=$S10_GOOD_RC bad=$S10_BAD_RC mq=$S10_MQ_RUN_RC out=${S10_MQ_RUN_OUT:0:200})"
fi

# S10-02: FOCUS 1.2 + Brownfield Drift + Migration Governance + Stack Audit
cat > "$S10_DIR/focus.csv" <<'CSV'
ProviderName,ServiceName,BilledCost,EffectiveCost,ResourceId,RegionId
AWS,Amazon EC2,120.50,108.00,i-0123456789abcdef0,us-east-1
Google Cloud,Cloud SQL,45.25,42.00,sql-prod-1,us-central1
CSV

cat > "$S10_DIR/aws-inv.json" <<'JSON'
[
  {
    "resource_type": "aws_s3_bucket",
    "resource_id": "acme-legacy-uploads",
    "suggested_name": "legacy_uploads",
    "attributes": {
      "bucket": "acme-legacy-uploads"
    }
  }
]
JSON

cat > "$S10_DIR/migrations/001_add_note.sql" <<'SQL'
ALTER TABLE orders ADD COLUMN IF NOT EXISTS note text;
SQL

run_cmd S10_FOCUS "$MAKEFAST_BIN" --root "$S10_DIR/repo" --json rollout focus-cost "$S10_DIR/focus.csv"
run_cmd S10_DRIFT "$MAKEFAST_BIN" --root "$S10_DIR/repo" --json drift \
  --cloud aws --inventory "$S10_DIR/aws-inv.json" --import-out "$S10_DIR/aws-imports.tf"
run_cmd S10_MIG "$MAKEFAST_BIN" --root "$S10_DIR/repo" --json migration-gov \
  "$S10_DIR/migrations" --pgroll-out "$S10_DIR/pgroll.json"
run_cmd S10_STACK "$MAKEFAST_BIN" --root "$S10_DIR/repo" --json stack --audit

if [ "$S10_FOCUS_RC" -eq 0 ] && jq -e '.records_ingested == 2' <<<"$S10_FOCUS_OUT" >/dev/null 2>&1 && \
   [ "$S10_DRIFT_RC" -eq 0 ] && grep -q 'import {' "$S10_DIR/aws-imports.tf" && \
   [ "$S10_MIG_RC" -eq 0 ] && [ -s "$S10_DIR/pgroll.json" ] && \
   [ "$S10_STACK_RC" -eq 0 ]; then
  pass_check "S10-02" "FOCUS 1.2 FinOps, brownfield drift import HCL, expand-contract migration governance, and stack --audit passed"
else
  fail_check "S10-02" "FinOps/drift/migration-gov/stack failed (focus=$S10_FOCUS_RC drift=$S10_DRIFT_RC mig=$S10_MIG_RC stack=$S10_STACK_RC)"
fi
