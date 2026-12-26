#!/usr/bin/env bash
# Stage S12 — Hardware-Aware Performance Profiler, Feature A/B Comparison & Capacity Sizing,
# and "Forgeway Tests Forgeway" Self-Hosting UI / Replays / SSE / CSRF Gate.
#
# CHECK: S12-01 new — forgeway profile hardware reports real host CPU model, positive cores, positive RAM GiB, and finite positive compute_power_index
# CHECK: S12-02 new — forgeway profile compare benchmarks live Baseline vs Feature X servers + build commands with PID RSS/CPU sampling and emulated target, signs verified Ed25519 DSSE receipt, emits 4 monotonic machine-capacity tiers, and persists to profile list
# CHECK: S12-03 new — forgeway ui self-test enforces 401 unauthenticated fail-closed, serves persisted profiles, replay sessions, and SSE events with Bearer token, rejects cross-port Origin CSRF with 403, and shuts down cleanly
# CHECK: S12-04 new — forgeway profile sandbox-run injects cheapest-AWS target env caps and reports enforced=false for advisory process-heap-and-thread-cap vs enforced=true for Linux/Lima cgroup v2 modes
# CHECK: S12-05 new — forgeway profile auto explores a real git diff, discovers HTTP routes + TIA unit tests + SQL migrations, auto-boots ephemeral baseline and candidate CoW forks without dirtying git status, writes .forgeway/replays/auto-*.json, signs a verified DSSE receipt, and serves POST /api/v1/profiles/auto-measure over forgeway ui
# CHECK: S12-06 new — POST /api/v1/tests/replay executes real unit test inside OS-sandboxed CoW fork (live_fork_test_execution, exit 0) and POST /api/v1/profiles/export-tests exports verified artifacts while rejecting path traversal
# CHECK: S12-07 new — forgeway ci init --write bootstraps .github/workflows/forgeway.yml and forgeway ci optimize --verify empirically measures Baseline vs Optimized CI DAG across Dual CoW Forks with hardware context, runner sizing, and zero dropped tests
# CHECK: S12-08 new — forgeway compare captures live OTLP gen_ai.* spans across forked baseline vs candidate servers, populates profile.genai, enforces [genai] budgets, and signs a verified Ed25519 receipt
# CHECK: S12-09 new — forgeway doctor reports real host readiness without mutating .forgeway/, ci init emits canonical --baseline-ref, and action.yml executes dual-fork compare, profile export-tests, and platform ci optimize with verified receipt outputs
# CHECK: S12-10 new — forgeway compare catches silent post-state SQLite corruption and declarative SQL/CEL [[invariants]] violations behind HTTP 200 OK with paired A-B-B-A SPRT statistical confidence
# CHECK: S12-11 new — forgeway compare --explore --prove-races catches live TOCTOU voucher double-claim concurrency race and signs verified DSSE receipt
# CHECK: S12-12 new — forgeway compare --mutate blocks surviving diff-scoped mutants under weak tests and 12-tool forgeway mcp verifies 100% killed mutants once strengthened

set -euo pipefail
# shellcheck source=../lib.sh
. "$HARNESS_ROOT/lib.sh"

S12_DIR="$WORK/s12"
mkdir -p "$S12_DIR/repo"
printf '[project]\nname = "forgeway-self"\n\n[approval]\nmode = "ask"\n' > "$S12_DIR/repo/forgeway.toml"

SRV_PID=""
UI_PID=""
cleanup_s12() {
  if [ -n "$UI_PID" ]; then
    kill -TERM "$UI_PID" 2>/dev/null || true
    wait "$UI_PID" 2>/dev/null || true
    UI_PID=""
  fi
  if [ -n "$SRV_PID" ]; then
    kill -TERM "$SRV_PID" 2>/dev/null || true
    wait "$SRV_PID" 2>/dev/null || true
    SRV_PID=""
  fi
}
trap cleanup_s12 EXIT

# ---------------------------------------------------------------------------
# S12-01: Live host hardware profile detection
# ---------------------------------------------------------------------------
run_cmd S12_HW "$FORGEWAY_BIN" --root "$S12_DIR/repo" --json profile hardware

if [ "$S12_HW_RC" -eq 0 ] && \
   jq -e '
     (.cpu_model | type == "string" and length > 0) and
     (.os | type == "string" and length > 0) and
     (.arch | type == "string" and length > 0) and
     (.physical_cores | type == "number" and . >= 1) and
     (.logical_cores | type == "number") and
     (.logical_cores >= .physical_cores) and
     (.total_ram_gib | type == "number" and . > 0) and
     (.compute_power_index | type == "number" and . > 0 and . < 1000)
   ' <<<"$S12_HW_OUT" >/dev/null 2>&1; then
  hw_model="$(jq -r '.cpu_model' <<<"$S12_HW_OUT")"
  hw_cores="$(jq -r '"\(.physical_cores)c/\(.logical_cores)t"' <<<"$S12_HW_OUT")"
  hw_idx="$(jq -r '.compute_power_index' <<<"$S12_HW_OUT")"
  pass_check "S12-01" "profile hardware detected real host (${hw_model}, ${hw_cores}, compute_power_index=${hw_idx})"
else
  fail_check "S12-01" "profile hardware failed (rc=$S12_HW_RC out=${S12_HW_OUT:0:220})"
fi

# ---------------------------------------------------------------------------
# S12-02: Feature A/B comparison against two real local HTTP servers + builds
# ---------------------------------------------------------------------------
read -r BASE_PORT CAND_PORT <<<"$(python3 -c 'import socket; s1=socket.socket(); s1.bind(("127.0.0.1",0)); s2=socket.socket(); s2.bind(("127.0.0.1",0)); print(s1.getsockname()[1], s2.getsockname()[1]); s1.close(); s2.close()')"

python3 - "$BASE_PORT" "$CAND_PORT" >"$S12_DIR/servers.log" 2>&1 <<'PY' &
import http.server, json, sys, threading
bp, cp = int(sys.argv[1]), int(sys.argv[2])

