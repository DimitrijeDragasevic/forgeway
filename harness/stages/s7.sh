#!/usr/bin/env bash
# Stage S7 — Control plane, unified embedded React console/PWA, and MCP tool server.
#
# CHECK: S7-01 new — forgeway serve exposes embedded React/Vite console, PWA manifest, /openapi.json, /api/snapshot, and /api/v1/state on one port
# CHECK: S7-02 new — forgeway mcp defaults to the 12-tool Verification Oracle (compare_branch, sql_prove, replay_traffic, browser_prove, inspect_trace, verify_properties, verify_diff_mutations, etc.) and supports --platform-tools (25 tools) over stdio JSON-RPC 2.0 with verified Ed25519 audit log
# CHECK: S7-03 new — embedded Web Console enforces minimal 3-tab Changes / Sandboxes / Traces navigation (flat-primary-nav, #050506, #f5c518, zero ops dropdown, zero legacy blue tokens)
# CHECK: S7-04 new — forgeway mcp --ui-apps serves air-gapped MCP Apps resource ui://forgeway/console.html (text/html;profile=mcp-app), multi-host entrypoints, and app-only workbench tools

set -euo pipefail
# shellcheck source=../lib.sh
. "$HARNESS_ROOT/lib.sh"

ROOT_DIR="$(cd -P "$HARNESS_ROOT/.." && pwd -P)"
S7_DIR="$WORK/s7"
mkdir -p "$S7_DIR/repo"
printf '[project]\nname = "s7-control"\n\n[approval]\nmode = "ask"\n' > "$S7_DIR/repo/forgeway.toml"

CP_PORT="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()')"
"$FORGEWAY_BIN" --root "$S7_DIR/repo" serve --bind "127.0.0.1:${CP_PORT}" --insecure-no-auth >"$S7_DIR/serve.log" 2>&1 &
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
STATE_JSON="$(curl -fsS "http://127.0.0.1:${CP_PORT}/api/v1/state" 2>/dev/null || true)"
OPENAPI_JSON="$(curl -fsS "http://127.0.0.1:${CP_PORT}/openapi.json" 2>/dev/null || true)"

kill "$CP_PID" 2>/dev/null || true
wait "$CP_PID" 2>/dev/null || true

if [[ "$SPA_HTML" == *"<!doctype html>"* || "$SPA_HTML" == *"<!DOCTYPE html>"* ]] && \
   jq -e '.name != null' <<<"$MANIFEST_JSON" >/dev/null 2>&1 && \
   jq -e '.project_name == "s7-control"' <<<"$SNAP_JSON" >/dev/null 2>&1 && \
   jq -e '(.active_forks | type) == "array" and (.proof_runs | type) == "array" and (.audit_receipts | type) == "array" and (.completed_job_results | type) == "array"' <<<"$STATE_JSON" >/dev/null 2>&1 && \
   jq -e '.openapi == "3.1.0"' <<<"$OPENAPI_JSON" >/dev/null 2>&1; then
  pass_check "S7-01" "forgeway serve exposed unified embedded React console, PWA manifest, OpenAPI 3.1, /api/snapshot, and /api/v1/state"
else
  fail_check "S7-01" "unified control plane check failed"
fi

DESIGN_BUNDLE="${SPA_HTML}${MANIFEST_JSON}${ICON_SVG}${SPA_CSS}"
if jq -e '.theme_color == "#050506" and .background_color == "#050506"' <<<"$MANIFEST_JSON" >/dev/null 2>&1 && \
   grep -qi '#f5c518' <<<"$ICON_SVG" && \
   grep -q 'flat-primary-nav' <<<"$SPA_CSS" && \
   ! grep -q 'pipeline-overview-strip' <<<"$SPA_CSS" && \
   grep -qi '#f5c518' <<<"$SPA_CSS" && \
   [[ "$SPA_JS" == *"Changes"* ]] && \
   [[ "$SPA_JS" == *"Sandboxes"* ]] && \
   [[ "$SPA_JS" == *"Traces"* ]] && \
   [[ "$SPA_JS" != *"ops-nav-toggle"* ]] && \
   [[ "$SPA_JS" != *"AI Provider"* ]] && \
   ! grep -qiE '#090d16|#0b1220|#5b8cff|#38bdf8|#2563eb' <<<"$DESIGN_BUNDLE"; then
  pass_check "S7-03" "embedded Web Console enforced minimal 3-tab Changes / Sandboxes / Traces navigation and clean design system"
else
  fail_check "S7-03" "embedded Web Console design system enforcement failed (css_href=${CSS_HREF:-none} js_href=${JS_HREF:-none})"
fi

printf 'DROP TABLE leaked_outside;\n' > "$S7_DIR/outside.sql"

MCP_REQ="$(cat <<JSON
{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2026-07-28","capabilities":{},"clientInfo":{"name":"harness","version":"1.0"}}}
{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}
{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"status_snapshot","arguments":{}}}
{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"plan_score","arguments":{"plan_json":"{}"}}}
{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"sql_prove","arguments":{"migrations_dir":"$S7_DIR/outside.sql"}}}
JSON
)"

