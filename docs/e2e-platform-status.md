# End-to-End Verification Status

This document records the verification state of Forgeway (`v1.1.0`, proprietary) across its **11 core Rust crates**, the dual-transport **React 19 + TypeScript 5 + Vite** verification console (`ui/` -> `ui/dist/` for HTTP and `ui/dist-mcp/mcp-app.html` for single-file MCP Apps `SEP-1865`), and the multi-host plugin bundle (`plugin/` for Antigravity, Claude App / Claude Code, and OpenAI Codex).

It separates three things clearly:
1. **What the `forgeway` binary executes end-to-end** (default paths vs. opt-in flags).
2. **Host-conditional drivers & library primitives** (what requires Linux/KVM or live cloud credentials vs. local laptop fallbacks).
3. **What is verified against real runtimes, kernels, and published vectors** vs. **offline in-process wire responders** in automated CI.

---

## 1. Core Workspace Architecture (11 Rust Crates + `ui/` + `plugin/`)

| Component | Responsibility on `main` |
| :--- | :--- |
| `crates/fw-protocol` | `forgeway.toml` parser (`[project]`, `[iac]`, `[approval]`, `[app]` unified with legacy `[database]`/`[[services]]` via `ForgewayConfig::effective_*` accessors, `[fork]`, `[replay]`, `[genai]`, `[browser]`, `[verify]`, `[aws]`, `[[invariants]]`, `[[verify.suites]]`), `SystemDiffGraph` contracts, DSSE receipt & proof models, `net_guard` pinned-DNS SSRF guards, pure-Rust AWS SigV4 signer, and `ForgewayOperations` trait. |
| `crates/fw-fork` | Copy-on-Write filesystem cloner (`APFS` `clonefile`, `Btrfs` subvolume/reflink, `ZFS` clone, `XFS` `FICLONE`, hardlink/copy fallback), PK/FK-preserving `ShadowMasker`, 1% FK-closed PostgreSQL `fork subset` engine, AWS Aurora SigV4 fast-clone client (`forgeway-fork-*` safety guard), `NeonBranchClient`, `PostgresForkDaemon`, Kubernetes cluster fork driver, and Linux microVM/CRIU drivers (`FirecrackerDriver`, `CloudHypervisorDriver`, `CriuCheckpointDriver`, `LimaVmDriver`). |
| `crates/fw-replay` | Live HTTP/1.1 recording proxy (auth/cookie scrubbing), sealed outbound egress stub (`HTTP 599` on unrecorded egress, canonical JSON + SSE cassette matching), Tri-Fork (`Base-A` / `Base-B` / `Candidate`) noise-subtracting proof engine, live SQLite & PostgreSQL (`pg_locks`) concurrent migration lock prover, post-state SQLite/PostgreSQL multiset & FK integrity differ (`db_state_diff`), choice-sequence stateful API explorer with Bentley–Yao shortlex counterexample shrinking (`pbt_explorer`), and Tarjan $O(V + E)$ Adya DSG cycle detector & barrier-synchronized concurrency race prover (`concurrency_prover`). |
| `crates/fw-browser` | `#![forbid(unsafe_code)]` pure-Rust RFC 1950/1951/2083 PNG codec & pixel heatmap diff, supervised Headless Chrome CDP controller (`chrome-headless-shell --deterministic-mode`), virtual-time + seeded-RNG deterministic session replayer, Twin-Fork `DeFlaker`, schema-edge UI boundary fuzzer (`null`, `[]`, `0`, UTF-8, `NaN`/`undefined`/`[object Object]`/blank-root DOM leak scanner), and `@playwright/test` `.spec.ts` exporter. |
| `crates/fw-gate` | Pre-rendered `plan.json` blast-radius & destructive/security scorer, PostgreSQL/MySQL expand-contract DDL governance (static hazard analysis + `pgroll`/`gh-ost` plan synthesis), Ed25519 DSSE (`in-toto` v1) receipts, SOC 2 separation-of-duties (`FW-SEC-001`) checks, and `SignedChangeLogEntry`. |
| `crates/fw-verify` | Cross-language Test Impact Analysis (`tia`, Rust/TypeScript/JS/Go/Python), SQLite WAL same-SHA `FlakyTestStore`, bounded CEL invariant & policy evaluator (`policy`), and `#![forbid(unsafe_code)]` fuel-metered `wasmtime` 49 + `wasmtime-wasi` 49 check runtime (`wasm_runtime`). |
| `crates/fw-telemetry` | OTLP HTTP/JSON + binary Protobuf/gRPC (`gzip`/`zstd` 32 MiB bounded) collector, paired `A-B-B-A` Hodges–Lehmann + Bootstrap CI + Wald's SPRT statistical profiler (`stats`), PostgreSQL wire-protocol SQL span & `PgSelectWriteBarrier` proxy (`pg_proxy`), real before-vs-after `SystemDiffGraph` & replay timeline builder, CPU hot-function profiler, OpenTelemetry `gen_ai.*` budget evaluator, hardware/HTTP workload profiler, and 9-service `AwsEmulatorServer` (`S3`, `SQS`, `DynamoDB`, `STS`, `KMS`, `SecretsManager`, `SSM`, `IAM`, `EventBridge`). |
| `crates/fw-forge-mcp` | SQLite WAL state/approval/changelog store, `reqwest` (`rustls-tls`) GitHub REST v3 + GitHub App `RS256` installation auth & GitLab REST v4 PR/MR comment/check/merge clients, Slack `v0` HMAC + Block Kit callbacks, and `forgeway mcp` stdio/HTTP server (**2-tool Focused default** `verify_change` + `sandbox`; **12-tool Verification Oracle** via `--oracle-tools`; **6-tool Core** via `--core-tools`; `--ui-apps` serving air-gapped `ui://forgeway/console.html` (`text/html;profile=mcp-app`) + 5 `visibility: ["app"]` workbench tools, Antigravity `aux_pane`/`global` entrypoints, static `--token` HTTP auth, and Ed25519 action auditing). |
| `crates/fw-agent` | Live macOS Seatbelt (`sandbox-exec`) & Linux `bubblewrap` network-denied execution, dual-fork `auto_measure` benchmark & post-workload DB snapshot harness, diff-scoped parallel CoW mutation adequacy engine (`diff_mutator` with `--end-of-options` git ref commit verification and symlink-free file confinement), real `/usr/bin/git` branch confinement, `GitInject` prompt-injection quarantine, and optional BYOK TLS (`rustls`) / AWS Bedrock SigV4 `ModelGateway`. |
| `crates/fw-ui` | Fail-closed (`--token` or `--insecure-no-auth`) HTTP/SSE web console server, strict `Origin`/CSRF guards, embedded `ui/dist/` static bundle (zero external CDN URLs), RFC 8291 VAPID Web Push encryptor, and `ratatui` terminal UI (`forgeway tui`). |
| `crates/fw-cli` | Unified `forgeway` binary orchestrating Split-Plane `verify --auto` (aliases `compare`, `check`), `init` (`--agents`, `--hook`, `--ci`), `fork`, `sql-prove` (`sql-lint`), `prove`, `record`, `replay`, `ui`, `mcp`, `bench` (`profile`), `status`, `doctor`, and hidden top-level utilities (`migration-gov`, `receipt-verify`, `browser-*`, `agent`, `policy`, `wasm-check`, `tia`, `tui`, `telemetry`, `aws-emulator`, `changelog`, `slack-approve`, `slack`, `forge`, `audit`, `ci init`). |
| `ui/` | Air-gapped `@container`-responsive React 19 + TypeScript 5 + Vite 3-tab dashboard (**Changes**, **Sandboxes**, **Traces**) with dual transport (`McpAppTransport` over `@modelcontextprotocol/ext-apps` + `HttpTransport` fallback), **Fix with Agent** / **Send to Agent** / **Ask Agent** / clickable IDE file links, plain-English **Why This PR Failed** reports, Deep Verification drawers (surviving mutant `file:line` diffs, shrunk API counterexamples, UI edge-case DOM leaks), Speed Confidence (`A-B-B-A` Hodges–Lehmann + SPRT) cards, live sandbox topology, and Chrome DevTools-style HTTP/SQL/CPU trace waterfalls. |
| `plugin/` | Portable multi-host plugin package (`plugin.json`, `.claude-plugin/plugin.json`, `.codex-plugin/plugin.json`, `mcp_config.json`, `.mcp.json`, physical-symlink-resolving `bin/forgeway-mcp`, and `skills/forgeway-verify/SKILL.md`) for Antigravity, Claude App / Claude Code, and OpenAI Codex. |

