# Forgeway Portable Agent Plugin (Antigravity · Claude App · OpenAI Codex)

This bundle packages Forgeway's **12-tool Verification Oracle MCP server** (`forgeway mcp --ui-apps`), its **native single-file MCP App UI** (`ui://forgeway/console.html` — **Changes**, **Sandboxes**, **Traces**), and the **`forgeway-verify` skill** into one portable plugin directory compatible across **Antigravity**, **Claude App / Claude Code**, and **OpenAI Codex**.

Zero local web server ports, zero Bearer tokens, and zero API keys required.

---

## Install by Host

### 1. Google Antigravity
Copy or symlink this folder to `~/.gemini/config/plugins/forgeway`:

```bash
ln -sfn "$(pwd)/plugin" ~/.gemini/config/plugins/forgeway
```

Antigravity discovers `plugin.json`, `mcp_config.json`, `skills/forgeway-verify/SKILL.md`, and registers **Forgeway** in:
- Inline conversation tool cards (`compare_branch`, `inspect_trace`, `fork_list`, `status_snapshot`)
- The Side Pane **`+`** menu (**Forgeway**)
- The Left Global Sidebar (**Forgeway**)

### 2. Claude App / Claude Desktop & Claude Code
Point Claude's plugin installer at this folder (uses `.claude-plugin/plugin.json` + `.mcp.json` + `skills/`), or register the MCP server directly:

```bash
claude mcp add forgeway -- "$(pwd)/plugin/bin/forgeway-mcp"
```

When running inside **Claude Desktop / Claude App** (or the VS Code extension), tool calls render the interactive Forgeway MCP App inline with one-click **Expand** fullscreen and **Fix with Agent** callbacks.

### 3. OpenAI Codex App & Codex CLI
Install this directory as a portable Agent Plugin (uses `plugin.json` / `.codex-plugin/plugin.json` + `.mcp.json` + `skills/`), or add `plugin/bin/forgeway-mcp` to `~/.codex/config.toml`:

```toml
[mcp_servers.forgeway]
command = "/absolute/path/to/forgeway/plugin/bin/forgeway-mcp"
```

---

## Environment Overrides (Optional)

- `FORGEWAY_BIN` — explicit path to the `forgeway` binary (otherwise auto-resolved from `PATH`, `~/.local/bin/forgeway`, `~/.cargo/bin/forgeway`, or `target/release/forgeway`).
- `FORGEWAY_ROOT` — explicit project directory containing `forgeway.toml` or `.git` (otherwise auto-detected from the active workspace directory).
- `FORGEWAY_APP_HTML` — optional path to a custom `mcp-app.html` file for live UI development without recompiling Rust.
