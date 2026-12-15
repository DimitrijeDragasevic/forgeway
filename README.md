# Makefast

**Test every code change on a real, private copy of your app and database in milliseconds—before you merge.**

Git lets you branch your code in a split second. Makefast does the same thing for your **running app and database**. It spins up a safe, throwaway copy, replays real traffic and browser sessions against it, measures whether your change made things faster or slower, and posts clear before-and-after proof on your pull request.

![How Makefast Tests a Change Before You Merge](docs/assets/architecture-flow.svg)

---

## Why Makefast Exists

Testing a real change usually forces an annoying choice:
- **Mocked tests** are fast, but miss real-world bugs: slow SQL queries, database locks that cause downtime, broken UI layouts, and memory spikes.
- **Full staging environments** catch real bugs, but restoring a database takes minutes, eats gigabytes of disk space, and breaks whenever two teammates test at the same time.

Makefast gives you real environments at unit-test speed:

1. **Instant Copies.** Instead of copying an entire 10 GB database file by file, Makefast shares untouched disk blocks with the original (*Copy-on-Write*) and only stores what your test changes. Real user data is automatically replaced with fake data, and the copy is cut off from the internet so it can never email a real customer or charge a real card.
2. **Honest Checks (Correctness + Speed).** Correctness tests run with a frozen clock and fixed randomness so flaky tests disappear. Speed tests run separately at full native speed so tracking tools never distort your latency numbers.
3. **Clear Proof on Every PR.** Every passing run produces a tamper-proof signed summary you can read right inside your GitHub/GitLab pull request, the built-in local web dashboard, or your terminal.

---

## Real Numbers

All benchmarks below were measured on an Apple M4 Max running Linux inside a VM (no fake or mocked numbers). See [docs/benchmarks.md](docs/benchmarks.md) for the full breakdown and honest limits.

![How Long It Takes to Clone a Database or Live App](docs/assets/benchmark-fork-latency.svg)

| Task | Old way | With Makefast | Difference |
| :--- | :--- | :--- | :--- |
| **Clone a 10 GB database** | `60.7 s` (backup & restore) | **`33 ms`** (instant disk snapshot) | **1,832× faster** |
| **Clone a live app + DB** (users stay signed in) | `10.1 s` (`1.2 GB` disk) | **`214 ms`** (`0.4 MB` disk) | **47× faster**, 3,000× less disk |
| **Start a micro-VM copy** | `11.6 s` (fresh boot) | **`192 ms`** (resume saved state) | **60× faster**, `4.3 MB` RAM/copy |
| **Repeat a browser screenshot test** | `7%–23%` match (normal Chrome) | **`100%`** match (`100/100` runs) | Zero flaky screenshots |

---

## Quick Start

Makefast is a single binary built in Rust (requires Rust `1.88+`; Node.js `20+` is only needed if you want to rebuild the bundled web dashboard from source). For a full 5-minute walkthrough with `makefast.toml` examples and AI tool setup, see [docs/getting-started.md](docs/getting-started.md).

### 1. Build Makefast

```bash
./scripts/cargo-safe.sh build --release -p mf-cli
```

### 2. Set up your project & test a change

```bash
# Scan your repo (Docker, Compose, Terraform/OpenTofu) and create makefast.toml
makefast --root ./my-service init

# Preview infrastructure changes safely (secrets are hidden automatically)
makefast --root ./my-service plan

# Compare your current branch against main on two isolated copies
makefast --root ./my-service profile auto
```

### 3. Open the local Web Dashboard

Makefast includes an offline web dashboard built right into the binary. Servers fail closed by default, so pass `--insecure-no-auth` for local `127.0.0.1` use or `--token <secret>` to protect it:

```bash
# Quick local-only dashboard at http://127.0.0.1:8789
makefast ui --bind 127.0.0.1:8789 --insecure-no-auth

# Or run the full local dev stack (Dashboard + API + local AWS simulator)
./scripts/dev-start.sh --with-emulator
./scripts/dev-stop.sh
```

### 4. Add it to GitHub Actions

Drop this into your workflow to block slow or broken PRs automatically (uses [`action.yml`](action.yml)):

```yaml
- name: Makefast PR Check
  uses: ./
  with:
    rounds: "5"
    concurrency: "4"
```

---

## Plain-English Glossary

- **Fork:** An instant, private, throwaway copy of your running app and database.
- **Copy-on-Write / Snapshot:** A filesystem feature (`APFS`, `Btrfs`, `ZFS`, `XFS`) that clones gigabytes of files in milliseconds by sharing unchanged disk blocks until you write to them.
- **Replay:** Feeding recorded real HTTP traffic or browser sessions back into a copy with a frozen clock so bugs repeat reliably.
- **Signed Receipt:** A tamper-proof `Ed25519` summary proving which checks actually passed (verifiable offline).
- **MCP:** Model Context Protocol — lets AI coding assistants like Claude Code, Cursor, or Codex call Makefast's 18 tools directly.

---

## Documentation

| Guide | What it explains |
| :--- | :--- |
| **[Getting Started](docs/getting-started.md)** | 5-minute walkthrough: `makefast.toml` examples, dashboard tabs, MCP setup, and troubleshooting. |
| **[How It Works](docs/architecture.md)** | Plain-English tour of the design, how Makefast tests itself without mocks, and codebase layout. |
| **[Security & Safety](docs/security.md)** | Fail-closed auth, private cut-off copies, OS sandboxes, Git guardrails, and signed receipts. |
| **[Benchmarks & Limits](docs/benchmarks.md)** | Visual charts, real measurements, and an honest list of what still has limits. |
| **[Command Cheat Sheet](docs/cli.md)** | Quick reference of every `makefast` command and common copy-paste recipes. |
| **[`makefast init` Reference](docs/init.md)** | Exact detection rules, Compose overrides, and `makefast.toml` writer behavior. |
| **[`makefast plan` Reference](docs/plan.md)** | OpenTofu/Terraform runner details, secret hiding rules, and PR comments. |
| **[Verification Harness](harness/README.md)** | All 12 end-to-end VM harness stages (`harness/run-proven.sh`). |
| **[Raw Benchmark Data](measurements/README.md)** | Every raw script, log, and CSV behind the numbers on this page. |

---

## License

Apache-2.0 — see [LICENSE](LICENSE).
