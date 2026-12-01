# Makefast (`v1.0.0`)

Production Copy-on-Write (CoW) stateful system fork, deterministic L7/browser/CI replay, asymmetric PR risk gate + live 3-role AI Review Council, Bazel REAPI v2 remote build cache, OS-sandboxed multi-turn autonomous remediation agent, incident auto-reproduction, OIDC/JWKS + PostgreSQL control plane, TLS 1.3 dial-out VPC worker, `wasmtime` WASI policy + OCI registry + multi-cloud discovery, `flagd` OFREP progressive rollouts + FinOps FOCUS 1.2, binary OTLP Protobuf/gRPC + ClickHouse + PromQL + 9-service AWS emulator, OpenTofu (`MPL-2.0`) AWS/GCP/Azure cloud generator, and embedded air-gapped React 19 + TypeScript + Vite Web Console + VAPID Web Push in one workspace.

## Workspace Architecture (17 Rust Crates + `ui/` React 19 / TypeScript / Vite Console)

| Component | Responsibility |
|---|---|
| `crates/mf-protocol` | Shared `makefast.toml` parser, AWS/GCP/Azure domain contracts, DSSE receipt & proof models, and `MakefastOperations` trait |
| `crates/mf-fork` | Copy-on-Write clone engine (`APFS`, `Btrfs`, `ZFS`, `XFS reflink`), relational PK/FK-preserving `ShadowMasker`, `FirecrackerDriver` & `CloudHypervisorDriver` Unix-socket microVM snapshot restore, `CriuCheckpointDriver`, `PreparedNetnsPool`, `LimaVmDriver`, `NeonBranchClient` TLS API v2, and `PostgresForkDaemon` |
| `crates/mf-replay` | Live HTTP/1.1 recording proxy, network-sealed outbound egress stub server (`HTTP 599` on unrecorded egress), Tri-Fork (`Base-A` / `Base-B` / `Candidate`) noise-subtracting proof engine, and live concurrent SQLite migration lock prover |
| `crates/mf-browser` | `#![forbid(unsafe_code)]` pure-Rust RFC 1950/1951/2083 PNG codec & heatmap diff, supervised stock Headless Chrome CDP controller, Mode-5 5 ms network replayer, Twin-Fork `DeFlaker`, and `@playwright/test` `.spec.ts` exporter |
| `crates/mf-gate` | OpenTofu/Terraform `plan.json` blast-radius & SKU cost scorer, PostgreSQL/MySQL expand-contract (`pgroll`/`gh-ost`) governance, static + live 3-role concurrent HTTPS BYOK AI Review Council (`evaluate_ai_council_live`), Ed25519 DSSE (`in-toto` v1) receipts, and `SignedChangeLogEntry` |
| `crates/mf-forge-mcp` | SQLite WAL state/approval/changelog store, `reqwest` (`rustls-tls`) GitHub REST v3 + GitHub App `RS256` installation auth & GitLab REST v4 single-comment proof upserts/checks/merges, GitHub pull request reads and marked-comment upserts that read every comment page, Slack `v0` HMAC + HTTPS Block Kit ChatOps, and `2026-07-28` 16-tool MCP server with RFC 9728 OAuth Protected Resource Metadata |
| `crates/mf-incident` | PagerDuty v3 / Datadog / OpenTelemetry alert webhook verifier & parser, pre-incident CoW snapshot selector, deterministic crash reproducer, and proven-fix PR generator |
| `crates/mf-control` | Async HTTP/SSE control plane, OpenAPI `3.1.0` (`/openapi.json`), live OIDC discovery + `RS256`/`ES256`/`EdDSA` JWKS rotation (`OidcJwksVerifier`), `PostgresControlStore` (`tokio-postgres` `FOR UPDATE SKIP LOCKED`) + SQLite queues, and Ed25519 `ActionAuditStore` (`/api/v1/audit`) |
| `crates/mf-worker` | Outbound-only TLS 1.3 (`rustls`) VPC Cluster Agent daemon verifying Ed25519 `SignedJobEnvelope`s and executing isolated multi-fork proof & incident jobs |
| `crates/mf-runner` | GitHub Actions workflow YAML/JSON parser, `${{ }}` expression evaluator, CoW step-snapshot mid-job resume, `RecordedWorkflowBundle` deterministic replay, Bazel REAPI v2 CAS + ActionCache server (`ReapiCacheServer` with untrusted PR `403` guard), and SLSA v1.0 provenance |
| `crates/mf-agent` | Live macOS Seatbelt (`sandbox-exec`) & Linux `bubblewrap` network-denied execution, multi-turn tool-calling autonomous agent (`run_multiturn_autonomous_agent`), real `/usr/bin/git` `GitBranchDriver`, `GitInject` quarantine, and TLS 1.3 + AWS Bedrock SigV4 `ModelGateway` |
| `crates/mf-drift` | Live read-only AWS SigV4, GCP Cloud Asset/Compute, Azure Resource Graph, and Kubernetes discovery clients, `0-diff` OpenTofu `import` HCL codifier, digest-pinned Stack Catalogue, CEL policy engine, `#![forbid(unsafe_code)]` `wasmtime` 49 + `wasmtime-wasi` 49 check runtime, and TLS 1.3 OCI Distribution v1.1 registry + air-gapped `.tar.gz` bundles |
| `crates/mf-rollout` | Canary SLO analyzer (`Argo Rollouts` `provider.web` + KEDA), `flagd`-compatible JSONLogic/`fractional`/`sem_ver` evaluator & OpenFeature OFREP server (`start_flagd_ofrep_server`), bisecting Speculative Merge Queue, cross-language TIA, `FlakyTestStore`, and FinOps FOCUS 1.2 cost reconciler |
| `crates/mf-telemetry` | OTLP HTTP/JSON, binary Protobuf (`opentelemetry-proto` + `gzip`/`zstd` 32 MiB bomb guard), and 5-byte gRPC gateway, live TLS 1.3 `ClickHouseClient`, `promql-parser` PromQL engine, Perses dashboards & `AlarmEngine`, and 9-service local AWS emulator (`Aes256Gcm` KMS, Secrets Manager, SSM, IAM, EventBridge, S3, SQS, DynamoDB, STS) |
| `crates/mf-ui` & `ui/` | Air-gapped React 19 + TypeScript 5 + Vite Web Console + offline PWA embedded via `rust-embed` (`ConsoleDistAssets`), RFC 8291 `aes128gcm` + RFC 8292 `VAPID` `ES256` Web Push (`WebPushClient`), and interactive/headless `ratatui` Terminal UI (`makefast tui`) |
| `crates/mf-cloud` | Validated OpenTofu (`MPL-2.0`) AWS, GCP, and Azure BYOC Fork-Pool, OIDC, K8s Node Autoscaling & Flux OCI GitOps generator (`makefast up`), live `tofu`/`terraform` `IacWorkspaceDriver`, and `.terraform.lock.hcl` `zh:` SHA-256 & tar-bomb verifier |
| `crates/mf-cli` | Unified `makefast` v1.0 single-binary CLI (`clap` + `inquire` + `indicatif` + `--no-prompt`) and `MakefastEngine` orchestrator |

