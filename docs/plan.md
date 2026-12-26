# `forgeway plan`

`forgeway plan` runs the repository's own OpenTofu or Terraform plan and shows what it would create, change, replace and destroy. It changes no infrastructure and takes no state lock.

```bash
forgeway plan                                   # the module in [iac].dir, else the repository root
forgeway plan --dir infra/prod --var-file prod.tfvars
forgeway plan --backend-config backend.hcl --backend-config key=prod.tfstate
forgeway plan --json                            # machine-readable summary
forgeway plan --github-pr 42                    # also post or update a comment on pull request 42
forgeway plan --from-json plan.json             # read a saved `show -json` plan instead of running the engine
```

## What runs

In the module directory, with the chosen engine:

1. `version`: the binary must be the chosen engine. A Terraform binary never stands in for OpenTofu, or the other way round.
2. `init -input=false [-backend-config=…]`, with the configured backend, so the plan is made against the real state. Backend files are passed relative to the module directory. `init` writes the `.terraform/` directory in the module directory. When the module has a `.terraform.lock.hcl`, `init` gets `-lockfile=readonly`, so it fails rather than change the file; without one, `init` may create it, and when it does, `plan` says so afterwards.
3. `plan -input=false -lock=false [-var-file=…] -out=<file>`. The plan file is created with mode `0600` in a new temporary directory that only the current user can open (mode `0700`), never in the repository, and it is deleted afterwards.
4. `show -json <file>`, which Forgeway reads and renders. Output that is not JSON, such as text a wrapper script adds, is an error naming the command and the size of the output, showing none of it, since it may quote the plan's values.

Each command runs with stdin from `/dev/null`, in its own process group. If it runs longer than the time limit (30 minutes by default), the whole group is stopped: the engine and everything it started, such as provider plugins and the programs of an `external` data source. On SIGHUP, SIGINT (Ctrl-C), SIGQUIT or SIGTERM during the run, `plan` does the same, waits briefly for the engine to exit, deletes the plan file and its directory, and exits with 129, 130, 131 or 143. SIGKILL cannot be caught: it leaves the engine running and the plan file in its temporary directory.

What these stops cannot reach:

- A program the engine starts in a new session or process group (with `setsid`, for example) is outside the group, so it keeps running.
- The engine is not in the terminal's foreground process group, so a program that asks for input on the terminal during `init`, such as `ssh` asking for a key's passphrase while fetching a module, stops and waits until the time limit or Ctrl-C. Use an SSH agent or a key without a passphrase.

When an engine command fails, the error names the command, with each `-backend-config` value shown as `(hidden)`, since backend settings may hold credentials; `-var-file` paths are shown. It shows what the engine wrote to stderr, never its stdout. If stdout held a plan, the values that plan marks sensitive are hidden in that text. This relies on the plan being the engine's own JSON: a wrapper script that rewrites the engine's output (pretty-printing it, for example) is outside what the hiding covers, and stderr is then shown as it is.

`plan` exits non-zero only when no plan can be produced (the engine fails, times out or is the wrong engine, or a setting is invalid), or when `--github-pr` cannot post or update its comment (after the plan has already been printed to stdout). It does not score risk; a plan that destroys resources still exits zero.

## Choosing the engine

The first of these that applies:

1. `--engine opentofu|terraform` (`tofu` is accepted for `opentofu`).
2. `engine` under `[iac]`.
3. What the module directory itself points to (subdirectories are not searched): the provider registry in `.terraform.lock.hcl`, `.tofu` or `.tofu.json` files, or a `.opentofu-version`, `.terraform-version` or `.tool-versions` file. Conflicting evidence in the module directory stops `plan` unless `--engine` or `[iac].engine` settles it.
4. OpenTofu.

The binary is `--iac-binary`, else a bare engine name (`tofu` or `terraform`) under `[iac].binary` resolved via `PATH`, else `tofu` or `terraform` found on `PATH`. Explicit binary paths are accepted only via `--iac-binary`, never from `forgeway.toml`.

## Options

| Flag | `[iac]` key | Meaning |
| :--- | :--- | :--- |
| `--dir <path>` | `dir` | Root module, relative to `--root` (default `.`). It must resolve, after symlinks and `..`, to a directory inside the repository, also with `--from-json`, where it names the plan and its pull request comment. |
| `--engine <name>` | `engine` | `opentofu` or `terraform`. |
| `--iac-binary <path>` | `binary` | Engine binary (`--iac-binary` accepts an explicit path; `[iac].binary` permits only bare `tofu` or `terraform` on `PATH`). |
| `--var-file <path>` (repeatable) | `var_files = ["…"]` | Variable files passed to `plan` with `-var-file`, in order: the `[iac]` files first, then the flags, so a flag's values win. |
| `--backend-config <value>` (repeatable) | `backend_config = ["…"]` | Backend settings passed to `init` only, with `-backend-config`, in order: the `[iac]` values first, then the flags. As with the engine's flag, a value containing `=` is a `key=value` setting; anything else is a file, which must exist. A file whose path from the module directory contains `=` is refused, because the engine would read it as a setting. |
| `--timeout <duration>` | `timeout` | Limit for each engine command: a whole number with `s`, `m` or `h`, such as `90s`, `45m`, `2h`. Zero is refused. Default `30m`. |

