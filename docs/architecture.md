# How Makefast Works

Makefast follows three simple rules:
1. **Your Git repo is the source of truth** — no hidden platform lock-in.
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
| **1. Correctness** | *"Did I break anything?"* | Freezes clocks and random numbers, replays recorded requests, checks database migrations for table locks, and compares browser screenshots pixel-by-pixel. |
| **2. Speed** | *"Did I make it slower or heavier?"* | Turns off all tracers and proxies. Runs the old code and new code side-by-side at full native speed, measuring real response times, memory usage, and server sizing. |

Both checks combine into one **signed proof receipt** (using `Ed25519` cryptographic signing so results can't be faked or edited) that posts to your pull request and local dashboard.

---

## How Copies Stay Safe

- **Cut off from the outside world:** Copies have no route to the internet. Outbound API calls are answered from saved recordings or a built-in local AWS simulator (so tests can never charge a real card or email a real user).
- **Private user data scrubbed:** Before any test or AI agent touches a database copy, Makefast replaces sensitive user fields with realistic fake values while keeping table relationships intact.
- **Sandboxed agents:** When Makefast runs automated fixes or benchmarks, it locks them inside your OS's built-in sandbox (macOS Seatbelt / Linux `bubblewrap`) with no network access, and never lets them push to `main` or `production`.
- **Your own AI keys:** Any AI code review or agent step uses your own API keys—never a locked-in vendor model.

---

## Two Ways to Run It

- **On your laptop or CI (default):** Just run the `makefast` binary. Everything is stored locally in SQLite, with a built-in web dashboard (`makefast ui`), terminal UI (`makefast tui`), and tool server for AI coding assistants (`makefast mcp`).
- **Across a team / cloud fleet:** Run `makefast serve` (central server backed by PostgreSQL) and `makefast worker` inside your private cloud. Workers only dial *out* to the server, so you never have to open inbound firewall ports.

---

## How the Codebase Is Organized

The repository has 17 Rust packages (`crates/`) plus the React web dashboard (`ui/`), grouped into four areas:

### 1. App Entrypoints & UI
- `mf-cli` — The `makefast` command-line tool.
- `mf-protocol` — Shared config (`makefast.toml`) and data formats used everywhere.
- `mf-ui` & `ui/` — The offline web dashboard (bundled inside the binary) and terminal UI.

### 2. Cloning, Replaying & Checking
- `mf-fork` — Fast disk copies (`APFS`, `Btrfs`, `ZFS`, `XFS`), data scrubbing, and instant app/VM resume (`CRIU`, `Firecracker`, Neon).
- `mf-replay` — Records real HTTP traffic, replays it against copies, filters out random noise, and tests database migrations for locks.
- `mf-browser` — Runs headless Chrome with frozen clocks/randomness to catch visual regressions and export Playwright tests.
- `mf-gate` — Scores infrastructure risk, checks migration safety, runs optional AI code review, and signs proof receipts.

### 3. CI, Automation & Developer Tools
- `mf-runner` — Runs GitHub Actions workflows locally, speeds up slow CI pipelines (`ci optimize`), and provides a shared build cache.
- `mf-agent` — Sandboxed code exploration, automated before/after profiling (`profile auto`), and fix generation.
- `mf-incident` — Replays production alerts on pre-crash snapshots to reproduce bugs and verify fixes.
- `mf-forge-mcp` — Posts PR comments on GitHub/GitLab, handles Slack approvals, and connects Makefast to AI tools like Claude Code or Cursor (`mcp`).

### 4. Cloud, Telemetry & Team Server
- `mf-cloud` — Runs OpenTofu/Terraform plans safely and generates cloud setup files (`makefast up`).
- `mf-drift` — Finds cloud resources that drifted from your code and runs custom policy checks.
- `mf-rollout` — Safe canary rollouts, feature flags, flaky test tracking, and smart merge queues.
- `mf-telemetry` — Hardware-aware speed profiler, metrics/logs collector, alarms, and local AWS simulator.
- `mf-control` & `mf-worker` — Optional central server and private-network workers for larger teams.
