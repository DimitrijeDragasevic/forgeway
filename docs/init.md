# `makefast init`

`makefast init` reads the repository, asks about what it cannot read there, and writes a
minimal `makefast.toml` at `--root`. It creates no other file: no `.makefast/` directory, no
generated Dockerfiles, compose files or infrastructure. `--root` must be an existing
directory; init does not create it.

It refuses to replace an existing `makefast.toml` unless given `--force`, and refuses a
`makefast.toml` that is a symlink, live or dangling, even with `--force`, since writing would
change a file somewhere else. `--force` replaces the file by renaming a new one over it.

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
  not a root module when:
  - it sits under `modules/`, `examples/`, `example/`, `fixtures/`, `test-fixtures/` or
    `testdata/`;
  - it sits below a directory that holds tests (`*_test.go`, as Terratest writes them, or
    `*.tftest.hcl`, `*.tftest.json`, `*.tofutest.hcl`, `*.tofutest.json`). A directory named
    `test` or `envs/test` is not a fixture by its name alone;
  - another module calls it through a local `source = "./..."`. A call from an example or a
    test fixture does not count, since those call the real module.
- **Engine evidence**: `.tofu` files, `.opentofu-version`, `.terraform-version`,
  `.tool-versions`, and which registry `.terraform.lock.hcl` locks providers from.
- **Clouds named in the configuration**: `aws`, `google`/`google-beta` and `azurerm`
  providers, their resource types, and registry module sources. Comments are ignored.
- **Dockerfiles** (`Dockerfile`, `Containerfile`, `Dockerfile.*`, `Containerfile.*`,
  `*.Dockerfile`, `*.dockerfile`) and
  **compose files** (`compose.yaml`, `docker-compose.yml` and their variants), with each
  compose file's services, images and build contexts. See [Compose files](#compose-files).
- **Delivery tooling**, reported only: CI workflows (GitHub Actions, GitLab CI, CircleCI,
  Jenkins, Azure Pipelines, Bitbucket), Kubernetes manifests (YAML whose `apiVersion` is a
  Kubernetes API group), Helm charts, Flux, Argo CD and Ansible.

## What it asks, and what happens without a terminal

| Question | Flag | Without a terminal and without the flag |
|---|---|---|
| Project name | `--name` | the directory name |
| Default branch. `origin`'s default branch is preselected | `--default-branch` | the branch `refs/remotes/origin/HEAD` points to, read from `.git` without running git or touching the network. Without it, **not set**: the summary says "not set; Makefast assumes main until it is set". A local branch, even the only one, and the checked-out branch are not evidence |
| Cloud: AWS, Google Cloud, Azure, or another or none. A cloud the configuration names is preselected | `--cloud aws\|gcp\|azure` | **not set**. The summary names the evidence it saw |
| Root module, whenever at least one is found, or none of them (no `[iac]` is written). A lone one is preselected | `--iac-dir` | the lone root module, and the summary says so. Several are **refused**, listing them; with none, no `[iac]` is written |
| Engine, OpenTofu or Terraform, once a root module is chosen. Preselected when the evidence agrees | `--engine` | the engine the evidence agrees on, and the summary names it; else OpenTofu. Evidence that disagrees is **refused**, naming each piece |
| Where the Dockerfiles and compose files are: the user gives paths, asks for a search, or says there are none. Either way the entries found are shown for confirmation | `--dockerfile`, `--compose-file` (repeatable) | **nothing recorded**. The summary lists what was found and not recorded |
| Database engine, for a compose service called `db` or `database` whose image names no known engine | none | `"unknown"` |
| Approval mode | `--mode ask\|auto\|propose` | `ask` |

When the default branch is not set, `default_branch` reads as `main`: the worker starts its
branches from `main`. Agents still never write to `main`, `master`, `trunk`, `production` or
`prod`.

`--name` and `--default-branch` are trimmed and must not be empty.

`--iac-dir`, `--dockerfile`, `--compose-file` and the typed paths are relative to `--root`.
Each must exist, and must stay inside `--root` once symlinks are resolved: `../x`, an
absolute path, and a symlink (or a path through a symlinked directory) that leads outside
are refused. A path is recorded as what it resolves to, so two spellings of one file are one
entry. A compose service whose build context leads outside `--root` is recorded without its
Dockerfile.

Typed paths are checked when they are typed, the same way init reads them, and asked again
until they pass. A Dockerfile is recognised by its name (`Dockerfile`, `Dockerfile.*`,
`*.Dockerfile`, `*.dockerfile`, `Containerfile`, `Containerfile.*`); any other path must be a
`.yml` or `.yaml` compose file. An empty answer records no services or databases, and the
summary says so. `--dockerfile` takes a file of any name, since the flag says what it is.

With `--dockerfile` or `--compose-file`, the Dockerfiles and compose services the scan found
that the flags do not cover are listed as found and not recorded.

### Compose files

- A compose override file (`compose.override.yaml`, `docker-compose.override.yml`) is laid
  over its base file in the same directory when both are found or given, as `docker compose`
  does: a service in both is one entry, and the override wins field by field. Other variants,
  such as `compose.prod.yaml`, are read on their own.
- YAML merge keys (`<<: *anchor`) are applied. A file whose merge keys cannot be applied is
  reported as unreadable.
- An image written as `${VAR:-postgres:16}` is classified by its default; one with no
  default names no engine.
- A service that builds from `dockerfile_inline`, or that `extends` another without its own
  image or build, is recorded without a Dockerfile, and the summary says why.
- A service that is not a mapping, or whose name is not a string, is not recorded, and the
  summary names it. A service with an empty name makes the file unreadable; a given file that
  is unreadable is refused, naming it.

## What it writes

Only `[project]`, `[approval]`, `[iac]` (when there is a root module) and `[app]` (when
something was confirmed):

```toml
[project]
name = "shop"
default_branch = "main"  # only when given, chosen or origin's; otherwise left as a comment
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
| `default_branch` | Branch pull requests merge into. Absent means `main` |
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
| `engine` | From the last segment of the image name: `postgres` (also `postgresql`, `postgis`, `timescaledb`), `mysql` (also `mysql-server`, `percona-server`), `mariadb`, `mongodb` (also `mongo`, `mongodb-community-server`, `mongodb-enterprise-server`, `percona-server-mongodb`), `redis` (also `redis-stack`, `redis-stack-server`), `valkey`, `cockroachdb`, `clickhouse`, `cassandra`, `couchdb`, `neo4j`; else the answer, or `unknown` |
| `image` | Image it runs |
| `compose_file`, `compose_service` | Compose file and service that run it |

The older `[[services]]` and `[database]` keys are still read by the worker, incident and
telemetry code; `init` does not write them.

## Without a `makefast.toml`

Commands that need a configuration and find no `makefast.toml` use the directory name as
the project name, mode `ask`, and nothing else: no cloud, no database, no overrides.
