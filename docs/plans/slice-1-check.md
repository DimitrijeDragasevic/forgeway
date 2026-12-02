# Slice 1 baseline check

What the code did before slice 1 was built, checked on 2026-11-30 by building `mf-cli` and running it. This is the baseline for [product-plan.md §7 row 1](product-plan.md#7-build-order).

## How it was checked

- Built `target/debug/makefast` from `main`.
- Downloaded OpenTofu 1.13.11 and Terraform 1.17.2 (darwin_arm64), verified each archive against its release `SHA256SUMS`.
- Scratch git repository: `infra/main.tf` (random, null and `terraform_data`), a GitHub Actions workflow, a Kubernetes Deployment, a Helm chart, a Flux Kustomization and an Ansible playbook.

## Result in one view

| Part | Runs end to end? | Finding |
| :--- | :--- | :--- |
| `makefast init` writes `makefast.toml` | Yes | Writes a config, but detects almost nothing and reports nothing it detected. |
| Detection | No | Only top-level `.tf` files (to guess a cloud) and a `migrations/` dir. No engine, CI, Kubernetes, Helm, Flux, Argo or Ansible detection. |
| `makefast plan` with a real engine | Partly | Runs real `tofu`/`terraform` with `--live-dir` and `--iac-binary`, but prints only counts and a risk verdict. |
| Engine choice | No | Not read from `makefast.toml`; silently falls back to the other engine. |
| GitHub adapter: read a PR | No | No method exists. |
| GitHub adapter: post a comment | Yes, against a mock | Upsert works on one page of comments; not wired to `plan`. |

## init

- `crates/mf-cli/src/main.rs:1083-1158`. In the scratch repo it printed only the project name, `Approval mode: Shadow` and a receipt public key. It said nothing about the Terraform files, workflow, chart, manifests or playbook that were there.
- Default mode is `shadow` (`main.rs:1126`). The owner's modes are `auto`, `ask` and `propose`; `shadow` is a fourth mode (`crates/mf-protocol/src/lib.rs:35`) used by other crates.
- `crates/mf-cli/src/lib.rs:856-930` (`detect_and_build_config`) reads only the top level of the repo (`lib.rs:873`). Because `infra/main.tf` sits in a subdirectory, it was not seen at all.
- `lib.rs:895-897` writes override rules nobody chose (`dependencies = auto`, `staging = auto`, `production = ask`). The file also gets `[fork]`, `[replay]` and `[browser]` sections with a random browser seed.
- `main.rs:1136` creates `.makefast/` holding 8 SQLite databases and a signing seed. This is state for later subsystems, not for init.
- Refusing to overwrite without `--force` works (`main.rs:1083-1090`); a second run exited 1 with a clear message.

## plan

- `makefast plan` with no arguments: `error: provide either <plan.json> path or --live-dir <workspace>`. It does not use `makefast.toml`.
- `plan --live-dir infra --iac-binary <tofu>` and the same with `<terraform>` both ran the real engine and printed:

  ```
  IaC Plan (opentofu) — risk: Low, passed_policy: true, monthly delta: $+0.00
    Actions: +3 ~0 -/+0 -0 (no-op 0)
  ```

  No resource names, no attributes, no replace reasons.
- The summary comes from `mf_gate::score_plan_json` (`main.rs:1321`), a blast-radius gate with hard-coded cost estimates, and plan exits 2 when the gate fails (`main.rs:1341`). The owner decided there is no gate.
- `crates/mf-cloud/src/iac_driver.rs:119-160` (`discover_iac_binary`): when the preferred engine is missing it silently uses the other one. A customer who chose Terraform could get an OpenTofu plan.
- `iac_driver.rs:292` runs `init -backend=false`. A repo with a remote backend would be planned against empty state, so every resource would show as "create".
- `iac_driver.rs:399` writes `makefast.tfplan` into the customer's directory (removed afterwards). `init` also leaves `.terraform/` and `.terraform.lock.hcl` there, which is normal engine behaviour.
- The environment allowlist (`iac_driver.rs:35`) drops `TF_VAR_*`, `TF_TOKEN_*` and `TF_PLUGIN_CACHE_DIR`, so variables and private registry credentials never reach the engine.

## GitHub adapter (`crates/mf-forge-mcp/src/forge_client.rs`)

- There is no call to read a pull request.
- `upsert_pr_proof_comment` (`forge_client.rs:711`) reads only the first page of comments (GitHub returns 30 by default). On a busy PR it posts a duplicate instead of updating.
- The token is redacted in `Debug` output and in error text. A test checks `Debug` output, but none checks error text.
- `merge_pull_request_if_allowed` (`forge_client.rs:816`) merges when the gate says `AutoMergeAllowed`. This conflicts with "no gate" and "agents open PRs". It is reported here and not extended.

## Tests: behaviour or restatement

- `crates/mf-cloud/tests/prod_iac_driver_and_lockfile_tests.rs:100-130` drives the IaC driver only against shell scripts that print canned JSON. No test runs a real engine.
- `crates/mf-cli/tests/prod_cumulative_e2e_p4.rs:126-214` runs `plan --live-dir` against a fake `tofu` script and checks the gate's counts. It proves the gate wiring, not a plan.
- No test covers init's detection or its output. The cumulative suites (`cumulative_e2e_s1.rs:146`, others) only check that `init --name --mode` exits 0.
- `crates/mf-forge-mcp/tests/live_forge_slack_suite.rs:182` proves real HTTP create-then-update against a local mock server, which is real behaviour. It covers one page of comments only and does not prove the token stays out of errors.
