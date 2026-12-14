# Architecture

Makefast is built around a simple rule: **Git is the source of truth, forks are cheap and sealed, and correctness is measured separately from performance.**

![Makefast Split-Plane Architecture](assets/architecture-flow.svg)

---

## Why Split-Plane Verification?

Early measurements in [`measurements/`](../measurements/README.md) exposed a core conflict: you cannot measure both **exact determinism** and **real performance** in the same execution mode.

- Serializing requests (`c=1`) makes single-client replay `100/100` exact, but collapses Go 16-client throughput by **91%** and inflates p99 latency by **512%**.
- Syscall trapping (`ptrace` / gVisor) cuts throughput by **63%**.
- Recording traffic through an intercepting proxy reduces throughput by **41%–42%**.

Makefast solves this by splitting verification into two independent planes over the same CoW fork:

| Plane | Goal | How it runs | What it proves |
| :--- | :--- | :--- | :--- |
| **Plane 1: Correctness** | Catch functional, data, and visual bugs | Controlled clocks, sealed egress stubs, Tri-Fork (`Base-A` / `Base-B` / `Candidate`) noise subtraction, stock headless Chrome with virtual time + fixed RNG | Changed HTTP responses, SQL migration lock hazards (`pg_locks`), pixel/DOM regressions |
| **Plane 2: Performance** | Measure real speed and resource cost | Unperturbed multi-core execution (zero `ptrace`, zero virtual clocks), interleaved `A-B-B-A` trials on identical CoW topology | Real p50/p95/p99 latency, throughput, peak RSS, build timing, and machine sizing |

Both planes feed into a single **Ed25519 DSSE (`in-toto` v1) signed receipt** that can be verified offline (`makefast receipt-verify`) and posted to pull requests, the Web Console, or MCP clients.

---

## Security & Isolation Boundaries

1. **Sealed Egress.** Forks have no route to production or third-party APIs. Outbound HTTP requests are answered from recorded stubs (returning `HTTP 599` on unrecorded egress) or the built-in local AWS emulator.
2. **PII Masking.** Relational databases are masked with primary-key and foreign-key preservation (`ShadowMasker`) inside the fork before tests or agents touch them.
3. **Sandboxed Execution.** Autonomous remediation and benchmark synthesis run inside OS sandboxes (macOS Seatbelt `sandbox-exec` / Linux `bubblewrap`) with network access disabled, and never push directly to protected branches (`main`, `master`, `trunk`, `production`, `prod`).
4. **Plain Code, Customer-Owned AI.** Generated infrastructure is standard OpenTofu/Terraform HCL and workflow YAML in your repository. AI review and remediation calls use your own keys/endpoints (BYOK).

---

## Deployment Modes

Makefast runs from the same binary in two topologies:

- **Local / Single-Node (default):** Runs directly on a developer laptop or CI runner with an embedded SQLite WAL store, local CoW forks, embedded Web Console (`makefast ui`), Terminal UI (`makefast tui`), and local MCP server (`makefast mcp`).
- **Team / Fleet Mode:** Adds the HTTP/SSE Control Plane (`makefast serve` backed by PostgreSQL + OIDC/JWKS) and outbound-only TLS 1.3 VPC workers (`makefast worker`) that dial out to the control plane and verify Ed25519-signed job envelopes without opening inbound VPC ports.

---

## Workspace Crates (Grouped by Layer)

The workspace contains 17 Rust crates plus the React/TypeScript frontend in [`ui/`](../ui/). Instead of memorizing all 17 crates, think of them in four layers:

### 1. Core Contracts & Entrypoints
| Crate | Role |
| :--- | :--- |
| `mf-protocol` | Shared `makefast.toml` schema, domain models, DSSE receipt types, and core traits. |
| `mf-cli` | Unified `makefast` binary (`clap` CLI, interactive prompts, `--json` mode) and engine orchestrator. |
| `mf-ui` & `ui/` | React 19 + TypeScript + Vite Web Console (embedded via `rust-embed` for offline use), Web Push, and `ratatui` TUI. |

### 2. Fork, Replay & Proof Engine
| Crate | Role |
| :--- | :--- |
| `mf-fork` | Copy-on-Write storage (`APFS`, `Btrfs`, `ZFS`, `XFS`), PK/FK-preserving PII masker, CRIU & Firecracker snapshot drivers, pre-warmed netns pool, and Neon branching. |
| `mf-replay` | HTTP/1.1 recording proxy, network-sealed egress stub server, Tri-Fork noise-subtracting proof engine, and concurrent SQL migration lock prover. |
| `mf-browser` | Pure-Rust PNG diff & heatmap generator, headless Chrome CDP controller, virtual-time/fixed-RNG deterministic runner, and Playwright `.spec.ts` exporter. |
| `mf-gate` | OpenTofu/Terraform `plan.json` blast-radius scorer, expand-contract SQL migration governance (`pgroll`/`gh-ost`), optional BYOK AI Review Council, and Ed25519 DSSE receipts. |

### 3. CI, Agents & Incident Reproduction
| Crate | Role |
| :--- | :--- |
| `mf-runner` | Local GitHub Actions workflow executor with CoW step-snapshots, CI workflow generator/optimizer (`ci init`, `ci optimize`), Bazel REAPI v2 build cache, and SLSA v1.0 provenance. |
| `mf-agent` | OS-sandboxed autonomous agent (`sandbox-exec` / `bubblewrap`), diff-exploring `profile auto` pipeline, git branch isolation, and `GitInject` quarantine. |
| `mf-incident` | PagerDuty/Datadog/OTel alert webhook parser, pre-incident snapshot selector, deterministic crash reproducer, and proven-fix PR generator. |
| `mf-forge-mcp` | GitHub & GitLab PR comment/check/merge clients, Slack ChatOps approvals, SQLite state store, and the MCP server for external AI coding agents. |

### 4. Cloud, Rollouts, Telemetry & Control Plane
| Crate | Role |
| :--- | :--- |
| `mf-cloud` | OpenTofu/Terraform runner (`makefast plan`), AWS/GCP/Azure BYOC fork-pool & Kubernetes autoscaling generator (`makefast up`, `autoscale`), and lockfile verification. |
| `mf-drift` | Read-only AWS/GCP/Azure/K8s drift discovery, `0-diff` OpenTofu `import` generator, CEL & `wasmtime` WASI policy engine, and OCI registry client. |
| `mf-rollout` | Canary SLO analysis, `flagd`/OFREP feature-flag server, bisecting speculative merge queue, test impact analysis (TIA), flaky test quarantine, and FinOps FOCUS 1.2 reconciler. |
| `mf-telemetry` | Hardware-aware A/B profiler, OTLP HTTP/gRPC gateway, ClickHouse client, PromQL engine, Perses dashboards/alarms, and 9-service local AWS emulator. |
| `mf-control` | Team control plane server (OpenAPI 3.1, OIDC/JWKS auth, PostgreSQL `SKIP LOCKED` job queue, Ed25519 action audit log). |
| `mf-worker` | Outbound-only TLS 1.3 VPC worker daemon executing signed proof and incident jobs. |
