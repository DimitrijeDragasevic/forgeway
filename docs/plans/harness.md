# Harness: proving each slice with the built binary

Status: active. S1 proven (`harness/proven` = 1).

The harness proves the rows of [product-plan.md §7](product-plan.md#7-build-order). It runs the built `makefast` binary on one shared sample repository and checks what a user would see. It is cumulative: run `K` re-runs slices 1 to K in order, and each stage works on what the earlier stages left behind.

Each stage is written from its slice's plan. The plan goes in. Out come a shell script for that slice's stage, and a coverage table that ties every clause of the plan to the check or test that proves it. A stage is used only after it has failed on the code it is meant to catch and passed review ([Writing a stage from a plan](#writing-a-stage-from-a-plan)).

A slice-end review runs after the harness passes. One reviewer with no part in the build runs the binary and tries to break the slice's row, and every defect it confirms becomes a permanent test.

## Why

The first build of the code had cumulative suites (`crates/mf-cli/tests/cumulative_e2e_s1.rs` to `s7_all.rs`, `prod_cumulative_e2e_p1.rs` to `p6_all.rs`), yet slice 1's baseline check ([slice-1-check.md](slice-1-check.md)) found defects at once:

- **Canned fakes.** `prod_cumulative_e2e_p4.rs:126-214` plans against a shell script that prints JSON, not against an engine.
- **Exit code only.** `cumulative_e2e_s1.rs:146` checks that `init` exits 0. It doesn't notice that `init` missed `infra/main.tf`, defaulted to `shadow` and created 8 stores.
- **In-process shortcuts.** `cumulative_e2e_s7_all.rs` calls crate functions with hand-built values (`ForkSpec` at `:598`, `RecordedExchange` at `:662`), so it skips flag parsing, the environment and the files that pass between commands.
- **Silent fallback.** `discover_iac_binary` (`crates/mf-cloud/src/iac_driver.rs:119-160`) runs the other engine when the chosen one is missing.

"Prove the row" (§7 step 3, slice 1 item E, slice 2 T8) is a manual run written up once in a plan file, and nothing re-runs it when a later slice lands. The harness turns that run into a script anyone can repeat, and makes each slice's stage work on the previous stage's output.

## What the harness holds, and what it doesn't

The harness holds only checks that need the built binary on the sample repository, or that cross slices. A behaviour that a crate's own test can prove through the binary is tested there, not here. For slice 1 these are in the crate suites:

- `crates/mf-cli/tests/init_cli.rs`: the cloud is never inferred (`:148`); only the confirmed sections are written and no state is created (`:1164`); `plan` creates no state directory (`:1425`); `shadow` is rejected (`:1452`); `--json init` emits valid JSON matching `makefast.toml` (`:1865`).
- `crates/mf-cli/tests/plan_command_tests.rs`: the engine gets the user's credentials but not the CLI-argument variables (`:127`); var files are passed in order (`:175`). And in `crates/mf-cloud/tests/engine_plan_reader_tests.rs`: sensitive values never render (`:659`, `:815`, `:1094`).

`makefast plan --github-pr` talks to GitHub. A real GitHub repository is the only real tool for it, so the harness doesn't cover it; its tests stay in `mf-forge-mcp` and `mf-agent`.

## Layout

```
harness/
  README.md                how to run it and how to write a stage (the owner page once built)
  run.sh                   run.sh K [--binary PATH] [--vm] [--red]: runs stages 1..K in one scratch directory
  proven                   the highest K merged to main; CI runs stages 1..proven
  lib.sh                   the checks that stages share, and the leftovers check
  lib-test.sh              shows that each shared check fails on a wrong outcome
  fixtures/sample-repo/    the files of the sample repository (made into a git repository at run time)
  stages/
    s<K>.sh                slice K's stage
    s<K>.coverage.md       every clause of slice K's plan -> the check, the crate test, or why neither
  results/                 records of the runs that proved a row (only those)
```

**Stages are shell scripts.** Each sources `lib.sh` and calls `makefast` as a user would.

- A stage lists its check IDs at the top, and marks the ones that must already hold before the slice is built.
- Every check reports `PASS` or `FAIL` under its ID.
- A failed check doesn't stop the stage, so one run shows every check's result.

`measurements/` is built the same way: scripts, a shared library, and tests of that library (`measurements/lib/test-vm-census.sh`).

**Engines.** There is one set of engine pins and one fetcher, shared with the crate tests and CI. Slice 1 item A already pins versions in `crates/mf-cloud/tests/fixtures/plans/versions.txt` and downloads them in CI (`MAKEFAST_TEST_TOFU`, `MAKEFAST_TEST_TERRAFORM`). H1 moves that download into one script that CI, the crate tests and the harness all call, checked against each release's `SHA256SUMS`. Binaries are cached outside the repository and never committed: Terraform is never shipped ([product-plan.md §6](product-plan.md#6-repositories-and-licensing)).

**The sample repository** is copied into `$WORK/repo` and `git init`-ed at run time, because a nested `.git` can't be committed.

- `infra/` uses only the built-in `terraform_data` resource, which needs no provider download in either engine, so a run needs no network.
- `infra/` declares a local backend with a state path that isn't the default. A plan that skips the backend (the baseline's `init -backend=false`) would then not find the state and would show every resource as a create.
- The state is made at run time by each engine, by applying `infra/base/` and then switching to the changed configuration. Nothing engine-specific is committed. The changed configuration has one resource unchanged, one updated, one removed and one added.
- An application to fork in later stages: the sample app's code is copied in from `measurements/real-app/sample/app/` at run time. The fixture's own `Dockerfile` and `compose.yaml` describe it and a PostgreSQL service. H3 adds an outbound call to it for S2.
- `.github/workflows/ci.yml` and a `migrations/` directory, as the baseline check's repository had.

## Rules

1. **The built binary only.** Stages call `makefast` as a user would. They don't link crates, build values in memory, or write a file that an earlier stage is supposed to produce.
2. **Real tools.** `tofu`, `terraform`, `git` and `postgres` are the real, pinned binaries. The only stand-ins are those the product defines itself, such as a fork's answers to outbound calls in slice 2.
3. **Every assertion checks an outcome**, not just an exit code: exit code and message, plus the files, state, processes or packets that result. Every "did not happen" assertion has a positive control in the same run: a case where the same probe does see the thing happen.
4. **Hermetic.** Under slice 1's decision 7 the engine sees the user's whole environment, so a run starts from `env -i`. It then sets an explicit list: `PATH` holding the pinned tools, a scratch `HOME` and `TMPDIR`, and `LANG`. Nothing from the owner's shell (`AWS_PROFILE`, `TF_WORKSPACE`, `TF_CLI_CONFIG_FILE`) reaches a stage unless the stage sets it.
5. **Ownership.**
   - Workers don't edit the guarded paths, which every brief lists under "Do not touch": `harness/`, `measurements/real-app/sample/` and `scripts/cargo-safe.sh`.
   - The orchestrator adds a slice's stage and its coverage table on the slice's integration branch (`slice-K-audit`), in a commit of their own that the advisor reviews.
   - Each worker branch must leave the guarded paths unchanged against its base: `git diff --quiet <base>...<branch> -- <guarded paths>`.
   - A hand-back runs the integration branch's harness against the worker's binary.
   - A worker who thinks a check is wrong asks the orchestrator, who settles it and updates the stage if needed.
   - Changes to the harness's CI job are reviewed when the slice merges.
6. **`main` stays green.**
   - CI on `main` runs stages `1..$(cat harness/proven)`.
   - A slice's stage and its fixes merge to `main` together, and the slice's merge commit raises `proven` to K.
   - A check added for a review finding lands in the same commit as its fix.
7. **A complete, honest record.** `run.sh` fails a run in which any check ID listed by stages 1..K reported no result, which catches an early exit. It also refuses K ≥ 2 without `--vm`.
   - The record holds: the harness commit; the commit the binary was built from, with its SHA-256 (a binary built from a dirty tree is refused); the tool versions; the OS and architecture; and each check's result. It names no host, user or path.
   - A run that proves a row is copied to `results/` and linked from the slice's plan.
8. **Nothing left behind.** The leftovers check in `lib.sh` runs after every run and looks for:
   - processes from the run's process group;
   - mounts under `$WORK`;
   - `makefast-plan-*` files in `TMPDIR`;
   - the harness's own VMs (named `mf-harness-*`).

## Writing a stage from a plan

The orchestrator writes a stage once per slice, at the slice's start: after its baseline check and decisions, before its code is written. From then on it is the target the slice's workers build toward. The slice is done when its stage passes and the slice-end review finds nothing blocking.

### Input

The input is the slice's plan and what it points to: its §7 row, its decisions, its work items and their stated behaviour. The plan is the only specification, and the stage adds no requirement of its own.

The orchestrator also reads, without changing:

- the earlier stages, for what they leave behind;
- the sample repository;
- `lib.sh`;
- the slice's crate tests.

### Steps

1. **Clauses.** Split the plan into testable clauses: each part of the "Done when", each decision, each stated behaviour of a work item, and each "only", "never" or "must". Each clause gets an ID and its `file:line` in the plan.
2. **Classify each clause.**
   - **harness:** it needs the built binary on the sample repository, or it crosses slices;
   - **crate test:** cite the existing test (`file:line`), or name the test the slice's work item must add;
   - **out of slice:** it belongs to another row, named;
   - **not testable as written:** the plan has to be sharpened, with the question to settle.
3. **The stage.** Write `stages/s<K>.sh` for the harness clauses:
   - each check has an ID;
   - every "did not happen" check has its positive control;
   - it starts from what earlier stages left in `$WORK`, never from a hand-written copy;
   - a check that more than one stage needs goes into `lib.sh`, with its test in `lib-test.sh`.

   Additions to the sample repository are allowed. Changes to what earlier stages use are not.
4. **Coverage.** Write `stages/s<K>.coverage.md`:
   - the plan commit it was written from;
   - one row per clause: its class, then its check IDs, test, row or question;
   - the plan clauses to sharpen.

### Before a stage is used

Every check below must pass before the stage is committed to the slice's integration branch.

1. **The red run.** `run.sh K --red --binary <baseline>` runs the stage against the baseline binary, built from `main` before the slice. It passes only when:
   - every check for behaviour the slice adds fails;
   - every check marked as already holding passes.

   A check for new behaviour that passes on the baseline can't tell the slice's work from its absence. It is rewritten, unless the review agrees the baseline already has that behaviour, and then it is marked as already holding.

   A check that fails on the baseline only because an earlier step failed has shown less than one that fails on its own. The review reads those checks with the most care.
2. **Earlier work still passes.** `lib-test.sh` passes, and stages 1..K−1 pass on the extended sample repository against the baseline binary, as before.
3. **Review.** The advisor reads the stage and its coverage table against the plan, without the writer's reasoning, and looks for:
   - a clause that is missing;
   - a clause in the wrong class;
   - a check a wrong implementation would still pass.

The plan clauses to sharpen go to the orchestrator, or to the owner if a decision is needed. The stage is updated once they are settled.

### When the plan changes

The orchestrator updates the coverage table and the stage in one commit, and the three checks above run again. Check IDs stay stable. A check added for a review finding stays unless its clause has left the plan, and the commit that removes it says so.

## Stages

### S1 foundation

S1 is the first stage: written from [slice-1.md](slice-1.md) and §7 row 1, with `main`'s binary as the baseline. Slice 1 is in progress: C is merged into `slice-1-audit` (`44e7ba5`), and A and B are on their own branches.

S1 is accepted only if its harness clauses include at least the chain below. It is the init→plan chain on the sample repository, run once with each engine, and the flags follow slice 1's final CLI.

| # | Run | Assert |
|---|---|---|
| 1 | `init --compose-file compose.yaml --engine <engine>` | It reports the root module `infra/` (in its subdirectory), the workflow, the Dockerfile and the compose file. `makefast.toml` records `[iac]` with that engine and directory, and `[app]` with the compose file's app and PostgreSQL service. No `.makefast/` is created. |
| 2 | bare `makefast plan`, no flags | It reads `[iac]` from #1, runs that engine, and shows the four resources by address with no-op, update, delete and create. The no-op shows that the backend's state was read. |
| 3 | `plan` on a copy whose `infra/` has invalid HCL | Exits non-zero, with the engine's error. |
| 4 | the engine #1 chose, with only the other engine on `PATH` | Exits non-zero with a message naming the chosen engine. The other engine was not run: no `.terraform/` was created and its version never appears. Positive control: with the chosen engine on `PATH`, #2 created `.terraform/`. |
| 5 | after #2 to #4 | No `makefast.tfplan` is left in `infra/`; the leftovers check is clean. |

What S1 leaves for S2: `$WORK/repo` with the `makefast.toml` from #1 (the Terraform run's copy).

S1 runs on macOS and, once `proven` reaches 1, in CI on `ubuntu-latest`. It needs no VM.

### S2 fork (outline; fixed when T2's design is decided)

S2 is written from [slice-2-tasks.md](slice-2-tasks.md) once its open decisions 2 and 3 are made ([Decisions for the owner](slice-2-tasks.md#decisions-for-the-owner)). It is accepted only if it covers at least the following:

- Bring up the sample app and PostgreSQL from S1's `compose.yaml`, under pgbench load, inside the VM that T2 chooses (and the cluster that T7 uses).
- `makefast fork create` from what S1 left in `$WORK/repo`, if decision 3 picks `makefast.toml` or the recorded compose file, and never from a hand-written config. Then `list` and `destroy`.
- Assert what T5 to T8 require, on the laptop VM and in the cluster:
  - the copy's service answers and has the data;
  - the copy's writes don't reach the original;
  - the app's outbound HTTP call gets the stand-in's answer;
  - raw TCP, UDP and DNS from the copy are dropped. Proven as `measurements/real-app` proves its VM is closed: per-user drop counters on the firewall that cuts the copy off, plus probes that try to leave (its README, "route_closed"). The positive control is a probe from outside the copy that does get out.
  - `destroy` leaves nothing behind.

S2 runs with `--vm`, locally. It isn't in CI until a runner with nested virtualization has been tried.

### S3 to S11

Each is written from its slice's plan when that slice's baseline check and decisions are done. Each consumes what the earlier stages produced (for example, slice 5's `up` output is planned by S1's `plan`). Nothing is specified here before the slice exists.

### The old suites

Each slice's baseline check classifies the old cumulative and end-to-end suites it covers: `cumulative_e2e_*`, `prod_cumulative_e2e_*`, `full_system_e2e.rs`, `phase2_full_e2e.rs`, `phase3_platform_e2e.rs`. A suite whose proof the harness now gives is deleted in that slice's commit. A suite that still proves something is kept, under a name that doesn't imply slice numbering. Their `s1`..`s7` names don't match §7: `s7_all` covers Azure, drift, WASM checks and flaky tests, which belong to slices 9 to 11.

## Gates

| When | What runs |
|---|---|
| Every hand-back | The worker's gates; the guarded-paths check; the integration branch's `harness/run.sh K --binary <worker binary>` (with `--vm` when the hand-back touches a VM-bound stage); the advisor's review |
| Every push to `main` | CI, including stages `1..proven` |
| Slice end, before `slice-K-audit` merges | The slice-end review below |
| After any fix round | The review's gates again; each fixed finding's reproducer re-run, which must now show correct behaviour; the advisor reviews the fix |
| After the merge | `harness/run.sh proven` on `main` |

## Slice-end review

This runs once per slice, after the harness passes and before the slice merges to `main`. It finds what the harness and the per-hand-back review missed, and accepts only defects that are shown to happen.

**1. Gates.** Plain commands, run by the orchestrator, not by a reviewer. A failure stops the review before any of it is spent on a broken branch.

```
git diff --quiet main...slice-K-audit -- scripts/cargo-safe.sh measurements/real-app/sample/
cargo fmt --all -- --check
nice -n 10 ./scripts/cargo-safe.sh clippy --workspace --all-targets -- -D warnings
nice -n 10 ./scripts/cargo-safe.sh test --workspace
nice -n 10 ./scripts/cargo-safe.sh build --release -p mf-cli
harness/run.sh K --binary target/release/makefast [--vm]
```

**2. One reviewer runs the binary.** The reviewer is at advisor level and had no part in building the slice.

- It gets the branch range, the slice's plan, §7, the decisions, the stage with its coverage table, the harness record and the release binary from step 1. It never gets the orchestrator's conclusions.
- It works on a scratch copy of the sample repository and changes nothing on the branch.
- It tries to break each "Done when" clause and each decision by running `makefast`.

It looks for:

- **Spec:** a "Done when" clause or a decision that the code doesn't meet.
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

- **A defect:** `file:line`, the rule it breaks (a plan line, decision or invariant), the mechanism, the command the reviewer ran with the output it saw, and a severity.
- **A gap:** the plan line or decision left unproven, a change to the code that no test or harness check would catch, and a severity.

A finding missing its fields is dropped. Features that §7 places in a later slice are not findings.

**3. Confirm.** No finding is acted on as reported.

- A defect: the orchestrator re-runs its command with the release binary on a fresh copy of the sample repository.
- A gap: a worker makes the change in its own worktree and runs the tests and the harness, which must all still pass.

Verdicts:

- `CONFIRMED`: reproduced, or the gap shown. The verdict gives the command and the output it saw.
- `REFUTED`: correct behaviour was observed, or a decision rules the finding out. The verdict gives the observation or the decision.
- `PLAUSIBLE`: neither, for example a race, or a path only another platform reaches. It isn't dropped: the orchestrator settles it, asking the advisor when unsure.

**4. Ratchet.**

- Each `CONFIRMED` finding that breaks this slice's row or decisions blocks the merge, however old the code. The slice's worker writes a failing test at the lowest layer that proves it, then the fix. If it needs the built binary or crosses slices, the orchestrator also adds a check to the stage, in the same commit as the fix. A confirmed gap also adds its missing row to the coverage table.
- Only a finding that belongs to another slice's row is recorded under the slice plan's "Out of scope, reported for later" instead of blocking.

**Merge when:**

- the gates are green, after the last fix round;
- no blocking `CONFIRMED` finding is open;
- every `PLAUSIBLE` finding is settled;
- the review's record is written to the slice's plan;
- `harness/run.sh K` passes on `main` after the merge.

### The wider review

One reviewer may not be enough for a slice whose subject is isolation, such as slice 2's fork. The wider review replaces steps 2 and 3:

- Four reviewers run in parallel, one for each of the four areas above.
- Plain code merges the four lists. It deduplicates on file, line window and rule, keeps a finding that only one reviewer raised, and lists every dropped or merged finding in full in the record.
- One judge per finding, at worker (hard) level, confirms it as step 3 does, in its own worktree.
- Judges take findings highest severity first, at most eight per round, and the record lists those left over for the next round.
- Judges that build run under `nice -n 10`, at most four at a time: each worktree has its own `target/`, which is several GB, and `cargo-safe.sh` doesn't serialize builds across worktrees.

It is kept with the owner's tooling, outside the repository. It uses four reviewers and up to eight judges a round where step 2 uses one reviewer, so the owner starts it.

## Work items

| Item | Scope | Depends on | Status |
|---|---|---|---|
| H1 | The sample repository; the shared engine fetcher; `run.sh`, `lib.sh` with `lib-test.sh`, and `proven`; S1 and its coverage table, written from `slice-1.md` and taken through the red run and the review; the S1 CI job; `harness/README.md`; old-suite cleanup for slice 1's scope. S1 green becomes the proof of slice 1 item E | None up to the red run, which needs only `main`. The green run, the CI job and the cleanup need slice 1 A and B merged into `slice-1-audit` | done |
| H2 | The slice-end review of `slice-1-audit`, before it merges to `main` | H1 | done |
| H3 | The sample app's outbound call; the VM, HTTP, SQL and firewall-counter checks; S2 written from `slice-2-tasks.md` | T2 decided, slice 2 decision 3 | not started |

Verified in `S1`:

- `init -backend=false` fails on a non-default local backend in both OpenTofu and Terraform (`plan` therefore runs `init -input=false` with the configured backend, proven by `S1-09` and `S1-21`);
- `terraform_data` needs zero provider download in both OpenTofu and Terraform.

## Design decisions

- **The gates are plain commands, not a reviewer.** A reviewer can misreport a failure, and the review should be spent on a branch already known to build and pass.
- **The harness on the integration branch runs against a worker's binary.** A guard inside the worker's own tree can be edited by the same change it guards.
- **The harness repeats no crate test.** Each behaviour is proven once, at the lowest layer that can prove it, and the harness proves the chain.
- **No harness for slices that don't exist yet.** S3 to S11 are written when their slice's check and decisions are done, and the VM, cluster and browser setup follows T2 and later decisions.
- **Stages are shell scripts with a small shared library, not a runner with its own scenario format.** There are eleven stages at most and one maintainer, and a runner would be a second program to build, test and keep. What a runner would guarantee, that a check can't silently prove nothing, comes from the red run and the positive controls.
- **The red run is the stage's own test.** A check that passes on code that lacks the behaviour proves nothing, however plausible it reads.
- **A stage is written at the slice's start, not its end.** Workers then build toward a fixed, reviewed target, instead of the slice's tests being written to fit the code.
- **One reviewer at slice end by default.** Slice 1's baseline check was one pass that built the binary and ran it, and it found what thirteen passing suites had missed. Whether four reviewers find more than one has not been measured here, so the wider review is kept for the slices where a missed defect costs most.

## Decisions for the owner

1. Adopt the harness, with stages written from plans as above, and S1 green (H1) as the proof of slice 1 item E.
2. Use the one-reviewer slice-end review on slice 1, and start the wider review yourself for the slices that need it.
3. Add the S1 CI job. Item A already downloads Terraform in CI for its tests; the job is one more user of that download, which touches the open Terraform licence point in [product-plan.md §8](product-plan.md#8-open-decisions).