def make_handler(is_cand):
    class H(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            if self.path == "/health":
                status, payload = 200, {"status": "ok", "version": "v2" if is_cand else "v1"}
            elif self.path == "/api/items":
                if is_cand:
                    status, payload = 200, {"version": "v2", "items": [1, 2, 3], "feature_x": True}
                else:
                    status, payload = 200, {"version": "v1", "items": [1, 2, 3]}
            elif self.path == "/api/feature-x":
                if is_cand:
                    status, payload = 200, {"feature": "x", "enabled": True}
                else:
                    status, payload = 404, {"error": "not_found"}
            else:
                status, payload = 404, {"error": "unknown_route"}
            body = json.dumps(payload).encode()
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
        def log_message(self, *args): pass
    return H

s1 = http.server.ThreadingHTTPServer(("127.0.0.1", bp), make_handler(False))
s2 = http.server.ThreadingHTTPServer(("127.0.0.1", cp), make_handler(True))
threading.Thread(target=s1.serve_forever, daemon=True).start()
s2.serve_forever()
PY
SRV_PID=$!

for _ in $(seq 1 40); do
  if curl -fsS "http://127.0.0.1:${BASE_PORT}/health" >/dev/null 2>&1 && \
     curl -fsS "http://127.0.0.1:${CAND_PORT}/health" >/dev/null 2>&1; then
    break
  fi
  sleep 0.1
done

run_cmd S12_COMPARE "$FORGEWAY_BIN" --root "$S12_DIR/repo" --json profile compare \
  --app forgeway-self \
  --feature feature-x \
  --baseline-ref main \
  --candidate-ref feat/feature-x \
  --baseline-url "http://127.0.0.1:${BASE_PORT}" \
  --candidate-url "http://127.0.0.1:${CAND_PORT}" \
  --baseline-pid "$SRV_PID" \
  --candidate-pid "$SRV_PID" \
  --endpoint GET:/health \
  --endpoint GET:/api/items \
  --endpoint GET:/api/feature-x \
  --rounds 4 \
  --concurrency 2 \
  --baseline-build-cmd "echo baseline-build-ok" \
  --candidate-build-cmd "echo candidate-build-ok" \
  --emulate-target aws-fargate-nano \
  --fork-ms 12 \
  --ci-step "unit-tests:passed:320" \
  --out "$S12_DIR/profile.json"

kill -TERM "$SRV_PID" 2>/dev/null || true
wait "$SRV_PID" 2>/dev/null || true
SRV_PID=""

run_cmd S12_LIST "$FORGEWAY_BIN" --root "$S12_DIR/repo" --json profile list --limit 10

PROFILE_ID="$(jq -r '.profile_id // empty' <<<"$S12_COMPARE_OUT" 2>/dev/null || true)"

compare_ok=0
if [ "$S12_COMPARE_RC" -eq 0 ] && [ "$S12_LIST_RC" -eq 0 ] && [ -n "$PROFILE_ID" ] && \
   jq -e '
     .receipt_verified == true and
     (.receipt_id | type == "string" and length > 0) and
     .baseline_build.succeeded == true and
     .candidate_build.succeeded == true and
     (.baseline_workload.endpoints | length) == 3 and
     (.candidate_workload.endpoints | length) == 3 and
     (.baseline_workload.peak_rss_mb > 0) and
     (.candidate_workload.peak_rss_mb > 0) and
     all(.baseline_workload.endpoints[]; .p50_ms >= 0 and .p50_ms <= .p95_ms and .p95_ms <= .p99_ms) and
     all(.candidate_workload.endpoints[]; .p50_ms >= 0 and .p50_ms <= .p95_ms and .p95_ms <= .p99_ms) and
     any(.candidate_workload.endpoints[]; .path == "/api/feature-x" and .baseline_status == 404 and .candidate_status == 200 and .body_changed == true) and
     any(.candidate_workload.endpoints[]; .path == "/api/items" and .body_changed == true and (.json_diff_summary | type == "string" and length > 0)) and
     (.recommendations | length) == 4 and
     ([.recommendations[].tier_name] == ["Dev / Preview", "Staging", "Production 1x", "Peak 5x"]) and
     (.recommendations[0].target_rpm < .recommendations[1].target_rpm) and
     (.recommendations[1].target_rpm < .recommendations[2].target_rpm) and
     (.recommendations[2].target_rpm < .recommendations[3].target_rpm) and
     ((.recommendations[0].compute_vcpus * .recommendations[0].replicas) <= (.recommendations[1].compute_vcpus * .recommendations[1].replicas)) and
     ((.recommendations[1].compute_vcpus * .recommendations[1].replicas) <= (.recommendations[2].compute_vcpus * .recommendations[2].replicas)) and
     ((.recommendations[2].compute_vcpus * .recommendations[2].replicas) <= (.recommendations[3].compute_vcpus * .recommendations[3].replicas)) and
     all(.recommendations[]; .compute_vcpus >= 1 and .replicas >= 1 and .compute_ram_gib > 0 and .headroom_pct >= 0 and .headroom_pct <= 100) and
     (.emulated_target.preset_name == "aws-fargate-nano") and
     (.emulated_target.target_ram_mb == 512) and
     (.emulated_target.target_vcpus == 0.5) and
     (.emulated_target.enforced == (.emulated_target.enforcement_mode == "linux-cgroup-v2" or .emulated_target.enforcement_mode == "lima-vm-cgroup-v2"))
   ' <<<"$S12_COMPARE_OUT" >/dev/null 2>&1 && \
   jq -e --arg pid "$PROFILE_ID" 'any(.[]; .profile_id == $pid)' <<<"$S12_LIST_OUT" >/dev/null 2>&1; then
  compare_ok=1
fi

if [ "$compare_ok" -eq 1 ]; then
  pass_check "S12-02" "profile compare produced verified Ed25519 receipt, detected Feature X endpoint/body diffs, emitted 4 monotonic machine-sizing tiers, and persisted ${PROFILE_ID}"
else
  fail_check "S12-02" "profile compare/list failed (cmp_rc=$S12_COMPARE_RC list_rc=$S12_LIST_RC pid=$PROFILE_ID out=${S12_COMPARE_OUT:0:220})"
fi

# ---------------------------------------------------------------------------
# S12-03: Forgeway tests Forgeway — UI auth, profiles, SSE, CSRF, clean shutdown
# ---------------------------------------------------------------------------
UI_PORT="$(python3 -c '
import socket
while True:
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    p = s.getsockname()[1]
    s.close()
    if p != 3000:
        print(p)
        break
')"
UI_TOK="s12-self-test-token"

"$FORGEWAY_BIN" --root "$S12_DIR/repo" ui --bind "127.0.0.1:${UI_PORT}" --token "$UI_TOK" >"$S12_DIR/ui.log" 2>&1 &
UI_PID=$!

ui_ready=0
for _ in $(seq 1 50); do
  if curl -fsS "http://127.0.0.1:${UI_PORT}/healthz" >/dev/null 2>&1; then
    ui_ready=1
    break
  fi
  sleep 0.1
done

unauth_code="$(curl -sS -o "$S12_DIR/unauth.json" -w '%{http_code}' \
  "http://127.0.0.1:${UI_PORT}/api/v1/profiles" || true)"

auth_prof_code="$(curl -sS -o "$S12_DIR/profiles.json" -w '%{http_code}' \
  -H "Authorization: Bearer ${UI_TOK}" \
  "http://127.0.0.1:${UI_PORT}/api/v1/profiles" || true)"

auth_replays_code="$(curl -sS -o "$S12_DIR/replays.json" -w '%{http_code}' \
  -H "Authorization: Bearer ${UI_TOK}" \
  "http://127.0.0.1:${UI_PORT}/api/v1/replays" || true)"

auth_snap_code="$(curl -sS -o "$S12_DIR/snapshot.json" -w '%{http_code}' \
  -H "Authorization: Bearer ${UI_TOK}" \
  "http://127.0.0.1:${UI_PORT}/api/extended-snapshot" || true)"

promql_code="$(curl -sS -o "$S12_DIR/promql.json" -w '%{http_code}' \
  -H "Authorization: Bearer ${UI_TOK}" \
  "http://127.0.0.1:${UI_PORT}/api/v1/query?query=http_requests_total" || true)"

tel_sum_code="$(curl -sS -o "$S12_DIR/telemetry-summary.json" -w '%{http_code}' \
  -H "Authorization: Bearer ${UI_TOK}" \
  "http://127.0.0.1:${UI_PORT}/api/v1/telemetry/summary" || true)"

sse_code="$(curl -sS -D "$S12_DIR/sse.hdr" -o "$S12_DIR/sse.body" -w '%{http_code}' \
  -H "Authorization: Bearer ${UI_TOK}" \
  "http://127.0.0.1:${UI_PORT}/api/v1/events?once=true" || true)"

csrf_code="$(curl -sS -o "$S12_DIR/csrf.json" -w '%{http_code}' \
  -X POST \
  -H "Origin: http://localhost:3000" \
  -H "Authorization: Bearer ${UI_TOK}" \
  -H "Content-Type: application/json" \
  -d '{"alarm_id":"alm-s12","actor":"alice"}' \
  "http://127.0.0.1:${UI_PORT}/api/actions/ack-alarm" || true)"

