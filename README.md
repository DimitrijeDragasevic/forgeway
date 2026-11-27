# Makefast Core (`makefast-core`)

Stateful Copy-on-Write system fork, deterministic traffic/browser replay, asymmetric PR risk gate, and signed SOC 2 CC8.1 audit receipts in a single Rust workspace.

## Workspace Architecture

| Crate | Responsibility |
|---|---|
| `crates/mf-protocol` | Shared `makefast.toml` parser, cross-subsystem contracts, and `MakefastOperations` trait |
| `crates/mf-fork` | Copy-on-Write clone engine (`APFS`, `Btrfs`, `ZFS`, `XFS reflink`, hardlink fallback), deterministic `HMAC-SHA256` Shadow-Masked PII/secret streamer, and isolated PostgreSQL fork preparation |
| `crates/mf-replay` | Async HTTP/1.1 recording reverse proxy, network-sealed outbound egress stub server (`HTTP 599` on unrecorded egress), and Tri-Fork (`Base-A` / `Base-B` / `Candidate`) noise-subtracting proof engine |
| `crates/mf-browser` | Zero-patch stock `chrome-headless-shell --deterministic-mode` WebSocket CDP controller, deterministic PRNG/clock/CSS preload, and Twin-Fork `DeFlaker` triage |
| `crates/mf-gate` | BUSL-safe OpenTofu/Terraform `plan.json` blast-radius & SKU cost scorer, zero-downtime PostgreSQL SQL migration linter (`MF-SQL-001`..`005`), asymmetric risk gate (`shadow` / `ask` / `auto` / `propose`), and Ed25519 DSSE (`in-toto` v1) receipts |
| `crates/mf-forge-mcp` | Embedded SQLite WAL state store, idempotent single-comment GitHub PR Proof renderer + Check-Run payload builder, and stateless `2026-07-28` MCP server (`stdio` + Streamable HTTP) |
| `crates/mf-cli` | Unified `makefast` binary and `MakefastEngine` orchestrator |

## Quick Start

```bash
# Run full workspace unit + end-to-end integration suite (throttled to 2 jobs)
./scripts/cargo-safe.sh test --workspace

# Initialize Makefast in a repository
cargo run -p mf-cli -- init --root ./my-service

# Create a PII-masked Copy-on-Write fork
cargo run -p mf-cli -- --root ./my-service fork create feat-1 --source ./golden-parent --db-port 15432

# Score an OpenTofu/Terraform plan JSON
cargo run -p mf-cli -- plan ./plan.json

# Start the 2026-07-28 MCP server for Claude Code / Cursor / Codex
cargo run -p mf-cli -- --root ./my-service mcp
```

## License

Apache-2.0 (`LICENSE`).
