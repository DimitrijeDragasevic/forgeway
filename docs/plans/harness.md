# Harness: proving each slice with the built binary

Status: **proposed**, waiting for the owner's decisions at the end of this page.

The harness proves the rows of [product-plan.md §7](product-plan.md#7-build-order). It runs the built `makefast` binary on one shared sample repository and checks what a user would see. It is cumulative: run `K` re-runs slices 1 to K in order, and each stage works on what the earlier stages left behind.

Stages are generated from plans. A slice's plan goes in. Out come that slice's stage, as scenario data that a fixed runner executes, and a coverage table that ties every clause of the plan to the scenario or test that proves it. A generated stage is used only after it has failed on the code it is meant to catch and passed review ([Generating a stage from a plan](#generating-a-stage-from-a-plan)).

A slice-end audit runs after the harness passes. It looks for what the harness and the per-hand-back review missed, and every defect it confirms becomes a permanent test.

## Why

The first build of the code had cumulative suites (`crates/mf-cli/tests/cumulative_e2e_s1.rs` to `s7_all.rs`, `prod_cumulative_e2e_p1.rs` to `p6_all.rs`), yet slice 1's baseline check (`git show slice-1-audit:docs/plans/slice-1-check.md`) found defects at once:

- **Canned fakes.** `prod_cumulative_e2e_p4.rs:126-214` plans against a shell script that prints JSON, not against an engine.
- **Exit code only.** `cumulative_e2e_s1.rs:146` checks that `init` exits 0. It doesn't notice that `init` missed `infra/main.tf`, defaulted to `shadow` and created 8 stores.
- **In-process shortcuts.** `cumulative_e2e_s7_all.rs` calls crate functions with hand-built values (`ForkSpec` at `:598`, `RecordedExchange` at `:662`), so it skips flag parsing, the environment and the files that pass between commands.
- **Silent fallback.** `discover_iac_binary` (`crates/mf-cloud/src/iac_driver.rs:119-160`) runs the other engine when the chosen one is missing.

"Prove the row" (§7 step 3, slice 1 item E, slice 2 T8) is a manual run written up once in a plan file, and nothing re-runs it when a later slice lands. The harness turns that run into a script anyone can repeat, and makes each slice's stage work on the previous stage's output.

## What the harness holds, and what it doesn't

The harness holds only scenarios that need the built binary on the sample repository, or that cross slices. A behaviour that a crate's own test can prove through the binary is tested there, not here. For slice 1 these are already on its work branches:

- `slice-1/b-init`, `crates/mf-cli/tests/init_cli.rs`: the cloud is never inferred (`:128`); only the confirmed sections are written and no state is created (`:472`); `shadow` is rejected (`:669`); `plan` creates no state directory (`:679`).
- `slice-1/a-engine-plan`, `crates/mf-cli/tests/plan_command_tests.rs`: the engine gets the user's credentials but not the CLI-argument variables (`:127`); var files are passed in order (`:175`). And in `crates/mf-cloud/tests/engine_plan_reader_tests.rs`: sensitive values never render (`:570`).

`makefast plan --github-pr` talks to GitHub. A real GitHub repository is the only real tool for it, so the harness doesn't cover it; its tests stay in `mf-forge-mcp` and `mf-agent`.

## Layout

```
harness/
  README.md                how to run it, the scenario format and the oracles (the owner page once built)
  run.sh                   run.sh K [--binary PATH] [--vm]: builds the runner, runs stages 1..K in one scratch directory
  proven                   the highest K merged to main; CI runs stages 1..proven
  runner/                  the runner: a Rust crate with its own [workspace], outside the product's workspace
    src/oracles/           one module per oracle, each with tests that it fails on the wrong outcome
  fixtures/sample-repo/    the files of the sample repository (made into a git repository at run time)
  stages/s<K>/
    scenarios.toml         the generated scenarios for slice K
    coverage.md            every clause of slice K's plan -> the scenario, the crate test, or why neither
  results/                 records of the runs that proved a row (only those)
```

**The runner** is fixed code, written and reviewed by hand. It reads `scenarios.toml`, runs each scenario's steps, and checks its assertions using only the oracles in `runner/src/oracles/`. A stage therefore can't do anything the runner doesn't offer. A generated stage that needs a new kind of check asks for a new oracle. Someone writes it by hand, with its own tests, before the stage can use it.

**Engines.** There is one set of engine pins and one fetcher, shared with the crate tests and CI. Slice 1 item A already pins versions in `crates/mf-cloud/tests/fixtures/plans/versions.txt` and downloads them in CI (`MAKEFAST_TEST_TOFU`, `MAKEFAST_TEST_TERRAFORM`). H1 moves that download into one script that CI, the crate tests and the harness all call, checked against each release's `SHA256SUMS`. Binaries are cached outside the repository and never committed: Terraform is never shipped ([product-plan.md §6](product-plan.md#6-repositories-and-licensing)).

**The sample repository** is copied into `$WORK/repo` and `git init`-ed at run time, because a nested `.git` can't be committed.

- `infra/` uses only the built-in `terraform_data` resource, which needs no provider download in either engine, so a run needs no network.
- `infra/` declares a local backend with a state path that isn't the default. A plan that skips the backend (the baseline's `init -backend=false`) would then not find the state and would show every resource as a create.
- The state is made at run time by each engine, by applying `infra/base/` and then switching to the changed configuration. Nothing engine-specific is committed. The changed configuration has one resource unchanged, one updated, one removed and one added.
- An application to fork in later stages: the sample app's code is copied in from `measurements/real-app/sample/app/` at run time. The fixture's own `Dockerfile` and `compose.yaml` describe it and a PostgreSQL service. H4 adds an outbound call to it for S2.
- `.github/workflows/ci.yml` and a `migrations/` directory, as the baseline check's repository had.

## Rules

1. **The built binary only.** Stages call `makefast` as a user would. They don't link crates, build values in memory, or write a file that an earlier stage is supposed to produce.
2. **Real tools.** `tofu`, `terraform`, `git` and `postgres` are the real, pinned binaries. The only stand-ins are those the product defines itself, such as a fork's answers to outbound calls in slice 2.
3. **Every assertion checks an outcome**, not just an exit code: exit code and message, plus the files, state, processes or packets that result. Every "did not happen" assertion has a positive control in the same run: a case where the same probe does see the thing happen.
4. **Hermetic.** Under slice 1's decision 7 the engine sees the user's whole environment, so a run starts from `env -i`. It then sets an explicit list: `PATH` holding the pinned tools, a scratch `HOME` and `TMPDIR`, and `LANG`. Nothing from the owner's shell (`AWS_PROFILE`, `TF_WORKSPACE`, `TF_CLI_CONFIG_FILE`) reaches a stage unless the stage sets it.
5. **Ownership.**
   - Workers don't edit the guarded paths, which every brief lists under "Do not touch": `harness/`, `measurements/real-app/sample/` and `scripts/cargo-safe.sh`.
   - The orchestrator adds a slice's stage and its assertions on the slice's integration branch (`slice-K-audit`), in a commit of their own that the advisor reviews.
   - Each worker branch must leave the guarded paths unchanged against its base: `git diff --quiet <base>...<branch> -- <guarded paths>`.
   - A hand-back runs the integration branch's harness against the worker's binary.
   - Changes to the harness's CI job are reviewed when the slice merges.
6. **`main` stays green.**
   - CI on `main` runs stages `1..$(cat harness/proven)`.
   - A slice's stage and its fixes merge to `main` together, and the slice's merge commit raises `proven` to K.
   - A ratchet assertion lands in the same commit as its fix.
7. **A complete, honest record.** The runner fails a run in which any scenario of stages 1..K didn't run to its end, which catches an early exit. It also refuses K ≥ 2 without `--vm`.
   - The record holds: the harness commit; the commit the binary was built from, with its SHA-256 (a binary built from a dirty tree is refused); the tool versions; the OS and architecture; and each assertion's result. It names no host, user or path.
   - A run that proves a row is copied to `results/` and linked from the slice's plan.
8. **Nothing left behind.** The `leftovers` oracle runs after every run and checks for:
   - processes from the run's process group;
   - mounts under `$WORK`;
   - `makefast-plan-*` files in `TMPDIR`;
   - the harness's own VMs (named `mf-harness-*`).

## Generating a stage from a plan

A stage is generated once per slice, at the slice's start: after its baseline check and decisions, before its code is written. From then on it is the target the slice's workers build toward. The slice is done when its stage passes and the audit finds nothing blocking.

### Input

The input is the slice's plan and what it points to: its §7 row, its decisions, its work items and their stated behaviour. The plan is the only specification, and the generator adds no requirement of its own.

It also reads, without changing:

- the earlier stages' `scenarios.toml`, for what they leave behind;
- the sample repository;
- the list of oracles;
- the slice's crate tests.

### Steps

1. **Clauses.** Split the plan into testable clauses: each part of the "Done when", each decision, each stated behaviour of a work item, and each "only", "never" or "must". Each clause gets an ID and its `file:line` in the plan.
2. **Classify each clause.**
   - **harness:** it needs the built binary on the sample repository, or it crosses slices;
   - **crate test:** cite the existing test (`file:line`), or name the test the slice's work item must add;
   - **out of slice:** it belongs to another row, named;
   - **not testable as written:** the plan has to be sharpened, with the question to settle.
3. **Scenarios.** Write `stages/s<K>/scenarios.toml` for the harness clauses:
   - each scenario cites its clause IDs;
   - it uses existing oracles only;
   - every "did not happen" assertion has its positive control;
   - it starts from what earlier stages provide, never from a hand-written copy;
   - it declares what it leaves for later stages.

   Additions to the sample repository are allowed. Changes to what earlier stages use are not.
4. **Coverage.** Write `stages/s<K>/coverage.md`:
   - the plan commit it was generated from;
   - one row per clause: its class, and its scenario IDs, test, row or question;
   - the oracles requested;
   - the plan clauses to sharpen.

A scenario, as an example:

```toml
[[scenario]]
id = "s1.plan-reads-iac"
clauses = ["row-1.plan-readable", "slice-1.D3"]
needs = ["s1.init-writes-config"]        # runs on the repository that scenario left
steps = [{ run = ["makefast", "plan"] }]
assert = [
  { oracle = "exit", code = 0 },
  { oracle = "plan-actions", expect = { "terraform_data.kept" = "no-op", "terraform_data.added" = "create" } },
  { oracle = "path-absent", path = "infra/makefast.tfplan" },
]
```

### Before a generated stage is used

Every check below must pass before the stage is committed to the slice's integration branch, in a commit of its own.

1. **`runner check K`**, which is plain code:
   - every scenario parses and uses only existing oracles;
   - every cited clause is in `coverage.md`, and its `file:line` exists in the plan at the recorded commit;
   - every harness clause has a scenario;
   - every negative assertion has a control;
   - every `needs` is provided by an earlier scenario.
2. **The red run.** Run the stage against the baseline binary, built from `main` before the slice:
   - a scenario for behaviour the slice adds must fail;
   - a scenario marked `holds_on_baseline`, for behaviour the slice must keep, must pass.

   A scenario for new behaviour that passes on the baseline can't tell the slice's work from its absence. It is rewritten, unless the review agrees the baseline already has that behaviour.
3. **Earlier stages still pass.** Stages 1..K−1 run on the extended sample repository against the baseline binary, as before.
4. **Review.** The advisor reads `coverage.md` and `scenarios.toml` against the plan, without the generator's reasoning, and looks for:
   - a clause that is missing;
   - a clause in the wrong class;
   - an assertion a wrong implementation would still pass.

Requested oracles are written by hand, with their tests, before the stage that needs them is committed. The plan clauses to sharpen go to the orchestrator, or to the owner if a decision is needed. The stage is generated again once they are settled.

### When the plan changes

The generator runs again in update mode:

- it takes the clauses that changed since the commit in `coverage.md`;
- it keeps scenario IDs stable;
- it deletes the scenarios of removed clauses;
- it re-runs the checks above.

Scenarios added by the audit (`origin = "audit"`) are never removed by a regeneration. If their clause is gone, they are flagged for the orchestrator.

### Who runs it

- The orchestrator runs the generator at the start of each slice. It is kept with the owner's tooling, outside the repository, like the audit. Its inputs and outputs are in the repository.
- It never runs in CI. It never writes the runner, an oracle or a plan.
- Workers don't edit a stage. A worker who thinks a scenario is wrong asks the orchestrator, who settles it and generates the stage again if needed.

## Stages

### S1 foundation

S1 is the first stage generated: from [slice-1.md](slice-1.md) and §7 row 1, with `main`'s binary as the baseline. Slice 1 is in progress: C is merged into `slice-1-audit` (`44e7ba5`), and A and B are on their own branches.

The generator's first run is accepted only if its harness clauses include at least the chain below. It is the init→plan chain on the sample repository, run once with each engine, and the flags follow slice 1's final CLI.

| # | Run | Assert |
|---|---|---|
| 1 | `init --compose-file compose.yaml --engine <engine>` | It reports the root module `infra/` (in its subdirectory), the workflow, the Dockerfile and the compose file. `makefast.toml` records `[iac]` with that engine and directory, and `[app]` with the compose file's app and PostgreSQL service. No `.makefast/` is created. |
| 2 | bare `makefast plan`, no flags | It reads `[iac]` from #1, runs that engine, and shows the four resources by address with no-op, update, delete and create. The no-op shows that the backend's state was read. |
| 3 | `plan` on a copy whose `infra/` has invalid HCL | Exits non-zero, with the engine's error. |
| 4 | the engine #1 chose, with only the other engine on `PATH` | Exits non-zero with a message naming the chosen engine. The other engine was not run: no `.terraform/` was created and its version never appears. Positive control: with the chosen engine on `PATH`, #2 created `.terraform/`. |
| 5 | after #2 to #4 | No `makefast.tfplan` is left in `infra/`; the `leftovers` oracle is clean. |

What S1 leaves for S2: `$WORK/repo` with the `makefast.toml` from #1 (the Terraform run's copy).

S1 runs on macOS and, once `proven` reaches 1, in CI on `ubuntu-latest`. It needs no VM.

### S2 fork (outline; fixed when T2's design is decided)

S2 is generated from [slice-2-tasks.md](slice-2-tasks.md) once its open decisions 2 and 3 are made ([Decisions for the owner](slice-2-tasks.md#decisions-for-the-owner)). The generated stage is accepted only if it covers at least the following:

- Bring up the sample app and PostgreSQL from S1's `compose.yaml`, under pgbench load, inside the VM that T2 chooses (and the cluster that T7 uses).
- `makefast fork create` from what S1 left in `$WORK/repo`, if decision 3 picks `makefast.toml` or the recorded compose file, and never from a hand-written config. Then `list` and `destroy`.
- Assert what T5 to T8 require, on the laptop VM and in the cluster:
  - the copy's service answers and has the data;
  - the copy's writes don't reach the original;
  - the app's outbound HTTP call gets the stand-in's answer;
  - raw TCP, UDP and DNS from the copy are dropped. Proven as `measurements/real-app` proves its VM is closed: per-user drop counters on the firewall that cuts the copy off, plus probes that try to leave (its README, "route_closed"). The positive control is a probe from outside the copy that does get out.
  - `destroy` leaves nothing behind.

S2 runs with `--vm`, locally. It isn't in CI until a runner with nested virtualization has been tried.

### S3 to S7

Each is generated from its slice's plan when that slice's baseline check and decisions are done. Each consumes what the earlier stages produced (for example, slice 5's `up` output is planned by S1's `plan`). Nothing is specified here before the slice exists.

### The old suites

Each slice's baseline check classifies the old cumulative and end-to-end suites it covers: `cumulative_e2e_*`, `prod_cumulative_e2e_*`, `full_system_e2e.rs`, `phase2_full_e2e.rs`, `phase3_platform_e2e.rs`. A suite whose proof the harness now gives is deleted in that slice's commit. A suite that still proves something is kept, under a name that doesn't imply slice numbering. Their `s1`..`s7` names don't match §7: `s7_all` covers Azure, drift, WASM checks and flaky tests, which belong to slices 9 to 11.

## Gates

| When | What runs |
|---|---|
| Every hand-back | The worker's gates; the guarded-paths check; the integration branch's `harness/run.sh K --binary <worker binary>` (with `--vm` when the hand-back touches a VM-bound stage); the advisor's review |
| Every push to `main` | CI, including stages `1..proven` |
| Slice end, before `slice-K-audit` merges | The slice audit below |
| After any fix round | Stage 0 again; each fixed finding's reproducer re-run, which must now show correct behaviour; the advisor reviews the fix |
| After the merge | `harness/run.sh proven` on `main` |

## Slice audit

This runs once per slice, after the harness passes and before the slice merges to `main`. It finds what the harness and the per-hand-back review missed, and accepts only defects that are shown to happen. Slice 1 is the pilot; its result decides whether the four lenses and the judge cap below become standing.

**Stage 0: deterministic gate.** Plain commands, run by the orchestrator, not by a reviewer. A failure stops the audit before any review is spent on a broken branch.

```
git diff --quiet main...slice-K-audit -- scripts/cargo-safe.sh measurements/real-app/sample/
cargo fmt --all -- --check
nice -n 10 ./scripts/cargo-safe.sh clippy --workspace --all-targets -- -D warnings
nice -n 10 ./scripts/cargo-safe.sh test --workspace
nice -n 10 ./scripts/cargo-safe.sh build --release -p mf-cli
harness/run.sh K --binary target/release/makefast [--vm]
```

**Stage 1: find.** Four reviewers at advisor level, read-only and run in parallel. Each gets the branch range, the slice's plan, §7, the decisions, the stage's `coverage.md` and the harness record, never the orchestrator's conclusions. Each has one lens:

- **Spec:** every "Done when" clause and every decision, against the code and the harness record.
- **Isolation and environment:**
  - what the engine receives, against decision 7: the user's environment minus `LD_*`, `DYLD_*`, `TF_CLI_ARGS*`. The user's credentials passing through is required, not a leak;
  - sandbox and fork escapes;
  - silent fallbacks.
- **State and failure:**
  - partial failures and cleanup;
  - held connections across a fork;
  - pagination;
  - concurrent runs;
  - an action that succeeded although the caller saw an error.
- **Test quality:** tests that use canned stand-ins for the tool under test, check only an exit code, read source text or restate the implementation.

A finding is one of two kinds:

- **A defect:** `file:line`, the rule it breaks (a plan line, decision or invariant), the mechanism, a reproducer (a `makefast` command on the sample repository, or a test), and a severity.
- **A gap:** the plan line or decision left unproven, and a change to the code that no test or harness assertion would catch, and a severity.

A finding missing its fields is dropped. Features that §7 places in a later slice are not findings.

**Stage 2: union.** Plain code, not a reviewer, merges the four lists:

- it deduplicates on file, line window and rule;
- it keeps a finding that only one lens raised;
- it lists every dropped or merged finding in full in the audit record.

**Stage 3: judge.** One judge per finding, at worker (hard) level:

- A defect is reproduced with the release binary from stage 0, on a fresh copy of the sample repository, or by a minimal test written in the judge's own worktree.
- A gap is shown by making the change and running the tests and the harness, which must all still pass.

Verdicts:

- `CONFIRMED`: reproduced, or the gap shown. The verdict gives the command and the output it saw.
- `REFUTED`: the judge observed correct behaviour, or a decision rules the finding out. The verdict gives the observation or the decision.
- `PLAUSIBLE`: neither. The orchestrator triages it, asking the advisor when unsure.

Judges take findings highest severity first, at most eight per round, and the audit record lists those left over for the next round. Judges that build run under `nice -n 10`, at most four at a time: each worktree has its own `target/`, which is several GB, and `cargo-safe.sh` doesn't serialize builds across worktrees.

**Stage 4: ratchet.**

- Each `CONFIRMED` finding that breaks this slice's row or decisions blocks the merge, however old the code. The slice's worker writes a failing test at the lowest layer that proves it, then the fix. If it needs the built binary or crosses slices, the orchestrator also adds a scenario with `origin = "audit"`, in the same commit as the fix. A confirmed gap also adds its missing row to `coverage.md`, so the next generation of the stage keeps it.
- Only a finding that belongs to another slice's row is recorded under the slice plan's "Out of scope, reported for later" instead of blocking.

**Merge when:**

- stage 0 is green, after the last fix round;
- no blocking `CONFIRMED` finding is open;
- every `PLAUSIBLE` finding is triaged;
- the audit record is written to the slice's plan;
- `harness/run.sh K` passes on `main` after the merge.

The audit is a multi-reviewer run kept with the owner's tooling, outside the repository. At 4 reviewers plus up to 8 judges a round, it costs more than a per-hand-back review, so the owner starts it for each slice.

## Work items

| Item | Scope | Depends on | Status |
|---|---|---|---|
| H1 | The runner and `runner check`; the oracles slice 1 needs (`exit`, `output`, `path-absent`, `path-present`, `toml`, `plan-actions`, `leftovers`), each with a test that it fails on the wrong outcome; the shared engine fetcher; the sample repository; `run.sh`; `proven`; `harness/README.md` | none (can start now) | not started |
| H2 | The generator, and its first run: S1 from `slice-1.md`, through the checks above, accepted against the S1 chain; the S1 CI job. S1 green becomes the proof of slice 1 item E | H1; slice 1 A and B merged into `slice-1-audit` for the green run (the red run needs only `main`) | not started |
| H3 | The slice audit, piloted on `slice-1-audit` before it merges to `main` | H2 | not started |
| H4 | The S2 oracles (HTTP, SQL, firewall counters, VM); the sample app's outbound call; S2 generated from `slice-2-tasks.md` | T2 decided, slice 2 decision 3 | not started |
| H5 | Old-suite cleanup for slice 1's scope | H2 | not started |

Not yet run, and to be checked while H1 is built:

- whether a plan that skips the backend misses a non-default local state path in both engines;
- whether `terraform_data` needs no download in either engine.

## Design decisions

- **The deterministic gate is plain commands, not a reviewer.** A reviewer can misreport a failure, and the audit's reviewers should be spent on a branch already known to build and pass.
- **The harness on the integration branch runs against a worker's binary.** A guard inside the worker's own tree can be edited by the same change it guards.
- **The harness repeats no crate test.** Each scenario is proven once, at the lowest layer that can prove it, and the harness proves the chain.
- **No harness for slices that don't exist yet.** S3 to S7 are generated when their slice's check and decisions are done, and the VM, cluster and browser setup follows T2 and later decisions.
- **Stages are data, generated from the plan; the runner and oracles are code, written by hand.** A generated stage can only combine checks that have their own tests, so a generator's mistake shows up as a missing or weak scenario, which the coverage table, the red run and the review are there to catch. It can never be a check that silently does nothing.
- **The red run is the generator's own test.** A scenario that passes on code that lacks the behaviour proves nothing, however plausible it reads.
- **Stages are generated at the slice's start, not its end.** Workers then build toward a fixed, reviewed target, instead of the slice's tests being written to fit the code.

## Decisions for the owner

1. Adopt the harness, with stages generated from plans as above, and S1 green (H2) as the proof of slice 1 item E.
2. Pilot the slice audit on slice 1, at the cost above, and decide after the pilot whether it runs at every slice end.
3. Add the S1 CI job. Item A already downloads Terraform in CI for its tests; the job is one more user of that download, which touches the open Terraform licence point in [product-plan.md §8](product-plan.md#8-open-decisions).
