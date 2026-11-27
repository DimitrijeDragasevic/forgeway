# Makefast (`v1.0.0`)

Stateful Copy-on-Write system fork, deterministic traffic/browser replay, asymmetric PR risk gate, workflow runner, sandboxed AI agent harness, incident auto-reproduction, control plane, dial-out VPC worker, brownfield drift/policy engine, progressive rollouts/FinOps, and OpenTofu cloud generator in one Rust workspace.

## Workspace Architecture (16 Crates)

| Crate | Responsibility |
|---|---|
| `crates/mf-protocol` | Shared `makefast.toml` parser, domain contracts across all subsystems, and `MakefastOperations` trait |
| `crates/mf-fork` | Copy-on-Write clone engine (`APFS`, `Btrfs`, `ZFS`, `XFS reflink`, hardlink fallback), deterministic `HMAC-SHA256` `ShadowMasker`, and isolated PostgreSQL fork configurator |
| `crates/mf-replay` | Live HTTP/1.1 recording proxy, network-sealed outbound egress stub server (`HTTP 599` on unrecorded egress), and Tri-Fork (`Base-A` / `Base-B` / `Candidate`) noise-subtracting proof engine |
| `crates/mf-browser` | Zero-patch stock `chrome-headless-shell --deterministic-mode` WebSocket CDP controller, deterministic PRNG/clock/CSS preload, and Twin-Fork `DeFlaker` |
| `crates/mf-gate` | BUSL-safe OpenTofu/Terraform `plan.json` blast-radius & SKU cost scorer, PostgreSQL migration linter (`MF-SQL-001`..`005`), asymmetric risk gate (`shadow` / `ask` / `auto` / `propose`), and Ed25519 DSSE (`in-toto` v1) receipts |
| `crates/mf-forge-mcp` | Embedded SQLite WAL state store, idempotent single-comment GitHub PR Proof renderer + Check-Run payload builder, and stateless `2026-07-28` MCP server (`stdio` + Streamable HTTP) |
| `crates/mf-incident` | PagerDuty v3 / Datadog / OpenTelemetry alert webhook verifier & parser, pre-incident snapshot selector, deterministic crash reproducer, and proven-fix PR generator |
| `crates/mf-control` | Async HTTP/SSE control plane, GitHub App `X-Hub-Signature-256` webhook receiver, durable SQLite job queue, and Ed25519-signed VPC runner job envelopes |
| `crates/mf-worker` | Outbound-only VPC Cluster Agent daemon verifying Ed25519 `SignedJobEnvelope`s and executing live multi-fork proof & incident jobs |
| `crates/mf-runner` | GitHub Actions workflow YAML/JSON parser, complete `${{ }}` expression evaluator, CoW step-snapshot mid-job resume, local OIDC/cache stand-in server, and SLSA v1.0 provenance |
| `crates/mf-agent` | Network-denied OS sandbox builder (`Seatbelt` / `bubblewrap` / microVM), base-branch policy & `GitInject` input quarantine, PR-only tool guard, and BYOK OTel GenAI model gateway |
| `crates/mf-drift` | Brownfield AWS/GCP cloud discovery, drift detector, `0-diff` OpenTofu `import` HCL codifier, digest-pinned Stack Catalogue, and CEL-subset policy engine |
| `crates/mf-rollout` | Canary SLO analyzer + `Argo Rollouts` `provider.web` endpoint, bisecting Speculative Merge Queue, cross-language Test-Impact Selection (TIA), release feedback, and FinOps FOCUS 1.2 cost reconciler |
| `crates/mf-ui` | Air-gapped embedded Web Console + PWA (`makefast ui`) and interactive/headless `ratatui` Terminal UI (`makefast tui`) |
| `crates/mf-cloud` | 100% OpenTofu (`MPL-2.0`) AWS & GCP BYOC NVMe Fork-Pool, OIDC workload identity, EKS/Karpenter, GKE Dataplane V2, and Flux OCI sync generator (`makefast up`) |
| `crates/mf-cli` | Unified `makefast` v1.0 binary and `MakefastEngine` orchestrator |

## Empirical Benchmark Suites in This Repository

- `measurements/` — Multi-slice fork, replay, concurrency, filesystem, and real-app measurements
- `gemini-measurements/` & `gemini-measurements.md` — Independent clean-room 5-slice verification suite

## Quick Start

```bash
# Run full 16-crate unit + end-to-end integration test suite
./scripts/cargo-safe.sh test --workspace

# Initialize Makefast in a repository
./target/debug/makefast init --root ./my-service

# Run a GitHub Actions workflow locally with CoW step snapshots & SLSA v1.0 provenance
./target/debug/makefast --root ./my-service run-workflow .github/workflows/ci.yml --job build

# Audit the digest-pinned Stack Catalogue or detect brownfield cloud drift
./target/debug/makefast stack --audit
./target/debug/makefast drift --cloud aws --inventory ./aws-inventory.json --import-out ./imports.tf

# Start Control Plane, Dial-Out VPC Worker, Web Console, TUI, or MCP Server
./target/debug/makefast serve --bind 127.0.0.1:8788
./target/debug/makefast worker --control-plane http://127.0.0.1:8788 --token "$AGENT_TOKEN"
./target/debug/makefast ui --bind 127.0.0.1:8789
./target/debug/makefast tui
./target/debug/makefast mcp
```

## License

Apache-2.0 (`LICENSE`).
