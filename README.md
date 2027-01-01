# Forgeway

**Test every code change on a real, private copy of your app and database in milliseconds—before you merge.**

**[Live Interactive Demos →](https://dimitrijedragasevic.github.io/forgeway/)** · **[Starter Examples (`examples/`)](examples/README.md)** · **[Getting Started](docs/getting-started.md)**

Git lets you branch your code in a split second. Forgeway does the same thing for your **running app and database**. It spins up a safe throwaway copy, replays real requests and browser pages against it, shows you which functions or SQL queries got slower, and posts clear before-and-after results on your pull request.

![How Forgeway Tests a Change Before You Merge](docs/assets/architecture-flow.svg)

---

## Why Use Forgeway?

Normally, testing a change forces a bad choice:
- **Mocked tests** are fast, but miss real bugs: slow database queries, table locks that cause downtime, broken page layouts, and memory spikes.
- **Staging environments** catch real bugs, but restoring a database with `pg_dump / pg_restore` takes minutes, uses gigabytes of disk, and breaks when two teammates test at once.

Forgeway gives you real copies without the wait:

1. **Instant, Private Copies.** Instead of duplicating a 10 GB database file by file, Forgeway shares unchanged disk blocks with the original and only stores what your test changes. Real customer info is replaced with fake data, and the copy has no internet access—so tests can never email a real user or charge a real card.
2. **Honest Results.** Behavior checks freeze the clock and randomness so flaky tests disappear. Speed checks run separately at full native speed so tracing never skews your numbers.
3. **Clear Proof on Every PR.** One command (`forgeway verify --auto`) routes checks from your git diff—running behavior checks, post-state database integrity & `[[invariants]]`, optional stateful API exploration (`--explore`), parallel race checks (`--prove-races`), UI boundary fuzzing (`--browser-fuzz`), diff-scoped mutation coverage (`--mutate`), static SQL lint & optional live database lock proofs (`--live-db`), paired `A-B-B-A` statistical speed checks, and live before-vs-after system telemetry (`SystemDiffGraph` + OpenTelemetry `gen_ai.*` checks)—explaining **why a PR failed**, signing an Ed25519 DSSE receipt, and surfacing results in the 3-tab dashboard (**Changes**, **Sandboxes**, **Traces**).
4. **Native Plugin & MCP App UI for Antigravity, Cursor, Claude App, Codex, and VS Code.** Run `forgeway init --agents` or install the portable [`plugin/`](plugin/README.md) bundle to connect `forgeway mcp --ui-apps`, exposing **2 focused coding-agent tools** (`verify_change`, `sandbox`) + **5 app-only workbench tools** (**7 total**) by default (or **12 granular Verification Oracle tools** with `--oracle-tools`, or **6 foundational tools** with `--core-tools`) **plus** the interactive 3-tab **Changes · Sandboxes · Traces** UI rendered natively inside coding IDEs—with zero local ports, zero Bearer tokens, and zero API keys.

---

## Real Numbers

Measured on an Apple M4 Max running Linux inside a VM (no fake or mocked numbers). Microbenchmark and full-application measurements are listed separately; see [docs/benchmarks.md](docs/benchmarks.md) for the full breakdown and limits.

![How Long It Takes to Copy a Database or Live App](docs/assets/benchmark-fork-latency.svg)

| Task | Baseline | With Forgeway | Measured Difference |
| :--- | :--- | :--- | :--- |
| **Copy a 10 GB database** | `60.7 s` (`pg_dump / pg_restore`) | **`33 ms`** (Btrfs snapshot) | **1,832× faster** |
| **Copy a live app + DB** (Next.js + Postgres, users stay signed in) | `10.1 s`, `1.2 GB` disk (`pg_dump / pg_restore`) | **`214 ms`**, `0.4 MB` disk, `201–262 MiB` RAM (CRIU + snapshot) · **`803 ms`** `[649–1,106]`, `806–883 MB` disk, `387–408 MiB` at load / `592 MiB` pool-reserved (Firecracker + snapshot) | **47× faster** (CRIU), 3,000× less disk |
| **Resume a small VM microbenchmark** (200 MiB Go service, nested KVM) | `11.6 s` (fresh VM boot) | **`192 ms`** (resume saved state) | **60× faster**, `4.3 MiB` read-only RAM/copy (`50` copies in 4 GiB VM; writes privatize pages) |
| **Repeat a browser screenshot test** | `7%–23%` match (normal Chrome) | **`100%`** match (`100/100` runs with `chrome-headless-shell --deterministic-mode`) | Zero flaky screenshots |

---

## Quick Start

Install a prebuilt binary on macOS or Linux without needing Rust (`curl | sh`, Homebrew, `npx`, or GHCR Docker), or build from source with Rust `1.96+`. For the full walkthrough (`forgeway.toml` examples, Docker usage, standalone `forgeway-plugin.tar.gz`, Linux prerequisites, dashboard views, and AI tool setup), see [docs/getting-started.md](docs/getting-started.md) or try one of the runnable **[Starter Examples](examples/README.md)** ([Node + SQLite](examples/node-http-sqlite/README.md), [Go + Postgres](examples/go-http-postgres/README.md), [Rust Axum + Postgres](examples/rust-axum-postgres/README.md)).

```bash
# 1. Install Forgeway (zero Rust required):
# Option A: SHA-256 verified binary (macOS / Linux) — add `-s -- --with-plugin` for the portable agent plugin
curl -fsSL https://raw.githubusercontent.com/DimitrijeDragasevic/forgeway/main/scripts/install.sh | sh

# Option B: Homebrew (macOS / Linux, using the release formula)
# brew install https://github.com/DimitrijeDragasevic/forgeway/releases/latest/download/forgeway.rb

# Option C: Run directly via npx (Node.js)
# npx forgeway doctor

# Option D: Official container image (GHCR)
# docker run --rm -v "$(pwd):/workspace" ghcr.io/dimitrijedragasevic/forgeway:latest doctor

# Option E: Build from source (Rust 1.96+)
# ./scripts/cargo-safe.sh build --release -p fw-cli

# 2. Check local OS, CoW filesystem, sandbox, and IDE agent readiness
forgeway doctor

# 3. Wire coding agents (Cursor, Claude, Codex, VS Code), optional pre-push hook, and CI workflow
forgeway --root ./my-service init --agents --hook --ci

# 4. Verify your current branch against main on isolated copies
#    (diff-routed tests, SQL/Postgres lock checks, SystemDiffGraph, speed, PR report & signed receipt)
forgeway --root ./my-service verify --auto

# 5. Install the native plugin + MCP App UI for Antigravity, Claude App, or Codex (zero ports or tokens!)
#    From a cloned Forgeway repo (or point your MCP host directly to `forgeway mcp --ui-apps`):
ln -sfn "$(pwd)/plugin" ~/.gemini/config/plugins/forgeway
```

### Native Plugin UI (Recommended) & Fallback Web Console

Forgeway ships its interactive 3-tab console (**Changes**, **Sandboxes**, **Traces**) directly inside **Antigravity**, **Claude App / Desktop**, and **OpenAI Codex** as a single-file **MCP App** (`ui://forgeway/console.html` via `forgeway mcp --ui-apps`)—see [`plugin/README.md`](plugin/README.md) for setup details.

For SSH sessions or terminal-only workflows without an MCP Apps host, Forgeway also embeds the same offline dashboard over local HTTP (plus a terminal UI via `forgeway tui`):

```bash
# Optional standalone HTTP fallback at http://127.0.0.1:8789
forgeway ui --bind 127.0.0.1:8789 --insecure-no-auth

# Or start the full dev setup (Dashboard + API + local 9-service AWS emulator via `forgeway aws-emulator`)
./scripts/dev-start.sh --with-emulator
./scripts/dev-stop.sh
```

### Add to GitHub Actions

Use [`action.yml`](action.yml) (6 inputs: `root`, `base`, `focus`, `migrations`, `live-db`, `forgeway-version`) to automatically block broken or slow pull requests:

```yaml
- uses: actions/checkout@v4
  with:
    fetch-depth: 0

- name: Forgeway PR Check
  uses: DimitrijeDragasevic/forgeway@v1
  with:
    focus: auto
```

---

## Documentation

| Guide | What's inside |
| :--- | :--- |
| **[Getting Started](docs/getting-started.md)** | Full setup, zero-Rust installs, sample `forgeway.toml`, dashboard tour, and AI editor setup. |
| **[Starter Examples](examples/README.md)** | Runnable starter templates: [Node + SQLite](examples/node-http-sqlite/README.md), [Go + Postgres](examples/go-http-postgres/README.md), and [Rust Axum + Postgres](examples/rust-axum-postgres/README.md). |
| **[Live Interactive Demos](https://dimitrijedragasevic.github.io/forgeway/)** | Interactive walkthrough of Forgeway's verification proofs, traces, and 3-tab console. |
| **[AWS Aurora & 1% Subsetting](docs/aws-aurora.md)** | Least-privilege AWS IAM/OIDC checklist, native Aurora fast clones, and 1% scrubbed DB subsets. |
| **[How It Works](docs/architecture.md)** | Plain-English explanation of the split-plane design and 11-crate core layout. |
| **[Platform & Verification Status](docs/e2e-platform-status.md)** | 11-crate architecture, default vs. opt-in CLI paths, and real-runtime test coverage. |
| **[Security & Safety](docs/security.md)** | How Forgeway keeps your data, secrets, and live servers safe. |
| **[Benchmarks & Limits](docs/benchmarks.md)** | Real measurements, charts, and an honest list of what still has limits. |
| **[Command Cheat Sheet](docs/cli.md)** | Quick list of `forgeway` commands, aliases, hidden utilities, and copy-paste examples. |
| **[`forgeway init`](docs/init.md)** | Detailed reference for repo detection, `--agents` IDE MCP wiring, hooks, and `forgeway.toml`. |
| **[Harness](harness/README.md)** · **[Raw Data](measurements/README.md)** | 7-stage core end-to-end test suite and raw benchmark files. |

---

## License

Proprietary — free to use locally and in CI via official releases. Source code is proprietary and all rights are reserved; see [LICENSE](LICENSE).

Need multi-tenant team dashboards, private VPC worker pools, or SSO/OIDC onboarding? Contact [dimitrije.sh](https://dimitrije.sh) for **Forgeway Team / Private Cloud**.

---

Built by [Dimitrije Dragašević](https://dimitrije.sh).
