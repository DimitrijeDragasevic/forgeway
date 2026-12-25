# Getting Started

Get Forgeway running on your project in about 5 minutes.

---

## What You Need

- **macOS (Apple Silicon / Intel)** or **Linux (`x86_64` / `aarch64`)** (use WSL2 on Windows).
- **Linux sandbox & CoW prerequisites:** `bubblewrap` for isolated sandboxes, plus `iproute2` and `nftables` for sealed network namespaces (`sudo apt-get install -y bubblewrap iproute2 nftables`). On Ubuntu 24.04+, allow unprivileged user namespaces with `sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0`.
- **Rust `1.88+`** *(only if building from source)* — prebuilt binaries are available via `scripts/install.sh` and GitHub Releases.
- **PostgreSQL (`pg_ctl` / `psql`)** *(optional)* — only for live Postgres forks and `pg_locks` migration proofs.
- **Node.js `22+`** *(optional)* — only if you want to edit the web dashboard (`ui/`). A prebuilt copy is already inside the binary.
- **OpenTofu or Terraform** *(optional)* — only for `forgeway plan` / `forgeway platform up`.
- **Chrome or Chromium** *(optional)* — only for screenshot diffs (`forgeway compare --browser-base ...` or `forgeway platform browser-prove`).

---

## 1. Install (or Build) Forgeway

```bash
# Option A: Install a SHA-256 verified release binary (macOS / Linux)
curl -fsSL https://raw.githubusercontent.com/DimitrijeDragasevic/forgeway/main/scripts/install.sh | sh

# Option B: Build from source (Rust 1.88+)
./scripts/cargo-safe.sh build --release -p fw-cli
```

Verify your host environment (CoW filesystem, OS sandbox, and optional tools) with:

```bash
forgeway doctor
```

---

## 2. Set Up Your Project

Run `init` on any repo. It looks for Dockerfiles, Compose files, and Terraform/OpenTofu folders, asks a few quick questions, and writes a single `forgeway.toml` file:

```bash
forgeway --root ./my-service init
```

Need it non-interactive (for scripts or CI)? Add `--no-prompt`:

```bash
forgeway --root ./my-service --no-prompt init --cloud aws --compose-file docker-compose.yml
```

### Example `forgeway.toml`

`init` only writes what it finds. You can add the optional `[fork]`, `[replay]`, or `[browser]` blocks anytime:

```toml
[project]
name = "shop"
default_branch = "main"
cloud = "aws"                    # aws, gcp, or azure (optional)

[iac]                            # Used by `forgeway plan`
engine = "opentofu"              # opentofu or terraform
dir = "infra"                    # Folder with your .tf or .tofu files

[approval]
mode = "ask"                     # ask (wait for human), auto (merge if green), or propose

[[app.services]]
name = "web"
dockerfile = "Dockerfile"
compose_file = "docker-compose.yml"
compose_service = "web"

[[app.databases]]
name = "postgres"
engine = "postgres"
image = "postgres:16-alpine"
compose_file = "docker-compose.yml"
compose_service = "postgres"

# Optional settings (all have safe defaults):

[fork]
backend = "auto"                 # Picks APFS on Mac, or Btrfs / ZFS / XFS on Linux
compute = "auto"                 # auto, process, criu, or firecracker
mask_pii = true                  # Replace real user info with fake data in copies
max_lock_ms = 250                # Flag SQL migrations that lock tables over 250 ms

[replay]
fail_on_5xx_increase = true      # Fail on more 500 errors
fail_on_schema_break = true      # Fail on response schema breaks
max_added_queries_per_req = 2    # Catch extra SQL queries per request
canonical_json_matching = false  # Set true for LLM/API JSON cassettes

[genai]                          # Optional AI/agent budgets (zero API keys)
max_cost_regression_pct = 20.0   # Fail if LLM $/req jumps over 20%
max_token_regression_pct = 25.0  # Fail if tokens/req jumps over 25%
max_guardrail_rate = 0.05        # Fail if guardrail rate exceeds 5%
min_handoff_success_rate = 0.95  # Fail if agent handoffs drop under 95%

[browser]
viewport_width = 1280
viewport_height = 720
max_pixel_diff = 0               # Require exact screenshot matches
routes = ["/"]

[verify]                         # Optional deep verification & statistical confidence
post_state_db_diff = true        # Compare actual DB rows & foreign keys after requests
explore_properties = false       # Set true (or pass --explore) to auto-probe edge cases & shrink bugs
prove_races = false              # Set true (or pass --prove-races) to test parallel double-spend races
browser_fuzz = false             # Set true (or pass --browser-fuzz) to probe UI routes with null/[]/0/UTF-8
mutate_diff = false              # Set true (or pass --mutate) to mutation-test changed lines in parallel
sprt_confidence = 0.99           # Paired A-B-B-A confidence level for latency comparisons

[[invariants]]                   # Optional business rules checked automatically on every run
name = "balances-never-negative"
sql = "SELECT COUNT(*) = 0 FROM accounts WHERE balance_cents < 0"

# [[verify.suites]]              # Optional external formal/property suites attested in receipts
# name = "domain-proptest"
# command = "cargo test --locked -- prop_"
```

---

## 3. Run Your First Checks