MCP_OUT="$(printf '%s\n' "$MCP_REQ" | "$FORGEWAY_BIN" --root "$S7_DIR/repo" mcp 2>/dev/null || true)"
MCP_PLAT_OUT="$(printf '%s\n' "$MCP_REQ" | "$FORGEWAY_BIN" --root "$S7_DIR/repo" mcp --platform-tools 2>/dev/null || true)"
run_cmd S7_AUDIT_LIST "$FORGEWAY_BIN" --root "$S7_DIR/repo" --json audit list --limit 5
jq '.[0]' <<<"$S7_AUDIT_LIST_OUT" > "$S7_DIR/audit0.json" 2>/dev/null || printf '{}' > "$S7_DIR/audit0.json"
run_cmd S7_AUDIT "$FORGEWAY_BIN" --root "$S7_DIR/repo" --json audit verify "$S7_DIR/audit0.json"

ORACLE_TOOL_COUNT="$(printf '%s\n' "$MCP_OUT" | sed -n '2p' | jq -r '.result.tools | length' 2>/dev/null || echo 0)"
HAS_COMPARE_TOOL="$(printf '%s\n' "$MCP_OUT" | sed -n '2p' | jq -r 'any(.result.tools[]; .name == "compare_branch")' 2>/dev/null || echo false)"
HAS_SQL_PROVE_TOOL="$(printf '%s\n' "$MCP_OUT" | sed -n '2p' | jq -r 'any(.result.tools[]; .name == "sql_prove")' 2>/dev/null || echo false)"
HAS_TRACE_TOOL="$(printf '%s\n' "$MCP_OUT" | sed -n '2p' | jq -r 'any(.result.tools[]; .name == "inspect_trace")' 2>/dev/null || echo false)"
PLAN_BLOCKED_IN_ORACLE="$(printf '%s\n' "$MCP_OUT" | sed -n '4p' | jq -r '(.error.code == -32602) and (.error.message | contains("Unknown tool in Verification Oracle mode"))' 2>/dev/null || echo false)"
OUTSIDE_SQL_BLOCKED="$(printf '%s\n' "$MCP_OUT" | sed -n '5p' | jq -r '.result.isError == true' 2>/dev/null || echo false)"
PLAT_TOOL_COUNT="$(printf '%s\n' "$MCP_PLAT_OUT" | sed -n '2p' | jq -r '.result.tools | length' 2>/dev/null || echo 0)"
if [ "$ORACLE_TOOL_COUNT" -eq 12 ] && [ "$HAS_COMPARE_TOOL" = "true" ] && [ "$HAS_SQL_PROVE_TOOL" = "true" ] && \
   [ "$HAS_TRACE_TOOL" = "true" ] && [ "$PLAN_BLOCKED_IN_ORACLE" = "true" ] && [ "$OUTSIDE_SQL_BLOCKED" = "true" ] && \
   [ "$PLAT_TOOL_COUNT" -eq 25 ] && \
   printf '%s\n' "$MCP_OUT" | sed -n '3p' | grep -q 's7-control' && \
   [ "$S7_AUDIT_LIST_RC" -eq 0 ] && \
   jq -e 'length >= 1' <<<"$S7_AUDIT_LIST_OUT" >/dev/null 2>&1 && \
   [ "$S7_AUDIT_RC" -eq 0 ] && \
   jq -e '.verified == true' <<<"$S7_AUDIT_OUT" >/dev/null 2>&1; then
  pass_check "S7-02" "forgeway mcp served 12-tool Verification Oracle (blocking unlisted tools & outside-root paths) + 25-tool --platform-tools over stdio with verified Ed25519 audit log"
else
  fail_check "S7-02" "MCP stdio or audit verification failed (oracle=$ORACLE_TOOL_COUNT plat=$PLAT_TOOL_COUNT plan_blocked=$PLAN_BLOCKED_IN_ORACLE outside_blocked=$OUTSIDE_SQL_BLOCKED list_rc=$S7_AUDIT_LIST_RC audit_rc=$S7_AUDIT_RC)"
fi

mkdir -p "$S7_DIR/repo/sub" "$S7_DIR/plugin-links"
ln -sf "$ROOT_DIR/plugin" "$S7_DIR/plugin-links/forgeway"

