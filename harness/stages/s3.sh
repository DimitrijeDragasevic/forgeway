#!/usr/bin/env bash
# Stage S3 — Runner: local/cloud parity, recording, and deterministic offline replay.
#
# CHECK: S3-01 new — run-workflow records OIDC, cache, and HTTP proxy exchanges and replays identically offline after upstream stops
# CHECK: S3-02 new — failing cloud workflow bundle reproduces the exact failing step and exit code locally on replay

set -euo pipefail
# shellcheck source=../lib.sh
. "$HARNESS_ROOT/lib.sh"

S3_DIR="$WORK/s3"
mkdir -p "$S3_DIR/ws-pass" "$S3_DIR/ws-fail" "$S3_DIR/replay-pass" "$S3_DIR/replay-fail" "$S3_DIR/snaps"

# Start a temporary upstream HTTP server for recording, then stop it before replay.
UP_PORT="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()')"
python3 - "$UP_PORT" >"$S3_DIR/upstream.log" 2>&1 <<'PY' &
import http.server, json, sys
port = int(sys.argv[1])
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path == "/v1/config":
            body = json.dumps({"release": "v3.1.0", "ok": True}).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
        else:
            body = b'{"error":"upstream_boom"}'
            self.send_response(500)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
    def log_message(self, *args): pass
http.server.HTTPServer(("127.0.0.1", port), H).serve_forever()
PY
UP_PID=$!
cleanup_s3() {
  kill "$UP_PID" 2>/dev/null || true
  wait "$UP_PID" 2>/dev/null || true
}
trap cleanup_s3 EXIT

for _ in $(seq 1 30); do
  if curl -fsS "http://127.0.0.1:${UP_PORT}/v1/config" >/dev/null 2>&1; then
    break
  fi
  sleep 0.1
done

cat > "$S3_DIR/pass.yml" <<YAML
name: S3 Pass Parity
on: [push]
jobs:
  build:
    runs-on: ubuntu-latest
    steps:
      - id: checkout
        uses: actions/checkout@v4
      - id: fetch_and_oidc
        run: |
          python3 -c '
          import os, urllib.request, json
          oidc = urllib.request.urlopen(urllib.request.Request(os.environ["ACTIONS_ID_TOKEN_REQUEST_URL"] + "?audience=makefast", headers={"Authorization": "Bearer " + os.environ["ACTIONS_ID_TOKEN_REQUEST_TOKEN"]})).read().decode()
          assert "value" in json.loads(oidc)
          proxy = urllib.request.ProxyHandler({"http": os.environ["HTTP_PROXY"]})
          opener = urllib.request.build_opener(proxy)
          data = json.loads(opener.open("http://127.0.0.1:${UP_PORT}/v1/config").read().decode())
          assert data["release"] == "v3.1.0"
          open("out.txt", "w").write(data["release"])
          '
YAML

cat > "$S3_DIR/fail.yml" <<YAML
name: S3 Fail Repro
on: [push]
jobs:
  failing:
    runs-on: ubuntu-latest
    steps:
      - id: boom
        run: |
          python3 -c '
          import os, sys, urllib.request, urllib.error
          proxy = urllib.request.ProxyHandler({"http": os.environ["HTTP_PROXY"]})
          opener = urllib.request.build_opener(proxy)
          try:
              opener.open("http://127.0.0.1:${UP_PORT}/v1/fail")
          except urllib.error.HTTPError as e:
              print("upstream_status", e.code, file=sys.stderr)
              sys.exit(42)
          '
YAML

run_cmd S3_REC_PASS "$MAKEFAST_BIN" --root "$WORK/repo" --json run-workflow "$S3_DIR/pass.yml" \
  --job build --commit abcdef1234567 --workspace "$S3_DIR/ws-pass" --snapshot-root "$S3_DIR/snaps/pass" \
  --record-bundle "$S3_DIR/pass-bundle.json"

run_cmd S3_REC_FAIL "$MAKEFAST_BIN" --root "$WORK/repo" --json run-workflow "$S3_DIR/fail.yml" \
  --job failing --commit abcdef1234567 --workspace "$S3_DIR/ws-fail" --snapshot-root "$S3_DIR/snaps/fail" \
  --record-bundle "$S3_DIR/fail-bundle.json"

# Stop upstream completely before offline replay!
kill "$UP_PID" 2>/dev/null || true
wait "$UP_PID" 2>/dev/null || true

run_cmd S3_REP_PASS "$MAKEFAST_BIN" --root "$WORK/repo" --json replay-workflow "$S3_DIR/pass-bundle.json" \
  --workspace "$S3_DIR/replay-pass" --snapshot-root "$S3_DIR/snaps/rpass"

if [ "$S3_REC_PASS_RC" -eq 0 ] && [ "$S3_REP_PASS_RC" -eq 0 ] && \
   [ -f "$S3_DIR/replay-pass/out.txt" ] && [ "$(cat "$S3_DIR/replay-pass/out.txt")" = "v3.1.0" ] && \
   jq -e '.deterministic_match == true and .workspace_digest_matched == true and .replay_report.passed == true' <<<"$S3_REP_PASS_OUT" >/dev/null 2>&1; then
  pass_check "S3-01" "run-workflow recorded OIDC + HTTP proxy exchanges and replay-workflow matched offline with upstream stopped"
else
  fail_check "S3-01" "S3 pass record/replay failed (rec_rc=$S3_REC_PASS_RC rep_rc=$S3_REP_PASS_RC)"
fi

run_cmd S3_REP_FAIL "$MAKEFAST_BIN" --root "$WORK/repo" --json replay-workflow "$S3_DIR/fail-bundle.json" \
  --workspace "$S3_DIR/replay-fail" --snapshot-root "$S3_DIR/snaps/rfail"

if [ "$S3_REC_FAIL_RC" -ne 0 ] && \
   jq -e '.deterministic_match == true and .step_outcomes_matched == true and .replay_report.passed == false' <<<"$S3_REP_FAIL_OUT" >/dev/null 2>&1; then
  pass_check "S3-02" "failed recorded workflow bundle reproduced exact failing step and outcome offline"
else
  fail_check "S3-02" "failed workflow replay did not reproduce failure (rec_rc=$S3_REC_FAIL_RC rep_rc=$S3_REP_FAIL_RC out=${S3_REP_FAIL_OUT:0:200})"
fi
