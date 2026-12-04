# Slice 2 tasks: fork

Tasks for building slice 2 of [product-plan.md §7](product-plan.md#7-build-order) while slice 1 is still being finished. Each task is written to be handed to one agent on its own.

**Slice 2, done when:** `makefast fork` gives a working copy of a running system with its database and data, on a laptop and in a cluster, and calls that leave the copy are answered by stand-ins.

Design background: [product-plan.md §3.1](product-plan.md#31-fork-replay-and-proof) (what the measurements showed, with links to each result) and [fork-replay-measurements.md](fork-replay-measurements.md).

## Order

| Task | Depends on | Status |
|---|---|---|
| T1 Baseline check | none | done ([slice-2-check.md](slice-2-check.md)) |
| T2 Design proposal | T1 | done ([slice-2-design.md](slice-2-design.md)) |
| Owner decision on T2 | T2 | adopted in [slice-2-design.md](slice-2-design.md#8-decisions-and-open-questions) (decisions 2 & 3 settled; decision 1 kept as-is) |
| H3 Harness stage S2 (written by the owner's side, not a worker task) | owner decisions 2 and 3 | done ([s2.sh](../../harness/stages/s2.sh), [s2.coverage.md](../../harness/stages/s2.coverage.md)) |
| T3 Data fork | owner decision, H3 | done |
| T4 Compute fork | owner decision, H3 | done |
| T5 Isolation and stand-ins | owner decision, H3 | done |
| T6 `makefast fork` end to end on a laptop | T3, T4, T5 | done |
| T7 Fork in a cluster | T3, T5, owner decision, H3 | done |
| T8 Prove the row | T6, T7 | done ([s2.txt](../../harness/results/s2.txt)) |

T3, T4 and T5 can run at the same time in separate worktrees. They start once harness stage S2 exists ([harness.md, S2](harness.md#s2-fork-outline-fixed-when-t2s-design-is-decided)), so every task builds toward the same fixed checks.

## Rules for every task

- **Where to work:** your own git worktree, on a branch named `slice-2/t<n>-<short-name>`, made from the current `main`. Before handing back, merge `main` into your branch. Do not push. Do not merge into `main`; the owner reviews and merges.
- **Stay inside slice 2.** `makefast init` and `makefast plan` are slice 1's and are proven by harness stage S1. Do not edit them, `crates/mf-cli/src/detect.rs`, `crates/mf-cli/src/iac_setup.rs`, `crates/mf-cloud/`, `crates/mf-forge-mcp/`, or the `project` and `approval` parts of `MakefastConfig` in `crates/mf-protocol/src/lib.rs`; if your task needs a change there, ask in your hand-back. To keep merge conflicts small:
  - put new protocol types in a new file, `crates/mf-protocol/src/fork.rs`, and add only a `mod` and `pub use` line to `lib.rs`;
  - move the fork command's handling out of `crates/mf-cli/src/main.rs` (`Commands::Fork`, about line 1192) into `crates/mf-cli/src/fork_cmd.rs`, and leave only a one-line call to it in `main.rs`.
- **Never touch the harness.** Do not change `harness/`, `measurements/real-app/sample/` or `scripts/cargo-safe.sh`; your branch must pass `git diff --quiet main...HEAD -- harness/ measurements/real-app/sample/ scripts/cargo-safe.sh`. From T3 on, stage S2 (`harness/stages/s2.sh` on the `slice-2-audit` branch; read it there, keep your branch based on `main`) is what your work is checked against. If you think one of its checks is wrong, say why in your hand-back instead of editing it.
- **Decisions are the owner's.** Do not settle anything listed under "Decisions for the owner" below, or any design choice whose effects reach beyond your task. Write the question, the options and your recommendation in your hand-back, and keep working on whatever does not depend on the answer.
- **Personal data:** never use `measurements/real-app/`'s private dump or any real customer data. Use generated data (pgbench, or a seeded sample app).
- **Tests prove behaviour.** Each test has one purpose that its name states. Do not write tests that read source text, restate the implementation, or drive a shell script that prints canned output in place of the real tool. Where a real tool is needed (PostgreSQL, a filesystem snapshot, a VM), run the real one, and mark tests that need it as `#[ignore]` with a comment naming what they need.
- **Docs change with the code.** A change to behaviour, a command, a config key or a data shape updates the docs that describe it in the same commit. Do not describe what doesn't exist yet as if it did.
- **Commits:** use the repository's git identity (Dimitrije Dragasevic). Never mention AI, agents or any assistant in commits, code comments or docs, and never add co-author or "generated with" trailers.
- **Remove what your change makes dead.** In the files you own, restructure rather than bolt on.
- **Gates**, all passing before hand-back:
  ```
  cargo fmt --all -- --check
  cargo clippy --workspace --all-targets -- -D warnings
  cargo test -p mf-fork -p mf-protocol -p mf-cli
  cargo build --release -p mf-cli && bash harness/run.sh 1 --binary target/release/makefast
  git diff --quiet main...HEAD -- harness/ measurements/real-app/sample/ scripts/cargo-safe.sh
  ```
  plus the real runs each task names. The owner's side also runs stage S2 (`harness/run.sh 2 --vm`) against your binary on `slice-2-audit`.
- **Hand-back** (your final message, which the owner passes on for review):
  - what changed, by file;
  - what each gate printed (pass, or the failing line);
  - tests added, changed or removed, and why;
  - the real runs: exact commands, machine, and results;
  - questions for the owner, with options and your recommendation;
  - what you didn't verify, and the remaining risks.

  Cite `file:line`. Put long logs in a file on the branch and give its path.

## Decisions for the owner

These are open until the owner records an answer here.

1. **How a fork treats personal data:** under the same access rules as production, or masked when the fork is made ([product-plan.md §8](product-plan.md#8-open-decisions)). Until this is decided, keep the current `mask_pii` behaviour and don't extend it.
2. **The compute and data methods for each platform** (macOS laptop, Linux laptop, cluster), from T2's proposal.
3. **What describes "the running system" to fork:** services from `makefast.toml`, a compose file the user points to, or what the cluster runs. This depends on slice 1, where `init` asks the user for, or is pointed to, their Dockerfiles and compose files.

## T1 Baseline check

**Goal:** find out what the existing fork code actually does, so the later tasks build on facts. This is the first step every slice takes ([product-plan.md §7](product-plan.md#7-build-order)). Slice 1's check is the model: [slice-1-check.md](slice-1-check.md).

**Read:** `crates/mf-fork/` (storage, live_db, microvm, masker, manager, postgres, about 4,000 lines), the fork commands in `crates/mf-cli/src/main.rs` (`ForkCommands` at about line 606, handling at about line 1192), and the fork tests in `crates/mf-fork/tests/` and `crates/mf-cli/tests/`.

**Run:** build `makefast`, then fork a real small system. That means PostgreSQL with pgbench data plus one HTTP service that reads it, made in a scratch directory outside the repository. Run it on this Mac, and on a Linux VM made with Lima, the way the `measurements/` harnesses make theirs. Try each `makefast fork` subcommand (`create`, `list`, `destroy`, `firecracker-restore`, `neon-branch`).

**Done when:** `docs/plans/slice-2-check.md` is on your branch, with:
- a table of each part of the "done when": runs end to end / partly / no, and the evidence;
- for each subcommand, what it really does on each machine: which storage method it chose, whether the data is shared or copied, whether the copy's service answers, and whether the copy can reach the internet;
- what is stubbed, unused, or only proven against fakes;
- each existing fork test classified as "proves behaviour" or "restates or fakes", with `file:line`.

No code changes in this task.

## T2 Design proposal

**Goal:** propose how slice 2 forks a running system on each platform, grounded in the measured figures, so the owner can decide before code is written.

**Read:** [product-plan.md §3.1](product-plan.md#31-fork-replay-and-proof) and §3.5, `measurements/README.md` and the READMEs it links (compute-fork, real-app stage B, database-fork, fork-filesystems, restore-network, restore-load), and T1's `slice-2-check.md`.

**Done when:** `docs/plans/slice-2-design.md` is on your branch and answers each of these, with the measured figure that supports the answer and a link to it:
- **Compute:** CRIU on a filesystem snapshot (fastest, 214 ms, but it stopped at 13 or 14 copies in 4 GiB), or a microVM (803 ms, 50 copies)? Answer for each platform, including how a Mac does it (Apple's Virtualization framework directly, or a Linux VM), and say which measurements don't cover the case (Cloud Hypervisor and Apple's Virtualization framework were not measured).
- **Data:** filesystem snapshot or clone (Btrfs, ZFS, XFS reflink, APFS clone), a Neon branch, or a dump. Include what happens under write load, where PostgreSQL refused its TEMPLATE copies every time.
- **Known limits and how the design handles them:** held database connections are reset in the copy, Go listeners under CRIU, copy counts, and cold versus prepared network setup.
- **Isolation:** how the copy is cut off from the outside, and what answers its outbound calls in slice 2. Recordings come in slice 4, so slice 2 uses stand-ins: name which ones.
- **Cluster:** how a fork is made inside a Kubernetes cluster (volume snapshots, a namespace copy, sandboxed pods per §4 of the product plan), and what can be tried locally with kind or k3d.
- **Code:** what existing code in `crates/mf-fork/` is kept, changed or deleted.
- **Questions for the owner**, with a recommendation for each.

No code changes in this task.

## T3 Data fork

Starts after the owner decides on T2.

**Goal:** a fork's database is a copy that shares storage with the original until something changes. It is made in the chosen way on each platform, and it works while the original is being written to.

**Own:** `crates/mf-fork/src/storage.rs`, `live_db.rs`, `postgres.rs`, and their tests.

**Prove, each with a test against real PostgreSQL:**
- a write in the copy doesn't appear in the original, and the reverse;
- the copy is made while the original is under write load (pgbench running), and the copy is consistent: PostgreSQL starts on it without recovery errors, and the row counts match a point in time;
- the copy shares storage: the extra disk used is far below the database size (measure it, as `fork-filesystems` did);
- when the chosen method isn't available on the machine, the fork fails with a message naming what is missing. It never quietly falls back to a full copy;
- destroying the copy frees its storage and leaves the original untouched.

**Real runs:** on this Mac and on a Lima Linux VM, at 1 GB of pgbench data. Report the time until the copy first answers, next to the measured figures.

## T4 Compute fork

Starts after the owner decides on T2.

**Goal:** a fork's services are restored from a snapshot of the running services, in the way T2 chose for each platform, and they answer requests against the copied data.

**Own:** `crates/mf-fork/src/microvm.rs` (or the new module T2 names), `manager.rs`, and their tests.

**Prove, each with a test against a real service:**
- a restored copy answers its health check and a request that reads from its database;
- a signed-in session that existed before the fork still works in the copy (as real-app stage B checked);
- a held database connection that is reset in the copy is handled (retried or reopened) without an error reaching the caller;
- several copies of one system run side by side without sharing state;
- a copy that fails to restore is cleaned up completely: no processes, network setup or storage left behind.

**Real runs:** the scratch system from T1 on each platform T2 chose. Report the time until the first answer and the memory per extra copy.

## T5 Isolation and stand-ins

Starts after the owner decides on T2.

**Goal:** a fork has no route to the outside. Calls that try to leave it get an answer from a stand-in, never from the real destination.

**Own:** the network setup for forks (where T2 places it), the stand-in service, and their tests. Read `ForkSpec::egress_stub_endpoint` and `ForkHandle::network_sealed` in `crates/mf-protocol/src/lib.rs`. Move them into `fork.rs` if you change them, and leave `network_sealed` true only when it was checked.

**Prove, from inside a real fork:**
- an HTTP or HTTPS call to an outside host gets the stand-in's answer, and the stand-in logs the call;
- a raw TCP connection, a UDP packet or a DNS lookup for an outside name doesn't leave the machine. Prove it the way `measurements/real-app` proves its VM is closed: per-user drop counters on the firewall that cuts the copy off, and probes that try to leave (its README, "route_closed"), with a probe from outside the copy that does get out as the positive control;
- the copy can still reach its own services and its own database;
- if the network can't be sealed, the fork isn't started.

**Real runs:** on each platform T2 chose, with the firewall counters and probe results as evidence.

## T6 `makefast fork` end to end on a laptop

Starts after T3, T4 and T5 are merged and slice 1 is merged.

**Goal:** one command forks the running system described in the project, and `list` and `destroy` manage the forks.

**Own:** `crates/mf-cli/src/fork_cmd.rs` and the fork subcommands. Also own the `[fork]` section of `makefast.toml`, which is written only when the user first forks, not by `init`, and its docs.

**Prove:**
- `makefast fork create` on the scratch system gives a working copy: its service answers, it has the data, and its outbound calls reach the stand-in. Prove this with an end-to-end test of the built binary;
- `list` shows each fork with its state, and `destroy` removes everything `create` made;
- each subcommand that T1 found stubbed is now either working or removed (`firecracker-restore` and `neon-branch` were measurement tools, so keep them only if T2 says so);
- errors name the missing piece (no PostgreSQL running, no snapshot support, no project file).

## T7 Fork in a cluster

Starts after T3 and T5, and after the owner decides on T2.

**Goal:** `makefast fork` makes a working copy of a system running in a Kubernetes cluster, isolated in the same way.

**Prove:** on a local kind or k3d cluster running the scratch system:
- the copy's pods answer and have the data;
- the copy's writes don't reach the original;
- outbound calls are answered by the stand-in;
- `destroy` removes the copy's namespace, volumes and snapshots.

State what the local cluster can't show about EKS and GKE, and propose the smoke check that would cover it.

## T8 Prove the row

**Goal:** run slice 2's "done when" for real on a laptop and in a cluster, record the results, and mark the row in [product-plan.md §7](product-plan.md#7-build-order).

**Done when:** `docs/plans/slice-2-check.md` has a final section with the exact commands, the machines, and the results for each part of the "done when", and the row's status says what was run and where. Before `slice-2-audit` merges, the owner's side also runs `bash harness/run.sh 2 --vm --binary target/release/makefast --record harness/results/s2.txt` on it and the slice-end review ([harness.md](harness.md#slice-end-review)), and fixes each confirmed finding with a lasting test or check.
