# `makefast init`

`makefast init` reads the repository, asks about what it cannot read there, and writes a
minimal `makefast.toml` at `--root`. It writes nothing else: no `.makefast/` directory, no
generated Dockerfiles, compose files or infrastructure. It refuses to replace an existing
`makefast.toml` unless given `--force`.

```bash
makefast --root ./shop init                       # in a terminal: asks
makefast --root ./shop --no-prompt init \
  --cloud aws --compose-file docker-compose.yml   # without a terminal: flags only
```

Without a terminal (`--no-prompt`, `--json`, or stdin or stdout not a terminal) nothing is
asked; what a question would have settled comes from a flag, a stated default, or is left
out, as the table below says.

## What it detects

The scan reads files only. It skips `.git`, `.terraform`, `.terragrunt-cache`, `.makefast`,
`node_modules`, `target`, `vendor`, `.venv`, `venv` and `__pycache__`, does not follow
symlinks, and says so when it stops early.

- **OpenTofu/Terraform directories** (`.tf`, `.tofu`, `.tf.json`, `.tofu.json`). A directory is
  not a root module when it sits under `modules/`, `examples/`, `example/`, a test fixture
  directory (`test/`, `tests/`, `testdata/`, `testing/`, `fixtures/`, `test-fixtures/`), or
  is called by another module through a local `source = "./..."`.
- **Engine evidence**: `.tofu` files, `.opentofu-version`, `.terraform-version`,
  `.tool-versions`, and which registry `.terraform.lock.hcl` locks providers from.
- **Clouds named in the configuration**: `aws`, `google`/`google-beta` and `azurerm`
  providers, their resource types, and registry module sources. Comments are ignored.
- **Dockerfiles** (`Dockerfile`, `Containerfile`, `Dockerfile.*`, `Containerfile.*`,
  `*.Dockerfile`, `*.dockerfile`) and
  **compose files** (`compose.yaml`, `docker-compose.yml` and their variants), with each
  compose file's services, images and build contexts.
- **Delivery tooling**, reported only: CI workflows (GitHub Actions, GitLab CI, CircleCI,
  Jenkins, Azure Pipelines, Bitbucket), Kubernetes manifests (YAML whose `apiVersion` is a
  Kubernetes API group), Helm charts, Flux, Argo CD and Ansible.

## What it asks, and what happens without a terminal

| Question | Flag | Without a terminal and without the flag |
|---|---|---|
| Project name | `--name` | the directory name |
| Default branch | `--default-branch` | the branch `origin/HEAD` points to, else the only local branch, else the one of `main`, `master`, `develop`, `trunk`, else the checked-out branch; `main` when there is no git repository |
| Cloud: AWS, Google Cloud, Azure, or another or none. A cloud the configuration names is preselected | `--cloud aws\|gcp\|azure` | **not set**. The summary names the evidence it saw |
| Root module, when several are found | `--iac-dir` | **refused**, listing the root modules. With one, that one is used; with none, no `[iac]` is written |
| Engine, OpenTofu or Terraform. Preselected when the evidence agrees | `--engine` | the engine the evidence agrees on, else OpenTofu. Evidence that disagrees is **refused**, naming each piece |
| Where the Dockerfiles and compose files are: the user gives paths, asks for a search, or says there are none. Either way the entries found are shown for confirmation | `--dockerfile`, `--compose-file` (repeatable) | **nothing recorded**. The summary lists what was found and not recorded |
| Database engine, for a compose service called `db` or `database` whose image names no known engine | none | `"unknown"` |
| Approval mode | `--mode ask\|auto\|propose` | `ask` |

`--iac-dir`, `--dockerfile` and `--compose-file` take paths relative to `--root` and refuse
anything outside it.

## What it writes

Only `[project]`, `[approval]`, `[iac]` (when there is a root module) and `[app]` (when
something was confirmed):

```toml
[project]
name = "shop"
default_branch = "main"
cloud = "aws"            # only when given or chosen; otherwise left as a comment

[iac]                    # see plan.md
engine = "opentofu"
dir = "infra"

[approval]
mode = "ask"

[[app.services]]
name = "web"
dockerfile = "Dockerfile"
compose_file = "docker-compose.yml"
compose_service = "web"

[[app.databases]]
name = "postgres"
engine = "postgres"
image = "postgres:16-alpine"
compose_file = "docker-compose.yml"
compose_service = "postgres"
```

### `[project]`

| Key | Meaning |
|---|---|
| `name` | Project name |
| `default_branch` | Branch pull requests merge into |
| `cloud` | `aws`, `gcp` or `azure`. Never inferred; absent means not set |

### `[approval]`

How Makefast handles a change it makes. Checks run in every mode, and a failing check stops
a change whatever the mode.

| `mode` | What Makefast does |
|---|---|
| `auto` | Opens the pull request and merges it itself once the checks pass |
| `ask` (default) | Opens the pull request and waits for a person to approve |
| `propose` | Reports what it would change and opens nothing until told to |

`[approval.overrides]` sets a mode per kind of change or environment
(`production = "ask"`); `init` does not write it.

### `[iac]`

The engine and root module `makefast plan` uses; see [plan.md](plan.md).

### `[app]`

The services and databases the user confirmed. Each entry needs at least one source:
`dockerfile`, `compose_file` or `image` for a service, `compose_file` or `image` for a
database. Paths are relative to `makefast.toml`.

| `[[app.services]]` key | Meaning |
|---|---|
| `name` | Service name: the compose service, or for a lone Dockerfile its directory (`api/Dockerfile`), suffix (`Dockerfile.worker`) or prefix (`web.Dockerfile`), else the project name |
| `dockerfile` | Dockerfile that builds it |
| `compose_file`, `compose_service` | Compose file and service that run it |
| `image` | Image it runs |

| `[[app.databases]]` key | Meaning |
|---|---|
| `name` | Compose service name |
| `engine` | From the image name: `postgres` (also `postgresql`, `postgis`, `timescaledb`), `mysql`, `mariadb`, `mongodb`, `redis`, `valkey`, `cockroachdb`, `clickhouse`, `cassandra`, `couchdb`, `neo4j`; else the answer, or `unknown` |
| `image` | Image it runs |
| `compose_file`, `compose_service` | Compose file and service that run it |

The older `[[services]]` and `[database]` keys are still read by the worker, incident and
telemetry code; `init` does not write them.

## Without a `makefast.toml`

Commands that need a configuration and find no `makefast.toml` use the directory name as
the project name, mode `ask`, and nothing else: no cloud, no database, no overrides.