# Clean shutdown of forgeway ui (must leave zero processes behind).
kill -TERM "$UI_PID" 2>/dev/null || true
wait "$UI_PID" 2>/dev/null || true
ui_stopped=0
if ! kill -0 "$UI_PID" 2>/dev/null; then
  ui_stopped=1
fi
UI_PID=""

sse_ok=0
if [ "$sse_code" = "200" ] && \
   grep -qi '^content-type:[[:space:]]*text/event-stream' "$S12_DIR/sse.hdr" && \
   grep -q 'event: forgeway' "$S12_DIR/sse.body" && \
   grep -q '"connected"' "$S12_DIR/sse.body"; then
  sse_ok=1
fi

prof_ok=0
if [ "$auth_prof_code" = "200" ] && [ -n "$PROFILE_ID" ] && \
   jq -e --arg pid "$PROFILE_ID" 'any(.profiles[]; .profile_id == $pid)' "$S12_DIR/profiles.json" >/dev/null 2>&1; then
  prof_ok=1
fi

snap_ok=0
if [ "$auth_snap_code" = "200" ] && [ "$auth_replays_code" = "200" ] && [ -n "$PROFILE_ID" ] && \
   jq -e '(.sessions | type == "array" and length >= 1)' "$S12_DIR/replays.json" >/dev/null 2>&1 && \
   jq -e --arg pid "$PROFILE_ID" 'any(.feature_profiles[]; .profile_id == $pid) and (.telemetry_summary.total_spans > 0) and (.replay_sessions | length >= 1)' "$S12_DIR/snapshot.json" >/dev/null 2>&1; then
  snap_ok=1
fi

promql_ok=0
if [ "$promql_code" = "200" ] && [ "$tel_sum_code" = "200" ] && \
   jq -e '.status == "success"' "$S12_DIR/promql.json" >/dev/null 2>&1 && \
   jq -e '.total_spans > 0 and (.services | length) >= 1' "$S12_DIR/telemetry-summary.json" >/dev/null 2>&1; then
  promql_ok=1
fi

if [ "$ui_ready" -eq 1 ] && [ "$unauth_code" = "401" ] && \
   [ "$prof_ok" -eq 1 ] && [ "$snap_ok" -eq 1 ] && [ "$promql_ok" -eq 1 ] && \
   [ "$sse_ok" -eq 1 ] && [ "$csrf_code" = "403" ] && [ "$ui_stopped" -eq 1 ]; then
  pass_check "S12-03" "forgeway ui self-test verified 401 unauth fail-closed, 200 profiles & extended-snapshot with live telemetry_summary, 200 live PromQL /api/v1/query & /api/v1/telemetry/summary, 200 SSE stream, 403 cross-port Origin CSRF block, and clean shutdown"
else
  fail_check "S12-03" "forgeway ui self-test failed (ready=$ui_ready unauth=$unauth_code prof=$auth_prof_code/$prof_ok snap=$auth_snap_code/$snap_ok promql=$promql_code/$tel_sum_code/$promql_ok sse=$sse_code/$sse_ok csrf=$csrf_code stopped=$ui_stopped)"
fi

# ---------------------------------------------------------------------------
# S12-04: Constrained target-machine sandbox execution & honest enforcement reporting
# ---------------------------------------------------------------------------
run_cmd S12_SANDBOX "$FORGEWAY_BIN" --root "$S12_DIR/repo" profile sandbox-run \
  --target aws-fargate-nano -- sh -c 'printf "NODE_OPTIONS=%s\nUV_THREADPOOL_SIZE=%s\n" "${NODE_OPTIONS:-}" "${UV_THREADPOOL_SIZE:-}"'

run_cmd S12_SANDBOX_JSON "$FORGEWAY_BIN" --root "$S12_DIR/repo" --json profile sandbox-run \
  --target aws-fargate-nano -- sh -c 'echo ok'

run_cmd S12_SANDBOX_LIMA "$FORGEWAY_BIN" --root "$S12_DIR/repo" --json profile sandbox-run \
  --target aws-t4g-micro --lima-vm forgeway-vm --dry-run -- node server.js

if [ "$S12_SANDBOX_RC" -eq 0 ] && [ "$S12_SANDBOX_JSON_RC" -eq 0 ] && [ "$S12_SANDBOX_LIMA_RC" -eq 0 ] && \
   grep -q -- '--max-old-space-size=' <<<"$S12_SANDBOX_OUT" && \
   grep -q -- 'UV_THREADPOOL_SIZE=1' <<<"$S12_SANDBOX_OUT" && \
   jq -e '
     (.plan.enforcement_mode == "linux-cgroup-v2" and .plan.enforced == true and .emulated_target.enforced == true) or
     (.plan.enforcement_mode == "lima-vm-cgroup-v2" and .plan.enforced == true and .emulated_target.enforced == true) or
     (.plan.enforcement_mode == "process-heap-and-thread-cap" and .plan.enforced == false and .emulated_target.enforced == false)
   ' <<<"$S12_SANDBOX_JSON_OUT" >/dev/null 2>&1 && \
   jq -e '.enforcement_mode == "lima-vm-cgroup-v2" and .enforced == true' <<<"$S12_SANDBOX_LIMA_OUT" >/dev/null 2>&1; then
  sb_mode="$(jq -r '.plan.enforcement_mode' <<<"$S12_SANDBOX_JSON_OUT")"
  sb_enforced="$(jq -r '.plan.enforced' <<<"$S12_SANDBOX_JSON_OUT")"
  pass_check "S12-04" "profile sandbox-run applied aws-fargate-nano caps with honest enforcement (host mode=${sb_mode}, enforced=${sb_enforced}; lima-vm-cgroup-v2 enforced=true)"
