# End-to-End Platform & Verification Status

This document records the current implementation and verification state of Makefast (`v1.0.0`, `Apache-2.0`) across all **17 Rust crates**, the dual-transport **React 19 + TypeScript 5 + Vite** verification console (`ui/` -> `ui/dist/` for HTTP/PWA and `ui/dist-mcp/mcp-app.html` for single-file MCP Apps `SEP-1865`), and the multi-host plugin bundle (`plugin/` for Antigravity, Claude App / Claude Code, and OpenAI Codex).

It separates three things clearly:
1. **What the `makefast` binary executes end-to-end** (default paths vs. opt-in flags).
2. **Host-conditional drivers & library primitives** (what requires Linux/KVM or live cloud credentials vs. local laptop fallbacks).
3. **What is verified against real runtimes, kernels, engines, and published vectors** vs. **offline in-process wire responders** in automated CI.

---

## 1. Workspace Architecture (17 Rust Crates + `ui/`)

| Component | Responsibility on `main` |
| :--- | :--- |
| `crates/mf-protocol` | `makefast.toml` parser (`[project]`, `[iac]`, `[approval]`, `[app]`, `[fork]`, `[replay]`, `[genai]`, `[browser]`, `[verify]`, `[[invariants]]`, `[[verify.suites]]`), AWS/GCP/Azure domain contracts, DSSE receipt & proof models, and `MakefastOperations` trait. |
| `crates/mf-fork` | Copy-on-Write filesystem cloner (`APFS` `clonefile`, `Btrfs` subvolume/reflink, `ZFS` clone, `XFS` `FICLONE`, hardlink/copy fallback), PK/FK-preserving `ShadowMasker`, 1% FK-closed PostgreSQL `fork subset` engine, AWS Aurora SigV4 fast-clone client (`makefast-fork-*` safety guard), `NeonBranchClient`, `PostgresForkDaemon`, and Linux microVM/CRIU drivers (`FirecrackerDriver`, `CloudHypervisorDriver`, `CriuCheckpointDriver`, `LimaVmDriver`). |
| `crates/mf-replay` | Live HTTP/1.1 recording proxy (auth/cookie scrubbing), sealed outbound egress stub (`HTTP 599` on unrecorded egress, canonical JSON + SSE cassette matching), Tri-Fork (`Base-A` / `Base-B` / `Candidate`) noise-subtracting proof engine, live SQLite & PostgreSQL (`pg_locks`) concurrent migration lock prover, post-state SQLite/PostgreSQL multiset & FK integrity differ (`db_state_diff`), choice-sequence stateful API explorer with Bentley–Yao shortlex counterexample shrinking (`pbt_explorer`), and Tarjan $O(V + E)$ Adya DSG cycle detector & barrier-synchronized concurrency race prover (`concurrency_prover`). |
| `crates/mf-browser` | `#![forbid(unsafe_code)]` pure-Rust RFC 1950/1951/2083 PNG codec & pixel heatmap diff, supervised Headless Chrome CDP controller, virtual-time + seeded-RNG deterministic session replayer, Twin-Fork `DeFlaker`, schema-edge UI boundary fuzzer (`null`, `[]`, `0`, UTF-8, `NaN`/`undefined`/`[object Object]`/blank-root DOM leak scanner), and `@playwright/test` `.spec.ts` exporter. |
| `crates/mf-gate` | OpenTofu/Terraform `plan.json` blast-radius & SKU cost scorer, PostgreSQL/MySQL expand-contract (`pgroll`/`gh-ost`) DDL governance, static + optional BYOK 3-role HTTPS AI Review Council, Ed25519 DSSE (`in-toto` v1) receipts, SOC 2 separation-of-duties (`MF-SEC-001`) checks, and `SignedChangeLogEntry`. |
| `crates/mf-forge-mcp` | SQLite WAL state/approval/changelog store, `reqwest` (`rustls-tls`) GitHub REST v3 + GitHub App `RS256` installation auth & GitLab REST v4 PR comment/check/merge clients, Slack `v0` HMAC + Block Kit callbacks, and `makefast mcp` stdio/HTTP server (**12-tool Verification Oracle** by default; **25 tools** with `--platform-tools`; `--ui-apps` serving air-gapped `ui://makefast/console.html` (`text/html;profile=mcp-app`) + 5 `visibility: ["app"]` workbench tools, Antigravity `aux_pane`/`global` entrypoints, RFC 9728 OAuth metadata, and Ed25519 action auditing). |
| `crates/mf-incident` | PagerDuty v3 / Datadog / OpenTelemetry alert webhook verifier & parser, pre-incident CoW snapshot selector, deterministic crash reproducer, and candidate-fix proof harness. |
| `crates/mf-control` | Async HTTP/SSE team control plane (`makefast platform serve`), OpenAPI `3.1.0` (`/openapi.json`), live OIDC discovery + `RS256`/`ES256`/`EdDSA` JWKS rotation (`OidcJwksVerifier`), `PostgresControlStore` (`tokio-postgres` `FOR UPDATE SKIP LOCKED`) + SQLite queues, and Ed25519 `ActionAuditStore`. |
| `crates/mf-worker` | Outbound-only TLS 1.3 (`rustls`) VPC worker (`makefast platform worker`) verifying Ed25519 `SignedJobEnvelope`s and running isolated multi-fork proof & incident jobs without inbound firewall ports. |
| `crates/mf-runner` | GitHub Actions workflow YAML parser & `${{ }}` evaluator (`makefast platform run-workflow`), CoW step-snapshot mid-job resume, `RecordedWorkflowBundle` offline replay, Bazel REAPI v2 CAS + ActionCache server (`reapi-cache` with untrusted PR `403` guard), CoW CI critical-path optimizer (`platform ci optimize`), and SLSA v1.0 provenance. |
| `crates/mf-agent` | Live macOS Seatbelt (`sandbox-exec`) & Linux `bubblewrap` network-denied execution, dual-fork `auto_measure` benchmark & post-workload DB snapshot harness, diff-scoped parallel CoW mutation adequacy engine (`diff_mutator` with `--end-of-options` git ref commit verification and symlink-free file confinement), real `/usr/bin/git` branch confinement, `GitInject` prompt-injection quarantine, and optional BYOK TLS 1.3 / AWS Bedrock SigV4 `ModelGateway`. |
| `crates/mf-drift` | Read-only AWS SigV4, GCP Cloud Asset/Compute, Azure Resource Graph, and Kubernetes discovery clients, `0-diff` OpenTofu `import` HCL codifier, digest-pinned SPDX Stack Catalogue (`stack --audit`), CEL policy engine, `#![forbid(unsafe_code)]` fuel-metered `wasmtime` 49 + `wasmtime-wasi` 49 check runtime, and TLS 1.3 OCI Distribution v1.1 registry + air-gapped `.tar.gz` bundles. |
| `crates/mf-rollout` | Canary SLO analyzer (`Argo Rollouts` `provider.web` + KEDA webhook), `flagd`-compatible JSONLogic/`fractional`/`sem_ver` evaluator & OpenFeature OFREP HTTP server, $O(\log N)$ pairwise semantic-conflict bisecting `SpeculativeMergeQueue`, cross-language Test Impact Analysis (TIA), `FlakyTestStore`, and FinOps FOCUS 1.2 cost reconciler. |
| `crates/mf-telemetry` | OTLP HTTP/JSON + binary Protobuf/gRPC (`gzip`/`zstd` 32 MiB bounded) collector, paired `A-B-B-A` Hodges–Lehmann + Bootstrap CI + Wald's SPRT statistical profiler (`stats`), PostgreSQL wire-protocol SQL span & `PgSelectWriteBarrier` proxy (`pg_proxy`), OpenTelemetry `gen_ai.*` budget evaluator, `promql-parser` AST evaluator, TLS 1.3 `ClickHouseClient`, Perses dashboard generator, SLO alarm engine, and 9-service `AwsEmulatorServer` (`S3`, `SQS`, `DynamoDB`, `STS`, `KMS`, `SecretsManager`, `SSM`, `IAM`, `EventBridge`). |
| `crates/mf-cloud` | Real OpenTofu / Terraform CLI driver (`makefast plan` with transitive secret hiding across resources, variables, keys, addresses, and stderr), AWS/GCP/Azure Fork-Pool VPC + Flux GitOps generator (`makefast platform up`), least-privilege AWS Aurora OIDC cloner IAM generator (`--aurora-only`), and Karpenter/NAP node autoscaling templates. |
| `crates/mf-ui` | Fail-closed (`--token` or `--insecure-no-auth`) HTTP/SSE web console server, strict `Origin`/CSRF guards, embedded `ui/dist/` static bundle (zero external CDN URLs), RFC 8291 VAPID Web Push encryptor, and `ratatui` terminal UI (`makefast tui`). |
| `crates/mf-cli` | Unified `makefast` binary orchestrating Split-Plane `compare` (`Planes 1A–1J` + `Plane 2`), `init`, `fork`, `plan`, `sql-lint`, `prove`, `record`, `replay`, `profile`, `ui`, `mcp`, `status`, `doctor`, and `platform`. |
| `ui/` | Air-gapped `@container`-responsive React 19 + TypeScript 5 + Vite 3-tab dashboard (**Changes**, **Sandboxes**, **Traces**) with dual transport (`McpAppTransport` over `@modelcontextprotocol/ext-apps` + `HttpTransport` fallback), **Fix with Agent** / **Send to Agent** / **Ask Agent** / clickable IDE file links, plain-English **Why This PR Failed** reports, Deep Verification drawers (surviving mutant `file:line` diffs, shrunk API counterexamples, UI edge-case DOM leaks), Speed Confidence (`A-B-B-A` Hodges–Lehmann + SPRT) cards, live sandbox topology, and Chrome DevTools-style HTTP/SQL/CPU trace waterfalls. |
| `plugin/` | Portable multi-host plugin package (`plugin.json`, `.claude-plugin/plugin.json`, `.codex-plugin/plugin.json`, `mcp_config.json`, `.mcp.json`, physical-symlink-resolving `bin/makefast-mcp`, and `skills/makefast-verify/SKILL.md`) for Antigravity, Claude App / Claude Code, and OpenAI Codex. |

