#!/usr/bin/env bash
# Stage S9 — Deterministic Browser Session Replay, Same-SHA Flaky Quarantine,
# and Local AWS Emulator (zero cloud account).
#
# CHECK: S9-01 new — browser-replay-session proves 3/3 byte-identical DOM + PNG screenshots on dynamic page and exports Playwright spec
# CHECK: S9-02 new — rollout tia-run auto-quarantines a same-SHA flaky test and aws-emulator serves all 9 AWS services + /_forgeway/status locally

set -euo pipefail
# shellcheck source=../lib.sh
. "$HARNESS_ROOT/lib.sh"

S9_DIR="$WORK/s9"
mkdir -p "$S9_DIR/repo" "$S9_DIR/aws-state"
printf '[project]\nname = "s9-dev"\n\n[approval]\nmode = "ask"\n' > "$S9_DIR/repo/forgeway.toml"

WEB_PORT="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()')"
AWS_PORT="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()')"

WEB_PID=""
AWS_PID=""
cleanup_s9() {
  [ -n "$WEB_PID" ] && kill "$WEB_PID" 2>/dev/null || true
  [ -n "$AWS_PID" ] && kill "$AWS_PID" 2>/dev/null || true
  wait "$WEB_PID" 2>/dev/null || true
  wait "$AWS_PID" 2>/dev/null || true
}
trap cleanup_s9 EXIT

python3 - "$WEB_PORT" >"$S9_DIR/web.log" 2>&1 <<'PY' &
import http.server, sys
port = int(sys.argv[1])
HTML = b"""<!doctype html>
<html>
<head><meta charset="utf-8"><title>Deterministic Demo</title></head>
<body style="font-family: sans-serif; padding: 20px;">
  <h1 id="title">Forgeway Browser Proof</h1>
  <p id="clock"></p>
  <p id="rand"></p>
  <script>
    document.getElementById('clock').textContent = 'now=' + Date.now();
    document.getElementById('rand').textContent = 'rand=' + Math.random().toFixed(8);
  </script>
</body>
</html>"""
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(HTML)))
        self.end_headers()
        self.wfile.write(HTML)
    def log_message(self, *args): pass
http.server.HTTPServer(("127.0.0.1", port), H).serve_forever()
PY
WEB_PID=$!

for _ in $(seq 1 30); do
  if curl -fsS "http://127.0.0.1:${WEB_PORT}/" >/dev/null 2>&1; then
    break
  fi
  sleep 0.1
done

cat > "$S9_DIR/session.json" <<'JSON'
{
  "session_id": "s9-det-session",
  "seed": 424242,
  "fixed_epoch_ms": 1764250000000,
  "viewport": [800, 600],
  "steps": [
    { "kind": "navigate", "path": "/" },
    { "kind": "assert_text", "selector": "#title", "expected_substring": "Forgeway Browser Proof" },
    { "kind": "screenshot", "label": "home" }
  ],
  "recorded_network": []
}
JSON

CHROME_ARGS=()
if [ -n "${HARNESS_CHROME_BIN:-}" ]; then
  CHROME_ARGS=(--binary "$HARNESS_CHROME_BIN")
elif [ -x "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" ]; then
  CHROME_ARGS=(--binary "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome")
fi

run_cmd S9_BROWSER "$FORGEWAY_BIN" --root "$S9_DIR/repo" --json browser-replay-session \
  "$S9_DIR/session.json" --origin "http://127.0.0.1:${WEB_PORT}" --runs 3 ${CHROME_ARGS[@]+"${CHROME_ARGS[@]}"}

run_cmd S9_PW "$FORGEWAY_BIN" --root "$S9_DIR/repo" browser-export-playwright \
  "$S9_DIR/session.json" --out "$S9_DIR/session.spec.ts"

kill "$WEB_PID" 2>/dev/null || true
wait "$WEB_PID" 2>/dev/null || true
WEB_PID=""

if [ "$S9_BROWSER_RC" -eq 0 ] && [ "$S9_PW_RC" -eq 0 ] && \
   jq -e '.runs == 3 and .all_dom_identical == true and .all_png_identical == true and .passed == true' <<<"$S9_BROWSER_OUT" >/dev/null 2>&1 && \
   grep -q "@playwright/test" "$S9_DIR/session.spec.ts"; then
  pass_check "S9-01" "browser-replay-session proved 3/3 byte-identical DOM+PNG on dynamic Date.now()/Math.random() page and exported Playwright spec"
else
  fail_check "S9-01" "browser replay or Playwright export failed (browser_rc=$S9_BROWSER_RC pw_rc=$S9_PW_RC out=${S9_BROWSER_OUT:0:220})"
fi

# S9-02: Same-SHA flaky quarantine via tia-run + Local AWS Emulator (S3 + STS)
FLAKE_MARKER="$S9_DIR/flake-toggle"
FLAKE_CMD="tests/flake_test=if [ ! -f '$FLAKE_MARKER' ]; then touch '$FLAKE_MARKER'; exit 0; else exit 1; fi"

run_cmd S9_TIA1 "$FORGEWAY_BIN" --root "$S9_DIR/repo" --json rollout tia-run --commit deadbeef --cmd "$FLAKE_CMD"
run_cmd S9_TIA2 "$FORGEWAY_BIN" --root "$S9_DIR/repo" --json rollout tia-run --commit deadbeef --cmd "$FLAKE_CMD"
run_cmd S9_FLAKY "$FORGEWAY_BIN" --root "$S9_DIR/repo" --json rollout flaky list