---

## 2. What the `forgeway` Binary Executes End-to-End

### A. Split-Plane PR Verification (`forgeway verify --auto` / `compare` / `check`)

`forgeway verify` runs two isolated verification planes across Copy-on-Write forks of baseline (`--base`, default `main`) and candidate (`--head`, default working tree / `HEAD`)—with `--auto` routing extra checks from the git diff and `--focus` targeting specific areas (`sql`, `races`, `mutations`, `ui`, `telemetry`)—producing a unified verdict (`ship_ready`, `review_perf`, or `blocked_regression`, exit code `2` on block), a **Why This PR Failed** Markdown report, a before-vs-after `SystemDiffGraph`, and an Ed25519 DSSE (`in-toto` v1) signed receipt:

| Plane / Stage | Trigger (Default vs. Opt-In) | Live Execution Path |
| :--- | :--- | :--- |
| **Sandboxed Tests & Discovery** | **Default** | Clones baseline & candidate into CoW forks, detects impacted test & build/start targets, and runs inside network-denied OS sandboxes (`sandbox-exec` on macOS, `bubblewrap` on Linux). |
| **1A. SQL DDL Lint & Live `pg_locks` Proof** | **Auto** when `migrations/` exists (`--migrations`, `--live-db`, or `--focus sql`) | Static DDL hazard scan (`fw-gate`) plus concurrent read/write workload lock-duration measurement against real SQLite or live PostgreSQL `pg_locks`. |
| **1B. Tri-Fork HTTP Traffic Replay** | **Opt-in** (`--corpus`, `--base-a`, `--base-b`, and `--candidate`) | Noise-subtracting `Base-A` vs. `Base-B` vs. `Candidate` replay with sealed outbound egress (`HTTP 599` on unrecorded calls) and optional canonical JSON + SSE LLM cassette matching. |
| **1C. Deterministic Browser Visual Diff** | **Opt-in** (`--browser-base`/`--browser-candidate`, or `--focus ui`) | Headless Chrome CDP (`chrome-headless-shell --deterministic-mode`) virtual-time + seeded-RNG pixel/DOM comparison (`fw-browser`) across configured routes. |
| **1D. Post-State DB Multiset & FK Diff** | **Default** for auto-discovered SQLite DBs (`[verify].post_state_db_diff = true`); **Opt-in** for PostgreSQL/custom DBs (`--base-a-db` & `--candidate-db`) | Captures post-workload baseline & candidate database snapshots, auto-masks volatile timestamp/UUID/sequence columns, diffs row multisets, and checks foreign-key integrity. |
| **1E. Declarative `[[invariants]]`** | **Auto** when `[[invariants]]` is configured in `forgeway.toml` | Evaluates SQL invariants against the post-workload candidate DB snapshot (failing closed on `false`, `0`, `NULL`, multi-row ambiguity, or missing target DB) plus CEL and fuel-metered Wasm invariants. |
| **1F. Stateful API Property Exploration** | **Opt-in** (`--explore`, `--auto` on API changes, or `[verify].explore_properties = true`) | Choice-sequence stateful API exploration (OpenAPI 3.0/3.1 or discovered routes) with Bentley–Yao galloping/binary shortlex counterexample shrinking (`pbt_explorer`). |
| **1G. Concurrency Race & Adya DSG Prover** | **Opt-in** (`--prove-races`, `--focus races`, or `[verify].prove_races = true`) | Barrier-synchronized concurrent HTTP race probing with Tarjan $O(V + E)$ Adya DSG isolation-anomaly cycle detection (`G0`/`G1c`/`G2-item`/`G2`). |
| **1H. Schema-Edge Browser Boundary Fuzzer** | **Opt-in** (`--browser-fuzz`, `--focus ui`, or `[verify].browser_boundary_fuzz = true`; auto-boots a Plane 1 CoW server or accepts an optional `--browser-candidate`/`--candidate` override) | Probes rendered Chrome UI routes with schema-edge payloads (`null`, `[]`, `0`, UTF-8) and flags DOM leaks (`NaN`, `undefined`, `[object Object]`, blank root, console/page errors). |
| **1I. Diff-Scoped CoW Mutation Gate** | **Opt-in** (`--mutate`, `--focus mutations`, `--auto`, or `[verify].mutate_diff = true`) | Parses changed hunks (`git diff --end-of-options`), generates language-aware semantic mutants on modified lines, runs tests across parallel network-denied CoW forks (invalidating bytecode caches), and reports surviving mutant `file:line` diffs. |
| **1J. External Prover Suites (`[[verify.suites]]`)** | **Auto** when `[[verify.suites]]` is configured in `forgeway.toml` | Executes external formal/property suites (`cargo kani`, `proptest`, `apalache-mc`, `pytest -m hypothesis`, etc.) inside network-denied CoW sandboxes and binds `command` + `exit_code` + `output_sha256` into the signed DSSE receipt. |
| **2. Paired `A-B-B-A` Speed, `SystemDiffGraph` & `gen_ai.*` Budgets** | **Default** (or `--focus telemetry`) | Runs native-speed interleaved `A-B-B-A` benchmark rounds without replay proxies, computing Hodges–Lehmann median shift, Bootstrap CIs, Wald's SPRT decision, before-vs-after `SystemDiffGraph`, memory/build deltas, SQL/CPU waterfalls, hardware sizing presets, and OTLP `gen_ai.*` cost/token/guardrail/handoff checks. |

