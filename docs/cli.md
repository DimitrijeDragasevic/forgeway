# Command Cheat Sheet

Every command accepts:
- `--root <folder>` — which project folder to run against (defaults to current folder)
- `--no-prompt` — never ask interactive questions (handy for CI)
- `--json` — print machine-readable JSON instead of human text

---

## Everyday Commands (Start Here)

| Command | What it does |
| :--- | :--- |
| `makefast init` | Scans your project (Docker, Compose, Terraform/OpenTofu) and writes a starter `makefast.toml`. Add `--ci` to also create a GitHub Actions workflow. ([Full guide](init.md)) |
| `makefast plan` | Previews your Terraform/OpenTofu infrastructure changes safely without locking state, hides secrets, and can post a clean summary to a PR with `--github-pr <num>`. ([Full guide](plan.md)) |
| `makefast profile auto` | Looks at your Git diff, finds the affected routes and tests, and compares your branch against `main` on two isolated copies (speed, memory, and build time). |
| `makefast ui` | Opens the built-in local web dashboard at `http://127.0.0.1:8789`. Works completely offline. |
| `makefast tui` | Opens a live terminal dashboard inside your shell. |
| `makefast status` | Shows running copies, recent test verdicts, open alerts, and queued jobs. |

---

## Cloning, Replaying & Testing

| Command | What it does |
| :--- | :--- |
| `makefast fork create <name>` | Creates a safe, isolated copy of your database and/or running app (private data scrubbed, internet blocked). |
| `makefast fork list` / `destroy <name>` | Lists active copies or deletes a copy and frees its disk space. |
| `makefast record --upstream <url> --corpus-out <file>` | Records real HTTP requests through a local proxy into a replay file (sensitive headers scrubbed). |
| `makefast replay --corpus <file> --target <url>` | Replays saved requests against a copy to make sure responses match. |
| `makefast prove` | Runs a full PR check (replay diffs, database lock check, optional AI review) and signs a tamper-proof receipt. |
| `makefast receipt-verify <file>` | Verifies a signed proof receipt offline. |
| `makefast sql-lint <path>` | Checks SQL migration files for statements that could lock tables and cause downtime. |
| `makefast browser-prove --base <url> --candidate <url>` | Takes pixel-repeatable screenshots of old vs. new pages and highlights visual differences. |
| `makefast browser-export-playwright <session.json>` | Turns a recorded browser session into a standard Playwright test file (`.spec.ts`). |

---

## Speed & CI Optimization

| Command | What it does |
| :--- | :--- |
| `makefast profile compare ...` | Manually compares a baseline and candidate command/URL with hardware-calibrated sizing advice. |
| `makefast profile hardware` | Prints your machine's CPU, RAM, disk, and speed score. |
| `makefast profile sandbox-run --target <size> -- <cmd>` | Runs a command inside a simulated smaller server (e.g. `aws-fargate-nano` or `1:512` for 1 CPU / 512 MB RAM). |
| `makefast ci init [--provider github\|gitlab] --write` | Creates a fast, cached CI workflow wired up with Makefast PR checks. |
| `makefast ci optimize [--verify] [--write]` | Finds bottlenecks in your existing CI workflow, generates a faster parallel version (keeping 100% of tests), and can test the speedup on two copies. |
| `makefast run-workflow ...` | Runs a GitHub Actions workflow locally on your machine with step snapshots so you can resume mid-job. |

---

## AI Tools, Local AWS & Incident Debugging

| Command | What it does |
| :--- | :--- |
| `makefast mcp` | Starts the tool server so AI coding tools (Claude Code, Cursor, Codex) can create forks and run checks directly. |
| `makefast aws-emulator` | Starts a local simulator for 9 AWS services (`S3`, `SQS`, `DynamoDB`, `STS`, `KMS`, `SecretsManager`, `SSM`, `IAM`, `EventBridge`) on port `4566`. |
| `makefast incident ...` | Replays a production alert (PagerDuty, Datadog, or OpenTelemetry) on a pre-crash copy to reproduce the bug and test a fix. |
| `makefast agent ...` | Runs sandboxed automated fixes with no internet access. |

---

## Cloud & Team Operations (Optional)

| Command | What it does |
| :--- | :--- |
| `makefast serve` / `makefast worker` | Runs the optional team server (PostgreSQL + login auth) and private-network workers. |
| `makefast up` / `makefast autoscale` | Generates OpenTofu and Kubernetes autoscaling files for AWS, GCP, or Azure. |
| `makefast drift` | Finds cloud resources that don't match your repo and generates clean `import` code. |
| `makefast policy` / `makefast wasm-check` | Runs custom safety rules against plans or proof bundles. |
| `makefast rollout` | Canary health checks, feature flags, flaky test tracking, and smart merge queues. |
| `makefast telemetry gateway` | Collects traces/metrics/logs locally or forwards them to ClickHouse. |
| `makefast reapi-cache` | Starts a shared remote build cache server. |
| `makefast audit` / `makefast changelog` | Views and verifies signed operator and change logs. |
