# Makefast

Stateful Copy-on-Write system fork, deterministic traffic/browser replay, asymmetric PR risk gate, incident auto-reproduction, control plane, air-gapped web/terminal UI, and OpenTofu BYOC cloud generator in one Rust workspace.

## Workspace Crates (11 Crates)

| Crate | Responsibility |
|---|---|
| `crates/mf-protocol` | Shared `makefast.toml` parser, domain contracts across Phases 1 & 2, and `MakefastOperations` trait |
| `crates/mf-fork` | Copy-on-Write clone engine (`APFS`, `Btrfs`, `ZFS`, `XFS reflink`, hardlink fallback), deterministic `HMAC-SHA256` `ShadowMasker`, and isolated PostgreSQL fork configurator |
| `crates/mf-replay` | Live HTTP/1.1 recording proxy, network-sealed outbound egress stub server (`HTTP 599` on unrecorded egress), and Tri-Fork (`Base-A` / `Base-B` / `Candidate`) noise-subtracting proof engine |
| `crates/mf-browser` | Zero-patch stock `chrome-headless-shell --deterministic-mode` WebSocket CDP controller, deterministic PRNG/clock/CSS preload, and Twin-Fork `DeFlaker` |
| `crates/mf-gate` | BUSL-safe OpenTofu/Terraform `plan.json` blast-radius & SKU cost scorer, PostgreSQL migration linter (`MF-SQL-001`..`005`), asymmetric risk gate (`shadow` / `ask` / `auto` / `propose`), and Ed25519 DSSE (`in-toto` v1) receipts |
| `crates/mf-forge-mcp` | Embedded SQLite WAL state store, idempotent single-comment GitHub PR Proof renderer + Check-Run payload builder, and stateless `2026-07-28` MCP server (`stdio` + Streamable HTTP) |
| `crates/mf-incident` | PagerDuty v3 / Datadog / OpenTelemetry alert webhook verifier & parser, pre-incident snapshot selector, deterministic crash reproducer, and proven-fix PR generator |
| `crates/mf-control` | Async HTTP/SSE control plane, GitHub App `X-Hub-Signature-256` webhook receiver, durable SQLite job queue, and Ed25519-signed VPC runner job envelopes |
| `crates/mf-ui` | Air-gapped embedded Web Console + PWA (`makefast ui`) and interactive/headless `ratatui` Terminal UI (`makefast tui`) |
| `crates/mf-cloud` | 100% OpenTofu (`MPL-2.0`) AWS & GCP BYOC NVMe Fork-Pool, OIDC workload identity, EKS/Karpenter, GKE Dataplane V2, and Flux OCI sync generator (`makefast up`) |
| `crates/mf-cli` | Unified `makefast` binary and `MakefastEngine` orchestrator |

## Empirical Benchmark Suites in This Repository

- `measurements/` — Multi-slice fork, replay, concurrency, filesystem, and real-app measurements
- `gemini-measurements/` & `gemini-measurements.md` — Independent clean-room 5-slice verification suite

## Quick Start

```bash
# Run full workspace unit + live end-to-end integration tests
./scripts/cargo-safe.sh test --workspace

# Initialize Makefast in a repository
cargo run -p mf-cli -- init --root ./my-service

# Generate AWS BYOC NVMe Fork-Pool + EKS Karpenter + Flux OCI manifests
cargo run -p mf-cli -- --root ./my-service up --cloud aws --k8s --flux --out ./infra-out

# Launch the air-gapped Web Console or Terminal UI
cargo run -p mf-cli -- --root ./my-service ui --bind 127.0.0.1:8789
cargo run -p mf-cli -- --root ./my-service tui

# Start the Control Plane HTTP/SSE server or 2026-07-28 MCP server
cargo run -p mf-cli -- --root ./my-service serve --bind 127.0.0.1:8788
cargo run -p mf-cli -- --root ./my-service mcp
```

## License

Apache-2.0 (`LICENSE`).