```bash
# Compare your current branch against main on isolated copies
# (runs tests, SQL/Postgres migration lock checks, speed & traces, and signs one PR receipt)
forgeway --root ./my-service compare

# Include a live PostgreSQL or SQLite database for real lock-duration proving (`pg_locks`)
forgeway --root ./my-service compare --migrations migrations --live-db postgres://user:pass@127.0.0.1:5432/app

# Automatically explore API edge cases, test concurrent races, and mutation-test modified lines
forgeway --root ./my-service compare --explore --prove-races --mutate

# See running copies and recent test verdicts
forgeway --root ./my-service status
```

You can also spin up and clean up a throwaway copy by hand (or clone an AWS Aurora DB / pull a 1% scrubbed subset — see [docs/aws-aurora.md](aws-aurora.md)):

```bash
forgeway --root ./my-service fork create pr-42
forgeway --root ./my-service fork list
forgeway --root ./my-service fork destroy pr-42
```

---

## 4. Connect Antigravity, Claude App, Codex, or Cursor (Native MCP App UI)

Forgeway ships a **portable multi-host plugin** ([`plugin/`](../plugin/README.md)) that gives **Antigravity**, **Claude App / Claude Code**, **OpenAI Codex**, and **Cursor** Forgeway's **12-tool Verification Oracle** *plus* the interactive 3-tab **Changes · Sandboxes · Traces** MCP App UI (`ui://forgeway/console.html`) right inside your AI host—with zero open TCP ports and zero Bearer tokens:

```bash
# Google Antigravity (auto-discovered in chat, Side Pane "+" menu, and Left Sidebar)
ln -sfn /absolute/path/to/forgeway/plugin ~/.gemini/config/plugins/forgeway

# Claude App / Claude Code
claude mcp add forgeway -- /absolute/path/to/forgeway/plugin/bin/forgeway-mcp
```

Or add `forgeway mcp --ui-apps` directly to any editor's MCP config (`.mcp.json`, `mcp_config.json`, or `~/.codex/config.toml`):

```json
{
  "mcpServers": {
    "forgeway": {
      "command": "/absolute/path/to/forgeway",
      "args": ["--root", "/absolute/path/to/your-repo", "mcp", "--ui-apps"]
    }
  }
}
```

This starts Forgeway's **Verification Oracle** with **12 focused model tools** (`fork_create`, `fork_list`, `fork_destroy`, `compare_branch`, `sql_prove`, `replay_traffic`, `browser_prove`, `inspect_trace`, `verify_properties`, `verify_diff_mutations`, `receipt_verify`, `status_snapshot`), interactive MCP App callbacks (`--ui-apps`), **Fix with Agent** failure handoff, and zero API keys inside Forgeway. Pass `--platform-tools` if you also want enterprise ops tools (all **25 tools**).

---

## 5. Optional: Standalone Web or Terminal Console (Team Server, SSH & Headless CLIs)

When working in a terminal-only environment without MCP Apps UI rendering (such as SSH or headless CLI sessions), use `forgeway tui` or open the embedded HTTP fallback console:

```bash
# Local-only HTTP fallback at http://127.0.0.1:8789
forgeway --root ./my-service ui --bind 127.0.0.1:8789 --insecure-no-auth

# Or run the full dev setup (live-reloading UI + API + local AWS simulator)
./scripts/dev-start.sh --root ./my-service --with-emulator
./scripts/dev-stop.sh
```

Both the native MCP App and the HTTP console share the exact same **3 focused tabs** and zero API-key setup:

- **Changes** — Pick a branch or PR to see the verdict, **Why this PR failed** report (with plain-English check cards, Deep Verification drawers for surviving mutant `file:line` diffs, shrunk API counterexamples, and UI edge cases, plus SQL lock findings, **Fix with Agent**, and inline **Inspect →** code + sandbox re-run), paired `A-B-B-A` Speed Confidence cards, latency/memory deltas, changed routes, sizing, and one-click Markdown report copy.
- **Sandboxes** — Inspect the live topology of active app/database copies, copy `psql` commands, or tear down sandboxes.
- **Traces** — Scrub through Chrome DevTools-style request timelines, nested SQL queries, and hot CPU functions to pinpoint regressions.

Prefer staying in the terminal? Run `forgeway --root ./my-service tui` *(legacy terminal dashboard alias)*.

---

## 6. Add to GitHub Actions

Drop [`action.yml`](../action.yml) into your workflow (or run `forgeway platform ci init --write` to generate a ready-to-use file):

```yaml
- name: Forgeway PR Check
  uses: DimitrijeDragasevic/forgeway@v1
  with:
    rounds: "5"
    warmup-rounds: "1"
    concurrency: "4"
```

Every run returns a `verdict`:
- `ship_ready` — passed.
- `review_perf` — non-blocking warning (e.g. minor latency shift); worth a quick look without blocking merge.
- `blocked_regression` — failed test, SQL lock hazard, broken route, or major slowdown; blocks the merge (exits `1` in `action.yml`, or `2` in `forgeway compare`).

---

## Common Questions

- **Why did `forgeway ui` ask for `--token`?** Forgeway refuses to open an unauthenticated port by default. Add `--insecure-no-auth` when running strictly on `127.0.0.1` on your own laptop, or pass `--token <secret>`.
- **Does it work on macOS and Linux?** Yes. On Mac it uses Apple's fast file cloning (`APFS`). On Linux it uses `Btrfs`, `ZFS`, or `XFS` fast copies. If a drive doesn't support fast copies, Forgeway falls back safely and lets you know.
- **Running from outside the project folder?** Put `--root <path>` before the subcommand: `forgeway --root ../api status`.
