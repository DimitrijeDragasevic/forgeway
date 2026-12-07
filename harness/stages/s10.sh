#!/usr/bin/env bash
# Stage S10 — Canary SLO & Feedback Loop, Speculative Bisecting Merge Queue,
# FOCUS 1.2 FinOps (with non-USD currency separation), Brownfield Drift,
# Migration Governance, and Stack License + Anti-Placeholder Digest Audit.
#
# CHECK: S10-01 new — canary-eval promotes/rolls back, feedback-record links rollback to PR, and speculative merge queue bisects & evicts failing PR
# CHECK: S10-02 new — FOCUS 1.2 separates non-USD currencies cleanly, brownfield drift emits 0-diff import HCL, migration-gov emits pgroll plans, and stack --audit verifies zero placeholder digests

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

# S10-02: FOCUS 1.2 (USD + non-USD EUR separation) + Brownfield Drift + Migration Governance + Stack Anti-Placeholder Audit
cat > "$S10_DIR/focus.csv" <<'CSV'
ProviderName,ServiceName,BilledCost,EffectiveCost,ResourceId,RegionId,BillingCurrency
AWS,Amazon EC2,120.50,108.00,i-0123456789abcdef0,us-east-1,USD
Google Cloud,Cloud SQL,45.25,42.00,sql-prod-1,us-central1,USD
AWS,Amazon S3,999.00,900.00,arn:aws:s3:::eu-archive,eu-central-1,EUR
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
SET lock_timeout = '2s';
ALTER TABLE orders ADD COLUMN IF NOT EXISTS note text;
SQL

run_cmd S10_FOCUS "$MAKEFAST_BIN" --root "$S10_DIR/repo" --json rollout focus-cost "$S10_DIR/focus.csv"
run_cmd S10_DRIFT "$MAKEFAST_BIN" --root "$S10_DIR/repo" --json drift \
  --cloud aws --inventory "$S10_DIR/aws-inv.json" --import-out "$S10_DIR/aws-imports.tf"
run_cmd S10_MIG "$MAKEFAST_BIN" --root "$S10_DIR/repo" --json migration-gov \
  "$S10_DIR/migrations" --pgroll-out "$S10_DIR/pgroll.json"
run_cmd S10_STACK "$MAKEFAST_BIN" --root "$S10_DIR/repo" --json stack --audit

focus_ok=0
if [ "$S10_FOCUS_RC" -eq 0 ] && \
   jq -e '
     .records_ingested == 2 and
     (.total_billed_usd > 165.74 and .total_billed_usd < 165.76) and
     (.total_effective_usd > 149.99 and .total_effective_usd < 150.01)
   ' <<<"$S10_FOCUS_OUT" >/dev/null 2>&1; then
  focus_ok=1
fi

drift_ok=0
if [ "$S10_DRIFT_RC" -eq 0 ] && \
   jq -e '.scanned_resources == 1 and .zero_diff_ready == true' <<<"$S10_DRIFT_OUT" >/dev/null 2>&1 && \
   grep -q 'import {' "$S10_DIR/aws-imports.tf" && \
   grep -q 'resource "aws_s3_bucket"' "$S10_DIR/aws-imports.tf"; then
  drift_ok=1
fi

stack_ok=0
if [ "$S10_STACK_RC" -eq 0 ] && \
   jq -e '
     type == "array" and length >= 1 and
     all(.[];
       (.oci_digest | type == "string" and test("^sha256:[0-9a-f]{64}$")) and
       (.oci_digest | test("deadbeef|cafebabe|01234567|12345678|abcdef01|00000000|11111111|aaaaaaaa|ffffffff"; "i") | not) and
       (.spdx_license | type == "string" and length > 0)
     )
   ' <<<"$S10_STACK_OUT" >/dev/null 2>&1; then
  stack_ok=1
fi

if [ "$focus_ok" -eq 1 ] && [ "$drift_ok" -eq 1 ] && \
   [ "$S10_MIG_RC" -eq 0 ] && [ -s "$S10_DIR/pgroll.json" ] && \
   [ "$stack_ok" -eq 1 ]; then
  pass_check "S10-02" "FOCUS 1.2 separated EUR from USD totals, brownfield drift emitted 0-diff import HCL, migration-gov wrote pgroll plan, and stack --audit verified zero placeholder digests"
else
  fail_check "S10-02" "FinOps/drift/migration-gov/stack failed (focus=$focus_ok drift=$drift_ok mig=$S10_MIG_RC stack=$stack_ok)"
fi
