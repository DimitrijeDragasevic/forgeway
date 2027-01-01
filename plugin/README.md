# Forgeway Portable Agent Plugin (Antigravity · Claude App · OpenAI Codex)

This bundle packages Forgeway's **MCP server** (`forgeway mcp --ui-apps`), its **native single-file MCP App UI** (`ui://forgeway/console.html` — **Changes**, **Sandboxes**, **Traces**), and the **`forgeway-verify` skill** into one portable plugin directory compatible across **Antigravity**, **Claude App / Claude Code**, and **OpenAI Codex**.

### MCP Tool Surfaces

- **Default (`forgeway mcp --ui-apps`, launched by `bin/forgeway-mcp`):** **2 focused coding-agent tools** (`verify_change`, `sandbox`) plus **5 app-only** (`visibility: ["app"]`) workbench tools = **7 total**.
- **Verification Oracle (`forgeway mcp --oracle-tools --ui-apps`):** **12 model-visible verification tools** (`fork_create`, `fork_list`, `fork_destroy`, `compare_branch`, `sql_prove`, `replay_traffic`, `browser_prove`, `inspect_trace`, `verify_properties`, `verify_diff_mutations`, `receipt_verify`, `status_snapshot`) plus **5 app-only** workbench tools = **17 total**.
- **Foundational Core (`forgeway mcp --core-tools --ui-apps`):** **6 model-visible core proof tools** (`fork_create`, `fork_list`, `fork_destroy`, `plan_score`, `prove_evaluate`, `receipt_verify`) plus **5 app-only** workbench tools = **11 total**.

Zero local web server ports, zero Bearer tokens, and zero API keys required.

---

## Standalone Install (No Repo Clone Required)

Install both the SHA-256 verified `forgeway` binary (`~/.local/bin/forgeway`) and the portable plugin bundle (`~/.gemini/config/plugins/forgeway`) in one command:

```bash
curl -fsSL https://raw.githubusercontent.com/DimitrijeDragasevic/forgeway/main/scripts/install.sh | sh -s -- --with-plugin
```

Or download, SHA-256 verify against `SHA256SUMS`, stage inside `~/.gemini/config/plugins`, and install the standalone `forgeway-plugin.tar.gz` release archive directly:

```bash
(
  set -eu
  PLUGINS_DIR="$HOME/.gemini/config/plugins"
  mkdir -p "$PLUGINS_DIR"
  TMP="$(mktemp -d "$PLUGINS_DIR/.forgeway-plugin.XXXXXX")" || exit 1
  trap 'rm -rf "$TMP"' EXIT
  BASE="https://github.com/DimitrijeDragasevic/forgeway/releases/latest/download"
  curl -fsSL "$BASE/forgeway-plugin.tar.gz" -o "$TMP/forgeway-plugin.tar.gz"
  curl -fsSL "$BASE/SHA256SUMS" -o "$TMP/SHA256SUMS"
  EXPECTED="$(awk '$2 == "forgeway-plugin.tar.gz" || $2 == "*forgeway-plugin.tar.gz" {print tolower($1); exit}' "$TMP/SHA256SUMS")"
  ACTUAL="$(if command -v sha256sum >/dev/null 2>&1; then sha256sum "$TMP/forgeway-plugin.tar.gz"; else shasum -a 256 "$TMP/forgeway-plugin.tar.gz"; fi | awk '{print tolower($1)}')"
  [ "${#EXPECTED}" -eq 64 ] && [ "$ACTUAL" = "$EXPECTED" ] || { echo "SHA-256 verification failed" >&2; exit 1; }
  tar -xzf "$TMP/forgeway-plugin.tar.gz" -C "$TMP"
  test -d "$TMP/plugin"
  rm -rf "$PLUGINS_DIR/forgeway"
  mv "$TMP/plugin" "$PLUGINS_DIR/forgeway"
)
```

To wire MCP config files and agent rules directly into a project repository (`.mcp.json`, `.cursor/mcp.json`, `.cursor/rules/forgeway.mdc`, `.vscode/mcp.json`, and `AGENTS.md` / `CLAUDE.md`), run:

```bash
forgeway init --agents
```

---

## Install by Host

### 1. Google Antigravity
Run `install.sh --with-plugin` above, extract `forgeway-plugin.tar.gz`, or symlink a local checkout to `~/.gemini/config/plugins/forgeway`:

```bash
ln -sfn "$(pwd)/plugin" ~/.gemini/config/plugins/forgeway
```

Antigravity discovers `plugin.json`, `mcp_config.json`, `skills/forgeway-verify/SKILL.md`, and registers **Forgeway** in:
- Inline conversation tool cards (`verify_change` and `sandbox` by default; or `fork_create`, `fork_list`, `compare_branch`, `inspect_trace`, and `status_snapshot` under `--oracle-tools`)
- The Side Pane **`+`** menu (**Forgeway**)
- The Left Global Sidebar (**Forgeway**)

### 2. Claude App / Claude Desktop & Claude Code
Point Claude's plugin installer at the installed plugin folder (uses `.claude-plugin/plugin.json` + `.mcp.json` + `skills/`), or register the MCP server directly:

```bash
claude mcp add forgeway -- ~/.gemini/config/plugins/forgeway/bin/forgeway-mcp
# Or from a local repo checkout:
claude mcp add forgeway -- "$(pwd)/plugin/bin/forgeway-mcp"
```

When running inside **Claude Desktop / Claude App** (or the VS Code extension), tool calls render the interactive Forgeway MCP App inline with one-click **Expand** fullscreen and **Fix with Agent** callbacks.

### 3. OpenAI Codex App & Codex CLI
Install the extracted `forgeway-plugin.tar.gz` directory as a portable Agent Plugin (uses `plugin.json` / `.codex-plugin/plugin.json` + `.mcp.json` + `skills/`), or add `bin/forgeway-mcp` to `~/.codex/config.toml`:

```toml
[mcp_servers.forgeway]
command = "/Users/<you>/.gemini/config/plugins/forgeway/bin/forgeway-mcp"
```

---

## Environment Overrides (Optional)

- `FORGEWAY_BIN` — explicit path to the `forgeway` binary (otherwise auto-resolved in two passes—preferring a binary that supports `--ui-apps`, then falling back to any executable—in order: `plugin/bin/forgeway`, newer of `target/release/forgeway` or `target/debug/forgeway` respecting `CARGO_TARGET_DIR`, `PATH`, `~/.local/bin/forgeway`, `~/.cargo/bin/forgeway`, `/opt/homebrew/bin/forgeway`, `/usr/local/bin/forgeway`).
- `FORGEWAY_ROOT` — explicit project directory containing `forgeway.toml` or `.git` (otherwise auto-detected from the active workspace/repo when launched outside the plugin directory; on read-only plugin installs, falls back to `PLUGIN_DATA`, `~/.forgeway-workspace`, or `${TMPDIR:-/tmp}/forgeway-workspace-$(id -u)`).
- `FORGEWAY_APP_HTML` — optional path to a custom `mcp-app.html` file for live UI development without recompiling Rust.
