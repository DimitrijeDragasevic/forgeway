# CLI Reference

Every command supports `--root <dir>` (target repository), `--no-prompt` (CI/headless), and `--json` (machine-readable output).

---

## 1. Setup & Infrastructure Plans

| Command | What it does |
| :--- | :--- |
| `makefast init [--ci] [--force]` | Scans the repo for IaC, Dockerfiles, and Compose files, then writes a minimal `makefast.toml`. Pass `--ci` to also generate `.github/workflows/makefast.yml`. See [docs/init.md](init.md). |
| `makefast plan [--dir <path>] [--github-pr <n>]` | Runs OpenTofu or Terraform (`-lock=false`), redacts sensitive values and copies, and optionally posts/updates a single PR comment. See [docs/plan.md](plan.md). |
| `makefast status` | Prints active forks, recent proof verdicts, open incidents, queued jobs, and the local Ed25519 public key. |

---

## 2. Fork, Replay & Correctness Proof

| Command | What it does |
| :--- | :--- |
| `makefast fork create <id> [--compute auto\|process\|criu\|firecracker]` | Creates an isolated CoW fork of your database and/or service with automatic PII masking and sealed egress. |
| `makefast fork list` / `makefast fork destroy <id>` | Lists active forks or tears down a fork and reclaims its CoW storage. |
| `makefast record --upstream <url> --corpus-out <file>` | Runs a scrubbing HTTP reverse proxy to capture real traffic into a replay corpus. |
| `makefast replay --corpus <file> --target <url> [--runs 3]` | Replays a recorded HTTP corpus against a fork to verify repeatable responses. |
| `makefast prove [--corpus <file>] [--migrations <dir>] [--github-pr <n>]` | Runs Tri-Fork noise-subtracted replay, SQL lock checks, optional AI Review Council, signs an Ed25519 DSSE receipt, and renders the PR proof. |
| `makefast receipt-verify <receipt.json>` | Verifies an Ed25519 DSSE (`in-toto` v1) audit receipt offline. |
| `makefast sql-lint <path>` | Lints PostgreSQL migrations for zero-downtime lock hazards. |
| `makefast migration-gov <path>` | Generates expand-contract (`pgroll` / `gh-ost`) migration plans. |
| `makefast browser-prove --base <url> --candidate <url>` | Runs headless Chrome with virtual time + fixed RNG to generate pixel-accurate visual diffs. |
| `makefast browser-export-playwright <session.json>` | Converts a recorded browser session into a runnable `@playwright/test` `.spec.ts` file. |

---

## 3. Performance Profiling & CI Optimization

| Command | What it does |
| :--- | :--- |
| `makefast profile auto [--rounds 5] [--concurrency 4]` | Explores your git diff, discovers affected routes/tests, and runs an isolated dual-fork A/B latency, RSS, and build comparison. |
| `makefast profile compare ...` | Runs a manual baseline-vs-candidate A/B profile with hardware calibration and machine-sizing recommendations. |
| `makefast profile hardware` | Detects host CPU, RAM, disk, load average, and normalized compute index. |
| `makefast profile sandbox-run --target <preset> -- <cmd>` | Benchmarks a command under constrained target presets (e.g. `aws-fargate-nano`, `aws-t4g-small`, or `<vcpus>:<ram_mb>`). |
| `makefast ci init [--provider github\|gitlab] [--write]` | Generates a parallelized, cached CI workflow wired with `profile auto` and DSSE proof gating. |
| `makefast ci optimize [--verify] [--write]` | Analyzes an existing CI workflow's critical path, synthesizes a faster parallel/cached version (keeping 100% of tests), and optionally verifies the speedup across dual CoW forks. |
| `makefast run-workflow ...` / `makefast replay-workflow <bundle>` | Runs GitHub Actions workflows locally with CoW step snapshots and deterministic replay. |

---

## 4. Interfaces, Agents & Local Services

| Command | What it does |
| :--- | :--- |
| `makefast ui [--bind 127.0.0.1:8789]` | Serves the embedded offline-capable React Web Console + PWA. |
| `makefast tui [--tab overview\|forks\|runs\|incidents\|receipts]` | Launches the live `ratatui` Terminal UI (add `--once` for a single snapshot frame). |
| `makefast mcp [--http <addr>]` | Starts the MCP server over stdio (default) or HTTP so Claude Code, Cursor, or Codex can run forks and proofs directly. |
| `makefast aws-emulator [--bind 127.0.0.1:4566]` | Starts the local 9-service AWS emulator (`S3`, `SQS`, `DynamoDB`, `STS`, `KMS`, `SecretsManager`, `SSM`, `IAM`, `EventBridge`). |
| `makefast agent ...` | Runs OS-sandboxed autonomous remediation or `GitInject` input quarantine. |
| `makefast incident ...` | Reproduces PagerDuty/Datadog/OTel alerts on pre-incident CoW snapshots and generates proven fixes. |

---

## 5. Cloud, Fleet & Operations

| Command | What it does |
| :--- | :--- |
| `makefast serve --bind <addr> --database-url <pg>` | Starts the team HTTP/SSE Control Plane (PostgreSQL job queue, OIDC/JWKS auth, OpenAPI 3.1, signed audit log). |
| `makefast worker --control-plane <url> --token <tok>` | Starts an outbound-only TLS 1.3 VPC worker daemon. |
| `makefast up ...` / `makefast autoscale --cloud aws\|gcp\|azure` | Generates OpenTofu BYOC fork-pool, OIDC, Flux GitOps, and Kubernetes node autoscaling manifests. |
| `makefast drift ...` | Detects cloud drift across AWS/GCP/Azure/K8s and emits `0-diff` OpenTofu `import` HCL. |
| `makefast policy` / `makefast wasm-check` | Evaluates CEL or fuel-metered WebAssembly (`wasmtime`) policy checks. |
| `makefast rollout ...` | Canary SLO analysis, `flagd`/OFREP feature-flag server, bisecting merge queue, TIA, and flaky quarantine. |
| `makefast telemetry gateway` | Starts the OTLP HTTP/gRPC gateway with ClickHouse export, PromQL queries, and alarms. |
| `makefast reapi-cache [--bind 127.0.0.1:8980]` | Starts the Bazel REAPI v2 content-addressable build cache server. |
| `makefast audit` / `makefast changelog` | Inspects and verifies tamper-evident Ed25519-signed operator and change logs. |
