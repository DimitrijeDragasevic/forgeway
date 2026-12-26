#!/usr/bin/env bash
# Stage S8 — Observability (OTLP gateway, Perses dashboards, PromQL, Alarms)
# and automated Incident Reproduction & Fix Proof.
#
# CHECK: S8-01 new — OTLP gateway ingests traces, telemetry generate emits Perses/SLO bundle, PromQL queries spans, and alarm eval fires & acks active alarm
# CHECK: S8-02 new — incident reproduce forks pre-incident snapshot, reproduces 5xx on broken server, proves 0 errors on fix server, and signs receipt

set -euo pipefail
# shellcheck source=../lib.sh
. "$HARNESS_ROOT/lib.sh"

S8_DIR="$WORK/s8"
mkdir -p "$S8_DIR/repo" "$S8_DIR/obs-out" "$S8_DIR/golden-snap"
printf '[project]\nname = "orders-api"\n\n[approval]\nmode = "ask"\n' > "$S8_DIR/repo/forgeway.toml"
printf 'pre-incident-data-v1\n' > "$S8_DIR/golden-snap/state.txt"

GW_PORT="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()')"
BRK_PORT="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()')"
FIX_PORT="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()')"

GW_PID=""
SRV_PID=""
cleanup_s8() {
  [ -n "$GW_PID" ] && kill "$GW_PID" 2>/dev/null || true
  [ -n "$SRV_PID" ] && kill "$SRV_PID" 2>/dev/null || true
  wait "$GW_PID" 2>/dev/null || true
  wait "$SRV_PID" 2>/dev/null || true
}
trap cleanup_s8 EXIT

"$FORGEWAY_BIN" --root "$S8_DIR/repo" telemetry gateway --bind "127.0.0.1:${GW_PORT}" >"$S8_DIR/gw.log" 2>&1 &
GW_PID=$!

for _ in $(seq 1 40); do
  if curl -fsS "http://127.0.0.1:${GW_PORT}/healthz" >/dev/null 2>&1; then
    break
  fi
  sleep 0.1
done

NOW_NS="$(python3 -c 'import time; print(int(time.time() * 1e9))')"
END_NS="$((NOW_NS + 400000000))"

python3 - "$NOW_NS" "$END_NS" "$S8_DIR/otlp-spans.json" <<'PY'
import json, sys
now_ns, end_ns, out_path = int(sys.argv[1]), int(sys.argv[2]), sys.argv[3]
spans = []
for i in range(6):
    spans.append({
        "traceId": f"0102030405060708090a0b0c0d0e0f1{i}",
        "spanId": f"111213141516171{i}",
        "name": "POST /checkout",
        "startTimeUnixNano": str(now_ns + i * 1000),
        "endTimeUnixNano": str(end_ns + i * 1000),
        "status": {"code": 2, "message": "db timeout"},
    })
payload = {
    "resourceSpans": [{
        "resource": {"attributes": [{"key": "service.name", "value": {"stringValue": "orders-api"}}]},
        "scopeSpans": [{"spans": spans}],
    }]
}
open(out_path, "w").write(json.dumps(payload))
PY

INGEST_CODE="$(curl -sS -o "$S8_DIR/ingest.out" -w '%{http_code}' \
  -H 'Content-Type: application/json' \
  --data-binary @"$S8_DIR/otlp-spans.json" \
  "http://127.0.0.1:${GW_PORT}/v1/traces" || true)"

kill "$GW_PID" 2>/dev/null || true
wait "$GW_PID" 2>/dev/null || true
GW_PID=""

run_cmd S8_GEN "$FORGEWAY_BIN" --root "$S8_DIR/repo" --json telemetry generate --out "$S8_DIR/obs-out" --overwrite
run_cmd S8_QUERY "$FORGEWAY_BIN" --root "$S8_DIR/repo" --json telemetry query --service orders-api
run_cmd S8_PROMQL "$FORGEWAY_BIN" --root "$S8_DIR/repo" --json telemetry promql 'forgeway_http_requests_total'
run_cmd S8_EVAL "$FORGEWAY_BIN" --root "$S8_DIR/repo" --json alarm eval --slo 0.99 --p99-ms 250
run_cmd S8_LIST "$FORGEWAY_BIN" --root "$S8_DIR/repo" --json alarm list
ALARM_ID="$(jq -r '.[0].alarm_id // empty' <<<"$S8_LIST_OUT" 2>/dev/null || true)"
if [ -n "$ALARM_ID" ]; then
  run_cmd S8_ACK "$FORGEWAY_BIN" --root "$S8_DIR/repo" --json alarm ack "$ALARM_ID" --by oncall-eng
else
  S8_ACK_RC=1
fi