---

## 2. What the `makefast` Binary Executes End-to-End

### A. Split-Plane PR Verification (`makefast compare` / `makefast check`)

`makefast compare` runs two isolated verification planes across Copy-on-Write forks of baseline (`--base`, default `main`) and candidate (`--head`, default working tree / `HEAD`) and produces a unified verdict (`ship_ready`, `review_perf`, or `blocked_regression`, exit code `2` on block), a **Why This PR Failed** Markdown report, and an Ed25519 DSSE (`in-toto` v1) signed receipt:

| Plane / Stage | Trigger (Default vs. Opt-In) | Live Execution Path |
| :--- | :--- | :--- |
| **1A. Sandboxed Tests & Discovery** | **Default** | Clones baseline & candidate into CoW forks, detects impacted test & build/start targets, and runs inside network-denied OS sandboxes (`sandbox-exec` on macOS, `bubblewrap` on Linux). |
| **1B. SQL DDL Lint & Live `pg_locks` Proof** | **Auto** when `migrations/` exists (`--migrations`, `--live-db`) | Static DDL hazard scan (`mf-gate`) plus concurrent read/write workload lock-duration measurement against real SQLite or live PostgreSQL `pg_locks`. |
| **1C. Tri-Fork HTTP Traffic Replay** | **Opt-in** (`--corpus` or recorded `.makefast` corpus) | Noise-subtracting `Base-A` vs. `Base-B` vs. `Candidate` replay with sealed outbound egress (`HTTP 599` on unrecorded calls) and optional canonical JSON + SSE LLM cassette matching. |
| **1D. Deterministic Browser Diff & UI Fuzzing** | **Opt-in** (`--browser-base`/`--browser-candidate`, `--browser-fuzz`) | Headless Chrome CDP virtual-time + seeded-RNG pixel/DOM comparison and schema-edge (`null`, `[]`, `0`, UTF-8) DOM leak scanning (`NaN`, `undefined`, `[object Object]`, blank root). |
| **1F. Post-State DB Multiset & FK Diff** | **Default** when SQLite/Postgres DB is present (`[verify].post_state_db_diff = true`) | Captures post-workload baseline & candidate database snapshots, auto-masks volatile timestamp/UUID/sequence columns, diffs row multisets, and checks foreign-key integrity. |
| **1G. Declarative `[[invariants]]`** | **Auto** when `[[invariants]]` is configured in `makefast.toml` | Evaluates SQL invariants against the post-workload candidate DB snapshot (failing closed on `false`, `0`, `NULL`, multi-row ambiguity, or missing target DB) plus CEL and fuel-metered Wasm invariants. |
| **1H. API Property Exploration & Race Proving** | **Opt-in** (`--explore`, `--prove-races`, or `[verify]`) | Choice-sequence stateful API exploration (OpenAPI 3.0/3.1 or discovered routes) with Bentley–Yao galloping/binary shortlex shrinking, plus barrier-synchronized concurrent HTTP race & Adya DSG cycle detection (`G0`/`G1c`/`G2-item`/`G2`). |
| **1I. Diff-Scoped CoW Mutation Gate** | **Opt-in** (`--mutate` or `[verify].mutate_diff = true`) | Parses changed hunks (`git diff --end-of-options`), generates language-aware semantic mutants on modified lines, runs tests across parallel network-denied CoW forks (invalidating bytecode caches), and reports surviving mutant `file:line` diffs. |
| **1J. External Prover Suites (`[[verify.suites]]`)** | **Auto** when `[[verify.suites]]` is configured in `makefast.toml` | Executes external formal/property suites (`cargo kani`, `proptest`, `apalache-mc`, `pytest -m hypothesis`, etc.) inside network-denied CoW sandboxes and binds `command` + `exit_code` + `output_sha256` into the signed DSSE receipt. |
| **2. Paired `A-B-B-A` Speed & `gen_ai.*` Budgets** | **Default** | Runs native-speed interleaved `A-B-B-A` benchmark rounds without replay proxies, computing Hodges–Lehmann median shift, Bootstrap CIs, Wald's SPRT decision, memory/build deltas, SQL/CPU waterfalls, hardware sizing presets, and OTLP `gen_ai.*` cost/token/guardrail/handoff checks. |

