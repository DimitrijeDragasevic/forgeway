# How Forgeway Works

Forgeway is built around three plain ideas:

1. **Your Git repo stays in charge** — plain config (`forgeway.toml`), standard migrations, and your real tests, with no vendor lock-in.
2. **Copies are fast and private** — real user info is scrubbed, and copies have no internet access.
3. **Behavior and speed are checked separately** — so tracking tools never mess up your speed numbers.

![How Forgeway Tests a Change Before You Merge](assets/architecture-flow.svg)

---

## Why Separate Behavior Checks from Speed Checks?

When we measured real apps (see [`measurements/`](../measurements/README.md)), we ran into a simple fact: **anything that makes a program repeat 100% identically also slows it way down.**

- Running requests one at a time cuts multi-user throughput by up to **91%** (Go, 16 clients; 58% in Python).
- Watching every OS call cuts throughput by up to **63%** (Go, 16 clients).
- Even just recording HTTP traffic through a proxy cuts throughput by **41%–42%** (Go and single-client Python).

So Forgeway runs two separate checks on identical copies of your app:

| Check | Question it answers | What Forgeway does |
| :--- | :--- | :--- |
| **1. Behavior** | *"Did anything break?"* | Freezes clocks and random numbers, replays recorded requests (including optional canonical JSON + SSE cassettes for LLM APIs), diffs post-state database tables & foreign keys, enforces declarative `[[invariants]]` (SQL, CEL, Wasm) and external prover suites (`[[verify.suites]]`), optionally explores edge-case API sequences (`--explore`), proves concurrent routes have no race bugs (`--prove-races`), fuzzes frontend UI boundary states (`--browser-fuzz`), mutation-tests changed lines across parallel copies (`--mutate`), checks SQL migrations for table locks (including live `pg_locks`), and compares browser screenshots pixel by pixel. |
| **2. Speed & System Diff** | *"Did it get slower or heavier?"* | Turns off proxies and frozen clocks. Runs old and new code side by side in interleaved `A-B-B-A` rounds at full speed, computing Hodges–Lehmann median shifts, Bootstrap confidence intervals, Wald's SPRT decisions, before-vs-after full-system telemetry graphs (`SystemDiffGraph`), memory/build deltas, SQL/CPU traces, and OpenTelemetry `gen_ai.*` spans (LLM latency, cost/req, tokens/req, agent handoffs, and guardrails). |

`forgeway verify --auto` (aliases: `compare`, `check`) routes checks automatically from your git diff, runs both planes, and combines them into a single **Why This PR Failed** report and **signed summary** (Ed25519 DSSE receipt so nobody can fake or edit the results) written for your pull request (via `--markdown-out` / GitHub Actions job summary, or PR/MR comments via `forgeway prove`) and local dashboard.

---

## How You Run It

- **Locally in your terminal or IDE (default):** Run the single `forgeway` binary (`forgeway verify --auto`, `forgeway fork`, `forgeway sql-prove`, `forgeway prove`). Everything saves locally in SQLite, with a **2-tool Focused MCP server** (`verify_change`, `sandbox`) and native single-file **MCP App UI** (`ui://forgeway/console.html`, adding **5 app-only** workbench tools with `--ui-apps` via [`plugin/`](../plugin/README.md) for Antigravity, Claude App, Codex, Cursor, and VS Code; pass `--oracle-tools` for all 12 granular tools or `--core-tools` for the 6 foundational tools), plus an offline HTTP fallback (`forgeway ui`) and terminal view (`forgeway tui`).
- **In GitHub Actions CI:** Drop the 6-input [`action.yml`](../action.yml) (`root`, `base`, `focus`, `migrations`, `live-db`, `forgeway-version`) into your PR workflow to enforce pre-merge verification automatically.
- **For teams & private clouds:** Multi-tenant dashboards, outbound VPC worker pools, and SSO/OIDC RBAC are available separately through commercial Forgeway Team / Private Cloud.

---

## Tested Against Real Tools (No Fake Mocks)

Forgeway tests itself against real software instead of faking it:
- A **7-stage core end-to-end test suite** (`bash harness/run-proven.sh`, `harness/proven = 7`) runs the real binary against a sample repo inside a VM.
- **30+ Model-Based, Property-Based, Differential, and Geometric Proof suites** across Rust crates and `ui/` exercise randomized state machines and choice-sequence shrinkers against real git repos, SQLite WAL stores, MCP stdio/HTTP servers, OS sandboxes, and PR failure reports.
- Integration tests run real **PostgreSQL 16/17** (including live `pg_locks` migration proving), real **headless Chrome**, and real **OS sandboxes** (`sandbox-exec` / `bubblewrap`).

---

## Codebase Map

The repository contains **11 core Rust crates** under `crates/` plus the React dashboard in `ui/` and portable IDE bundle in `plugin/`:

| Area | Folders | What they handle |
| :--- | :--- | :--- |
| **CLI, Config & Console** | `fw-cli`, `fw-protocol`, `fw-ui`, `ui/`, `plugin/` | Command-line tool, `forgeway.toml` config & `SystemDiffGraph` contracts, `net_guard` SSRF protection, single-file MCP App & HTTP React console, terminal UI, and portable Antigravity/Claude/Codex plugin. |
| **Copies, Replay & Browser** | `fw-fork`, `fw-replay`, `fw-browser` | Instant disk/app copies (APFS/Btrfs/ZFS/XFS, Aurora/Neon, CRIU/Firecracker), PII masking, 1% FK subsetting, traffic replay, DB state diffing, property exploration, race proving, and deterministic headless Chrome diffs & UI boundary fuzzing. |
| **Gates, Verification & Telemetry** | `fw-gate`, `fw-verify`, `fw-telemetry` | SQL migration hazard linting & `pgroll`/`gh-ost` plans, Ed25519 DSSE receipts & changelogs, TIA & flaky quarantine, CEL/Wasm policy checks (`wasmtime` 49), OTLP collector, `PgWireProxy`, `SystemDiffGraph`, `A-B-B-A` statistical profiler, `gen_ai.*` budgets, and local 9-service AWS emulator. |
| **Agents & MCP** | `fw-agent`, `fw-forge-mcp` | OS-level network-denied sandboxes (`sandbox-exec`/`bubblewrap`), diff-scoped CoW mutation testing, `auto_measure`, `GitInject` quarantine, GitHub/GitLab/Slack adapters, and the MCP stdio/HTTP server. |

For how Forgeway keeps untrusted code and data safe, see [docs/security.md](security.md). For the full crate-by-crate implementation and real-runtime test breakdown, see [docs/e2e-platform-status.md](e2e-platform-status.md).
