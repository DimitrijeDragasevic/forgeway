# How Makefast Works

Makefast follows three simple rules:
1. **Your Git repo is the source of truth** — plain config and infrastructure files, no hidden platform lock-in.
2. **Every test copy is instant and safe** — real user data is scrubbed, and the copy has no internet access.
3. **Correctness and speed are tested separately** — so tracking tools never skew your performance numbers.

![How Makefast Tests a Change Before You Merge](assets/architecture-flow.svg)

---

## Why Test Correctness and Speed Separately?

When we benchmarked recording and replaying real apps (see [`measurements/`](../measurements/README.md)), we hit a basic physics problem: **anything that makes a program 100% repeatable also makes it much slower.**

- Running requests one at a time makes replay 100% identical, but cuts multi-user throughput by **91%**.
- Watching every system call cuts throughput by **63%**.
- Even just recording HTTP traffic through a proxy cuts throughput by **41%–42%**.

So Makefast splits every check into two separate runs on identical copies of your app:

| Check | What it answers | How it runs |
| :--- | :--- | :--- |
| **1. Correctness** | *"Did I break anything?"* | Freezes clocks and random numbers, replays recorded requests (running the old code twice and new code once to filter out random jitter), checks database migrations for table locks, and compares browser screenshots pixel-by-pixel. |
| **2. Speed** | *"Did I make it slower or heavier?"* | Turns off all tracers and proxies. Runs the old code and new code side-by-side at full native speed, measuring real response times, memory usage, build speed, and server sizing. |

Both checks combine into one **signed proof receipt** (`Ed25519` cryptographic signing so results cannot be edited or faked) that posts to your pull request and local dashboard.

---

## How Copies Stay Safe

Makefast applies four fail-closed safety layers (see [docs/security.md](security.md) for the full breakdown):

- **Fail-closed servers:** The web dashboard (`ui`), control plane (`serve`), HTTP MCP server (`mcp --http`), and build cache (`reapi-cache`) all require authentication tokens by default unless local loopback mode is explicitly requested.
- **Cut off from the outside world:** Copies have no route to the internet. Outbound API calls are answered from saved recordings (blocking anything unrecorded with `HTTP 599`) or the built-in 9-service local AWS simulator.
- **Private user data scrubbed:** Before any test or AI agent touches a database copy, Makefast replaces sensitive user fields with realistic fake values while keeping table relationships intact.
- **Sandboxed agents & safe Git:** Automated exploration (`profile auto`) and fixes run inside macOS Seatbelt or Linux `bubblewrap` with network access off, host credentials hidden, Git hooks disabled, and protected branches (`main`, `master`, `trunk`, `production`, `prod`) locked.

---

## Two Ways to Run It

- **On your laptop or CI (default):** Run the single `makefast` binary. State is stored locally in SQLite, with a built-in web dashboard (`makefast ui`), terminal UI (`makefast tui`), and 18-tool MCP server for AI coding assistants (`makefast mcp`).
- **Across a team / cloud fleet:** Run `makefast serve` (central server backed by PostgreSQL + OIDC login) and `makefast worker` inside your private cloud (`--root /var/lib/makefast/cow-pool` on mounted NVMe storage in AWS, GCP, and Azure). Workers only dial *out* over TLS 1.3, so you never open inbound firewall ports.

---

## Tested Against Real Systems (Zero Mocks)

Makefast verifies itself against real execution paths rather than fake stubs:
- **12-stage end-to-end VM harness** (`harness/proven = 12`, run via `bash harness/run-proven.sh`).
- **Real PostgreSQL 17**, **real headless Chrome**, **real OpenTofu & Terraform**, **real `ControlPlaneServer`**, and **real OS sandboxes** power the integration and E2E test suites.

---

## How the Codebase Is Organized

The repository contains 17 Rust packages (`crates/`) plus the React web dashboard (`ui/`), grouped into four areas:

### 1. App Entrypoints & UI
- `mf-cli` — The `makefast` command-line tool.
- `mf-protocol` — Shared config (`makefast.toml`) and data formats used everywhere.
- `mf-ui` & `ui/` — The offline web dashboard (bundled inside the binary) and terminal UI.

### 2. Cloning, Replaying & Checking
- `mf-fork` — Fast disk copies (`APFS`, `Btrfs`, `ZFS`, `XFS`), data scrubbing, and instant app/VM resume (`CRIU`, `Firecracker`, Neon).
- `mf-replay` — Records real HTTP traffic, replays it against copies, filters out random noise, and tests database migrations for locks.
- `mf-browser` — Runs headless Chrome with frozen clocks/randomness to catch visual regressions and export Playwright tests.
- `mf-gate` — Scores infrastructure risk, checks migration safety, runs optional AI code review (using your own keys), and signs proof receipts.

### 3. CI, Automation & Developer Tools
- `mf-runner` — Runs GitHub Actions workflows locally (failing closed on unsupported external `uses:` actions), speeds up slow CI pipelines (`ci optimize`), and provides a shared build cache.
- `mf-agent` — Sandboxed code exploration, automated before/after profiling (`profile auto`), and fix generation.
- `mf-incident` — Replays production alerts on pre-crash snapshots to reproduce bugs and verify fixes.
- `mf-forge-mcp` — Posts PR comments on GitHub/GitLab, handles Slack approvals, and connects Makefast's 18 tools to AI assistants like Claude Code or Cursor (`mcp`).

### 4. Cloud, Telemetry & Team Server
- `mf-cloud` — Runs OpenTofu/Terraform plans safely and generates AWS/GCP/Azure setup files (`makefast up`).
- `mf-drift` — Finds cloud resources that drifted from your code and runs custom policy checks (CEL & WebAssembly).
- `mf-rollout` — Safe canary rollouts, feature flags (`flagd`), flaky test tracking, and smart merge queues.
- `mf-telemetry` — Hardware-aware speed profiler, metrics/logs collector, alarms, and local 9-service AWS simulator.
- `mf-control` & `mf-worker` — Optional central team server and private-network workers.
