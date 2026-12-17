# Command Cheat Sheet

Put these global flags **before** any subcommand:
- `--root <folder>` — target project folder (default: current folder)
- `--no-prompt` — skip interactive questions (for scripts and CI)
- `--json` — print JSON instead of plain text

---

## Daily Commands

| Command | What it does |
| :--- | :--- |
| `makefast init [--ci] [--force]` | Scans your repo and creates `makefast.toml`. Add `--ci` to also add a GitHub Actions workflow. ([Details](init.md)) |
| `makefast plan [--dir <path>] [--github-pr <n>]` | Previews Terraform/OpenTofu changes safely, hides secrets, and can update one PR comment. ([Details](plan.md)) |
| `makefast profile auto [--rounds 5]` | Checks your Git diff, runs your branch vs. `main` on two private copies, and compares speed, memory, SQL queries, and hot CPU functions. |
| `makefast ui --insecure-no-auth` *(or `--token <tok>`)* | Opens the built-in offline web dashboard at `http://127.0.0.1:8789`. |
| `makefast tui` | Opens a live dashboard right in your terminal. |
| `makefast status` | Shows running copies, recent test verdicts, open alerts, and queued jobs. |

---

## Copies, Replays & Checks

| Command | What it does |
| :--- | :--- |
| `makefast fork create <name>` | Creates a private, offline copy of your database and/or running app with user data scrubbed. |
| `makefast fork list` / `destroy <name>` | Lists active copies or removes a copy and frees its disk space. |
| `makefast fork subset --source-url <pg> --target-dir <dir> --percent 1.0` | Pulls an FK-valid 1% scrubbed subset from Postgres/Aurora into a local folder or target DB. ([Guide](aws-aurora.md)) |
| `makefast fork aurora-clone --source-cluster <id> --fork-id <name>` | Creates a native AWS Aurora Copy-on-Write fast clone (`aurora-status` / `aurora-delete` to inspect or remove). ([Guide](aws-aurora.md)) |
| `makefast record --upstream <url> --corpus-out <file>` | Records real HTTP traffic into a replay file (sensitive headers removed). |
| `makefast replay --corpus <file> --target <url>` | Replays saved requests against a copy and reports any differences. |
| `makefast prove [--corpus <file>] [--migrations <dir>] [--github-pr <n>]` | Runs a full PR check (requires real test evidence) and creates a signed proof receipt. |
| `makefast receipt-verify <file>` | Checks that a signed proof receipt is genuine (works offline). |
| `makefast sql-lint <path>` | Flags SQL migrations that could lock tables and cause downtime. |
| `makefast migration-gov <path>` | Generates safer step-by-step migration plans (`pgroll` / `gh-ost`). |
| `makefast browser-prove --base <url> --candidate <url>` | Compares screenshots of old vs. new pages with zero flaky diffs. |
| `makefast browser-export-playwright <session.json>` | Turns a recorded browser session into a standard Playwright `.spec.ts` test. |

---

## Speed, CI & Debugging

| Command | What it does |
| :--- | :--- |
| `makefast profile compare ...` | Manually compares an old vs. new command or URL and suggests server sizing. |
| `makefast profile hardware` | Prints your machine's CPU, RAM, disk, and speed score. |
| `makefast profile sandbox-run --target <size> -- <cmd>` | Runs a command inside a smaller simulated server (e.g. `aws-fargate-nano` or `1:512`). |
| `makefast ci init [--provider github\|gitlab] --write` | Creates a fast, cached CI workflow wired with Makefast PR checks. |
| `makefast ci optimize [--verify] [--write]` | Finds slow bottlenecks in your CI workflow, writes a faster parallel version (keeping all tests), and can test the speedup on two copies. |
| `makefast run-workflow ...` / `replay-workflow <bundle>` | Runs GitHub Actions workflows locally with step snapshots (stops on unknown third-party actions). |
| `makefast mcp` | Starts the 18-tool local server for Claude Code, Cursor, or Codex. (HTTP mode `--http <addr>` requires `--token` or `--oauth-issuer`.) |
| `makefast aws-emulator` | Starts a local simulator for 9 AWS services (`S3`, `SQS`, `DynamoDB`, `STS`, `KMS`, `SecretsManager`, `SSM`, `IAM`, `EventBridge`) on port `4566`. |
| `makefast incident ...` | Replays a production alert on a pre-crash copy to reproduce the bug and verify a fix. |
| `makefast agent ...` | Runs sandboxed automated fixes with no internet access. |

---

## Team & Cloud Commands (Optional)

| Command | What it does |
| :--- | :--- |
| `makefast serve` / `makefast worker` | Runs the optional team server (needs `--webhook-secret` + `--agent-token`, or `--insecure-no-auth`) and private-network workers. |
| `makefast up --cloud aws --aurora-only --aurora-cluster <id>` | Generates least-privilege AWS GitHub OIDC + Aurora fast-clone IAM OpenTofu files (drop `--aurora-only` for full VPC fork pool). ([Guide](aws-aurora.md)) |
| `makefast autoscale` | Generates Kubernetes node autoscaling files for AWS, GCP, or Azure. |
| `makefast drift` | Finds cloud resources that don't match your repo and writes clean `import` code. |
| `makefast policy` / `makefast wasm-check` | Runs custom safety rules against plans or test results. |
| `makefast rollout` | Canary checks, feature flags, flaky test tracking, and smart merge queues. |
| `makefast telemetry gateway` | Collects traces, metrics, and logs locally or sends them to ClickHouse. |
| `makefast reapi-cache [--write-token <tok>] [--read-only-untrusted]` | Runs a shared remote build cache server. |
| `makefast audit` / `makefast changelog` | Views and verifies signed action and change logs. |

---

## Handy Examples

```bash
# Start local dashboard + live reload + local AWS simulator
./scripts/dev-start.sh --root ./my-service --with-emulator

# Profile your branch and save generated tests to a folder
makefast --root ./my-service profile auto --rounds 5 --export-tests tests/generated

# Verify a signed PR receipt offline
makefast receipt-verify ./proof-receipt.json

# Run Makefast's 12-stage self-test suite
bash harness/run-proven.sh
```
