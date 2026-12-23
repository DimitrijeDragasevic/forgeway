# Makefast

**Test every code change on a real, private copy of your app and database in milliseconds—before you merge.**

Git lets you branch your code in a split second. Makefast does the same thing for your **running app and database**. It spins up a safe throwaway copy, replays real requests and browser pages against it, shows you which functions or SQL queries got slower, and posts clear before-and-after results on your pull request.

![How Makefast Tests a Change Before You Merge](docs/assets/architecture-flow.svg)

---

## Why Use Makefast?

Normally, testing a change forces a bad choice:
- **Mocked tests** are fast, but miss real bugs: slow database queries, table locks that cause downtime, broken page layouts, and memory spikes.
- **Staging environments** catch real bugs, but restoring a database takes minutes, uses gigabytes of disk, and breaks when two teammates test at once.

Makefast gives you real copies without the wait:

1. **Instant, Private Copies.** Instead of duplicating a 10 GB database file by file, Makefast shares unchanged disk blocks with the original and only stores what your test changes. Real customer info is replaced with fake data, and the copy has no internet access—so tests can never email a real user or charge a real card.
2. **Honest Results.** Behavior checks freeze the clock and randomness so flaky tests disappear. Speed checks run separately at full native speed so tracing never skews your numbers.
3. **Clear Proof on Every PR.** One command (`makefast compare`) runs behavior, post-state database integrity & `[[invariants]]`, optional stateful API exploration (`--explore`), parallel race checks (`--prove-races`), UI boundary fuzzing (`--browser-fuzz`), diff-scoped mutation coverage (`--mutate`), database lock proofs, paired `A-B-B-A` statistical speed checks, and OpenTelemetry `gen_ai.*` checks—explaining **why a PR failed**, signing a proof receipt, and opening in the 3-tab dashboard (**Changes**, **Sandboxes**, **Traces**).
4. **Built as a Verification Oracle for AI Coding Agents.** Connect Claude Code, Cursor, or Codex over `makefast mcp` (12 focused verification tools including `compare_branch`, `verify_properties`, and `verify_diff_mutations`, with zero API keys in Makefast) so your agent verifies edits against real sandboxes, databases, concurrency races, and traces before asking you to merge.

---

## Real Numbers

Measured on an Apple M4 Max running Linux inside a VM (no fake or mocked numbers). See [docs/benchmarks.md](docs/benchmarks.md) for the full breakdown and limits.

![How Long It Takes to Copy a Database or Live App](docs/assets/benchmark-fork-latency.svg)

| Task | Old way | With Makefast | Difference |
| :--- | :--- | :--- | :--- |
| **Copy a 10 GB database** | `60.7 s` (backup & restore) | **`33 ms`** (disk snapshot) | **1,832× faster** |
| **Copy a live app + DB** (users stay signed in) | `10.1 s` (`1.2 GB` disk) | **`214 ms`** (`0.4 MB` disk) | **47× faster**, 3,000× less disk |
| **Start a small VM copy** | `11.6 s` (fresh boot) | **`192 ms`** (resume saved state) | **60× faster**, `4.3 MB` RAM/copy |
| **Repeat a browser screenshot test** | `7%–23%` match (normal Chrome) | **`100%`** match (`100/100` runs) | Zero flaky screenshots |

---

## Quick Start

Install a prebuilt binary on macOS or Linux (SHA-256 verified), or build from source with Rust `1.88+`. For the full 5-minute walkthrough (`makefast.toml` examples, Linux prerequisites, dashboard views, and AI tool setup), see [docs/getting-started.md](docs/getting-started.md).

```bash
# 1. Install Makefast (macOS / Linux)
curl -fsSL https://raw.githubusercontent.com/DimitrijeDragasevic/makefast/main/scripts/install.sh | sh

# Or build from source (Rust 1.88+):
# ./scripts/cargo-safe.sh build --release -p mf-cli

# 2. Check local OS, CoW filesystem, and sandbox readiness
makefast doctor

# 3. Scan your project and create makefast.toml
makefast --root ./my-service init

# 4. Compare your current branch against main on isolated copies
#    (tests, SQL/Postgres lock checks, speed, traces, PR report & signed receipt)
makefast --root ./my-service compare

# 5. Open the 3-tab local dashboard (Changes, Sandboxes, Traces)
makefast --root ./my-service ui --bind 127.0.0.1:8789 --insecure-no-auth
```

### Open the Built-In Web Dashboard

Makefast bundles an offline web dashboard inside the binary. To prevent accidentally exposing an open server, pass `--insecure-no-auth` for local-only use on your machine (or `--token <secret>` to lock it):

```bash
# Local dashboard at http://127.0.0.1:8789
makefast ui --bind 127.0.0.1:8789 --insecure-no-auth

# Or start the full dev setup (Dashboard + API + local AWS simulator)
./scripts/dev-start.sh --with-emulator
./scripts/dev-stop.sh
```

### Add to GitHub Actions

Use [`action.yml`](action.yml) to automatically block broken or slow pull requests:

```yaml
- name: Makefast PR Check
  uses: DimitrijeDragasevic/makefast@v1
  with:
    rounds: "5"
    concurrency: "4"
```

---

## Documentation

| Guide | What's inside |
| :--- | :--- |
| **[Getting Started](docs/getting-started.md)** | 5-minute setup, sample `makefast.toml`, dashboard tour, and AI editor setup. |
| **[AWS Aurora & 1% Subsetting](docs/aws-aurora.md)** | One-command AWS IAM role setup, native Aurora fast clones, and 1% scrubbed DB subsets. |
| **[How It Works](docs/architecture.md)** | Plain-English explanation of the design and codebase layout. |
| **[Platform & Verification Status](docs/e2e-platform-status.md)** | Crate-by-crate architecture, default vs. opt-in CLI paths, and real-runtime test coverage. |
| **[Security & Safety](docs/security.md)** | How Makefast keeps your data, secrets, and live servers safe. |
| **[Benchmarks & Limits](docs/benchmarks.md)** | Real measurements, charts, and an honest list of what still has limits. |
| **[Command Cheat Sheet](docs/cli.md)** | Quick list of `makefast` commands and copy-paste examples. |
| **[`makefast init`](docs/init.md)** · **[`makefast plan`](docs/plan.md)** | Detailed references for repo detection and Terraform/OpenTofu plans. |
| **[Harness](harness/README.md)** · **[Raw Data](measurements/README.md)** | End-to-end test suite and raw benchmark files. |

---

## License

Apache-2.0 — see [LICENSE](LICENSE).

---

Built by [Dimitrije Dragašević](https://dimitrije.sh).
