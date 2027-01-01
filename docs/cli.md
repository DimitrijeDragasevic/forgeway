# Command Cheat Sheet

Put these global flags **before** any subcommand:
- `--root <folder>` — target project folder (default: current folder)
- `--no-prompt` — skip interactive questions (for scripts and CI)
- `--json` — print JSON instead of plain text

---

## Core Commands (`forgeway --help`)

| Command | What it does |
| :--- | :--- |
| `forgeway init [--agents] [--hook] [--ci] [--force]` | Scans your repo and creates `forgeway.toml`. Add `--agents` to wire MCP configs and instructions for Claude, Cursor, Codex, and VS Code, `--hook` to install a `.git/hooks/pre-push` check, and `--ci` to bootstrap `.github/workflows/forgeway.yml`. ([Details](init.md)) |
| `forgeway verify` *(aliases: `compare`, `check`)* | **Primary Split-Plane check:** compares `--base` (`--baseline-ref`) vs. `--head` (`--candidate-ref`) on isolated copies. Add `--auto` to route checks from your git diff and repeatable `--focus sql\|races\|mutations\|ui\|telemetry` to target areas—running sandboxed tests, SQL/Postgres (`pg_locks`, `--migrations` + `--live-db`) lock proofs, HTTP replay (`--corpus` + `--base-a`/`--base-b`/`--candidate`), post-state DB diffing (`--base-a-db`/`--base-b-db`/`--candidate-db`), declarative `[[invariants]]` & `[[verify.suites]]`, optional API property exploration (`--explore`, `--explore-cases`, `--openapi`), parallel race proving (`--prove-races`), headless Chrome diffs (`--browser-base` + `--browser-candidate`, `--browser-routes`) & UI boundary fuzzing (`--browser-fuzz`), diff-scoped mutation testing (`--mutate`, `--max-mutants`), paired `A-B-B-A` speed/trace profiling (`--rounds 5`, `--warmup-rounds 1`, `--concurrency 4`, `--target`/`--emulate-target`, `--build-cmd`, `--start-cmd`, `--health-path`, `--endpoint`, `--name`/`--feature`, `--app`, `--markdown-out`), and before-vs-after full-system telemetry (`SystemDiffGraph`) into one verdict, one **Why This PR Failed** report, and one signed Ed25519 DSSE receipt. |
| `forgeway fork create <name> --source <path>` | Creates a private, offline copy of your database and/or running app with user data scrubbed (`--source` optional if `[fork].data_dir` or `--cluster` is set; supports `--backend auto\|apfs\|btrfs\|zfs\|xfs\|copy`, `--compute auto\|process\|criu\|firecracker`, `--firecracker-snapshot <dir>`, `--firecracker-bin <path>`, `--standin-image <img>` for `--cluster` stand-in pods, `--service-cmd`, `--strict-egress`, `--no-mask`, `--with-aws-emulator`, plus `list` / `destroy` / `subset` / `aurora-clone` / `aurora-status` / `aurora-delete` / `neon-branch` / `neon-delete` / `probe-isolation` / `standin-server` / `firecracker-restore`). ([Aurora Guide](aws-aurora.md)) |
| `forgeway sql-prove <path> [--live-db <sqlite\|postgres://...>]` *(alias: `sql-lint`)* | Flags SQL migrations that could lock tables and cause downtime, and optionally runs concurrent read probes (`--workload-query`) against live SQLite or PostgreSQL (`pg_locks`). |
| `forgeway prove [--corpus <file> --base-a <url> --base-b <url> --candidate <url>] [--migrations <dir>] [--live-db <sqlite\|postgres://...>]` | Runs Tri-Fork replay, PR proof bundle JSON (`--bundle`), pre-rendered plan JSON (`--plan`), and/or live SQLite/PostgreSQL (`pg_locks`) migration lock proof and writes a signed Ed25519 DSSE receipt (`--receipt-out`, `--comment-out`, `--forge github\|gitlab`, `--github-pr <n>`, `--gitlab-mr <n>`, `--gitlab-project <id>`, `--gitlab-api-url <url>`, `--apply-merge`). Fails closed (exit `2`) if given zero proof inputs. |
| `forgeway record --upstream <url> --corpus-out <file>` | Records real HTTP traffic into a replay file (sensitive headers removed; defaults: `--bind 127.0.0.1:8890`, `--corpus-id recorded-corpus`, optional `--max-requests`). |
| `forgeway replay --corpus <file> --target <url>` | Replays saved requests against a sandbox or URL and reports differences (defaults: `--runs 3`, optional `--fixed-clock`). |
| `forgeway ui --insecure-no-auth` *(or `--token <tok>`)* | Opens the built-in 3-tab offline web dashboard (**Changes**, **Sandboxes**, **Traces**) at `http://127.0.0.1:8789`. |
| `forgeway mcp [--ui-apps] [--focused\|--oracle-tools\|--core-tools]` | Starts the Forgeway MCP server and air-gapped **MCP App UI** (`ui://forgeway/console.html`) for Antigravity, Claude App/Code, Codex, Cursor, and VS Code. Defaults to **2 focused tools** (`verify_change`, `sandbox`; **7 total** with `--ui-apps` adding 5 app-only workbench tools). Pass `--oracle-tools` for all **12 Verification Oracle tools** (**17** with `--ui-apps`) or `--core-tools` for **6 foundational proof tools** (**11** with `--ui-apps`). HTTP mode (`--http <addr>`) requires `--token <tok>`. |
| `forgeway bench auto\|compare\|hardware\|list\|aggregate\|export-tests\|probe-aws-edge\|sandbox-run` *(alias: `profile`)* | Measures before-vs-after latency, memory, routes, CPU hot functions, live edge probes, server sizing, and exports archived verified tests (`auto` has alias `auto-measure`). |
| `forgeway status` | Shows active sandboxes and recent runs. |
| `forgeway doctor [--strict]` | Checks local OS, CoW filesystem, sandbox, database, Chrome, and IDE agent readiness (read-only). |