"$FORGEWAY_BIN" --root "$S9_DIR/repo" aws-emulator --bind "127.0.0.1:${AWS_PORT}" --state-dir "$S9_DIR/aws-state" >"$S9_DIR/aws.log" 2>&1 &
AWS_PID=$!

for _ in $(seq 1 40); do
  if curl -fsS -X POST "http://127.0.0.1:${AWS_PORT}/" -d 'Action=GetCallerIdentity' >/dev/null 2>&1; then
    break
  fi
  sleep 0.1
done

STS_OUT="$(curl -fsS -X POST "http://127.0.0.1:${AWS_PORT}/" -d 'Action=GetCallerIdentity' 2>/dev/null || true)"
curl -fsS -X PUT "http://127.0.0.1:${AWS_PORT}/s9-bucket" >/dev/null 2>&1 || true
curl -fsS -X PUT --data-binary 'hello-local-s3' "http://127.0.0.1:${AWS_PORT}/s9-bucket/key.txt" >/dev/null 2>&1 || true
S3_GET="$(curl -fsS "http://127.0.0.1:${AWS_PORT}/s9-bucket/key.txt" 2>/dev/null || true)"
SQS_OUT="$(curl -fsS -X POST "http://127.0.0.1:${AWS_PORT}/" -H 'X-Amz-Target: AmazonSQS.CreateQueue' -H 'Content-Type: application/x-amz-json-1.0' -d '{"QueueName":"s9-jobs"}' 2>/dev/null || true)"
DDB_OUT="$(curl -fsS -X POST "http://127.0.0.1:${AWS_PORT}/" -H 'X-Amz-Target: DynamoDB_20120810.CreateTable' -H 'Content-Type: application/x-amz-json-1.0' -d '{"TableName":"s9-items","KeySchema":[{"AttributeName":"id","KeyType":"HASH"}],"AttributeDefinitions":[{"AttributeName":"id","AttributeType":"S"}],"BillingMode":"PAY_PER_REQUEST"}' 2>/dev/null || true)"
KMS_OUT="$(curl -fsS -X POST "http://127.0.0.1:${AWS_PORT}/" -H 'X-Amz-Target: TrentService.CreateKey' -H 'Content-Type: application/x-amz-json-1.1' -d '{"Description":"s9-key"}' 2>/dev/null || true)"
SEC_OUT="$(curl -fsS -X POST "http://127.0.0.1:${AWS_PORT}/" -H 'X-Amz-Target: secretsmanager.CreateSecret' -H 'Content-Type: application/x-amz-json-1.1' -d '{"Name":"s9/app-secret","SecretString":"s9-value"}' 2>/dev/null || true)"
SSM_OUT="$(curl -fsS -X POST "http://127.0.0.1:${AWS_PORT}/" -H 'X-Amz-Target: AmazonSSM.PutParameter' -H 'Content-Type: application/x-amz-json-1.1' -d '{"Name":"/s9/env","Value":"prod","Type":"String"}' 2>/dev/null || true)"
IAM_OUT="$(curl -fsS -X POST "http://127.0.0.1:${AWS_PORT}/" -d 'Action=CreateRole&RoleName=s9-lambda-exec&AssumeRolePolicyDocument=%7B%7D' 2>/dev/null || true)"
EVB_OUT="$(curl -fsS -X POST "http://127.0.0.1:${AWS_PORT}/" -H 'X-Amz-Target: AWSEvents.PutEvents' -H 'Content-Type: application/x-amz-json-1.1' -d '{"Entries":[{"Source":"forgeway.s9","DetailType":"TestEvent","Detail":"{}"}]}' 2>/dev/null || true)"
EMU_STATUS="$(curl -fsS "http://127.0.0.1:${AWS_PORT}/_forgeway/status" 2>/dev/null || true)"

kill "$AWS_PID" 2>/dev/null || true
wait "$AWS_PID" 2>/dev/null || true
AWS_PID=""

if [ "$S9_TIA1_RC" -eq 0 ] && \
   jq -e 'any(.[]; .test_id == "tests/flake_test")' <<<"$S9_FLAKY_OUT" >/dev/null 2>&1 && \
   [[ "$STS_OUT" == *"GetCallerIdentityResult"* ]] && \
   [ "$S3_GET" = "hello-local-s3" ] && \
   [[ "$SQS_OUT" == *"QueueUrl"* ]] && \
   [[ "$DDB_OUT" == *"TableDescription"* ]] && \
   [[ "$KMS_OUT" == *"KeyMetadata"* ]] && \
   [[ "$SEC_OUT" == *"ARN"* ]] && \
   [[ "$SSM_OUT" == *"Version"* ]] && \
   [[ "$IAM_OUT" == *"CreateRoleResult"* ]] && \
   [[ "$EVB_OUT" == *"FailedEntryCount"* ]] && \
   jq -e '.running == true and .total_requests >= 9 and (.services | length) == 9' <<<"$EMU_STATUS" >/dev/null 2>&1; then
  pass_check "S9-02" "tia-run auto-quarantined same-SHA flaky test and aws-emulator served all 9 AWS services (S3, SQS, DynamoDB, STS, KMS, Secrets, SSM, IAM, EventBridge) + /_forgeway/status"
else
  fail_check "S9-02" "flaky quarantine or 9-service AWS emulator failed (tia1=$S9_TIA1_RC s3='$S3_GET' status=${EMU_STATUS:0:220})"
fi
