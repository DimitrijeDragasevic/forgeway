# Makefast

**Fork a running application and its database in milliseconds, replay real traffic against it, and verify every change with measured before-and-after proof before it merges.**

Makefast is a single Rust binary (with an embedded local Web Console) that gives pull requests, local development, and AI coding agents isolated Copy-on-Write copies of your real stack. Every fork is sealed off from the internet and real customers, so you can test migrations, API behavior, browser pixels, and performance safely on your laptop or in CI.

![Makefast Split-Plane Architecture](docs/assets/architecture-flow.svg)

---

## Why Makefast Exists

Testing a real change usually forces an ugly trade-off:
- **Mocked unit tests** are fast, but miss SQL lock hazards, real query plans, broken UI states, and latency regressions.
- **Full staging / `pg_restore` environments** catch real bugs, but take minutes to spin up, cost gigabytes per copy, and get shared or clobbered by concurrent PRs.

Makefast removes that trade-off by combining three primitives:

1. **Fork (Copy-on-Write).** Clones your running service and database (`APFS`, `Btrfs`, `ZFS`, `XFS`, or Neon) while sharing untouched blocks. PII is masked automatically, and outbound traffic is sealed so forks can never hit real customers or third-party APIs.
2. **Replay & Measure (Split-Plane).** Correctness tests run with deterministic clocks, browser virtual time, and noise-subtracted Tri-Fork HTTP diffs. Performance benchmarks run separately on real multi-core hardware (`A-B-B-A` paired trials) so tracing never distorts latency or throughput.
3. **Gate (Signed Proof).** Every run produces a tamper-evident `Ed25519` (`in-toto` DSSE) receipt rendered directly in your GitHub/GitLab PR comment, local Web Console, Terminal UI, or MCP client.

---

## Measured Performance

All figures below are real medians measured on an Apple M4 Max (inside a Lima Linux arm64 VM). Full methodology, ranges, and honest limits are in [docs/benchmarks.md](docs/benchmarks.md) and [measurements/](measurements/README.md).

![Fork Latency: Database and Full Running App](docs/assets/benchmark-fork-latency.svg)

| What was measured | Traditional baseline | Makefast (CoW / Snapshot) | Speedup / Impact |
| :--- | :--- | :--- | :--- |
| **10 GB PostgreSQL fork** (time to first query) | `60.65 s` (`pg_dump \| pg_restore`) | **`33.1 ms`** (Btrfs snapshot) | **1,832× faster** |
| **Full app fork** (Next.js + Postgres 16, signed in) | `10,112 ms` (`dump` + cold start) | **`214 ms`** (`snap` + CRIU) | **47× faster**, `0.4 MB` disk vs `1.2 GB` |
| **MicroVM compute restore** (Firecracker, Go) | `11,615 ms` (cold boot) | **`192 ms`** (snapshot restore) | **60× faster**, `4.3 MiB` RAM/copy |
| **Isolated network setup** (netns + tap + DNAT) | `24.79 ms` (cold setup) | **`0.01 ms`** (pre-warmed pool) | **2,479× faster** |
| **Browser visual repeatability** (real Next.js pages) | `7%–23%` identical (stock Chrome) | **`100%`** (`16/16` cells, `100/100` runs) | Zero screenshot flake |

---

## Quick Start

### 1. Build from source

Requires Rust `1.88+` (and Node.js `20+` if building the Web Console frontend).

```bash
# Build the CLI (uses cargo-safe.sh to cap memory/jobs safely)
./scripts/cargo-safe.sh build --release -p mf-cli

# Or run the full verification suite (Rust workspace + React/TypeScript UI)
./scripts/cargo-safe.sh test --workspace
(cd ui && npm ci && npm run typecheck && npm test && npm run build)
```

### 2. Initialize a repository and inspect changes

```bash
# Scan the repo (IaC, Dockerfiles, Compose) and write a minimal makefast.toml
makefast --root ./my-service init

# Preview an OpenTofu/Terraform plan with automatic secret redaction
makefast --root ./my-service plan

# Automatically explore git diffs and run an isolated dual-fork A/B profile
makefast --root ./my-service profile auto
```

### 3. Open the local Web Console

Makefast ships an offline-capable React Web Console embedded directly inside the binary:

```bash
# Production embedded console on http://127.0.0.1:8789
makefast ui --bind 127.0.0.1:8789

# Or local development stack (Backend API + Vite HMR + optional AWS emulator)
./scripts/dev-start.sh --with-emulator
./scripts/dev-stop.sh
```

### 4. Gate pull requests in GitHub Actions

Use the composite action in [`action.yml`](action.yml) to run dual-fork A/B checks and block regressions automatically:

```yaml
- name: Makefast Dual-Fork Proof Gate
  uses: ./
  with:
    rounds: "5"
    concurrency: "4"
    optimize-ci: "true"
```

---

## Documentation

| Guide | What you will find |
| :--- | :--- |
| **[Architecture](docs/architecture.md)** | How the Split-Plane engine works, the isolation model, and how the 17 crates fit together. |
| **[Benchmarks & Metrics](docs/benchmarks.md)** | Visual charts, filesystem/runtime comparisons, determinism scorecard, and known limits. |
| **[CLI Reference](docs/cli.md)** | Task-oriented command cheat sheet for setup, forks, replay, profiling, CI, and operations. |
| **[`makefast init`](docs/init.md)** | Exact repository detection rules, compose overrides, and `makefast.toml` schema. |
| **[`makefast plan`](docs/plan.md)** | OpenTofu/Terraform plan runner, secret redaction rules, and PR comment updates. |
| **[Harness](harness/README.md)** | End-to-end verification harness (`harness/run-proven.sh`) and stage coverage maps. |
| **[Raw Measurements](measurements/README.md)** | Full raw data, scripts, and per-slice reports behind every chart in this repo. |

---

## License

Apache-2.0 — see [LICENSE](LICENSE).
