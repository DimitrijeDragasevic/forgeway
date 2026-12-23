# Command Cheat Sheet

Put these global flags **before** any subcommand:
- `--root <folder>` — target project folder (default: current folder)
- `--no-prompt` — skip interactive questions (for scripts and CI)
- `--json` — print JSON instead of plain text

---

## Core Commands (`makefast --help`)

| Command | What it does |
| :--- | :--- |
| `makefast init [--ci] [--force]` | Scans your repo and creates `makefast.toml`. Add `--ci` to also add a GitHub Actions workflow. ([Details](init.md)) |
| `makefast compare` *(alias: `check`)* | **Hero Split-Plane check:** compares your branch vs. base on isolated copies—running sandboxed tests, SQL/Postgres (`pg_locks`) lock proofs, post-state DB diffing, declarative `[[invariants]]` & `[[verify.suites]]`, optional API property exploration (`--explore`), parallel race proving (`--prove-races`), UI boundary fuzzing (`--browser-fuzz`), diff-scoped mutation testing (`--mutate`), and paired `A-B-B-A` statistical speed/trace profiling into one verdict, one **Why This PR Failed** report, and one signed Ed25519 receipt. |
| `makefast fork create <name>` | Creates a private, offline copy of your database and/or running app with user data scrubbed (`list` / `destroy` / `subset` / `aurora-clone` / `aurora-status` / `aurora-delete`). ([Aurora Guide](aws-aurora.md)) |
| `makefast plan [--dir <path>] [--github-pr <n>]` | Runs your repository's OpenTofu or Terraform plan without locking state, hiding sensitive values and copies of them. ([Details](plan.md)) |
| `makefast sql-lint <path>` | Flags SQL migrations that could lock tables and cause downtime. |
| `makefast prove [--corpus <file>] [--migrations <dir>] [--live-db <sqlite\|postgres://...>]` | Runs Tri-Fork replay and/or live SQLite/PostgreSQL (`pg_locks`) migration lock proof and writes a signed Ed25519 proof receipt. |
| `makefast record --upstream <url> --corpus-out <file>` | Records real HTTP traffic into a replay file (sensitive headers removed). |
| `makefast replay --corpus <file> --target <url>` | Replays saved requests against a sandbox or URL and reports differences. |
| `makefast profile auto\|compare\|hardware\|sandbox-run` | Measures branch latency, memory, routes, CPU hot functions, and server sizing. |
| `makefast ui --insecure-no-auth` *(or `--token <tok>`)* | Opens the built-in 3-tab offline web dashboard (**Changes**, **Sandboxes**, **Traces**) at `http://127.0.0.1:8789`. |
| `makefast mcp [--ui-apps] [--platform-tools]` | Starts the **12-tool Verification Oracle** MCP server and air-gapped **MCP App UI** (`ui://makefast/console.html`) for Antigravity, Claude App/Code, Codex, or Cursor (`fork_*`, `compare_branch`, `sql_prove`, `replay_traffic`, `browser_prove`, `inspect_trace`, `verify_properties`, `verify_diff_mutations`, `receipt_verify`, `status_snapshot`). Pass `--ui-apps` for interactive UI workbench callbacks and `--platform-tools` for all 25 tools. HTTP mode (`--http <addr>`) requires `--token` or `--oauth-issuer`. |
| `makefast status` | Shows active sandboxes and recent runs. |
| `makefast doctor [--strict]` | Checks local OS, CoW filesystem, sandbox, database, and optional tool readiness (read-only). |
| `makefast platform <subcommand>` | Enterprise & platform operations (listed below). |

---

## Enterprise & Platform Commands (`makefast platform --help`)

Enterprise and operations commands live under `makefast platform <subcommand>` to keep the daily CLI focused. (Existing top-level aliases remain supported for backwards compatibility.)

| Command | What it does |
| :--- | :--- |
| `makefast platform serve` / `worker` | Runs the optional team control-plane server (requires `--webhook-secret` + `--agent-token`, or `--insecure-no-auth`) and outbound private-network workers. |
| `makefast platform up --cloud aws [--aurora-only]` | Generates cloud infrastructure or least-privilege AWS Aurora IAM OpenTofu manifests. ([Guide](aws-aurora.md)) |
| `makefast platform drift` | Detects brownfield cloud drift and generates `0-diff` OpenTofu `import` HCL. |
| `makefast platform ci init\|optimize` | Bootstraps fast CI workflows or empirically optimizes CI critical paths across CoW forks. |
| `makefast platform aws-emulator` | Starts the local 9-service AWS simulator (`S3`, `SQS`, `DynamoDB`, `STS`, `KMS`, `SecretsManager`, `SSM`, `IAM`, `EventBridge`) on port `4566`. |
| `makefast platform telemetry` / `alarm` | Runs the OTLP telemetry gateway, PromQL queries, Perses dashboards, and SLO alarms. |
| `makefast platform incident` | Replays production alerts on pre-incident copies to reproduce bugs and verify fixes. |
| `makefast platform rollout` | Canary SLO checks, feature flags (`flagd`), flaky test quarantine, TIA, and $O(\log N)$ pairwise-bisecting merge queues. |
| `makefast platform agent` | Builds network-denied OS sandboxes and runs quarantined remediation loops. |
| `makefast platform wasm-check` | Runs or packages fuel-metered WebAssembly 1.0 policy checks. |
| `makefast platform run-workflow` | Runs GitHub Actions workflows locally with CoW step snapshots and SLSA v1.0 provenance. |
| `makefast platform browser-prove` | Runs standalone deterministic headless Chrome screenshot/DOM diffs. |
| `makefast platform receipt-verify <file>` | Verifies a signed Ed25519 proof receipt offline. |
| `makefast platform audit` / `changelog` | Inspects and verifies signed action and change logs. |

---

## Handy Examples

```bash
# Run a full Split-Plane comparison with live Postgres lock proving and save the Markdown PR report
makefast --root ./my-service compare \
  --migrations migrations \
  --live-db postgres://postgres:postgres@127.0.0.1:5432/app \
  --workload-query "SELECT count(*) FROM orders" \
  --markdown-out pr-report.md

# Explore edge-case API sequences, prove concurrent routes have no double-spend races, fuzz UI edge states, and mutation-test changed lines
makefast --root ./my-service compare --explore --prove-races --browser-fuzz --mutate

# Pull a 1% FK-valid scrubbed Postgres subset or clone an AWS Aurora cluster
makefast fork subset --source-url postgres://... --target-dir ./subset --percent 1.0
makefast fork aurora-clone --source-cluster prod-cluster --fork-id pr-42

# Start the 3-tab local dashboard
makefast --root ./my-service ui --bind 127.0.0.1:8789 --insecure-no-auth

# Verify a signed PR receipt offline
makefast platform receipt-verify ./proof-receipt.json

# Run Makefast's 12-stage self-test suite
bash harness/run-proven.sh
```