else
  fail_check "S12-04" "profile sandbox-run failed (rc=$S12_SANDBOX_RC json_rc=$S12_SANDBOX_JSON_RC lima_rc=$S12_SANDBOX_LIMA_RC out=${S12_SANDBOX_OUT:0:220})"
fi

# ---------------------------------------------------------------------------
# S12-05: Automatic Diff-Exploring & Dual-Fork A/B Measurement (CLI + UI API)
# ---------------------------------------------------------------------------
AUTO_REPO="$S12_DIR/auto-repo"
mkdir -p "$AUTO_REPO/tests" "$AUTO_REPO/migrations"
printf '[project]\nname = "s12-auto-svc"\ndefault_branch = "main"\n\n[approval]\nmode = "ask"\n' > "$AUTO_REPO/forgeway.toml"
printf "SET lock_timeout = '2s';\nCREATE TABLE IF NOT EXISTS widgets (id BIGINT PRIMARY KEY);\n" > "$AUTO_REPO/migrations/001_widgets.sql"

cat > "$AUTO_REPO/server.py" <<'PY'
import http.server, json, os
def list_widgets():
    return [1, 2, 3]
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path == "/health":
            st, body = 200, {"ok": True, "v": 1}
        elif self.path == "/api/widgets":
            st, body = 200, {"v": 1, "widgets": list_widgets()}
        else:
            st, body = 404, {"error": "not_found"}
        raw = json.dumps(body).encode()
        self.send_response(st)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)
    def log_message(self, *args): pass
if __name__ == "__main__":
    p = int(os.environ.get("PORT", "8080"))
    http.server.ThreadingHTTPServer(("127.0.0.1", p), H).serve_forever()
PY

cat > "$AUTO_REPO/tests/test_widgets.py" <<'PY'
import unittest, server
class WidgetTest(unittest.TestCase):
    def test_count(self):
        self.assertEqual(len(server.list_widgets()), 3)
PY

git -C "$AUTO_REPO" init -q -b main
git -C "$AUTO_REPO" config user.name "Harness"
git -C "$AUTO_REPO" config user.email "harness@forgeway.local"
git -C "$AUTO_REPO" add .
git -C "$AUTO_REPO" commit -q -m "Baseline widgets service"

git -C "$AUTO_REPO" checkout -q -b feat/fast-summary
cat > "$AUTO_REPO/server.py" <<'PY'
import http.server, json, os
def list_widgets():
    return [1, 2, 3]
def widget_summary():
    return {"count": 3, "fast": True}
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path == "/health":
            st, body = 200, {"ok": True, "v": 2}
        elif self.path == "/api/widgets":
            st, body = 200, {"v": 2, "widgets": list_widgets(), "fast": True}
        elif self.path == "/api/summary":
            st, body = 200, widget_summary()
        else:
            st, body = 404, {"error": "not_found"}
        raw = json.dumps(body).encode()
        self.send_response(st)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)
    def log_message(self, *args): pass
if __name__ == "__main__":
    p = int(os.environ.get("PORT", "8080"))
    http.server.ThreadingHTTPServer(("127.0.0.1", p), H).serve_forever()
PY
git -C "$AUTO_REPO" add server.py
git -C "$AUTO_REPO" commit -q -m "Add /api/summary route"

run_cmd S12_AUTO "$FORGEWAY_BIN" --root "$AUTO_REPO" --json profile auto --rounds 2 --warmup-rounds 0 --concurrency 2

AUTO_DIRTY="$(git -C "$AUTO_REPO" status --porcelain | grep -v '\.forgeway' || true)"
AUTO_CORPUS_REL="$(jq -r '.discovery.generated_corpus_path // ""' <<<"$S12_AUTO_OUT" 2>/dev/null || true)"

AUTO_UI_PORT="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()')"
AUTO_UI_TOK="s12-auto-ui-tok"
"$FORGEWAY_BIN" --root "$AUTO_REPO" ui --bind "127.0.0.1:${AUTO_UI_PORT}" --token "$AUTO_UI_TOK" >"$S12_DIR/auto-ui.log" 2>&1 &
UI_PID=$!
auto_ui_ready=0
for _ in $(seq 1 40); do
  if curl -fsS "http://127.0.0.1:${AUTO_UI_PORT}/healthz" >/dev/null 2>&1; then
    auto_ui_ready=1
    break
  fi
  sleep 0.1
done

auto_api_code="$(curl -sS -o "$S12_DIR/auto-api.json" -w '%{http_code}' \
  -X POST \
  -H "Authorization: Bearer ${AUTO_UI_TOK}" \
  -H "Content-Type: application/json" \
  -d '{"rounds":2,"warmup_rounds":0}' \
  "http://127.0.0.1:${AUTO_UI_PORT}/api/v1/profiles/auto-measure" || true)"

API_PROF_ID="$(jq -r '.profile.profile_id // ""' "$S12_DIR/auto-api.json" 2>/dev/null || true)"

live_replay_code="$(curl -sS -o "$S12_DIR/live-test-replay.json" -w '%{http_code}' \
  -X POST \
  -H "Authorization: Bearer ${AUTO_UI_TOK}" \
  -H "Content-Type: application/json" \
  -d '{"test_id":"test_count","test_name":"tests/test_widgets.py"}' \
  "http://127.0.0.1:${AUTO_UI_PORT}/api/v1/tests/replay" || true)"

export_ok_code="$(curl -sS -o "$S12_DIR/export-tests.json" -w '%{http_code}' \
  -X POST \
  -H "Authorization: Bearer ${AUTO_UI_TOK}" \
  -H "Content-Type: application/json" \
  -d "{\"profile_id\":\"${API_PROF_ID}\",\"target_dir\":\"tests/forgeway\"}" \
  "http://127.0.0.1:${AUTO_UI_PORT}/api/v1/profiles/export-tests" || true)"

