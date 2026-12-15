# Command Cheat Sheet

Every command accepts these global flags (put them **before** the subcommand):
- `--root <folder>` — which project folder to run against (defaults to current folder)
- `--no-prompt` — never ask interactive questions (handy for CI)
- `--json` — print machine-readable JSON instead of human text

---

## Everyday Commands (Start Here)

| Command | What it does |
| :--- | :--- |
| `makefast init [--ci] [--force]` | Scans your project (Docker, Compose, Terraform/OpenTofu) and writes a starter `makefast.toml`. Add `--ci` to also create `.github/workflows/makefast.yml`. ([Full guide](init.md)) |
| `makefast plan [--dir <path>] [--github-pr <n>]` | Previews Terraform/OpenTofu changes without locking state, hides secrets, and optionally updates one clean PR comment. ([Full guide](plan.md)) |
| `makefast profile auto [--rounds 5]` | Inspects your Git diff, finds affected routes and tests, and compares your branch against `main` on two isolated copies (latency, memory, build time). |
| `makefast ui --token <tok>` *(or `--insecure-no-auth`)* | Opens the built-in offline web dashboard on `127.0.0.1:8789`. Requires `--token` (`MAKEFAST_UI_TOKEN`) unless `--insecure-no-auth` is explicitly passed for local loopback use. |
| `makefast tui [--once]` | Opens a live terminal dashboard inside your shell. |
| `makefast status` | Shows running copies, recent test verdicts, open alerts, queued jobs, and your signing key. |

---

## Cloning, Replaying & Testing

| Command | What it does |
| :--- | :--- |
| `makefast fork create <name> [--compute auto\|process\|criu\|firecracker]` | Creates a safe, isolated copy of your database and/or running app (private data scrubbed, internet blocked). |
| `makefast fork list` / `destroy <name>` | Lists active copies or deletes a copy and frees its disk space. |
| `makefast record --upstream <url> --corpus-out <file>` | Records real HTTP requests through a local proxy into a replay file (sensitive headers scrubbed). |
| `makefast replay --corpus <file> --target <url> [--runs 3]` | Replays saved requests against a copy to confirm responses match. |
| `makefast prove [--corpus <file>] [--migrations <dir>] [--github-pr <n>]` | Runs a full PR check (requires real replay, browser, or migration evidence) and signs a tamper-proof `Ed25519` receipt. |
| `makefast receipt-verify <file>` | Verifies a signed proof receipt offline. |
| `makefast sql-lint <path>` | Checks SQL migration files for statements that could lock tables and cause downtime. |
| `makefast migration-gov <path>` | Generates zero-downtime expand-contract plans (`pgroll` / `gh-ost`). |
| `makefast browser-prove --base <url> --candidate <url>` | Takes pixel-repeatable screenshots of old vs. new pages and highlights visual differences. |
| `makefast browser-export-playwright <session.json>` | Turns a recorded browser session into a standard Playwright `.spec.ts` test. |

---

## Speed & CI Optimization

| Command | What it does |
| :--- | :--- |
| `makefast profile compare ...` | Manually compares a baseline and candidate command/URL with hardware-calibrated sizing advice. |
| `makefast profile hardware` | Prints your machine's CPU, RAM, disk, load average, and speed score. |
| `makefast profile sandbox-run --target <size> -- <cmd>` | Runs a command inside a simulated smaller server (e.g. `aws-fargate-nano` or `1:512` for 1 CPU / 512 MB RAM). |
| `makefast ci init [--provider github\|gitlab] --write` | Creates a fast, cached CI workflow wired up with Makefast PR checks. |
| `makefast ci optimize [--verify] [--write]` | Finds bottlenecks in your existing CI workflow, writes a faster parallel version (keeping 100% of tests), and can verify the speedup on two copies. |
| `makefast run-workflow ...` | Runs a GitHub Actions workflow locally with step snapshots. Fails closed on unsupported external `uses:` actions and only signs provenance when the run passes. |
| `makefast replay-workflow <bundle>` | Replays a recorded workflow bundle locally (optionally resuming from `--resume-step <n>`). |

---

## AI Tools, Local AWS & Incident Debugging

| Command | What it does |
| :--- | :--- |
| `makefast mcp` | Starts the 18-tool MCP server over local stdio for Claude Code, Cursor, or Codex. |
| `makefast mcp --http <addr> --token <tok>` | Serves MCP over Streamable HTTP (requires `--token` or `--oauth-issuer https://...` + `--oauth-audience`; refuses unauthenticated startup). |
| `makefast aws-emulator [--bind 127.0.0.1:4566]` | Starts a local simulator for 9 AWS services (`S3`, `SQS`, `DynamoDB`, `STS`, `KMS`, `SecretsManager`, `SSM`, `IAM`, `EventBridge`). |
| `makefast incident ...` | Replays a production alert (PagerDuty, Datadog, or OpenTelemetry) on a pre-crash copy to reproduce the bug and verify a fix. |
| `makefast agent ...` | Runs OS-sandboxed automated remediation with no internet access. |

---

## Cloud & Team Operations (Optional)

| Command | What it does |
| :--- | :--- |
| `makefast serve --bind <addr> --webhook-secret <s1> --agent-token <s2>` | Starts the central team server (SQLite or `--database-url <postgres>`, optional paired `--oidc-issuer` + `--oidc-audience`). Requires secrets unless `--insecure-no-auth` is passed. |
| `makefast worker --control-plane <url> --token <tok>` | Starts an outbound-only TLS 1.3 private-network worker daemon. |
| `makefast up` / `makefast autoscale` | Generates OpenTofu and Kubernetes autoscaling files for AWS, GCP, or Azure (workers mount `/var/lib/makefast/cow-pool`). |
| `makefast drift` | Finds cloud resources that drifted from your repo and generates clean `import` HCL. |
| `makefast policy` / `makefast wasm-check` | Evaluates CEL or WebAssembly policy rules against plans or proof bundles. |
| `makefast rollout` | Canary health checks, feature flags (`flagd`), flaky test tracking, and smart merge queues. |
| `makefast telemetry gateway` | Collects traces/metrics/logs locally or forwards them to ClickHouse. |
| `makefast reapi-cache --bind <addr> [--write-token <tok>] [--read-only-untrusted]` | Starts a shared Bazel REAPI v2 build cache server with optional write-token protection. |
| `makefast audit` / `makefast changelog` | Inspects and verifies signed operator and change logs. |

---

## Common Recipes

```bash
# Start local dashboard + hot reload + AWS simulator in one command
./scripts/dev-start.sh --root ./my-service --with-emulator

# Profile your branch and save synthesized tests to a folder
makefast --root ./my-service profile auto --rounds 5 --export-tests tests/generated

# Verify a signed PR receipt offline
makefast receipt-verify ./proof-receipt.json

# Run Makefast's full 12-stage self-verification harness
bash harness/run-proven.sh
```