### B. Verification Oracle MCP Server & Native MCP App (`makefast mcp` / `makefast mcp --ui-apps`)

- **Default profile (12 Verification Oracle tools):** `fork_create`, `fork_list`, `fork_destroy`, `compare_branch`, `sql_prove`, `replay_traffic`, `browser_prove`, `inspect_trace`, `verify_properties`, `verify_diff_mutations`, `receipt_verify`, and `status_snapshot`. All path-accepting tools enforce workspace root confinement (`canonicalize` check rejecting `..` and out-of-workspace symlinks).
- **Enterprise profile (`--platform-tools`, 25 model-visible tools):** Adds `plan_score`, `prove_evaluate`, `alarm_list`, `alarm_ack`, `incident_list`, `changelog_list`, `pr_approve`, `stack_audit`, `policy_eval`, `drift_detect`, `canary_eval`, `profile_auto_measure`, and `ci_optimize_pipeline`.
- **Native MCP Apps UI (`--ui-apps`, `SEP-1865` / `@modelcontextprotocol/ext-apps`):** Negotiates MCP host protocol versions (`2024-11-05`..`2026-07-28`), advertises `io.modelcontextprotocol/ui`, serves the single-file air-gapped `ui://makefast/console.html` (`text/html;profile=mcp-app`, 0 external `https://` URLs) via `resources/list` and `resources/read`, registers Antigravity Side Pane (`aux_pane`) and Left Sidebar (`global`) entrypoints on `inspect_trace`, and exposes 5 app-only (`visibility: ["app"]`) workbench tools (`ui_extended_snapshot`, `ui_test_source`, `ui_replay_test`, `ui_auto_measure`, `ui_export_tests`) without adding any tools to the LLM's model-visible catalog (`12` or `25`).
- **Transports:** Default local `stdio` (zero open ports, launched automatically via `plugin/bin/makefast-mcp`) or `--http <addr>` (refuses startup without `--token` or `--oauth-issuer`, with 100% `stdio == HTTP` differential parity).