export_bad_code="$(curl -sS -o /dev/null -w '%{http_code}' \
  -X POST \
  -H "Authorization: Bearer ${AUTO_UI_TOK}" \
  -H "Content-Type: application/json" \
  -d "{\"profile_id\":\"${API_PROF_ID}\",\"target_dir\":\"../escape\"}" \
  "http://127.0.0.1:${AUTO_UI_PORT}/api/v1/profiles/export-tests" || true)"

kill -TERM "$UI_PID" 2>/dev/null || true
wait "$UI_PID" 2>/dev/null || true
UI_PID=""

if [ "$S12_AUTO_RC" -eq 0 ] && [ -z "$AUTO_DIRTY" ] && \
   [ -n "$AUTO_CORPUS_REL" ] && [ -f "$AUTO_REPO/$AUTO_CORPUS_REL" ] && \
   [ "$auto_ui_ready" -eq 1 ] && [ "$auto_api_code" = "200" ] && \
   jq -e '
     (.profile.receipt_verified == true) and
     (.discovery.baseline_ref == "main") and
     (.discovery.candidate_ref == "HEAD") and
     (.discovery.changed_files | any(.path == "server.py")) and
     (.discovery.discovered_routes | any(.path == "/api/summary" and .touched_by_diff == true)) and
     (.discovery.measured_test_targets | length >= 2) and
     (.profile.delta.endpoints_added >= 1) and
     (.profile.recommendations | length == 4)
   ' <<<"$S12_AUTO_OUT" >/dev/null 2>&1 && \
   jq -e '.profile.receipt_verified == true and (.discovery.discovered_routes | length >= 3)' "$S12_DIR/auto-api.json" >/dev/null 2>&1; then
  auto_pid="$(jq -r '.profile.profile_id' <<<"$S12_AUTO_OUT")"
  auto_routes="$(jq -r '.discovery.discovered_routes | length' <<<"$S12_AUTO_OUT")"
  auto_tests="$(jq -r '.discovery.measured_test_targets | length' <<<"$S12_AUTO_OUT")"
  pass_check "S12-05" "profile auto & POST /api/v1/profiles/auto-measure discovered git diff, ${auto_routes} routes, and ${auto_tests} test targets across isolated CoW forks (${auto_pid}, worktree clean)"
else
  fail_check "S12-05" "profile auto failed (rc=$S12_AUTO_RC dirty=${AUTO_DIRTY} ui=$auto_ui_ready/$auto_api_code corpus=${AUTO_CORPUS_REL} out=${S12_AUTO_OUT:0:240})"
fi

if [ "$live_replay_code" = "200" ] && [ "$export_ok_code" = "200" ] && [ "$export_bad_code" = "400" ] && \
   jq -e '
     (.passed == true) and
     (.exit_code == 0) and
     (.executed_command | length >= 3) and
     (.assertions | any(.check == "live_fork_test_execution" and .passed == true))
   ' "$S12_DIR/live-test-replay.json" >/dev/null 2>&1 && \
   jq -e '.target_dir == "tests/forgeway" and (.exported_corpus_path != null)' "$S12_DIR/export-tests.json" >/dev/null 2>&1; then
  pass_check "S12-06" "POST /api/v1/tests/replay ran real unit test inside OS-sandboxed CoW fork (exit=0) and POST /api/v1/profiles/export-tests promoted artifacts while blocking ../escape (400)"
else
  fail_check "S12-06" "live fork test replay or export-tests check failed (replay=$live_replay_code export=$export_ok_code/$export_bad_code)"
fi

# ---------------------------------------------------------------------------
# S12-07: Automated CI Pipeline Bootstrapper & Empirical Dual-Fork CI Optimizer
# ---------------------------------------------------------------------------
mkdir -p "$AUTO_REPO/.github/workflows"
cat > "$AUTO_REPO/.github/workflows/ci.yml" <<'YAML'
name: Serial CI
on: [push, pull_request]
jobs:
  serial:
    runs-on: ubuntu-latest
    steps:
      - name: Checkout
        uses: actions/checkout@v4
      - name: Syntax Lint
        run: python3 -m compileall -q .
      - name: Widget Unit Suite
        run: python3 -m unittest tests/test_widgets.py
YAML

run_cmd S12_CI_INIT "$FORGEWAY_BIN" --root "$AUTO_REPO" --json ci init --write
run_cmd S12_CI_OPT "$FORGEWAY_BIN" --root "$AUTO_REPO" --json ci optimize --workflow .github/workflows/ci.yml --verify

if [ "$S12_CI_INIT_RC" -eq 0 ] && [ -f "$AUTO_REPO/.github/workflows/forgeway.yml" ] && \
   [ "$S12_CI_OPT_RC" -eq 0 ] && \
   jq -e '
     (.verified_empirically == true) and
     (.preserved_test_count >= 1) and
     (.hardware_profile.logical_cores >= 1) and
     (.runner_sizing | length == 1) and
     (.findings | length >= 2) and
     (.speedup_factor >= 1.0)
   ' <<<"$S12_CI_OPT_OUT" >/dev/null 2>&1; then
  ci_speedup="$(jq -r '.speedup_factor' <<<"$S12_CI_OPT_OUT")"
  ci_tier="$(jq -r '.runner_sizing[0].recommended_tier' <<<"$S12_CI_OPT_OUT")"
  pass_check "S12-07" "ci init bootstrapped .github/workflows/forgeway.yml and ci optimize --verify empirically measured ${ci_speedup}x Dual-Fork speedup (runner=${ci_tier}, 0 dropped tests)"
else
  fail_check "S12-07" "ci init or ci optimize --verify failed (init_rc=$S12_CI_INIT_RC opt_rc=$S12_CI_OPT_RC out=${S12_CI_OPT_OUT:0:240})"
fi

# ---------------------------------------------------------------------------
# S12-08: Live OTLP gen_ai.* span capture & [genai] budget gate in forgeway compare
# ---------------------------------------------------------------------------
GENAI_REPO="$S12_DIR/genai-repo"
mkdir -p "$GENAI_REPO"
git -C "$GENAI_REPO" init -q -b main
git -C "$GENAI_REPO" config user.email "harness@forgeway.io"
git -C "$GENAI_REPO" config user.name "Forgeway Harness"
cat > "$GENAI_REPO/forgeway.toml" <<'TOML'
[project]
name = "genai-harness"
default_branch = "main"

[approval]
mode = "ask"

[genai]
max_cost_regression_pct = 20.0
max_token_regression_pct = 25.0
min_handoff_success_rate = 0.95
TOML

cat > "$GENAI_REPO/server.py" <<'PY'
import http.server, json, os, time, urllib.request

PORT = int(os.environ.get("PORT", "8080"))
OTLP = os.environ.get("OTEL_EXPORTER_OTLP_ENDPOINT", "").rstrip("/")
MODEL = "gpt-4o-mini"
IN_TOK = 500

