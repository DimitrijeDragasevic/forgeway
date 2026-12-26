# How Forgeway Works

Forgeway is built around three plain ideas:

1. **Your Git repo stays in charge** — plain config and infrastructure files, no lock-in.
2. **Copies are fast and private** — real user info is scrubbed, and copies have no internet access.
3. **Behavior and speed are checked separately** — so tracking tools never mess up your speed numbers.

![How Forgeway Tests a Change Before You Merge](assets/architecture-flow.svg)

---

## Why Separate Behavior Checks from Speed Checks?

When we measured real apps (see [`measurements/`](../measurements/README.md)), we ran into a simple fact: **anything that makes a program repeat 100% identically also slows it way down.**

- Running requests one at a time cuts multi-user throughput by **91%**.
- Watching every OS call cuts throughput by **63%**.
- Even just recording HTTP traffic through a proxy cuts throughput by **41%–42%**.

So Forgeway runs two separate checks on identical copies of your app:

| Check | Question it answers | What Forgeway does |
| :--- | :--- | :--- |
| **1. Behavior** | *"Did anything break?"* | Freezes clocks and random numbers, replays recorded requests (including optional canonical JSON + SSE cassettes for LLM APIs), diffs post-state database tables & foreign keys, enforces declarative `[[invariants]]` (SQL, CEL, Wasm) and external prover suites (`[[verify.suites]]`), optionally explores edge-case API sequences (`--explore`), proves concurrent routes have no race bugs (`--prove-races`), fuzzes frontend UI boundary states (`--browser-fuzz`), mutation-tests changed lines across parallel copies (`--mutate`), checks database migrations for table locks, and compares browser screenshots pixel by pixel. |
| **2. Speed** | *"Did it get slower or heavier?"* | Turns off proxies and frozen clocks. Runs old and new code side by side in interleaved `A-B-B-A` rounds at full speed, computing Hodges–Lehmann median shifts, Bootstrap confidence intervals, and Wald's SPRT decisions on response times alongside memory, build time, SQL/CPU traces, and OpenTelemetry `gen_ai.*` spans (LLM latency, cost/req, tokens/req, agent handoffs, guardrails, and external evals). |

`forgeway compare` orchestrates both checks in one run and combines them into a single **Why This PR Failed** report and **signed summary** (using `Ed25519` signing so nobody can fake or edit the results) posted to your pull request and local dashboard.

---

## Two Ways to Run It

- **On your laptop or in CI (default):** Run the single `forgeway` binary (`forgeway compare`, `forgeway fork`, `forgeway prove`). Everything saves locally in SQLite, with a **12-tool Verification Oracle & native single-file MCP App UI** (`ui://forgeway/console.html` via `forgeway mcp --ui-apps` and the portable [`plugin/`](../plugin/README.md) bundle for Antigravity, Claude App, and Codex; pass `--platform-tools` for all 25 enterprise tools), plus an offline HTTP fallback (`forgeway ui`) and terminal view (`forgeway platform tui`).
- **For a larger team or private cloud:** Use `forgeway platform serve` (central server using PostgreSQL) and `forgeway platform worker` on your cloud machines. Workers connect *out* to the server, so you never have to open inbound firewall ports into your network.

---

## Tested Against Real Tools (No Fake Mocks)

Forgeway tests itself against real software instead of faking it:
- A **12-stage end-to-end test suite** (`bash harness/run-proven.sh`) runs the real binary against a sample repo inside a VM.
- **30+ Model-Based, Property-Based, Differential, and Geometric Proof suites** across Rust crates and `ui/` exercise randomized state machines and choice-sequence shrinkers against real git repos, SQLite WAL stores, MCP stdio/HTTP servers, OS sandboxes, and PR failure reports.
- Integration tests run real **PostgreSQL 17** (including live `pg_locks` migration proving), real **headless Chrome**, real **OpenTofu / Terraform**, and real **OS sandboxes**.

---

## Codebase Map

The repo has 17 Rust packages under `crates/` plus the React dashboard in `ui/`, split into four areas:

| Area | Folders | What they handle |
| :--- | :--- | :--- |
| **CLI & Dashboard** | `fw-cli`, `fw-protocol`, `fw-ui`, `ui/`, `plugin/` | Command-line tool, `forgeway.toml` config, single-file MCP App & HTTP React console, terminal UI, and portable Antigravity/Claude/Codex plugin. |
| **Copies, Replay & Checks** | `fw-fork`, `fw-replay`, `fw-browser`, `fw-gate` | Instant disk/app copies, data scrubbing, traffic replay, screenshot diffs, migration checks, and signed PR results. |
| **CI, Agents & Integrations** | `fw-runner`, `fw-agent`, `fw-incident`, `fw-forge-mcp` | Local GitHub Actions runs, CI speedup tool, sandboxed auto-profiling, bug reproduction, PR comments, Slack, and AI editor tools (MCP). |
| **Cloud, Tracing & Team Server** | `fw-cloud`, `fw-drift`, `fw-rollout`, `fw-telemetry`, `fw-control`, `fw-worker` | Terraform/OpenTofu plans, cloud setup files, request waterfalls & CPU profiling, local AWS simulator, and optional team server/workers. |

For how Forgeway keeps untrusted code and data safe, see [docs/security.md](security.md). For the full crate-by-crate implementation and real-runtime test breakdown, see [docs/e2e-platform-status.md](e2e-platform-status.md).
