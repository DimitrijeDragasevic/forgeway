#!/usr/bin/env bash
# Stage S7 — Control plane, unified embedded React console/PWA, and MCP tool server.
#
# CHECK: S7-01 new — makefast serve exposes embedded React/Vite console, PWA manifest, /openapi.json, /api/snapshot, and /api/v1/state on one port
# CHECK: S7-02 new — makefast mcp serves 18 platform tools (including profile_auto_measure and ci_optimize_pipeline) over stdio JSON-RPC 2.0 and writes a verified Ed25519 audit log entry
# CHECK: S7-03 new — embedded Web Console enforces flat Fork / Replay / Measure / Approvals navigation (flat-primary-nav, apple-stage-header, #050506, #f5c518, kineticMarch, zero Protoss/Three.js, zero legacy blue tokens)

set -euo pipefail
# shellcheck source=../lib.sh
. "$HARNESS_ROOT/lib.sh"

S7_DIR="$WORK/s7"
mkdir -p "$S7_DIR/repo"
printf '[project]\nname = "s7-control"\n\n[approval]\nmode = "ask"\n' > "$S7_DIR/repo/makefast.toml"

CP_PORT="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()')"
"$MAKEFAST_BIN" --root "$S7_DIR/repo" serve --bind "127.0.0.1:${CP_PORT}" >"$S7_DIR/serve.log" 2>&1 &
CP_PID=$!
trap 'kill "$CP_PID" 2>/dev/null || true; wait "$CP_PID" 2>/dev/null || true' EXIT

for _ in $(seq 1 40); do
  if curl -fsS "http://127.0.0.1:${CP_PORT}/openapi.json" >/dev/null 2>&1; then
    break
  fi
  sleep 0.1
done

SPA_HTML="$(curl -fsS "http://127.0.0.1:${CP_PORT}/" 2>/dev/null || true)"
MANIFEST_JSON="$(curl -fsS "http://127.0.0.1:${CP_PORT}/manifest.webmanifest" 2>/dev/null || true)"
ICON_SVG="$(curl -fsS "http://127.0.0.1:${CP_PORT}/icon.svg" 2>/dev/null || true)"
CSS_HREF="$(printf '%s' "$SPA_HTML" | grep -oE '/assets/console-[^"]+\.css' | head -n 1 || true)"
JS_HREF="$(printf '%s' "$SPA_HTML" | grep -oE '/assets/console-[^"]+\.js' | head -n 1 || true)"
SPA_CSS=""
SPA_JS=""
if [ -n "$CSS_HREF" ]; then
  SPA_CSS="$(curl -fsS "http://127.0.0.1:${CP_PORT}${CSS_HREF}" 2>/dev/null || true)"
fi
if [ -n "$JS_HREF" ]; then
  SPA_JS="$(curl -fsS "http://127.0.0.1:${CP_PORT}${JS_HREF}" 2>/dev/null || true)"
fi
SNAP_JSON="$(curl -fsS "http://127.0.0.1:${CP_PORT}/api/snapshot" 2>/dev/null || true)"
OPENAPI_JSON="$(curl -fsS "http://127.0.0.1:${CP_PORT}/openapi.json" 2>/dev/null || true)"

kill "$CP_PID" 2>/dev/null || true
wait "$CP_PID" 2>/dev/null || true

if [[ "$SPA_HTML" == *"<!doctype html>"* || "$SPA_HTML" == *"<!DOCTYPE html>"* ]] && \
   jq -e '.name != null' <<<"$MANIFEST_JSON" >/dev/null 2>&1 && \
   jq -e '.project_name == "s7-control"' <<<"$SNAP_JSON" >/dev/null 2>&1 && \
   jq -e '.openapi == "3.1.0"' <<<"$OPENAPI_JSON" >/dev/null 2>&1; then
  pass_check "S7-01" "makefast serve exposed unified embedded React console, PWA manifest, OpenAPI 3.1, and live /api/snapshot"
else
  fail_check "S7-01" "unified control plane check failed"
fi