`--from-json <file>` reads a saved `show -json` plan instead of running the engine, and `--json` prints the summary as JSON (see [Output](#output)). `--github-pr`, `--github-repo` and `--github-api-url` are under [Pull request comment](#pull-request-comment).

Paths from flags are relative to the current directory, except `--dir`, which is relative to `--root`. File paths in `forgeway.toml` (`dir`, `var_files`, `backend_config`) are relative to the file's directory (`[iac].binary` does not accept paths). Flags override `[iac]` values, except `--var-file` and `--backend-config`, which add to `var_files` and `backend_config`.

```toml
[iac]
engine = "terraform"
dir = "infra/prod"
var_files = ["infra/common.tfvars", "infra/prod.tfvars"]
backend_config = ["infra/prod.s3.tfbackend"]
timeout = "45m"
```

A key under `[iac]` that Forgeway does not know stops `plan` before any engine runs, with an error naming the key and the closest known one (`var_file`: did you mean `var_files`?). Other commands ignore unknown `[iac]` keys.

## Environment

The engine runs with the user's own environment, so the credentials its backend and providers read (`AWS_*`, `GOOGLE_*`, `ARM_*`, `KUBECONFIG`, `TF_TOKEN_*`, `TF_HTTP_*`, an SSH agent and so on) reach it. These are removed, because they change how the engine is loaded or add arguments to its commands:

- `LD_*` and `DYLD_*`
- `TF_CLI_ARGS` and `TF_CLI_ARGS_<command>`

Forgeway also sets `TF_IN_AUTOMATION=1` and `CHECKPOINT_DISABLE=1`, and sets `PATH` to the system directories if it is unset.

## Output

Each changed resource is listed with its action, the reason the engine gives, and the attributes that change:

```text
    + terraform_data.created                create
        id: (known after apply)
        input.name: "new"
  -/+ terraform_data.replaced               replace
        triggers_replace: "v1" -> "v2"  (forces replacement)
    ~ module.child.terraform_data.inner     update in place
        input: "c1" -> "c2"

Plan: 1 to create, 1 to update, 1 to replace, 0 to delete.
```

| Symbol | Action |
| :--- | :--- |
| `+` | create |
| `~` | update in place |
| `-/+` | replace (`+/.` when the old object is removed from state instead of destroyed) |
| `-` | delete (deposed objects, left over from a replacement that did not finish, are labelled) |
| `<=` | read a data source |
| `->` | move |
| `<-` | import (an import with changes says "import, then …") |
| `.` | forget: removed from state, the object stays in the cloud |
| `?` | an action list the reader does not recognise, shown as the engine wrote it |

A plan that only imports reports the imports, not "No changes".

A list element is labelled by its index in the new list (`ports[1]`); an element that only the old list had is labelled `ports[old 1]`. An element whose value is the same on both sides is not listed, even if only its sensitive mark changed.

Values the engine marks sensitive are never shown, in the text, in `--json` or in the pull request comment. When either the old or the new value of an attribute is marked sensitive, or anything above it is, both sides print as `(sensitive)`; a resource that is sensitive as a whole prints one line, `(all attributes sensitive)`.

The engine marks values, not copies of them: `terraform_data.output`, for example, holds an unmarked copy of `input`. Forgeway hides such copies on a best-effort basis:

- A string or number found under a sensitive mark anywhere in the plan, or in the value of a root variable declared `sensitive`, is hidden wherever else it appears: as a value, inside a longer string, as an object key or attribute name, as an import ID, and in an instance key of a resource address (`aws_s3_bucket.logs[(sensitive)]`), including the address a resource moved from.
- An object nothing in which is marked, with exactly the keys of an object under a sensitive mark, is hidden whole as `(sensitive)`. This catches a copied map, even one keyed by a secret, but also hides an unrelated object that has the same keys.

What is not hidden: booleans, and strings or numbers shorter than 4 characters (hiding every `true`, `on` or `80` would hide most of the plan); a secret used as a key and then copied into an object of another shape or into a string; and any transformed copy (encoded, upper-cased, cut). Hiding fails closed: an unrelated value that equals or contains a secret is hidden too, and secrets that overlap in one string are hidden together.

Long strings are shortened around their first difference and shown with their length, so two long values that differ only near the end still print differently.

## Pull request comment

With `--github-pr <number>`, the plan is posted as a comment on that pull request, or the earlier comment for the same directory is updated. The token is read from `GITHUB_TOKEN`; the repository from `--github-repo` or `GITHUB_REPOSITORY` (`owner/repo`, checked before running the engine); the API from `--github-api-url`, `GITHUB_API_URL` or `https://api.github.com`. The rendered plan is printed to stdout before contacting GitHub, so if posting or updating the comment fails, the plan remains on stdout while the error is written to stderr and `plan` exits non-zero.

## Untrusted pull requests

Running `plan` on a branch runs code that branch controls: while Forgeway refuses arbitrary binary paths in `[iac].binary`, the IaC engine itself can still run programs during a plan (the `external` data source, provider binaries, backend configuration). Plan untrusted pull requests, such as those from forks, only in an isolated runner that holds no credentials.

## Testing against real engines

`crates/fw-cloud/tests/engine_plan_reader_tests.rs` and `crates/fw-cli/tests/plan_command_tests.rs` run OpenTofu and Terraform from `FORGEWAY_TEST_TOFU` and `FORGEWAY_TEST_TERRAFORM`. Without them those tests skip; with `FORGEWAY_REQUIRE_ENGINES=1` a missing engine fails them. `scripts/engine-tests.sh` runs both test files that way: it calls `scripts/fetch-engines.sh` to download the pinned engines for macOS or Linux (amd64 or arm64) into an out-of-repository cache once, checks each against its pinned SHA-256 and `SHA256SUMS`, and passes extra arguments to `cargo test`. The plan fixtures in `crates/fw-cloud/tests/fixtures/plans/` were generated by the engine versions in `versions.txt` there, which also gives the command that regenerates them.