### B. MCP Server & Native MCP App (`forgeway mcp` / `forgeway mcp --ui-apps`)

- **Default Focused profile (`forgeway mcp` / `--focused`, 2 model-visible tools):** `verify_change` and `sandbox` (plus **5 app-only** workbench tools = **7 total** with `--ui-apps`, which `plugin/bin/forgeway-mcp` enables by default).
- **Verification Oracle profile (`--oracle-tools`, 12 model-visible tools):** `fork_create`, `fork_list`, `fork_destroy`, `compare_branch`, `sql_prove`, `replay_traffic`, `browser_prove`, `inspect_trace`, `verify_properties`, `verify_diff_mutations`, `receipt_verify`, and `status_snapshot` (**17 total** with `--ui-apps`).
- **Foundational Core profile (`--core-tools`, 6 model-visible tools):** `fork_create`, `fork_list`, `fork_destroy`, `plan_score`, `prove_evaluate`, and `receipt_verify` (**11 total** with `--ui-apps`).
- **Workspace confinement & UI Apps (`--ui-apps`, `SEP-1865` / `@modelcontextprotocol/ext-apps`):** All path-accepting tools enforce repository root confinement (`canonicalize` check rejecting `..` and out-of-workspace symlinks). `--ui-apps` negotiates MCP protocol versions (`2024-11-05`..`2026-07-28`), advertises `io.modelcontextprotocol/ui`, serves the single-file air-gapped `ui://forgeway/console.html` (`text/html;profile=mcp-app`, 0 external `https://` URLs) via `resources/list` and `resources/read`, registers Antigravity Side Pane (`aux_pane`) and Left Sidebar (`global`) entrypoints, and adds 5 app-only (`visibility: ["app"]`) workbench tools (`ui_extended_snapshot`, `ui_test_source`, `ui_replay_test`, `ui_auto_measure`, `ui_export_tests`) without adding any tools to the model-visible catalog.
- **Transports:** Default local `stdio` (zero open ports, launched automatically via `plugin/bin/forgeway-mcp`) or `--http <addr>` (refuses startup without `--token <secret>`, with `stdio == HTTP` differential parity and exact-port `Origin` / `Sec-Fetch-Site` CSRF guards).