---

## Hidden Top-Level Utilities

Specialized utilities are available directly as top-level subcommands (without a wrapper prefix) to keep `forgeway --help` focused:

| Command | What it does |
| :--- | :--- |
| `forgeway migration-gov <path>` | Evaluates expand-contract DDL governance and synthesizes `pgroll` / `gh-ost` migration plans. |
| `forgeway receipt-verify <file-or-receipt-id> [--pubkey <hex>]` | Verifies a signed Ed25519 DSSE proof receipt offline from a JSON file path or stored receipt ID. |
| `forgeway browser-prove` / `browser-config` / `browser-replay-session` / `browser-export-playwright` | Runs standalone deterministic headless Chrome visual diffs, emits `chrome-headless-shell` deterministic flags/preload scripts, replays recorded sessions for determinism, and exports `@playwright/test` `.spec.ts` files. |
| `forgeway agent sandbox-plan\|sandbox-exec\|quarantine\|run-autonomous` | Builds/runs network-denied OS sandboxes (`Seatbelt` / `bubblewrap`), quarantines untrusted inputs (`GitInject` defense), and runs optional sandboxed remediation loops. |
| `forgeway policy --rules <file> --input <file>` | Evaluates CEL-subset declarative policy rules against JSON documents or proof bundles. |
| `forgeway wasm-check exec\|package-oci` | Executes or packages fuel-metered WebAssembly 1.0 / WASI Preview 1 check extensions via `wasmtime`. |
| `forgeway tia select\|run\|flaky` | Cross-language Test Impact Analysis (Rust, TypeScript/JS, Go, Python) and SQLite WAL same-SHA flaky-test quarantine. |
| `forgeway tui [--once] [--tab <tab>]` | Launches the interactive `ratatui` Terminal UI (or renders a single frame with `--once`). |
| `forgeway telemetry gateway\|query` | Starts the local HTTP/1.1 & HTTP/2 OTLP (JSON/Protobuf/gRPC) telemetry gateway (`127.0.0.1:4318`) or queries stored service SLOs. |
| `forgeway aws-emulator [--bind 127.0.0.1:4566]` | Starts the local 9-service AWS stand-in (`S3`, `SQS`, `DynamoDB`, `STS`, `KMS`, `SecretsManager`, `SSM`, `IAM`, `EventBridge`) for offline forks. |
| `forgeway changelog list\|verify` / `forgeway audit list\|verify` | Inspects and cryptographically verifies Ed25519-signed change logs and local action audit logs. |
| `forgeway slack send` / `forgeway slack-approve` | Posts Block Kit PR approval/alarm notifications to an outbound Slack webhook and verifies Slack `v0` HMAC interactive approval callbacks. |
| `forgeway forge gitlab-comment` | Posts or updates a single marked Forgeway proof note on a GitLab Merge Request via GitLab REST v4. |
| `forgeway ci init [--provider github\|gitlab] [--write]` | Bootstraps a minimal GitHub Actions or GitLab CI workflow wired to `forgeway verify --auto`. |

---

## Handy Examples

```bash
# Run diff-routed Split-Plane verification with live Postgres lock proving and save the Markdown PR report
forgeway --root ./my-service verify --auto \
  --migrations migrations \
  --live-db postgres://postgres:postgres@127.0.0.1:5432/app \
  --workload-query "SELECT count(*) FROM orders" \
  --markdown-out pr-report.md

# Focus on specific checks or add stateful API exploration, race proving, and touched-line mutations
forgeway --root ./my-service verify --focus sql --focus races --explore --prove-races --mutate

# Also fuzz UI routes for edge-state crashes/console errors (auto-boots a Plane 1 CoW server, or pass --browser-candidate <url> to override)
forgeway --root ./my-service verify --browser-fuzz

# Prove SQL migrations standalone against live Postgres `pg_locks`
forgeway --root ./my-service sql-prove migrations --live-db postgres://postgres:postgres@127.0.0.1:5432/app

# Pull a 1% FK-valid scrubbed Postgres subset or clone an AWS Aurora cluster
forgeway fork subset --source-url postgres://... --target-dir ./subset --percent 1.0
forgeway fork aurora-clone --source-cluster prod-cluster --fork-id pr-42

# Start the 3-tab local dashboard
forgeway --root ./my-service ui --bind 127.0.0.1:8789 --insecure-no-auth

# Verify a signed PR receipt offline
forgeway receipt-verify ./proof-receipt.json

# Run Forgeway's 7-stage core self-test suite
bash harness/run-proven.sh
```

---

## Exit Codes

| Code | Meaning |
| :--- | :--- |
| `0` | Success (including `verify`/`compare` verdicts `ship_ready` and non-blocking `review_perf`). |
| `1` | CLI usage, configuration, runtime, or host readiness error (`doctor` failing required checks or warnings with `--strict`). |
| `2` | Verification, policy, or gate block (`verify`/`compare` `blocked_regression`, `prove` blocked or zero inputs, `sql-prove`/`sql-lint`, `migration-gov`, `replay`, `browser-prove`, `browser-replay-session`, `receipt-verify`, `audit verify`, `changelog verify`, `policy`, `wasm-check exec`, `tia run` blocking failure, `agent sandbox-exec` failure). |
| `1..=255` | `bench sandbox-run` (`profile sandbox-run`) propagates the sandboxed child process exit code. |
