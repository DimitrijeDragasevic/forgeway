# How Makefast Works

Makefast is built around three plain ideas:

1. **Your Git repo stays in charge** — plain config and infrastructure files, no lock-in.
2. **Copies are fast and private** — real user info is scrubbed, and copies have no internet access.
3. **Behavior and speed are checked separately** — so tracking tools never mess up your speed numbers.

![How Makefast Tests a Change Before You Merge](assets/architecture-flow.svg)

---

## Why Separate Behavior Checks from Speed Checks?

When we measured real apps (see [`measurements/`](../measurements/README.md)), we ran into a simple fact: **anything that makes a program repeat 100% identically also slows it way down.**

- Running requests one at a time cuts multi-user throughput by **91%**.
- Watching every OS call cuts throughput by **63%**.
- Even just recording HTTP traffic through a proxy cuts throughput by **41%–42%**.

So Makefast runs two separate checks on identical copies of your app:

| Check | Question it answers | What Makefast does |
| :--- | :--- | :--- |
| **1. Behavior** | *"Did anything break?"* | Freezes clocks and random numbers, replays recorded requests (running the old code twice and new code once so random jitter gets filtered out), checks database migrations for table locks, and compares browser screenshots pixel by pixel. |
| **2. Speed** | *"Did it get slower or heavier?"* | Turns off proxies and frozen clocks. Runs old and new code side by side at full speed, measuring response times, memory, build time, and capturing request timelines (showing which SQL query or CPU function caused a slowdown). |

Both checks combine into a single **signed summary** (using `Ed25519` signing so nobody can fake or edit the results) posted to your pull request and local dashboard.

---

## Two Ways to Run It

- **On your laptop or in CI (default):** Run the single `makefast` binary. Everything saves locally in SQLite, with a built-in web dashboard (`makefast ui`), terminal view (`makefast tui`), and 18 tools for AI coding editors (`makefast mcp`).
- **For a larger team or private cloud:** Run `makefast serve` (central server using PostgreSQL) and `makefast worker` on your cloud machines. Workers connect *out* to the server, so you never have to open inbound firewall ports into your network.

---

## Tested Against Real Tools (No Fake Mocks)

Makefast tests itself against real software instead of faking it:
- A **12-stage end-to-end test suite** (`bash harness/run-proven.sh`) runs the real binary against a sample repo inside a VM.
- Integration tests run real **PostgreSQL 17**, real **headless Chrome**, real **OpenTofu / Terraform**, and real **OS sandboxes**.

---

## Codebase Map

The repo has 17 Rust packages under `crates/` plus the React dashboard in `ui/`, split into four areas:

| Area | Folders | What they handle |
| :--- | :--- | :--- |
| **CLI & Dashboard** | `mf-cli`, `mf-protocol`, `mf-ui`, `ui/` | Command-line tool, `makefast.toml` config, offline web dashboard, and terminal UI. |
| **Copies, Replay & Checks** | `mf-fork`, `mf-replay`, `mf-browser`, `mf-gate` | Instant disk/app copies, data scrubbing, traffic replay, screenshot diffs, migration checks, and signed PR results. |
| **CI, Agents & Integrations** | `mf-runner`, `mf-agent`, `mf-incident`, `mf-forge-mcp` | Local GitHub Actions runs, CI speedup tool, sandboxed auto-profiling, bug reproduction, PR comments, Slack, and AI editor tools (MCP). |
| **Cloud, Tracing & Team Server** | `mf-cloud`, `mf-drift`, `mf-rollout`, `mf-telemetry`, `mf-control`, `mf-worker` | Terraform/OpenTofu plans, cloud setup files, request waterfalls & CPU profiling, local AWS simulator, and optional team server/workers. |

For how Makefast keeps untrusted code and data safe, see [docs/security.md](security.md).
