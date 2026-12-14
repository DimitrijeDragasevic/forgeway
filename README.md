# Makefast

**Test every code change on a real, private copy of your app and database in milliseconds—before you merge.**

Git lets you branch your code in a split second. Makefast does the same thing for your **running app and database**. It spins up a safe, throwaway copy, replays real traffic and browser sessions against it, measures whether your change made things faster or slower, and posts clear before-and-after proof on your pull request.

![How Makefast Tests a Change Before You Merge](docs/assets/architecture-flow.svg)

---

## The Problem Makefast Solves

Normally, testing a change forces an annoying choice:
- **Mocked tests** are fast, but they miss real-world bugs: slow SQL queries, database locks that cause downtime, broken UI layouts, and memory spikes.
- **Full staging environments** catch real bugs, but restoring a database takes minutes, eats gigabytes of disk space, and breaks whenever two teammates test at the same time.

Makefast gives you real environments at unit-test speed:

1. **Instant Copies.** Instead of copying an entire 10 GB database file by file, Makefast shares untouched disk blocks with the original (called *Copy-on-Write*) and only stores what your test changes. Real user data is automatically replaced with fake data, and the copy is cut off from the internet so it can never email a real customer or hit a real payment API.
2. **Honest Checks (Correctness + Speed).** Correctness tests run with a frozen clock and fixed randomness so flaky tests disappear. Speed tests run separately at full native speed so tracking tools never distort your latency numbers.
3. **Clear Proof on Every PR.** Every run creates a tamper-proof summary you can read right inside your GitHub/GitLab pull request, the built-in local web dashboard, or your terminal.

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

Makefast is a single binary built in Rust (requires Rust `1.88+`, plus Node.js `20+` if you want to build the web dashboard from source).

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

Makefast includes a full web dashboard built right into the binary (works completely offline):

```bash
# Start the dashboard at http://127.0.0.1:8789
makefast ui --bind 127.0.0.1:8789

# Or run the full local dev setup (Dashboard + API + local AWS simulator)
./scripts/dev-start.sh --with-emulator
./scripts/dev-stop.sh
```

### 4. Add it to GitHub Actions

Drop this into your workflow to automatically block slow or broken PRs (uses [`action.yml`](action.yml)):

```yaml
- name: Makefast PR Check
  uses: ./
  with:
    rounds: "5"
    concurrency: "4"
```

---

## Guides

| Guide | What it explains |
| :--- | :--- |
| **[How It Works](docs/architecture.md)** | Plain-English tour of the design, safety rules, and how the codebase is organized. |
| **[Benchmarks & Limits](docs/benchmarks.md)** | Charts, real measurements, and an honest list of what still has limits. |
| **[Command Cheat Sheet](docs/cli.md)** | Quick reference of every `makefast` command grouped by what you want to do. |
| **[`makefast init` Details](docs/init.md)** | Exactly how `init` scans your repo and writes `makefast.toml`. |
| **[`makefast plan` Details](docs/plan.md)** | How infrastructure previews work, including secret hiding and PR comments. |
| **[Verification Harness](harness/README.md)** | How Makefast tests itself end-to-end (`harness/run-proven.sh`). |
| **[Raw Benchmark Data](measurements/README.md)** | Every raw script, log, and CSV behind the numbers on this page. |

---

## License

Apache-2.0 — see [LICENSE](LICENSE).
