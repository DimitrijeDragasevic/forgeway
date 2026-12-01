# Slice 1: foundation

Row 1 of [product-plan.md §7](product-plan.md#7-build-order). **Done when:** `makefast init` in a repository detects what exists, and `makefast plan` shows a readable plan from either engine.

Work happens on branch `slice-1-audit`. Its base (`33887b4`) is a first build of detection, engine setup, the plan reader and the GitHub adapter. Its baseline check of the old code is `docs/plans/slice-1-check.md` on that branch. An audit of that base found the defects listed under the work items below.

## Decisions

Decisions 1–6 were settled by the owner on 2026-11-30.

1. **`init` asks which cloud** the project uses: a prompt in a terminal, `--cloud` otherwise. It never infers the cloud from file contents. What the files suggest may be preselected in the prompt, but it is never written without being confirmed.
2. **Services and databases.** `init` asks the user to point to their Dockerfiles and compose files. If they don't know, it searches the repository and shows what it found for them to confirm. Nothing is assumed, so the old "Postgres on 5432 because `migrations/` exists" rule goes. Generating Dockerfiles when none exist is slice 5's job.
3. **`makefast.toml` holds only what slice 1 uses:** `[project]`, `[approval]`, `[iac]`, and the services and databases the user confirmed. Later slices add their own sections when they are built. Neither `init` nor `plan` creates `.makefast/` state (stores or the signing key); later slices create what they need.
4. **`makefast plan` shows the plan.** It exits non-zero only when the plan can't be produced. Risk scoring and policy checks are not part of `plan`; the checks of [§3.4](product-plan.md#34-approval-modes-ai-review-and-change-log) come in slice 6.
5. **Approval modes are `auto`, `ask` and `propose`, as §3.4 defines them, and the default is `ask`.** `shadow` is removed from the CLI. The `ApprovalMode::Shadow` variant in `mf-protocol` and its uses in the gate stay until slice 6 reworks the gate.
6. **In `auto` mode Makefast merges its own pull requests once the checks pass** (§3.4). Slice 1 doesn't change merging.
7. **The engine runs with the user's own environment**, minus the variables that change how the engine or its loader behaves: `LD_*`, `DYLD_*`, `TF_CLI_ARGS` and `TF_CLI_ARGS_*`. The engine is the customer's own tool, run with their own credentials, and an allowlist drops every credential it doesn't name (GCP, Azure, `KUBECONFIG`, SSH agents, third-party providers). Variable files are passed with `--var-file`. Engine commands time out after 30 minutes by default; the limit can be changed.
8. **Confirmed services and databases go in a new `[app]` section** (`[[app.services]]` and `[[app.databases]]`, each pointing to a Dockerfile, a compose file and service, or an image). The older `[[services]]` and `[database]` keys are left as they are, still read by the worker and incident code, and `init` no longer writes them. Merging the two shapes waits for slice 2's decision on what describes the running system. Without a `makefast.toml`, commands use the directory name, mode `ask`, and no cloud, database or overrides.

Decided by the orchestrator: decisions 7 and 8.

## Work items

| Item | Scope | Owner | Status |
|---|---|---|---|
| A | Engine and plan reader: sensitive-value leak, environment handling, timeout, var files, binary path, directory confinement, plan file permissions, reader cases (truncation, imports, unknown actions, attributes of creates and deletes), real-engine tests that run in CI, `docs/plan.md` | worker, branch `slice-1/a-engine-plan` | two fix rounds; merged into `slice-1-audit` (`44f9ff6`); narrow re-check of the second round running |
| B | `init`: cloud question, Dockerfile and compose question and search, root-module and engine choice, mode wording per §3.4, removing the Postgres assumption, `init` tests, `docs/init.md` | worker, branch `slice-1/b-init` | three fix rounds; merged into `slice-1-audit` (`85281b8`) |
| C | Second GitHub adapter (`crates/mf-agent/src/git_driver.rs`) reads one page of comments: fix it, or replace it with `mf-forge-mcp`'s client | worker, branch `slice-1/c-agent-github` | merged into `slice-1-audit` (`44e7ba5`); it keeps its own HTTP client (different proxy and CA settings) and shares the page size and marker rule |
| D | Advisor review of A, B and C; fix rounds; merge into `slice-1-audit` | orchestrator | merged; gates pass on `slice-1-audit` (346 tests with both engines required) |
| E | Prove the row: real `init` and `plan` with OpenTofu and Terraform on a sample repository; record the runs here; merge to `main`; mark §7 | orchestrator | runs recorded below; docs audit and merge to `main` next |

Merge order into `slice-1-audit`: C, A, B.

Out of scope, reported for later:
- The GitLab adapter reads one page of comments too (GitLab support is an open decision, §8).
- `makefast plan` doesn't show drift the engine finds during refresh (`resource_drift` in `show -json`).

## Proof of the row

Run on 2026-12-01 with the debug build of `slice-1-audit` (`a1b4a14`), OpenTofu 1.13.11 and Terraform 1.17.2, on macOS. The sample repository has one root module (`infra/`: two `terraform_data` resources, a sensitive `db_password` set from `staging.tfvars`, a local backend), `app/Dockerfile`, and a `docker-compose.yml` with a built `web` service and a `postgres:16` `db`. `origin/HEAD` points to `main`.

| Run | Result |
|---|---|
| `init --no-prompt`, no flags | Lists the root module, the Dockerfile and both compose services. Writes `[project]` (name, `default_branch = "main"` from `origin/HEAD`, cloud left unset), `[iac]` (`infra`, OpenTofu as the default, said so) and `[approval]` (`ask`). Records no service or database and lists them as found, not recorded. |
| `init --no-prompt --force --cloud aws --compose-file docker-compose.yml` | Records `cloud = "aws"`, service `web` (Dockerfile and compose service) and database `db` (`postgres`, image `postgres:16`). |
| `init --no-prompt --cloud gcp --engine terraform --dockerfile app/Dockerfile --mode propose` | Records `gcp`, Terraform, `propose`, service `app`; the compose database stays unrecorded. |
| After both `init` runs | The only new file is `makefast.toml`; no `.makefast/`. |
| `plan --var-file infra/staging.tfvars`, OpenTofu and Terraform | Same readable plan from both: two creates, `input.password: (sensitive)`, one output; exit 0. |
| `plan --json`, OpenTofu | Same plan as JSON; the password shows as `(sensitive)`. |
| `plan` without the variable file, Terraform | The engine's error, exit 1. |
| All output | The secret's value never appears. |

The run showed one defect, fixed in `a1b4a14`: a failed engine command printed `exit=Some(1)`; it now says `exit code 1`.