---

## 3. Host-Conditional Drivers & Honest Scope Boundaries

Forgeway runs as a single self-contained binary on macOS and Linux laptops as well as Linux CI runners, with explicit host requirements for kernel-specific subsystems:

- **Filesystem Copy-on-Write (`fw-fork`):** Uses `APFS` `clonefile(2)` on macOS and `Btrfs`, `ZFS`, or `XFS` (`FICLONE`) on Linux. On filesystems without CoW support (such as plain `ext4` or `tmpfs`), `forgeway fork create` fails closed unless `--backend copy` or `[fork].backend = "copy"` is explicitly configured, while ephemeral scratch worktrees (`forgeway verify`, `bench auto`) opt into copy fallback (`HardlinkCopy` / full copy with write decoupling so shared hardlinks are never corrupted); `forgeway doctor` reports host filesystem capabilities.
- **Compute Snapshot Drivers (`fw-fork`):** `FirecrackerDriver`, `CloudHypervisorDriver`, and `CriuCheckpointDriver` require Linux hosts with `/dev/kvm` or `criu` installed; `LimaVmDriver` requires `limactl` on macOS. On laptops or CI runners without KVM/CRIU, Forgeway uses process isolation inside CoW directory forks (`compute = "auto"`).
- **OS Sandboxing & Network Sealing (`fw-agent`, `fw-fork`, `fw-replay`):** Uses kernel Seatbelt (`sandbox-exec` with `(deny default)`, `(deny network*)`, host credential-path denials, and fork-dir write confinement) on macOS, `bubblewrap` (`bwrap --unshare-net`) on Linux, and `bwrap --unshare-user` + system-dir allowlisting inside `AppleVzLima` guests (local benchmark servers use `LoopbackOnly`), paired with `fw-replay`'s `HTTP 599` sealed egress proxy. `PreparedNetnsPool` in `fw-fork` tracks pre-allocated network pool slots in memory; kernel namespace setup on Linux uses `bubblewrap` / `iproute2` / `nftables` (checked by `forgeway doctor`).
- **Database, Cloud & Forge Integrations (`fw-fork`, `fw-forge-mcp`):**
  - `forgeway fork subset`, `forgeway sql-prove --live-db`, and `forgeway verify --live-db postgres://...` connect to real PostgreSQL / Aurora endpoints over `tokio-postgres`.
  - `forgeway fork aurora-clone`, `NeonBranchClient`, `GitHubRestAdapter`, `GitLabRestAdapter`, and Slack webhook delivery speak real HTTPS/SigV4/REST protocols via `rustls` when given live credentials/endpoints, and require no cloud credentials for local CoW workflows.