MCP_APP_REQ="$(cat <<'JSON'
{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"antigravity-host","version":"1.0"}}}
{"jsonrpc":"2.0","id":2,"method":"resources/list","params":{}}
{"jsonrpc":"2.0","id":3,"method":"resources/read","params":{"uri":"ui://forgeway/console.html"}}
{"jsonrpc":"2.0","id":4,"method":"tools/list","params":{}}
{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"ui_extended_snapshot","arguments":{}}}
JSON
)"
MCP_APP_OUT="$(cd "$S7_DIR/repo/sub" && FORGEWAY_BIN="$FORGEWAY_BIN" FORGEWAY_ROOT="$S7_DIR/repo" bash "$S7_DIR/plugin-links/forgeway/bin/forgeway-mcp" <<<"$MCP_APP_REQ" 2>/dev/null || true)"
APP_NEG_VER="$(printf '%s\n' "$MCP_APP_OUT" | sed -n '1p' | jq -r '.result.protocolVersion' 2>/dev/null || echo "")"
APP_RES_URI="$(printf '%s\n' "$MCP_APP_OUT" | sed -n '2p' | jq -r '.result.resources[0].uri' 2>/dev/null || echo "")"
APP_RES_MIME="$(printf '%s\n' "$MCP_APP_OUT" | sed -n '3p' | jq -r '.result.contents[0].mimeType' 2>/dev/null || echo "")"
APP_HTML_TEXT="$(printf '%s\n' "$MCP_APP_OUT" | sed -n '3p' | jq -r '.result.contents[0].text' 2>/dev/null || echo "")"
APP_HTML_LEN="${#APP_HTML_TEXT}"
APP_TOOL_COUNT="$(printf '%s\n' "$MCP_APP_OUT" | sed -n '4p' | jq -r '.result.tools | length' 2>/dev/null || echo 0)"
APP_MODEL_TOOL_COUNT="$(printf '%s\n' "$MCP_APP_OUT" | sed -n '4p' | jq -r '[.result.tools[] | select((._meta.ui.visibility // ["model"]) | index("model"))] | length' 2>/dev/null || echo 0)"
APP_HAS_ENTRYPOINT="$(printf '%s\n' "$MCP_APP_OUT" | sed -n '4p' | jq -r 'any(.result.tools[]; .name == "inspect_trace" and ._meta.ui.resourceUri == "ui://forgeway/console.html" and (._meta["com.google.antigravity/ui"].entrypoints | length == 2))' 2>/dev/null || echo false)"
APP_SNAP_PROJECT="$(printf '%s\n' "$MCP_APP_OUT" | sed -n '5p' | jq -r '.result.structuredContent.snapshot.project_name' 2>/dev/null || echo "")"
APP_SNAP_WS_ROOT="$(printf '%s\n' "$MCP_APP_OUT" | sed -n '5p' | jq -r '.result.structuredContent.workspace_root' 2>/dev/null || echo "")"

if [ "$APP_NEG_VER" = "2025-11-25" ] && \
   [ "$APP_RES_URI" = "ui://forgeway/console.html" ] && \
   [ "$APP_RES_MIME" = "text/html;profile=mcp-app" ] && \
   [ "$APP_HTML_LEN" -gt 20000 ] && \
   [[ "$APP_HTML_TEXT" == *'<meta name="forgeway-surface" content="mcp-app" />'* ]] && \
   [[ "$APP_HTML_TEXT" != *'https://'* ]] && \
   [ "$APP_TOOL_COUNT" -eq 17 ] && \
   [ "$APP_MODEL_TOOL_COUNT" -eq 12 ] && \
   [ "$APP_HAS_ENTRYPOINT" = "true" ] && \
   [ "$APP_SNAP_PROJECT" = "s7-control" ] && \
   [ -n "$APP_SNAP_WS_ROOT" ] && \
   bash -n "$ROOT_DIR/plugin/bin/forgeway-mcp" && \
   jq -e '.name == "forgeway"' "$ROOT_DIR/plugin/plugin.json" >/dev/null 2>&1 && \
   jq -e '.name == "forgeway"' "$ROOT_DIR/plugin/.claude-plugin/plugin.json" >/dev/null 2>&1 && \
   jq -e '.name == "forgeway"' "$ROOT_DIR/plugin/.codex-plugin/plugin.json" >/dev/null 2>&1 && \
   jq -e '.mcpServers.forgeway != null' "$ROOT_DIR/plugin/mcp_config.json" >/dev/null 2>&1 && \
   jq -e '.mcpServers.forgeway != null' "$ROOT_DIR/plugin/.mcp.json" >/dev/null 2>&1 && \
   [ -f "$ROOT_DIR/plugin/assets/logo.svg" ] && \
   [ -f "$ROOT_DIR/plugin/skills/forgeway-verify/SKILL.md" ]; then
  pass_check "S7-04" "symlinked plugin/bin/forgeway-mcp served air-gapped MCP App resource ui://forgeway/console.html, 12+5 tool partition, validated multi-host manifests, and app-only snapshot callback"
else
  fail_check "S7-04" "MCP App resource/plugin check failed (ver=$APP_NEG_VER uri=$APP_RES_URI mime=$APP_RES_MIME len=$APP_HTML_LEN tools=$APP_TOOL_COUNT/$APP_MODEL_TOOL_COUNT entry=$APP_HAS_ENTRYPOINT proj=$APP_SNAP_PROJECT)"
fi