---

## 3. Host-Conditional Drivers & Honest Scope Boundaries

Makefast runs as a single self-contained binary on macOS and Linux laptops as well as Linux CI/cloud workers, with explicit host requirements for kernel-specific subsystems:

- **Filesystem Copy-on-Write (`mf-fork`):** Uses `APFS` `clonefile(2)` on macOS and `Btrfs`, `ZFS`, or `XFS` (`FICLONE`) on Linux. On filesystems without CoW support (such as plain `ext4` or `tmpfs`), Makefast falls back safely (`HardlinkCopy` / full copy), decouples mutated files before in-place writes so shared hardlinks are never corrupted, and reports filesystem capabilities in `makefast doctor`.
- **Compute Snapshot Drivers (`mf-fork`):** `FirecrackerDriver`, `CloudHypervisorDriver`, and `CriuCheckpointDriver` require Linux hosts with `/dev/kvm` or `criu` installed; `LimaVmDriver` requires `limactl` on macOS. On laptops or CI runners without KVM/CRIU, Makefast uses process isolation inside CoW directory forks (`compute = "auto"`).
- **OS Sandboxing & Network Sealing (`mf-agent`, `mf-replay`):** Uses kernel Seatbelt (`sandbox-exec` with `(deny network-outbound)`) on macOS and `bubblewrap` (`bwrap --unshare-net`) on Linux, paired with `mf-replay`'s `HTTP 599` sealed egress proxy. `PreparedNetnsPool` in `mf-fork` tracks pre-allocated network pool slots in memory; kernel namespace setup on Linux uses `bubblewrap` / `iproute2` / `nftables` (checked by `makefast doctor`).
- **Cloud, Forge & Database Integrations (`mf-fork`, `mf-cloud`, `mf-drift`, `mf-forge-mcp`, `mf-control`, `mf-telemetry`):**
  - `makefast plan` invokes the real `tofu` or `terraform` binary installed on the host.
  - `makefast fork subset` and `makefast compare --live-db postgres://...` connect to real PostgreSQL / Aurora endpoints over `tokio-postgres`.
  - `makefast fork aurora-clone`, `NeonBranchClient`, `AwsLiveDiscoveryClient`, `GcpLiveDiscoveryClient`, `AzureLiveDiscoveryClient`, `KubernetesDiscoveryClient`, `OciRegistryClient`, `GitHubRestAdapter`, `GitLabRestAdapter`, `OidcJwksVerifier`, and `ClickHouseClient` speak real HTTPS/SigV4/REST protocols via `rustls` when given live credentials/endpoints, and require no cloud credentials for local CoW workflows.