---

## 4. What Is Tested Against Real Software vs. Offline Wire Responders

### Verified Against Real Kernels, Databases, Browsers, and Published Vectors

- **7-Stage Core Cumulative Binary Harness (`harness/stages/s1.sh`..`s7.sh`, `harness/proven = 7`):** Executes the compiled release `forgeway` binary under `env -i` against a shared sample git repository across all 7 core slices:
  - `s1`: `forgeway init`, `forgeway init --agents --hook --ci`, and `forgeway doctor --json`
  - `s2`: Linux VM Btrfs/ZFS/XFS PostgreSQL forks, write isolation, stand-in egress, nftables seal, K8s cluster fork, bubblewrap sandbox, and SQL PII masking (`--vm`)
  - `s3`: `record`, `replay`, `prove`, PR markdown, and Ed25519 `receipt-verify`
  - `s4`: Approval policy modes (`ask`/`propose`/`auto` + distinct approver), fail-closed proof gate (`SEC-C10`), and Ed25519-verifiable Change Log
  - `s5`: Embedded Web Console (`forgeway ui`, 3-tab Changes/Sandboxes/Traces) & 2-tool Focused / 12-tool `--oracle-tools` / SEP-1865 `--ui-apps` MCP
  - `s6`: Deterministic Headless Chrome session replay (`browser-replay-session`, `browser-export-playwright`), `tia run` / `tia flaky list` quarantine, and local 9-service `aws-emulator`
  - `s7`: Hardware profiler (`bench hardware`/`compare`/`sandbox-run`/`auto`), `forgeway ui` self-test (401/SSE/CSRF), live fork test replay & export, `verify --auto` `SystemDiffGraph` + SQL-diff routing, GenAI OTLP budgets, 6-input `action.yml`, post-state SQLite diff & `[[invariants]]`, concurrency race proving, and diff-scoped CoW mutation verification
