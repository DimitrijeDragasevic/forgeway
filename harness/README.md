# Harness

The harness proves the rows of [docs/plans/product-plan.md §7](../docs/plans/product-plan.md#7-build-order) by running the built `makefast` binary against one shared sample repository and checking what a user sees. Design background and slice-end review rules live in [docs/plans/harness.md](../docs/plans/harness.md).

Runs are cumulative: `run.sh K` executes stages `1..K` in order inside one scratch directory (`$WORK`), and each stage works on the repository state that earlier stages left behind in `$WORK/repo`.

The harness holds only checks that need the built binary on the sample repository or that cross slices. Behaviour that a crate test can prove stays in its crate (`crates/mf-cli/tests/`, `crates/mf-cloud/tests/`, and sibling crates) and is never duplicated here. Commands that require a live GitHub repository (`makefast plan --github-pr`) also stay in their crate tests.

## Commands

Fetch and verify pinned OpenTofu and Terraform binaries (cached outside the repository under `${MAKEFAST_ENGINE_CACHE:-${RUNNER_TEMP:-/tmp}/makefast-engines-$(id -u)}` with mode `0700` and checked against published SHA-256 sums so Terraform is never committed or shipped):

```sh
bash scripts/fetch-engines.sh
# Export MAKEFAST_TEST_TOFU and MAKEFAST_TEST_TERRAFORM into the current shell:
eval "$(bash scripts/fetch-engines.sh)"
```

Run the shared assertion and leftovers self-tests:

```sh
bash harness/lib-test.sh
```

Run the red gate at the start of slice `K` against the pre-slice `main` binary (every `new` check in `s<K>.sh` must fail; every `baseline` check and stages `1..K-1` must pass):

```sh
bash harness/run.sh K --red --binary <baseline-binary>
```

Prove stages `1..K` against a release build (`--vm` is required for `K >= 2`; `--record` refuses a dirty working tree and writes a host-free provenance and verdict log):

```sh
bash harness/run.sh K --binary target/release/makefast [--vm] [--record harness/results/sK.txt]
```

When `--binary` points inside a git worktree (such as `target/release/makefast`), `run.sh` verifies that worktree is clean and records its `HEAD` commit automatically. When `--binary` lives outside any git worktree (for example a copied `<baseline-binary>` or an out-of-tree `CARGO_TARGET_DIR`), set both `MAKEFAST_BINARY_COMMIT` (the commit hash the binary was built from) and `MAKEFAST_BINARY_TREE` (the clean git worktree checked out at that commit) so `run.sh` can verify clean-tree provenance:

```sh
MAKEFAST_BINARY_COMMIT=<commit> MAKEFAST_BINARY_TREE=<clean-worktree> \
  bash harness/run.sh K --red --binary <baseline-binary>
```

Run the harness job of the local CI run: the self-tests, a release build, and stages `1..proven` (with `--vm` once `proven` reaches 2):

```sh
bash harness/run-proven.sh
```

## Layout

```text
harness/
  README.md                how to run the harness and how to write a stage
  run.sh                   runs stages 1..K in one scratch directory under env -i
  proven                   highest K merged to main (0 before Slice 1 lands)
  run-proven.sh            the local CI run's harness job: lib-test.sh, release build, stages 1..proven
  lib.sh                   shared outcome assertions, PASS/FAIL reporting, and leftovers check
  lib-test.sh              proves every shared check in lib.sh fails on a wrong outcome
  fixtures/sample-repo/    sample repository files copied to $WORK/repo and git-initialized at run time
  stages/
    s<K>.sh                slice K's stage script
    s<K>.coverage.md       clause-by-clause mapping from slice K's plan to checks or crate tests
  results/                 committed records of the runs that proved each row (only those)
```

`fixtures/sample-repo/` uses only the built-in `terraform_data` resource under `infra/` with a non-default local backend path so `tofu` and `terraform` run offline while still testing real backend initialization and state reads. At run time `run.sh` copies `fixtures/sample-repo/` into `$WORK/repo`, copies the sample application from `measurements/real-app/sample/app/` into `$WORK/repo/app/`, and runs `git init` with an initial commit on `main`. `stages/s1.sh` (not `run.sh`) then runs each engine against `infra/base/` (`init` and `apply`) to populate the non-default local backend state (`infra/state/custom.tfstate`), switches `infra/main.tf` to `infra/changed/main.tf`, and removes `.terraform`, `.terraform.lock.hcl`, `infra/base/`, and `infra/changed/` before testing `makefast init` and `makefast plan`.

## Writing a Stage (`s<K>.sh` and `s<K>.coverage.md`)

Write slice `K`'s stage at slice start, after the baseline check and owner decisions are settled and before slice implementation begins.

1. **Map the plan to `stages/s<K>.coverage.md`.** Split the slice plan and its §7 row into individual testable clauses (`Done when` items, decisions, work-item guarantees, and every `only`, `never`, or `must`) with `file:line` references. Record the plan commit at the top of `s<K>.coverage.md` and classify every clause as one of:
   - `harness` — requires the built binary on the sample repository or crosses slices (cite `S<K>-<NN>` check IDs);
   - `crate test` — proven at crate level (cite existing `file:line` or the test the slice will add);
   - `out of slice` — belongs to a named later §7 row;
   - `not testable as written` — lists the exact question to settle before locking the stage.

2. **Declare checks at the top of `stages/s<K>.sh`.** List every check in header comments before any commands run:

   ```sh
   # CHECK: S1-01 new — init writes [iac] and [app] to makefast.toml without creating .makefast/
   # CHECK: S1-02 baseline — invalid HCL in infra/ exits non-zero with engine diagnostics
   ```

   Mark behaviour introduced by slice `K` as `new` and behaviour that already holds on `main` before the slice as `baseline`. `run.sh` parses `# CHECK:` headers up front and fails the run if any declared ID emits no verdict (catching early script exits) or if an undeclared ID reports. Failed checks record `FAIL` without aborting the stage so one run reports every check.

3. **Assert outcomes and include positive controls.** Source `"$HARNESS_ROOT/lib.sh"` and invoke `makefast` (on `PATH` via `$SYS_BIN_DIR`) or `"$MAKEFAST_BIN"` as a user would—never build crate types in memory or hand-write files an earlier stage produces. Check exit codes, output messages, and resulting files, state, processes, or packets; never check exit code alone. Every negative ("did not happen") assertion needs a positive control in the same run showing that the same probe detects the condition when it does happen. Move assertions needed by more than one stage into `lib.sh` and add a failing-case test in `lib-test.sh`.

4. **Respect the `env -i` sandbox and `$WORK` chain.** `run.sh` starts stages under `env -i` with an explicit variable set (`PATH` set to `$ENGINE_BOTH_DIR:$SYS_BIN_DIR` containing the pinned engines, `makefast`, and standard system tools, scratch `HOME` and `TMPDIR`, `LANG` / `LC_ALL`, `WORK`, `HARNESS_ROOT`, `MAKEFAST_BIN`, `TOFU_BIN`, `TERRAFORM_BIN`, `ENGINE_BOTH_DIR`, `TOFU_ONLY_DIR`, `TERRAFORM_ONLY_DIR`, `SYS_BIN_DIR`, `HARNESS_RED`, `HARNESS_VM`, and `HARNESS_RESULTS_FILE`). Host shell variables (`AWS_PROFILE`, `TF_WORKSPACE`, `TF_CLI_CONFIG_FILE`, `LD_*`, `DYLD_*`, `TF_CLI_ARGS*`) never enter unless a stage exports them explicitly for a check. Start from what stages `1..K-1` left in `$WORK/repo`; additions to `fixtures/sample-repo/` are allowed only when stages `1..K-1` still pass unchanged.

5. **Pass the red run and leftovers check before use.** Before committing `s<K>.sh` to `slice-K-audit`:
   - `bash harness/lib-test.sh` must pass;
   - `bash harness/run.sh $((K - 1)) --binary <baseline-binary>` must pass on the updated fixture (with `MAKEFAST_BINARY_COMMIT` and `MAKEFAST_BINARY_TREE` set when `<baseline-binary>` is outside a git worktree);
   - `bash harness/run.sh K --red --binary <baseline-binary>` must pass (every `new` check fails on `<baseline-binary>` and every `baseline` check passes);
   - `lib.sh`'s post-run leftovers check must come back clean: no surviving processes in the run's process group, no mounts under `$WORK`, no `makefast-plan-*` files in `$TMPDIR`, and no `mf-harness-*` VMs.

6. **Prove and raise `harness/proven` on merge.** Feature branches never modify `harness/`, `measurements/real-app/sample/`, or `scripts/cargo-safe.sh`:

   ```sh
   git diff --quiet <base>...<branch> -- harness/ measurements/real-app/sample/ scripts/cargo-safe.sh
   ```

   When slice `K` passes all gates, its recorded proof (`--record harness/results/sK.txt`), and its slice-end review, update `harness/proven` to `K` in the merge commit to `main`. From then on the local CI run (`harness/run-proven.sh`) runs stages `1..K` before every merge to `main`.
