# Makefast Portable Agent Plugin (Antigravity · Claude App · OpenAI Codex)

This bundle packages Makefast's **12-tool Verification Oracle MCP server** (`makefast mcp --ui-apps`), its **native single-file MCP App UI** (`ui://makefast/console.html` — **Changes**, **Sandboxes**, **Traces**), and the **`makefast-verify` skill** into one portable plugin directory compatible across **Antigravity**, **Claude App / Claude Code**, and **OpenAI Codex**.

Zero local web server ports, zero Bearer tokens, and zero API keys required.

---

## Install by Host

### 1. Google Antigravity
Copy or symlink this folder to `~/.gemini/config/plugins/makefast`:

```bash
ln -sfn "$(pwd)/plugin" ~/.gemini/config/plugins/makefast
```

Antigravity discovers `plugin.json`, `mcp_config.json`, `skills/makefast-verify/SKILL.md`, and registers **Makefast** in:
- Inline conversation tool cards (`compare_branch`, `inspect_trace`, `fork_list`, `status_snapshot`)
- The Side Pane **`+`** menu (**Makefast**)
- The Left Global Sidebar (**Makefast**)

### 2. Claude App / Claude Desktop & Claude Code
Point Claude's plugin installer at this folder (uses `.claude-plugin/plugin.json` + `.mcp.json` + `skills/`), or register the MCP server directly:

```bash
claude mcp add makefast -- "$(pwd)/plugin/bin/makefast-mcp"
```

When running inside **Claude Desktop / Claude App** (or the VS Code extension), tool calls render the interactive Makefast MCP App inline with one-click **Expand** fullscreen and **Fix with Agent** callbacks.

### 3. OpenAI Codex App & Codex CLI
Install this directory as a portable Agent Plugin (uses `plugin.json` / `.codex-plugin/plugin.json` + `.mcp.json` + `skills/`), or add `plugin/bin/makefast-mcp` to `~/.codex/config.toml`:

```toml
[mcp_servers.makefast]
command = "/absolute/path/to/makefast/plugin/bin/makefast-mcp"
```

---

## Environment Overrides (Optional)

- `MAKEFAST_BIN` — explicit path to the `makefast` binary (otherwise auto-resolved from `PATH`, `~/.local/bin/makefast`, `~/.cargo/bin/makefast`, or `target/release/makefast`).
- `MAKEFAST_ROOT` — explicit project directory containing `makefast.toml` or `.git` (otherwise auto-detected from the active workspace directory).
- `MAKEFAST_APP_HTML` — optional path to a custom `mcp-app.html` file for live UI development without recompiling Rust.