def emit(tid):
    if not OTLP or not tid:
        return
    ns = int(time.time() * 1_000_000_000)
    payload = {"resourceSpans": [{"resource": {"attributes": [{"key": "service.name", "value": {"stringValue": "genai-harness"}}]}, "scopeSpans": [{"spans": [
        {"traceId": tid, "spanId": "1111111111111111", "name": "invoke_agent router", "kind": 1, "startTimeUnixNano": str(ns), "endTimeUnixNano": str(ns + 20_000_000),
         "attributes": [{"key": "gen_ai.operation.name", "value": {"stringValue": "invoke_agent"}}, {"key": "gen_ai.agent.name", "value": {"stringValue": "router"}}]},
        {"traceId": tid, "spanId": "2222222222222222", "parentSpanId": "1111111111111111", "name": "chat " + MODEL, "kind": 3, "startTimeUnixNano": str(ns + 2_000_000), "endTimeUnixNano": str(ns + 15_000_000),
         "attributes": [{"key": "gen_ai.operation.name", "value": {"stringValue": "chat"}}, {"key": "gen_ai.request.model", "value": {"stringValue": MODEL}}, {"key": "gen_ai.usage.input_tokens", "value": {"intValue": IN_TOK}}, {"key": "gen_ai.usage.output_tokens", "value": {"intValue": 100}}]}
    ]}]}]}
    req = urllib.request.Request(OTLP + "/v1/traces", data=json.dumps(payload).encode(), headers={"Content-Type": "application/json"}, method="POST")
    try:
        urllib.request.urlopen(req, timeout=1.0).read()
    except Exception:
        pass

class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        tp = self.headers.get("traceparent", "").split("-")
        if self.path == "/api/chat":
            emit(tp[1] if len(tp) >= 3 else "")
        body = b'{"ok":true}'
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def log_message(self, *args): pass

http.server.ThreadingHTTPServer(("127.0.0.1", PORT), H).serve_forever()
PY
git -C "$GENAI_REPO" add .
git -C "$GENAI_REPO" commit -q -m "base"
git -C "$GENAI_REPO" checkout -q -b feat/expensive
sed -i.bak 's/gpt-4o-mini/gpt-4o/; s/IN_TOK = 500/IN_TOK = 2000/' "$GENAI_REPO/server.py" && rm -f "$GENAI_REPO/server.py.bak"
git -C "$GENAI_REPO" add server.py
git -C "$GENAI_REPO" commit -q -m "regress cost"

run_cmd S12_GENAI "$FORGEWAY_BIN" --root "$GENAI_REPO" --json compare \
  --baseline-ref main --candidate-ref HEAD \
  --rounds 2 --warmup-rounds 1 --concurrency 1 \
  --start-cmd "python3 server.py" --health-path /health --endpoint "GET /api/chat"

if [ "$S12_GENAI_RC" -eq 2 ] && \
   jq -e '
     (.passed == false) and
     (.verdict == "blocked_regression") and
     (.receipt_verified == true) and
     (.profile.genai.cost_delta_pct > 20) and
     (.profile.genai.tokens_delta_pct > 25) and
     (.markdown_report | contains("### AI"))
   ' <<<"$S12_GENAI_OUT" >/dev/null 2>&1; then
  pass_check "S12-08" "forgeway compare captured live OTLP gen_ai.* spans, blocked cost/token regression, and signed verified DSSE receipt"
else
  fail_check "S12-08" "forgeway compare genai check failed (rc=$S12_GENAI_RC out=${S12_GENAI_OUT:0:260})"
fi

# ---------------------------------------------------------------------------
# S12-09: Release readiness — forgeway doctor + canonical CI flags + action.yml
# ---------------------------------------------------------------------------
DOCTOR_DIR="$S12_DIR/doctor-clean"
mkdir -p "$DOCTOR_DIR"
run_cmd S12_DOC "$FORGEWAY_BIN" --root "$DOCTOR_DIR" --json doctor

doctor_clean=0
if [ ! -d "$DOCTOR_DIR/.forgeway" ]; then
  doctor_clean=1
fi

ci_flags_ok=0
if grep -q -- '--baseline-ref ' "$AUTO_REPO/.github/workflows/forgeway.yml" && \
   ! grep -q -- '--baseline ' "$AUTO_REPO/.github/workflows/forgeway.yml"; then
  ci_flags_ok=1
fi

ACTION_GH_OUT="$S12_DIR/action-gh-output"
: > "$ACTION_GH_OUT"
ACTION_SCRIPT="$(python3 -c '
import sys, pathlib
lines = pathlib.Path(sys.argv[1]).read_text().splitlines()
in_step = False
buf = []
for line in lines:
    if "id: auto_measure" in line:
        in_step = True
    elif in_step and line.strip() == "run: |":
        buf = []
        in_step = "run"
    elif in_step == "run":
        if line and not line.startswith("        "):
            break
        buf.append(line[8:] if line.startswith("        ") else "")
print("\n".join(buf))
' "$HARNESS_ROOT/../action.yml")"

action_rc=0
INPUT_ROOT="$AUTO_REPO" \
INPUT_BASELINE="main" \
INPUT_CANDIDATE="HEAD" \
INPUT_ROUNDS="2" \
INPUT_WARMUP="0" \
INPUT_CONCURRENCY="1" \
INPUT_EMULATE="" \
INPUT_EXPORT_DIR="exported-action-tests" \
INPUT_OPTIMIZE_CI="true" \
INPUT_BIN="$FORGEWAY_BIN" \
GITHUB_OUTPUT="$ACTION_GH_OUT" \
  bash -c "$ACTION_SCRIPT" >"$S12_DIR/action.log" 2>&1 || action_rc=$?

action_prof_id="$(awk -F= '$1=="profile_id"{print $2; exit}' "$ACTION_GH_OUT")"
action_export_ok=0
if [ -n "$action_prof_id" ] && [ -f "$AUTO_REPO/exported-action-tests/auto-${action_prof_id}.json" ]; then
  action_export_ok=1
fi

if [ "$S12_DOC_RC" -eq 0 ] && [ "$doctor_clean" -eq 1 ] && [ "$ci_flags_ok" -eq 1 ] && \
   [ "$action_rc" -eq 0 ] && [ "$action_export_ok" -eq 1 ] && \
   jq -e '.ready == true and (.checks | length >= 7)' <<<"$S12_DOC_OUT" >/dev/null 2>&1 && \
   grep -q '^profile_id=prof-' "$ACTION_GH_OUT" && \
   grep -q '^receipt_verified=true$' "$ACTION_GH_OUT" && \
   grep -Eq '^verdict=(ship_ready|review_perf)$' "$ACTION_GH_OUT"; then
  pass_check "S12-09" "forgeway doctor passed read-only, ci init emitted canonical --baseline-ref, and action.yml executed dual-fork compare, profile export-tests, and platform ci optimize with verified receipt"
