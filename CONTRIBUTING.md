# Contributing to Makefast

Thanks for your interest in contributing to Makefast!

## Prerequisites

- **Rust `1.88+`** (stable toolchain with `rustfmt` and `clippy`)
- **Node.js `22+`** (only when editing `ui/` or `landing/`)
- **Linux testing extras** (optional for full CoW/isolation tests): `bubblewrap`, `iproute2`, `nftables`, `postgresql`, `xfsprogs` / `btrfs-progs`

Run `makefast doctor` after building to verify your local environment.

## Local Development Workflow

```bash
# Build the CLI (uses bounded build parallelism on laptops)
./scripts/cargo-safe.sh build -p mf-cli

# Format, lint, and run the Rust workspace test suite
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --no-fail-fast

# Run real OpenTofu + Terraform engine integration tests
eval "$(bash scripts/fetch-engines.sh)"
MAKEFAST_REQUIRE_ENGINES=1 cargo test -p mf-cloud -p mf-cli

# Web console checks (when editing ui/)
cd ui && npm ci && npm run typecheck && npm test && npm run build

# End-to-end 12-stage real-software harness (Linux with CoW + Postgres + K3s)
bash harness/run-proven.sh
```

## Engineering Expectations

1. **Test real execution paths:** Do not mock out the system under test or weaken existing assertions to make checks pass.
2. **Keep `ui/dist` in sync:** If you edit `ui/src/`, run `npm run build` inside `ui/` so the embedded bundle in `crates/mf-ui` stays current.
3. **Update the harness:** New features or CLI behavior changes should include unit/integration tests and corresponding coverage in `harness/`.
4. **Stay clean:** Remove dead code, obsolete docs, and temporary files before opening a pull request.

## License

By submitting a contribution, you agree that your work will be licensed under the [Apache License 2.0](LICENSE).
