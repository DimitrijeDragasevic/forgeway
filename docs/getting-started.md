# Getting Started

Get Forgeway running on your project—or explore the **[Live Interactive Demos](https://dimitrijedragasevic.github.io/forgeway/)** and **[Starter Examples](../examples/README.md)** first.

---

## What You Need

- **macOS (Apple Silicon / Intel)** or **Linux (`x86_64` / `aarch64`)** (use WSL2 on Windows).
- **Linux sandbox & CoW prerequisites:** `bubblewrap` for isolated sandboxes, plus `iproute2` and `nftables` for sealed network namespaces (`sudo apt-get install -y bubblewrap iproute2 nftables`). On Ubuntu 24.04+, allow unprivileged user namespaces with `sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0`.
- **Rust `1.96+`** *(only if building from source)* — prebuilt binaries require zero Rust toolchain via `curl | sh`, Homebrew, `npx`, or GHCR Docker.
- **PostgreSQL (`pg_ctl` / `psql`)** *(optional)* — only for live Postgres forks and `pg_locks` migration proofs.
- **Node.js `22+`** *(optional)* — only if running `npx forgeway` or editing the web dashboard (`ui/`). A prebuilt copy of the dashboard is already embedded in the binary.
- **Chrome or Chromium** *(optional)* — only for screenshot diffs (`forgeway verify --browser-base <url> --browser-candidate <url>`), UI boundary fuzzing (`--browser-fuzz`), and `forgeway browser-prove` / `forgeway browser-replay-session`.

---

## 1. Install (or Build) Forgeway

```bash
# Option A: Install a SHA-256 verified release binary (macOS / Linux, no Rust required)
curl -fsSL https://raw.githubusercontent.com/DimitrijeDragasevic/forgeway/main/scripts/install.sh | sh

# Option A2: Install the binary AND the portable MCP App plugin bundle in one command
curl -fsSL https://raw.githubusercontent.com/DimitrijeDragasevic/forgeway/main/scripts/install.sh | sh -s -- --with-plugin

# Option B: Homebrew (macOS / Linux, using the release formula)
brew install https://github.com/DimitrijeDragasevic/forgeway/releases/latest/download/forgeway.rb

# Option C: Run directly via npx (Node.js)
npx forgeway doctor

# Option D: Official multi-stage container image (GHCR: Debian Bookworm + bubblewrap/iproute2/nftables)
docker run --rm -v "$(pwd):/workspace" ghcr.io/dimitrijedragasevic/forgeway:latest doctor

# Expose the standalone local dashboard from Docker (port 8789):
# docker run --rm -p 127.0.0.1:8789:8789 -v "$(pwd):/workspace" \
#   ghcr.io/dimitrijedragasevic/forgeway:latest ui --bind 0.0.0.0:8789 --token "<secret>"

# Option E: Build from source (Rust 1.96+)
./scripts/cargo-safe.sh build --release -p fw-cli
```

GitHub Releases attach the Homebrew formula (`forgeway.rb`, populated with verified archive checksums) and the standalone portable plugin archive (`forgeway-plugin.tar.gz`), with all `.tar.gz` release archives verified in `SHA256SUMS` and GitHub build provenance attestations.

Verify your host environment (CoW filesystem, OS sandbox, IDE agent configs, and optional tools) with:

```bash
forgeway doctor
```

### Starter Examples

Want a working project immediately? Copy or run any of the three minimal templates under [`examples/`](../examples/README.md):

- **[`examples/node-http-sqlite/`](../examples/node-http-sqlite/README.md)** — Zero-dependency Node.js (`>= 22.5`) HTTP API + SQLite migration + `node --test` + `[[invariants]]`.
- **[`examples/go-http-postgres/`](../examples/go-http-postgres/README.md)** — Zero-dependency Go `net/http` API + PostgreSQL migration + `docker-compose.yml` + `go test`.
- **[`examples/rust-axum-postgres/`](../examples/rust-axum-postgres/README.md)** — Standalone Rust `axum` API + PostgreSQL migration + `docker-compose.yml` + `cargo test`.

---

## 2. Set Up Your Project

Run `init` on any repo. It inspects Dockerfiles and Compose files, writes `forgeway.toml`, and—with `--agents --hook --ci`—wires IDE MCP configs (`.mcp.json`, `.cursor/mcp.json`, `.cursor/rules/forgeway.mdc`, `.vscode/mcp.json`, `AGENTS.md`/`CLAUDE.md`), an optional `.git/hooks/pre-push` check, and `.github/workflows/forgeway.yml`:

```bash
forgeway --root ./my-service init --agents --hook --ci
```

Need it non-interactive (for scripts or CI)? Add `--no-prompt`:

```bash
forgeway --root ./my-service --no-prompt init --cloud aws --compose-file docker-compose.yml --agents --ci
```

### Example `forgeway.toml`

`init` only writes what is confirmed. You can add optional sections such as `[fork]`, `[replay]`, `[genai]`, `[browser]`, `[verify]`, `[aws]`, `[[invariants]]`, or `[[verify.suites]]` anytime:

```toml
[project]
name = "shop"
default_branch = "main"
cloud = "aws"                    # aws, gcp, or azure (optional)

[approval]
mode = "ask"                     # ask (wait for human), auto (merge if green), or propose
# require_distinct_approver = true  # Default: author cannot self-approve
# [approval.overrides]           # Optional per-environment/change-type mode overrides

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

# Optional settings:

[fork]
backend = "auto"                 # auto, apfs, btrfs, zfs, xfs_reflink, or copy
compute = "auto"                 # auto, process, criu, firecracker, or cluster
# data_dir = "./pgdata"          # Default source DB dir for `forgeway fork create` (or pass --source)
mask_pii = true                  # Replace real user info with fake data in DB copies
max_lock_ms = 250                # Flag SQL migrations that lock tables over 250 ms

[replay]
fail_on_5xx_increase = true      # Fail on more 500 errors
fail_on_schema_break = true      # Fail on response schema breaks
max_added_queries_per_req = 2    # Catch extra SQL queries per request
ignore_headers = ["date", "x-request-id"]  # Headers ignored during response comparison
canonical_json_matching = false  # Set true for LLM/API JSON cassettes

[genai]                          # Optional AI/agent budgets (all unset/disabled by default; example values below)
max_cost_regression_pct = 20.0   # Fail if LLM $/req jumps over 20%
max_token_regression_pct = 25.0  # Fail if tokens/req jumps over 25%
max_guardrail_rate = 0.05        # Fail if guardrail rate exceeds 5%
min_handoff_success_rate = 0.95  # Fail if agent handoffs drop under 95%

[browser]
viewport_width = 1280
viewport_height = 720
max_pixel_diff = 0               # Require exact screenshot matches
routes = ["/"]
# seed = 1337                    # Optional deterministic RNG seed
# binary_path = "/usr/bin/chromium"  # Optional standard Chrome/Chromium path

[verify]                         # Optional deep verification & statistical confidence
post_state_db_diff = true        # Compare actual DB rows & foreign keys after requests
explore_properties = false       # Set true (or pass --explore) to auto-probe edge cases & shrink bugs
explore_cases = 24               # Choice-sequence cases per route when --explore is enabled
prove_races = false              # Set true (or pass --prove-races) to test parallel double-spend races
race_concurrency = 2             # Concurrent requests per race check
browser_boundary_fuzz = false    # Set true (or pass --browser-fuzz) to probe UI routes with null/[]/0/UTF-8
mutate_diff = false              # Set true (or pass --mutate) to mutation-test changed lines in parallel
max_mutants = 12                 # Maximum diff-scoped mutants per verify run
# min_mutation_score_pct = 80.0  # Optional minimum mutation kill rate (0.0..=100.0)
sprt_confidence = 0.99           # Paired A-B-B-A confidence level for latency comparisons
sprt_max_rounds = 24             # Maximum A-B-B-A quartets before stopping

[[invariants]]                   # Optional business rules checked automatically (sql, cel, or wasm_module)
name = "balances-never-negative"
sql = "SELECT COUNT(*) = 0 FROM accounts WHERE balance_cents < 0"
# allow_vacuous = false          # Default: fail closed if an invariant evaluates 0 rows/samples

# [[verify.suites]]              # Optional external formal/property suites attested in receipts
# name = "domain-proptest"
# kind = "custom"
# command = "cargo test --locked -- prop_"
# working_dir = "."

# [aws]                          # Optional live AWS edge target metadata (region, live_url, cloudfront_*, lambda_*, etc.)
```

---

## 3. Run Your First Checks

```bash
# Verify your current branch against main on isolated copies (aliases: `compare`, `check`)
# Automatically routes checks from git diff: tests, SQL/Postgres locks, SystemDiffGraph, speed, PR report & signed receipt
forgeway --root ./my-service verify --auto

# Include a live PostgreSQL or SQLite database for real lock-duration proving (`pg_locks`)
forgeway --root ./my-service verify --auto --migrations migrations --live-db postgres://user:pass@127.0.0.1:5432/app

# Or run standalone SQL migration linting & live lock proof
forgeway --root ./my-service sql-prove migrations --live-db postgres://user:pass@127.0.0.1:5432/app

# Target specific areas or run stateful API exploration, concurrent race checks, and touched-line mutations
forgeway --root ./my-service verify --focus sql --focus races --explore --prove-races --mutate

# See running copies and recent test verdicts
forgeway --root ./my-service status
```

You can also spin up and clean up a throwaway copy by hand (or clone an AWS Aurora DB / pull a 1% scrubbed subset — see [docs/aws-aurora.md](aws-aurora.md)):

```bash
forgeway --root ./my-service fork create pr-42 --source ./pgdata
forgeway --root ./my-service fork list
forgeway --root ./my-service fork destroy pr-42
```

---

## 4. Connect Antigravity, Claude App, Codex, Cursor, or VS Code (Native MCP App UI)

Run `forgeway init --agents` in any repository to wire `.mcp.json`, `.cursor/mcp.json`, `.cursor/rules/forgeway.mdc`, `.vscode/mcp.json`, and `AGENTS.md`/`CLAUDE.md` automatically, or install the **portable multi-host plugin** ([`plugin/`](../plugin/README.md)) for **Antigravity**, **Claude App / Claude Code**, and **OpenAI Codex**—rendering the interactive 3-tab **Changes · Sandboxes · Traces** MCP App UI (`ui://forgeway/console.html`) right inside your AI host with zero open TCP ports and zero Bearer tokens.

```bash
# One-line binary + portable plugin install (macOS / Linux)
curl -fsSL https://raw.githubusercontent.com/DimitrijeDragasevic/forgeway/main/scripts/install.sh | sh -s -- --with-plugin

# Or unpack the standalone release archive directly:
# curl -fsSLO https://github.com/DimitrijeDragasevic/forgeway/releases/latest/download/forgeway-plugin.tar.gz
# tar -xzf forgeway-plugin.tar.gz && ln -sfn "$(pwd)/plugin" ~/.gemini/config/plugins/forgeway

# From a cloned repository:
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

By default, `forgeway mcp --ui-apps` exposes **2 focused coding-agent tools** (`verify_change`, `sandbox`) plus **5 app-only** workbench tools (**7 total**), **Fix with Agent** failure handoff, and zero API keys inside Forgeway. Pass `--oracle-tools` for all **12 granular Verification Oracle tools** (**17** with `--ui-apps`), or `--core-tools` for the **6 foundational proof tools** (**11** with `--ui-apps`).

---

## 5. Optional: Standalone Web or Terminal Console (SSH & Headless CLIs)

When working in a terminal-only environment without MCP Apps UI rendering (such as SSH or headless CLI sessions), use `forgeway tui` or open the embedded HTTP fallback console:

```bash
# Local-only HTTP fallback at http://127.0.0.1:8789
forgeway --root ./my-service ui --bind 127.0.0.1:8789 --insecure-no-auth

# Or run the full dev setup (live-reloading UI + API + local 9-service AWS simulator via `forgeway aws-emulator`)
./scripts/dev-start.sh --root ./my-service --with-emulator
./scripts/dev-stop.sh
```

Both the native MCP App and the HTTP console share the exact same **3 focused tabs** and zero API-key setup:

- **Changes** — Pick a branch or PR to see the verdict, **Why this PR failed** report (with plain-English check cards, Deep Verification drawers for surviving mutant `file:line` diffs, shrunk API counterexamples, and UI edge cases, plus SQL lock findings, **Fix with Agent**, and inline **Inspect →** code + sandbox re-run), paired `A-B-B-A` Speed Confidence cards, before-vs-after `SystemDiffGraph`, latency/memory deltas, changed routes, sizing, and one-click Markdown report copy.
- **Sandboxes** — Inspect the live topology of active app/database copies, copy `psql` commands, or tear down sandboxes.
- **Traces** — Scrub through Chrome DevTools-style request timelines, nested SQL queries, and hot CPU functions to pinpoint regressions.

Prefer staying in the terminal? Run `forgeway --root ./my-service tui`.

---

## 6. Add to GitHub Actions

Drop the 6-input [`action.yml`](../action.yml) (`root`, `base`, `focus`, `migrations`, `live-db`, `forgeway-version`) into your workflow—or run `forgeway init --ci` (or `forgeway ci init --write`) to generate it automatically:

```yaml
- uses: actions/checkout@v4
  with:
    fetch-depth: 0

- name: Forgeway PR Check
  uses: DimitrijeDragasevic/forgeway@v1
  with:
    focus: auto
```

Every run returns a `verdict`:
- `ship_ready` — passed.
- `review_perf` — non-blocking warning (e.g. minor latency shift); worth a quick look without blocking merge.
- `blocked_regression` — failed test, SQL lock hazard, broken route, or major slowdown; blocks the merge (exits `1` in `action.yml`, or `2` in `forgeway verify`).

---

## Common Questions

- **Why did `forgeway ui` ask for `--token`?** Forgeway refuses to open an unauthenticated port by default. Add `--insecure-no-auth` when running strictly on `127.0.0.1` on your own laptop, or pass `--token <secret>`.
- **Does it work on macOS and Linux?** Yes. On Mac it uses Apple's fast file cloning (`APFS`). On Linux it uses `Btrfs`, `ZFS`, or `XFS` fast copies. On drives without CoW support (such as `ext4`), `forgeway verify` (alias `compare`) falls back to standard copies and `forgeway doctor` warns you, while `forgeway fork create` fails closed unless you explicitly pass `--backend copy` (or set `[fork].backend = "copy"`).
- **Running from outside the project folder?** Put `--root <path>` before the subcommand: `forgeway --root ../api status`.