else
  fail_check "S12-09" "release readiness check failed (doc_rc=$S12_DOC_RC clean=$doctor_clean ci_flags=$ci_flags_ok action_rc=$action_rc export_ok=$action_export_ok gh_out=$(tr '\n' ';' <"$ACTION_GH_OUT"))"
fi

# ---------------------------------------------------------------------------
# S12-10: Post-State SQLite Diff + Declarative [[invariants]] + Paired A-B-B-A SPRT
# ---------------------------------------------------------------------------
MATH_DB_REPO="$S12_DIR/math-db-repo"
mkdir -p "$MATH_DB_REPO"
git -C "$MATH_DB_REPO" init -q -b main
git -C "$MATH_DB_REPO" config user.email "s12@forgeway.io"
git -C "$MATH_DB_REPO" config user.name "S12 Harness"

cat >"$MATH_DB_REPO/forgeway.toml" <<'EOF'
[project]
name = "math-ledger"
default_branch = "main"

[verify]
post_state_db_diff = true
sprt_confidence = 0.99

[[invariants]]
name = "non-negative-balances"
sql = "SELECT COUNT(*) = 0 FROM accounts WHERE balance_cents < 0"

[[invariants]]
name = "charge-200-ok"
route = "GET /api/charge"
cel = "response.status == 200"
EOF

python3 - "$MATH_DB_REPO/ledger.sqlite" <<'PY'
import sqlite3, sys
conn = sqlite3.connect(sys.argv[1])
conn.execute("CREATE TABLE accounts (id INTEGER PRIMARY KEY, balance_cents INTEGER NOT NULL)")
conn.execute("INSERT INTO accounts (id, balance_cents) VALUES (1, 1000)")
conn.commit()
conn.close()
PY

cat >"$MATH_DB_REPO/server.py" <<'PY'
import json, os, sqlite3
from http.server import BaseHTTPRequestHandler, HTTPServer

PORT = int(os.environ.get("PORT", "8080"))