if [ "$INGEST_CODE" = "200" ] && \
   [ "$S8_GEN_RC" -eq 0 ] && \
   jq -e '(.written_paths | length) >= 2' <<<"$S8_GEN_OUT" >/dev/null 2>&1 && \
   jq -e '.total_spans >= 2 and .error_spans >= 2' <<<"$S8_QUERY_OUT" >/dev/null 2>&1 && \
   jq -e '.status == "success"' <<<"$S8_PROMQL_OUT" >/dev/null 2>&1 && \
   [ "$S8_EVAL_RC" -eq 0 ] && [ -n "$ALARM_ID" ] && [ "$S8_ACK_RC" -eq 0 ]; then
  pass_check "S8-01" "OTLP gateway ingested error spans, generated Perses/SLO bundle, served PromQL, fired & acknowledged alarm $ALARM_ID"
else
  fail_check "S8-01" "telemetry/alarm check failed (ingest=$INGEST_CODE gen=$S8_GEN_RC eval=$S8_EVAL_RC alarm=$ALARM_ID ack=$S8_ACK_RC)"
fi

# S8-02: Automated Incident Reproduction & Candidate Fix Proof
python3 - "$BRK_PORT" "$FIX_PORT" >"$S8_DIR/inc-servers.log" 2>&1 <<'PY' &
import http.server, sys, threading
bp, fp = int(sys.argv[1]), int(sys.argv[2])
def make_h(status, body):
    class H(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
        def log_message(self, *args): pass
    return H
s1 = http.server.ThreadingHTTPServer(("127.0.0.1", bp), make_h(500, b'{"error":"null_pointer"}'))
s2 = http.server.ThreadingHTTPServer(("127.0.0.1", fp), make_h(200, b'{"ok":true}'))
threading.Thread(target=s1.serve_forever, daemon=True).start()
s2.serve_forever()
PY
SRV_PID=$!

for _ in $(seq 1 30); do
  if curl -fsS "http://127.0.0.1:${FIX_PORT}/checkout" >/dev/null 2>&1; then
    break
  fi
  sleep 0.1
done

run_cmd S8_SNAP "$FORGEWAY_BIN" --root "$S8_DIR/repo" --json incident snapshot-register \
  snap-pre-inc --path "$S8_DIR/golden-snap" --commit abc1234 --created-at "2026-12-04T11:50:00Z"

cat > "$S8_DIR/alert.json" <<'JSON'
{
  "incident_id": "inc-s8-001",
  "source": "generic",
  "service": "orders-api",
  "title": "500 spike on /checkout",
  "triggered_at_utc": "2026-12-04T12:00:00Z",
  "failing_route": "/checkout",
  "error_rate_pct": 100.0
}
JSON

cat > "$S8_DIR/inc-corpus.json" <<'JSON'
{
  "corpus_id": "inc-s8-corpus",
  "created_at_utc": "2026-12-04T11:59:00Z",
  "pii_scrubbed": true,
  "exchanges": [
    {
      "exchange_id": "ex-1",
      "recorded_at_utc": "2026-12-04T11:59:01Z",
      "inbound_request": {
        "method": "GET",
        "path": "/checkout",
        "headers": {},
        "body_utf8": ""
      },
      "recorded_response": {
        "status": 500,
        "headers": {},
        "body_utf8": "{\"error\":\"null_pointer\"}"
      }
    }
  ]
}
JSON

run_cmd S8_REPRO "$FORGEWAY_BIN" --root "$S8_DIR/repo" --json incident reproduce \
  --alert "$S8_DIR/alert.json" \
  --corpus "$S8_DIR/inc-corpus.json" \
  --broken "http://127.0.0.1:${BRK_PORT}" \
  --fix "http://127.0.0.1:${FIX_PORT}" \
  --fix-commit "fix9999" \
  --source generic \
  --repo "acme/orders"

if [ "$S8_SNAP_RC" -eq 0 ] && [ "$S8_REPRO_RC" -eq 0 ] && \
   jq -e '.incident.status == "fix_proven" and .incident.before_5xx_count >= 1 and .incident.after_5xx_count == 0 and .receipt != null and .receipt.decision.checks_passed == true and .receipt.decision.action == "await_human_approval" and .receipt.decision.distinct_approver_satisfied == false' <<<"$S8_REPRO_OUT" >/dev/null 2>&1; then
  pass_check "S8-02" "incident reproduce forked pre-incident snapshot, reproduced 5xx on broken target, proved 0 errors on fix target, and signed receipt"
else
  fail_check "S8-02" "incident reproduce failed (snap_rc=$S8_SNAP_RC repro_rc=$S8_REPRO_RC out=${S8_REPRO_OUT:0:220})"
fi