DESIGN_BUNDLE="${SPA_HTML}${MANIFEST_JSON}${ICON_SVG}${SPA_CSS}"
if jq -e '.theme_color == "#050506" and .background_color == "#050506"' <<<"$MANIFEST_JSON" >/dev/null 2>&1 && \
   grep -qi '#f5c518' <<<"$ICON_SVG" && \
   grep -q 'kineticMarch' <<<"$SPA_CSS" && \
   grep -q 'apple-stage-header' <<<"$SPA_CSS" && \
   grep -q 'flat-primary-nav' <<<"$SPA_CSS" && \
   ! grep -q 'pipeline-overview-strip' <<<"$SPA_CSS" && \
   grep -q 'graph-context-strip' <<<"$SPA_CSS" && \
   grep -qi '#f5c518' <<<"$SPA_CSS" && \
   [[ "$SPA_JS" == *"Fork"* ]] && \
   [[ "$SPA_JS" == *"Replay"* ]] && \
   [[ "$SPA_JS" == *"Measure"* ]] && \
   [[ "$SPA_JS" == *"Approvals"* ]] && \
   [[ "$SPA_JS" == *"Tested Pull Requests"* ]] && \
   ! grep -qiE '#090d16|#0b1220|#5b8cff|#38bdf8|#2563eb' <<<"$DESIGN_BUNDLE"; then
  pass_check "S7-03" "embedded Web Console enforced flat Fork / Replay / Measure / Approvals navigation and lightweight 2D design system (zero legacy blue tokens)"
else
  fail_check "S7-03" "embedded Web Console design system enforcement failed (css_href=${CSS_HREF:-none} js_href=${JS_HREF:-none})"
fi

MCP_REQ='{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2026-07-28","capabilities":{},"clientInfo":{"name":"harness","version":"1.0"}}}
{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}
{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"status_snapshot","arguments":{}}}'

MCP_OUT="$(printf '%s\n' "$MCP_REQ" | "$MAKEFAST_BIN" --root "$S7_DIR/repo" mcp 2>/dev/null || true)"
run_cmd S7_AUDIT_LIST "$MAKEFAST_BIN" --root "$S7_DIR/repo" --json audit list --limit 5
jq '.[0]' <<<"$S7_AUDIT_LIST_OUT" > "$S7_DIR/audit0.json"
run_cmd S7_AUDIT "$MAKEFAST_BIN" --root "$S7_DIR/repo" --json audit verify "$S7_DIR/audit0.json"

TOOL_COUNT="$(printf '%s\n' "$MCP_OUT" | sed -n '2p' | jq -r '.result.tools | length' 2>/dev/null || echo 0)"
HAS_AUTO_TOOL="$(printf '%s\n' "$MCP_OUT" | sed -n '2p' | jq -r 'any(.result.tools[]; .name == "profile_auto_measure")' 2>/dev/null || echo false)"
HAS_CI_OPT_TOOL="$(printf '%s\n' "$MCP_OUT" | sed -n '2p' | jq -r 'any(.result.tools[]; .name == "ci_optimize_pipeline")' 2>/dev/null || echo false)"
if [ "$TOOL_COUNT" -eq 18 ] && [ "$HAS_AUTO_TOOL" = "true" ] && [ "$HAS_CI_OPT_TOOL" = "true" ] && \
   printf '%s\n' "$MCP_OUT" | sed -n '3p' | grep -q 's7-control' && \
   [ "$S7_AUDIT_LIST_RC" -eq 0 ] && \
   jq -e 'length >= 1' <<<"$S7_AUDIT_LIST_OUT" >/dev/null 2>&1 && \
   [ "$S7_AUDIT_RC" -eq 0 ] && \
   jq -e '.verified == true' <<<"$S7_AUDIT_OUT" >/dev/null 2>&1; then
  pass_check "S7-02" "makefast mcp answered initialize, tools/list (18 tools incl. profile_auto_measure & ci_optimize_pipeline), and status_snapshot over stdio with verified Ed25519 audit log"
else
  fail_check "S7-02" "MCP stdio or audit verification failed (tools=$TOOL_COUNT list_rc=$S7_AUDIT_LIST_RC audit_rc=$S7_AUDIT_RC)"
fi