---

## 4. What Is Tested Against Real Software vs. Offline Wire Responders

### Verified Against Real Kernels, Databases, Browsers, Compilers, and Published Vectors

- **12-Stage Cumulative Binary Harness (`harness/stages/s1.sh`..`s12.sh`, `harness/proven = 12`):** Executes the compiled release `makefast` binary under `env -i` against a shared sample git repository across all 12 platform slices—including `S12-01`..`S12-12` verifying Split-Plane `compare`, paired `A-B-B-A` SPRT metadata, fail-closed SQL/CEL `[[invariants]]`, choice-sequence API property exploration + shrinking + race proving, parallel CoW diff-scoped mutation testing (`--mutate`), `makefast mcp` 12-tool vs. 25-tool gating, and air-gapped 3-tab UI serving. *(Note: the latest committed Linux run record under `harness/results/` is `s11.txt` from `18a9f9d`; re-run `bash harness/run-proven.sh --record harness/results/s12.txt` on Linux CI once Actions billing is unblocked to commit a fresh `s12.txt` record.)*
- **Live PostgreSQL 16/17 (`pg_ctl`, `MAKEFAST_REQUIRE_POSTGRES=1` in CI):** Ephemeral real PostgreSQL clusters exercise concurrent `pg_locks` migration lock proving, 1% FK-preserving `fork subset` extraction, sequence synchronization, PII masking, and post-state multiset/FK diffing.
- **Real Headless Google Chrome CDP (`MAKEFAST_REQUIRE_CHROME=1` in CI):** Live browser tests verify `100%` deterministic virtual-time screenshot/DOM replay, 4-viewport (`1728×1117`, `1280×800`, `768×1024`, `390×844`) Web Console interaction journeys (`0` JS/network errors), live MCP App `<iframe>` `@modelcontextprotocol/ext-apps` `postMessage` hydration + Blink `getBoundingClientRect()` zero-overlap proofs across `420px` Side Pane and `1180px` Fullscreen container queries, and schema-edge DOM boundary fuzzing.
- **Real OpenTofu & Terraform Engines (`MAKEFAST_REQUIRE_ENGINES=1`):** Pinned, SHA-256 verified `tofu` and `terraform` binaries run real `init`, `validate`, `plan`, and `show -json` across `mf-cloud` and `mf-cli` integration suites and Linux CI.
- **Real OS Sandboxes, CoW Mounts & Wasmtime 49:** Live macOS `sandbox-exec` and Linux `bubblewrap` + loop-mounted `XFS` (`reflink=1` in `.github/workflows/ci.yml`), real `/usr/bin/git` branch/diff confinement, and `#![forbid(unsafe_code)]` `wasmtime` 49 executing compiled `wasm32-wasip1` `.wasm` modules with fuel & memory caps.
- **Published Cryptographic Vectors & 30+ MBT/PBT/Geometric Proof Suites:** AWS SigV4 S3 reference vector, IETF RFC 8291 Appendix A Web Push encryption vector, `rustls` TLS 1.3 certificate & custom CA validation, `RS256`/`ES256`/`EdDSA` JWT/JWKS rotation, Ed25519 DSSE (`in-toto` v1) tamper rejection, and **30+ Model-Based, Property-Based, Differential, and 2D Geometric AABB Non-Overlap test suites** across all 17 Rust crates (`proptest`) and `ui/` (`Vitest`, 11 suites / 38 tests).