## Empirical Benchmark Suites in This Repository

- `measurements/` — Multi-slice fork, replay, concurrency, filesystem, and real-app measurements
- `gemini-measurements/` & `gemini-measurements.md` — Independent clean-room 5-slice verification suite

## Quick Start

```bash
# Run full 17-crate Rust + React/TypeScript Vite verification
./scripts/cargo-safe.sh clippy --workspace --all-targets -- -D warnings
./scripts/cargo-safe.sh test --workspace
(cd ui && npm ci && npm run typecheck && npm test && npm run build)

# Write makefast.toml for a repository: asks in a terminal; without one, records the flags plus what is unambiguous (a lone root module, the engine its evidence agrees on, origin's default branch) (docs/init.md)
./target/debug/makefast --root ./my-service init
./target/debug/makefast --root ./my-service --no-prompt init --cloud aws --compose-file docker-compose.yml --mode ask

# Start Control Plane (Postgres + OIDC JWKS), VPC Worker, Web Console, Flagd OFREP, REAPI Cache, or OTLP/ClickHouse Gateway
./target/debug/makefast serve --bind 127.0.0.1:8788 --database-url "$DATABASE_URL" --oidc-issuer "$OIDC_ISSUER" --oidc-audience makefast-cp --oidc-jwks-discovery
./target/debug/makefast worker --control-plane https://cp.internal:8788 --token "$AGENT_TOKEN"
./target/debug/makefast ui --bind 127.0.0.1:8789
./target/debug/makefast rollout flagd-serve --bind 127.0.0.1:8016 --flags-path ./flags.json
./target/debug/makefast reapi-cache --bind 127.0.0.1:8980
./target/debug/makefast telemetry gateway --bind 127.0.0.1:4318 --clickhouse-url https://ch.internal:8443
```

## License

Apache-2.0 (`LICENSE`).