class H(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass
    def do_GET(self):
        if self.path.startswith("/api/charge"):
            conn = sqlite3.connect("ledger.sqlite")
            conn.execute("UPDATE accounts SET balance_cents = MAX(0, balance_cents - 100) WHERE id = 1")
            conn.commit()
            conn.close()
        body = json.dumps({"ok": True}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

HTTPServer(("127.0.0.1", PORT), H).serve_forever()
PY

git -C "$MATH_DB_REPO" add .
git -C "$MATH_DB_REPO" commit -q -m "base safe ledger"
git -C "$MATH_DB_REPO" checkout -q -b feat/silent-overdraft
sed -i.bak 's/MAX(0, balance_cents - 100)/-500/' "$MATH_DB_REPO/server.py" && rm -f "$MATH_DB_REPO/server.py.bak"
git -C "$MATH_DB_REPO" add server.py
git -C "$MATH_DB_REPO" commit -q -m "silent db overdraft behind 200 OK"

run_cmd S12_MATH_DB "$FORGEWAY_BIN" --root "$MATH_DB_REPO" --json compare \
  --baseline-ref main --candidate-ref HEAD \
  --rounds 2 --warmup-rounds 0 --concurrency 1 \
  --start-cmd "python3 server.py" --health-path /health --endpoint "GET /api/charge"

if [ "$S12_MATH_DB_RC" -eq 2 ] && \
   jq -e '
     (.passed == false) and
     (.verdict == "blocked_regression") and
     (.receipt_verified == true) and
     (.db_post_state_diff.passed == false) and
     (.invariants.passed == false) and
     (.statistical_comparison.schedule == "paired_abba_sprt")
   ' <<<"$S12_MATH_DB_OUT" >/dev/null 2>&1; then
  pass_check "S12-10" "forgeway compare caught silent post-state SQLite corruption & SQL [[invariants]] violation behind HTTP 200 OK with paired A-B-B-A SPRT stats"
else
  fail_check "S12-10" "post-state DB diff & invariants check failed (rc=$S12_MATH_DB_RC out=${S12_MATH_DB_OUT:0:320})"
fi

# ---------------------------------------------------------------------------
# S12-11: Choice-Sequence API Explorer + Concurrency Race Prover (--explore --prove-races)
# ---------------------------------------------------------------------------
MATH_RACE_REPO="$S12_DIR/math-race-repo"
mkdir -p "$MATH_RACE_REPO"
git -C "$MATH_RACE_REPO" init -q -b main
git -C "$MATH_RACE_REPO" config user.email "s12@forgeway.io"
git -C "$MATH_RACE_REPO" config user.name "S12 Harness"

cat >"$MATH_RACE_REPO/forgeway.toml" <<'EOF'
[project]
name = "math-vouchers"
default_branch = "main"

[[invariants]]
name = "single-voucher-claim"
sql = "SELECT COALESCE(SUM(claimed), 0) <= 1 FROM vouchers"
EOF

python3 - "$MATH_RACE_REPO/vouchers.sqlite" <<'PY'
import sqlite3, sys
conn = sqlite3.connect(sys.argv[1])
conn.execute("CREATE TABLE vouchers (code TEXT PRIMARY KEY, claimed INTEGER NOT NULL)")
conn.execute("INSERT INTO vouchers (code, claimed) VALUES ('PROMO-1', 0)")
conn.commit()
conn.close()
PY

cat >"$MATH_RACE_REPO/server.py" <<'PY'
import json, os, sqlite3, time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PORT = int(os.environ.get("PORT", "8080"))

class H(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass
    def do_GET(self):
        body = json.dumps({"ok": True}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def do_POST(self):
        n = int(self.headers.get("Content-Length", "0"))
        if n > 0:
            _ = self.rfile.read(n)
        conn = sqlite3.connect("vouchers.sqlite", timeout=5.0, isolation_level=None)
        cur = conn.execute("UPDATE vouchers SET claimed = claimed + 1 WHERE code = 'PROMO-1' AND claimed = 0")
        ok = cur.rowcount == 1
        conn.close()
        code = 200 if ok else 409
        body = json.dumps({"claimed": ok}).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

ThreadingHTTPServer(("127.0.0.1", PORT), H).serve_forever()
PY

git -C "$MATH_RACE_REPO" add .
git -C "$MATH_RACE_REPO" commit -q -m "atomic voucher baseline"
git -C "$MATH_RACE_REPO" checkout -q -b feat/toctou-race

cat >"$MATH_RACE_REPO/server.py" <<'PY'
import json, os, sqlite3, time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PORT = int(os.environ.get("PORT", "8080"))

class H(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass
    def do_GET(self):
        body = json.dumps({"ok": True}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def do_POST(self):
        n = int(self.headers.get("Content-Length", "0"))
        if n > 0:
            _ = self.rfile.read(n)
        conn = sqlite3.connect("vouchers.sqlite", timeout=5.0, isolation_level=None)
        row = conn.execute("SELECT claimed FROM vouchers WHERE code = 'PROMO-1'").fetchone()
        already = row[0] if row else 1
        if already == 0:
            time.sleep(0.04)
            conn.execute("UPDATE vouchers SET claimed = claimed + 1 WHERE code = 'PROMO-1'")
            ok = True
        else:
            ok = False
        conn.close()
        code = 200 if ok else 409
        body = json.dumps({"claimed": ok}).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

ThreadingHTTPServer(("127.0.0.1", PORT), H).serve_forever()
PY

git -C "$MATH_RACE_REPO" add server.py
git -C "$MATH_RACE_REPO" commit -q -m "introduce toctou voucher double claim"

run_cmd S12_MATH_RACE "$FORGEWAY_BIN" --root "$MATH_RACE_REPO" --json compare \
  --baseline-ref main --candidate-ref HEAD \
  --rounds 1 --warmup-rounds 0 --concurrency 2 \
  --explore --explore-cases 6 --prove-races \
  --start-cmd "python3 server.py" --health-path /health \
  --endpoint "GET /health" --endpoint "POST /api/claim"

if [ "$S12_MATH_RACE_RC" -eq 2 ] && \
   jq -e '
     (.passed == false) and
     (.verdict == "blocked_regression") and
     (.receipt_verified == true) and
     (.property_exploration != null) and
     (.race_proof.passed == false) and
     ((.race_proof.anomalies | length) >= 1)
   ' <<<"$S12_MATH_RACE_OUT" >/dev/null 2>&1; then
  pass_check "S12-11" "forgeway compare --explore --prove-races caught live TOCTOU voucher double-claim concurrency race and signed verified receipt"
else
  fail_check "S12-11" "concurrency race prover check failed (rc=$S12_MATH_RACE_RC out=${S12_MATH_RACE_OUT:0:320})"
fi

# ---------------------------------------------------------------------------
# S12-12: Diff-Scoped CoW Mutation Gate (--mutate) + 12-Tool MCP Verification Oracle
# ---------------------------------------------------------------------------
MATH_MUT_REPO="$S12_DIR/math-mut-repo"
mkdir -p "$MATH_MUT_REPO/tests"
git -C "$MATH_MUT_REPO" init -q -b main
git -C "$MATH_MUT_REPO" config user.email "s12@forgeway.io"
git -C "$MATH_MUT_REPO" config user.name "S12 Harness"

cat >"$MATH_MUT_REPO/forgeway.toml" <<'EOF'
[project]
name = "math-mutations"
default_branch = "main"

[verify]
min_mutation_score_pct = 100.0
EOF

cat >"$MATH_MUT_REPO/discount.py" <<'PY'
def final_price(subtotal, discount):
    return max(0, subtotal - discount)
PY

cat >"$MATH_MUT_REPO/tests/test_discount.py" <<'PY'
import unittest
import discount

class DiscountTest(unittest.TestCase):
    def test_basic(self):
        self.assertEqual(discount.final_price(100, 20), 80)
PY

git -C "$MATH_MUT_REPO" add .
git -C "$MATH_MUT_REPO" commit -q -m "base discount"
git -C "$MATH_MUT_REPO" checkout -q -b feat/vip-tier

cat >"$MATH_MUT_REPO/discount.py" <<'PY'
def final_price(subtotal, discount, vip=False):
    if subtotal >= 1000 and vip:
        return max(0, subtotal - discount - 50)
    return max(0, subtotal - discount)
PY

git -C "$MATH_MUT_REPO" add discount.py
git -C "$MATH_MUT_REPO" commit -q -m "add untested vip tier"

run_cmd S12_MUT_WEAK "$FORGEWAY_BIN" --root "$MATH_MUT_REPO" --json compare \
  --baseline-ref main --candidate-ref HEAD \
  --rounds 1 --warmup-rounds 0 --concurrency 1 \
  --mutate --max-mutants 6

# Strengthen test suite to cover boundary 1000, 999, and vip=False/True, then verify via 12-tool MCP stdio!
cat >"$MATH_MUT_REPO/tests/test_discount.py" <<'PY'
import unittest
import discount

class DiscountTest(unittest.TestCase):
    def test_boundaries(self):
        self.assertEqual(discount.final_price(100, 20, False), 80)
        self.assertEqual(discount.final_price(1000, 100, True), 850)
        self.assertEqual(discount.final_price(999, 100, True), 899)
        self.assertEqual(discount.final_price(1200, 100, False), 1100)
        self.assertEqual(discount.final_price(30, 10, True), 20)
PY

git -C "$MATH_MUT_REPO" add tests/test_discount.py
git -C "$MATH_MUT_REPO" commit -q -m "add vip boundary assertions"

MCP_OUT_FILE="$S12_DIR/mcp-math.jsonl"
"$FORGEWAY_BIN" --root "$MATH_MUT_REPO" mcp >"$MCP_OUT_FILE" <<'EOF'
{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}
{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"verify_properties","arguments":{}}}
{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"verify_diff_mutations","arguments":{"baseline_ref":"main","candidate_ref":"HEAD","max_mutants":6,"min_mutation_score_pct":100.0}}}
EOF

mcp_tools_cnt="$(sed -n '1p' "$MCP_OUT_FILE" | jq -r '.result.tools | length' 2>/dev/null || echo 0)"
mcp_mut_passed="$(sed -n '3p' "$MCP_OUT_FILE" | jq -r '.result.structuredContent.passed' 2>/dev/null || echo false)"
mcp_mut_survived="$(sed -n '3p' "$MCP_OUT_FILE" | jq -r '.result.structuredContent.report.survived_mutants' 2>/dev/null || echo 99)"

if [ "$S12_MUT_WEAK_RC" -eq 2 ] && \
   jq -e '(.passed == false) and (.diff_mutations.passed == false) and (.diff_mutations.survived_mutants >= 1)' <<<"$S12_MUT_WEAK_OUT" >/dev/null 2>&1 && \
   [ "$mcp_tools_cnt" -eq 12 ] && \
   [ "$mcp_mut_passed" = "true" ] && \
   [ "$mcp_mut_survived" -eq 0 ]; then
  pass_check "S12-12" "forgeway compare --mutate blocked surviving diff mutants under weak tests and 12-tool forgeway mcp verified 100% killed mutants once strengthened"
else
  fail_check "S12-12" "diff mutation & 12-tool MCP check failed (weak_rc=$S12_MUT_WEAK_RC tools=$mcp_tools_cnt mut_passed=$mcp_mut_passed survived=$mcp_mut_survived)"
fi