### Tested Offline Against In-Process TLS/HTTP Wire Responders in CI

Automated `cargo test` and GitHub Actions CI run completely offline without external SaaS accounts or bare-metal hypervisors:
- **External Cloud, Registry & SaaS APIs:** AWS RDS/EC2/S3, GCP Cloud Asset, Azure Resource Graph, Kubernetes API, Neon API v2, OCI v1.1 registries, GitHub/GitLab REST APIs, Slack/PagerDuty/Datadog webhooks, external OIDC identity providers, LLM provider endpoints, and ClickHouse HTTP endpoints are tested against local in-process `hyper` / `tokio-rustls` servers enforcing wire-format, signature, retry, and auth contracts.
- **Hypervisor Socket Drivers in Unit Tests:** `FirecrackerDriver` and `CloudHypervisorDriver` protocol clients are tested against local Unix-domain socket responders in crate tests; real microVM and CRIU snapshot benchmarks live in [`measurements/compute-fork/`](../measurements/compute-fork/README.md) and [`measurements/real-app/`](../measurements/real-app/README.md).

---

## 5. Reproducible Verification Commands

```bash
# 1. Rust formatting, strict Clippy lints, and full workspace unit + integration + MBT/PBT tests
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --no-fail-fast

# 2. Real OpenTofu + Terraform engine integration suites
eval "$(bash scripts/fetch-engines.sh)"
MAKEFAST_REQUIRE_ENGINES=1 cargo test -p mf-cloud -p mf-cli

# 3. Dual-transport React 19 / TypeScript 5 Console typecheck, 38-test Vitest suite, and dist + dist-mcp bundles
(cd ui && npm ci && npm run typecheck && npm test && npm run build)

# 4. Digest-pinned open-source stack catalogue & SPDX license audit + host doctor check
cargo run -p mf-cli -- stack --audit
cargo run -p mf-cli -- doctor

# 5. Harness assertion self-tests (138 checks) & full 12-stage cumulative binary harness
bash harness/lib-test.sh
bash harness/run-proven.sh
```