- **Live PostgreSQL 16/17 (`pg_ctl`, `FORGEWAY_REQUIRE_POSTGRES=1` in CI):** Ephemeral real PostgreSQL clusters exercise concurrent `pg_locks` migration lock proving, 1% FK-preserving `fork subset` extraction, sequence synchronization, PII masking, and post-state multiset/FK diffing.
- **Real Headless Google Chrome CDP (`FORGEWAY_REQUIRE_CHROME=1` in CI):** Live browser tests verify `100%` deterministic virtual-time screenshot/DOM replay (with `chrome-headless-shell --deterministic-mode` in `measurements/browser-determinism`), 4-viewport (`1728×1117`, `1280×800`, `768×1024`, `390×844`) Web Console interaction journeys (`0` JS/network errors), live MCP App `<iframe>` `@modelcontextprotocol/ext-apps` `postMessage` hydration + Blink `getBoundingClientRect()` zero-overlap proofs across `420px` Side Pane and `1180px` Fullscreen container queries, and schema-edge DOM boundary fuzzing.
- **Exhaustive Multi-User Journey & Release Ship-Gate Runner (`harness/run-journeys.sh`):** `--full --strict` auto-detects and enforces local Chrome and PostgreSQL (`FORGEWAY_REQUIRE_CHROME=1`, `FORGEWAY_REQUIRE_POSTGRES=1`) and runs the combinatorial matrix alongside `invariants_and_db_diff_e2e`, `phase2_math_verification_e2e`, `phase3_mutation_prover_mcp_e2e`, `mcp_apps_plugin_e2e`, `genai_compare_e2e`, `init_agents_e2e`, `stage1_zero_config_e2e`, and `release_readiness_tests`.
- **Runnable Starter Templates (`examples/`):** [`examples/node-http-sqlite/`](../examples/node-http-sqlite/README.md), [`examples/go-http-postgres/`](../examples/go-http-postgres/README.md), and [`examples/rust-axum-postgres/`](../examples/rust-axum-postgres/README.md) are config- and migration-validated by the built `forgeway` binary in CI (with `node --test` executed on the Node.js starter).
- **Real OS Sandboxes, CoW Mounts & Wasmtime 49:** Live macOS `sandbox-exec` and Linux `bubblewrap` + loop-mounted `XFS` (`reflink=1` in `.github/workflows/ci.yml`), real `/usr/bin/git` branch/diff confinement, and `#![forbid(unsafe_code)]` `wasmtime` 49 executing compiled `wasm32-wasip1` `.wasm` modules with fuel & memory caps.
- **Published Cryptographic Vectors & 30+ MBT/PBT/Geometric Proof Suites:** AWS SigV4 S3 reference vector, IETF RFC 8291 Appendix A Web Push encryption vector, `rustls` certificate & custom CA validation (tested against TLS 1.3 servers), Ed25519 DSSE (`in-toto` v1) tamper rejection, and **30+ Model-Based, Property-Based, Differential, and 2D Geometric AABB Non-Overlap test suites** across all **11 core Rust crates** (`proptest`) and `ui/` (`Vitest`).

### Tested Offline Against In-Process TLS/HTTP Wire Responders in CI

Automated `cargo test` and GitHub Actions CI run completely offline without external SaaS accounts or bare-metal hypervisors:
- **External Cloud & Forge APIs:** AWS RDS Aurora, Neon API v2, GitHub/GitLab REST APIs, Slack webhooks, and optional BYOK LLM provider endpoints are tested against local in-process `hyper` / `tokio-rustls` servers enforcing wire-format, signature, retry, and auth contracts.
- **Hypervisor Socket Drivers in Unit Tests:** `FirecrackerDriver` and `CloudHypervisorDriver` protocol clients are tested against local Unix-domain socket responders in crate tests; real microVM and CRIU snapshot benchmarks live in [`measurements/compute-fork/`](../measurements/compute-fork/README.md) and [`measurements/real-app/`](../measurements/real-app/README.md).

---

## 5. Reproducible Verification Commands

```bash
# 1. Rust formatting, strict Clippy lints, and full 11-crate workspace unit + integration + MBT/PBT tests
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --no-fail-fast

# 2. Dual-transport React 19 / TypeScript 5 Console typecheck, Vitest suite, and dist + dist-mcp bundles
(cd ui && npm ci && npm run typecheck && npm test && npm run build)

# 3. Local environment preflight check
cargo run -p fw-cli -- doctor

# 4. Harness assertion self-tests, full 7-stage core binary harness & strict journey matrix
bash harness/lib-test.sh
bash harness/run-proven.sh
bash harness/run-journeys.sh --full --strict
```
