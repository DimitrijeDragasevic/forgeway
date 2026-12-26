#!/usr/bin/env bash
# Stage S4 — Record, Replay & Proof: live traffic recording, deterministic multi-run
# replay, measured Tri-Fork before/after proof, Ed25519 receipt verification, and PR markdown.
#
# CHECK: S4-01 new — forgeway record captures live scrubbed traffic and forgeway replay verifies 3/3 identical runs
# CHECK: S4-02 new — forgeway prove measures Tri-Fork before/after latency & diffs, emits PR markdown, and signs a verifiable receipt

set -euo pipefail
# shellcheck source=../lib.sh
. "$HARNESS_ROOT/lib.sh"

S4_DIR="$WORK/s4"
mkdir -p "$S4_DIR"

BASE_PORT="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()')"
CAND_PORT="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()')"
REC_PORT="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()')"

python3 - "$BASE_PORT" "$CAND_PORT" >"$S4_DIR/servers.log" 2>&1 <<'PY' &
import http.server, json, sys, threading, time
bp, cp = int(sys.argv[1]), int(sys.argv[2])
def make_handler(is_cand):
    class H(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            if is_cand:
                time.sleep(0.015)
            body = json.dumps({
                "path": self.path,
                "version": "v2" if is_cand else "v1",
                "items": [1, 2, 3],
            }).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("x-fw-sql-queries", "2")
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
REC_PID=""
cleanup_s4() {
  [ -n "$REC_PID" ] && kill "$REC_PID" 2>/dev/null || true
  kill "$SRV_PID" 2>/dev/null || true
  wait "$SRV_PID" 2>/dev/null || true
}
trap cleanup_s4 EXIT

for _ in $(seq 1 30); do
  if curl -fsS "http://127.0.0.1:${BASE_PORT}/api/items" >/dev/null 2>&1; then
    break
  fi
  sleep 0.1
done

"$FORGEWAY_BIN" --root "$WORK/repo" record \
  --upstream "http://127.0.0.1:${BASE_PORT}" \
  --bind "127.0.0.1:${REC_PORT}" \
  --corpus-out "$S4_DIR/corpus.json" \
  --corpus-id "s4-live" \
  --max-requests 2 >"$S4_DIR/rec.out" 2>"$S4_DIR/rec.err" &
REC_PID=$!

for _ in $(seq 1 30); do
  if curl -fsS -H 'Authorization: Bearer s4-live-secret-token' -H 'Cookie: session=s4-secret-cookie' "http://127.0.0.1:${REC_PORT}/api/items" >/dev/null 2>&1; then
    break
  fi
  sleep 0.1
done
curl -fsS -H 'Authorization: Bearer s4-live-secret-token' "http://127.0.0.1:${REC_PORT}/api/health" >/dev/null 2>&1 || true
wait "$REC_PID" 2>/dev/null || true
REC_PID=""

run_cmd S4_REPLAY "$FORGEWAY_BIN" --root "$WORK/repo" --json replay \
  --corpus "$S4_DIR/corpus.json" \
  --target "http://127.0.0.1:${BASE_PORT}" \
  --runs 3 \
  --fixed-clock "2026-12-04T12:00:00Z"

s4_scrubbed=0
if ! grep -q 's4-live-secret-token' "$S4_DIR/corpus.json" && \
   ! grep -q 's4-secret-cookie' "$S4_DIR/corpus.json"; then
  s4_scrubbed=1
fi

if [ "$S4_REPLAY_RC" -eq 0 ] && [ -s "$S4_DIR/corpus.json" ] && [ "$s4_scrubbed" -eq 1 ] && \
   jq -e '.runs == 3 and .identical_runs == 3 and .all_identical == true' <<<"$S4_REPLAY_OUT" >/dev/null 2>&1; then
  pass_check "S4-01" "recorded 2 live HTTP exchanges and replayed 3/3 identical runs against base"
else
  fail_check "S4-01" "record/replay failed (rc=$S4_REPLAY_RC out=${S4_REPLAY_OUT:0:200})"
fi

run_cmd S4_PROVE "$FORGEWAY_BIN" --root "$WORK/repo" --json prove \
  --corpus "$S4_DIR/corpus.json" \
  --base-a "http://127.0.0.1:${BASE_PORT}" \
  --base-b "http://127.0.0.1:${BASE_PORT}" \
  --candidate "http://127.0.0.1:${CAND_PORT}" \
  --repo "acme/demo" --pr 42 \
  --comment-out "$S4_DIR/pr-comment.md" \
  --receipt-out "$S4_DIR/receipt.json"

run_cmd S4_VERIFY "$FORGEWAY_BIN" --root "$WORK/repo" --json receipt-verify "$S4_DIR/receipt.json"

if [ -s "$S4_DIR/pr-comment.md" ] && [ "$S4_VERIFY_RC" -eq 0 ] && \
   jq -e '.verified == true' <<<"$S4_VERIFY_OUT" >/dev/null 2>&1 && \
   grep -q "Tri-Fork" "$S4_DIR/pr-comment.md" && \
   grep -qi "latency" "$S4_DIR/pr-comment.md"; then
  pass_check "S4-02" "Tri-Fork proof measured before/after latency & diffs, wrote PR markdown, and signed a verified Ed25519 receipt"
else
  fail_check "S4-02" "Tri-Fork proof or receipt verify failed (prove_rc=$S4_PROVE_RC verify_rc=$S4_VERIFY_RC)"
fi
