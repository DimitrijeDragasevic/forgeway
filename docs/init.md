# `forgeway init`

`forgeway init` reads the repository, asks about what it cannot read there, and writes a
minimal `forgeway.toml` at `--root`. By default it creates no other file: no `.forgeway/`
directory, no generated Dockerfiles, compose files, or infrastructure. Optional flags extend
what `init` wires:
- `--agents` wires MCP configs and verification instructions for Claude, Cursor, Codex, and VS Code.
- `--hook` installs a `.git/hooks/pre-push` hook running `forgeway verify --auto`.
- `--ci` bootstraps `.github/workflows/forgeway.yml` wired with `forgeway verify --auto` (and initializes `.forgeway/`).

`--root` must be an existing directory; `init` does not create it.

It refuses to replace an existing `forgeway.toml` unless given `--force` (which also lets `--ci` overwrite an existing `.github/workflows/forgeway.yml` and `--hook` overwrite an existing user-authored `.git/hooks/pre-push`), and refuses a `forgeway.toml` or agent/hook file that is a symlink, live or dangling, even with `--force`, since writing would change a file somewhere else. When `--agents` or `--hook` is passed without `--ci` or config flags (`--name`, `--cloud`, etc.), `init` only wires the agent/hook files without overwriting or prompting for `forgeway.toml`; when combined with `--ci` or config flags and `forgeway.toml` already exists without `--force`, the existing `forgeway.toml` is preserved. `forgeway.toml` is written whole or not at all: the text goes to a new temporary file (`.forgeway.toml.<pid>.<n>.tmp`, never one that already exists), which is hard-linked into place, or with `--force` given the old file's permissions and renamed over it. On a filesystem without hard links, `forgeway.toml` is created exclusively and removed if writing it fails.

```bash
forgeway --root ./shop init                       # in a terminal: asks and writes forgeway.toml
forgeway --root ./shop init --agents --hook --ci  # wire IDE MCP configs, pre-push hook & GitHub Actions
forgeway --root ./shop --no-prompt init \
  --cloud aws --compose-file docker-compose.yml   # without a terminal: flags only
```

Without a terminal (`--no-prompt`, `--json`, or stdin or stdout not a terminal) nothing is
asked; what a question would have settled comes from a flag, a stated default, or is left
out, as the table below says.

## Agent, Hook & CI Wiring (`--agents`, `--hook`, `--ci`)

All paths written by `--agents`, `--hook`, and `--ci` are strictly confined inside `--root` and never follow symlinks:

- **`.mcp.json`** (Claude Code / Claude Desktop / Codex) and **`.cursor/mcp.json`** (Cursor): merges `"forgeway": { "command": "forgeway", "args": ["mcp", "--ui-apps"] }` into `"mcpServers"` without clobbering other servers.
- **`.cursor/rules/forgeway.mdc`**: writes an `alwaysApply: true` rule instructing Cursor to call `verify_change` before finishing a task or opening a PR.
- **`.vscode/mcp.json`** (VS Code Copilot Chat): merges `"forgeway": { "type": "stdio", "command": "forgeway", "args": ["mcp", "--ui-apps"] }` into `"servers"`.
- **`AGENTS.md`** (and **`CLAUDE.md`** if already present): idempotently upserts a bounded `<!-- forgeway:start -->` / `<!-- forgeway:end -->` verification block referencing `verify_change` and `forgeway verify --auto`.
- **`.git/hooks/pre-push`** (when `--hook` is passed inside a `.git/` worktree): installs an executable (`0755`) hook running `forgeway verify --auto` (bypassable with `git push --no-verify`). Existing user-managed `pre-push` hooks are preserved unless `--force` is passed.
- **`.github/workflows/forgeway.yml`** (when `--ci` is passed): writes a minimal GitHub Actions workflow using `DimitrijeDragasevic/forgeway@v1` with `focus: auto`.

## What it detects

The scan reads files only. It skips `.git`, `.terraform`, `.terragrunt-cache`, `.forgeway`,
`node_modules`, `target`, `vendor`, `.venv`, `venv` and `__pycache__`, does not follow
symlinks, and says so when it stops early.

- **Infrastructure directories** (`.tf`, `.tofu`, `.tf.json`, `.tofu.json`, recorded as optional metadata). Every one is
  a candidate root module except:
  - a directory with a path segment named `modules`, `examples`, `example`, `fixtures`,
    `test-fixtures` or `testdata`. No other name excludes a directory: `test/fixture` and
    `live/test/us-east-1` are both candidates;
  - a directory another directory's `module` block calls through a local `source`. Calls
    from `modules/` count. A call does not count when the caller has a segment named
    `examples`, `example`, `fixtures`, `test-fixtures` or `testdata`, is named `test` or
    `tests`, or sits below one, since those call the real module.

  Test files (`*_test.go`, `*.tftest.hcl` and the like) play no part. A test layout such as
  `test/fixture` beside `infra` is therefore a second candidate: `init` asks, or without a
  terminal refuses, and `--iac-dir infra` settles it.

  Known limit: a deployable directory whose own path has one of the excluded segments, such
  as `services/example/terraform` or `platform/modules/prod`, is never offered, and a lone
  sibling such as `services/api/terraform` is then recorded as the only root module. The
  excluded directory is listed among the modules found, and `--iac-dir` records it.
- **Engine evidence**: `.tofu` and `.tofu.json` files, `.opentofu-version`,
  `.terraform-version`, `.tool-versions`, which registry `.terraform.lock.hcl` locks
  providers from, and `opentofu/setup-opentofu` or `hashicorp/setup-terraform` in
  `.github/workflows/`. Comments are ignored.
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
| Default branch. `origin`'s default branch is preselected | `--default-branch` | the branch `refs/remotes/origin/HEAD` points to, read from `.git` without running git or touching the network. Without it, **not set**: the summary says "not set; Forgeway assumes main until it is set". A local branch, even the only one, and the checked-out branch are not evidence |
| Cloud: AWS, Google Cloud, Azure, or another or none. A cloud the configuration names is preselected | `--cloud aws\|gcp\|azure` | **not set**. The summary names the evidence it saw |
| Root module, whenever at least one is found, or none of them (no `[iac]` is written). A lone one is preselected | `--iac-dir` | the lone root module, and the summary says so. Several are **refused**, listing them; with none, no `[iac]` is written |
| Engine, OpenTofu or Terraform, once a root module is chosen. Preselected when the evidence agrees | `--engine opentofu\|terraform` *(alias: `tofu`)* | the engine the evidence agrees on, and the summary names it; else OpenTofu. Evidence that disagrees is **refused**, naming each piece; `--engine` with no root module is also **refused** unless `--iac-dir` is passed |
| Where the Dockerfiles and compose files are: the user gives paths, asks for a search, or says there are none. Either way the entries found are shown for confirmation | `--dockerfile`, `--compose-file` (repeatable) | **nothing recorded**. The summary lists what was found and not recorded |
| Database engine, for a compose service with an image, called `db` or `database`, whose image names no known engine | none | `"unknown"` |
| Approval mode | `--mode ask\|auto\|propose` | `ask` |

When the default branch is not set, `default_branch` reads as `main`: Forgeway defaults its
baseline branch to `main`. Agents still never write to `main`, `master`, `trunk`, `production`,
`prod`, or `HEAD`.

`--name` and `--default-branch` are trimmed and must not be empty.

`--iac-dir`, `--dockerfile`, `--compose-file` and the typed paths are relative to `--root`.
Each must exist, and must stay inside `--root` once symlinks are resolved: `../x`, an
absolute path, and a symlink (or a path through a symlinked directory) that leads outside
are refused. A path is recorded as what it resolves to, so two spellings of one file are one
entry.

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
- A service that builds is a service. One that does not build is a database when its image
  names a known engine (see `engine` below), or when it has an image and is called `db` or
  `database`. A service without an image is never a database by its name: `redis: {}` is a
  service.
- An image is read as far as the file says: `${VAR:-postgres:16}` and `${VAR-postgres:16}` by
  their default, `${REGISTRY:?msg}/postgres:16` by the part written out. When the image's
  name rests on a value the file does not hold (`${IMG}`, `${IMG:?need-postgres}`,
  `${IMG:+postgres}`), it names no engine.
- A `build` mapping in an override merges over a `build` string in the base, the string being
  the context: `build: ./api` overridden by `build: {dockerfile: Dockerfile.dev}` builds
  `api/Dockerfile.dev`.
- A service defined only in an override file records that file as its `compose_file`.
- A service that builds from `dockerfile_inline`, or that `extends` another without its own
  image or build, is recorded without a Dockerfile, and the summary says why. So is one whose
  Dockerfile is missing, is an absolute path, or lies outside `--root`.
- A service that is not a mapping, or whose name is not a string, is not recorded, and the
  summary names it. A service with an empty name makes the file unreadable; a given file that
  is unreadable is refused, naming it.

## What it writes

Only `[project]`, `[approval]`, `[iac]` (optional metadata when a root module is confirmed) and `[app]` (when
something was confirmed):

```toml
[project]
name = "shop"
default_branch = "main"  # only when given, chosen or origin's; otherwise left as a comment
cloud = "aws"            # only when given or chosen; otherwise left as a comment

[iac]                    # optional detected infrastructure directory metadata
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

How Forgeway handles a change it makes. Checks run in every mode, and a failing check stops
a change whatever the mode.

| `mode` | What Forgeway does |
|---|---|
| `auto` | Opens the pull request and merges it itself once the checks pass |
| `ask` (default) | Opens the pull request and waits for a person to approve |
| `propose` | Reports what it would change and opens nothing until told to |

A `mode = "shadow"` from an older file is still read: the gate then reports its verdict
without blocking the merge. `init` never writes it.

`[approval.overrides]` sets a mode per kind of change or environment
(`production = "ask"`), and `require_distinct_approver` defaults to `true`; `init` does not
write either key.

### `[iac]`

Optional repository metadata recording a detected infrastructure engine (`opentofu` or `terraform`) and root module directory. (Pre-rendered plan JSON files can still be scored via `forgeway prove --plan <plan.json>`.)

### `[app]`

The services and databases the user confirmed. Each entry needs at least one source:
`dockerfile`, `compose_file` or `image` for a service, `compose_file` or `image` for a
database. Paths are relative to `forgeway.toml`.

| `[[app.services]]` key | Meaning |
|---|---|
| `name` | Service name: the compose service, or for a lone Dockerfile its directory (`api/Dockerfile`), suffix (`Dockerfile.worker`) or prefix (`web.Dockerfile`), else the project name |
| `dockerfile` | Dockerfile that builds it |
| `compose_file`, `compose_service` | Compose file and service that run it |
| `image` | Image it runs |

| `[[app.databases]]` key | Meaning |
|---|---|
| `name` | Compose service name (see [Compose files](#compose-files) for which services are databases) |
| `engine` | From the last segment of the image name: `postgres` (also `postgresql`, `postgis`, `timescaledb`), `mysql` (also `mysql-server`, `percona-server`), `mariadb`, `mongodb` (also `mongo`, `mongodb-community-server`, `mongodb-enterprise-server`, `percona-server-mongodb`), `redis` (also `redis-stack`, `redis-stack-server`), `valkey`, `cockroachdb` (also `cockroach`), `clickhouse` (also `clickhouse-server`), `cassandra`, `couchdb`, `neo4j`; else the answer, or `unknown` |
| `image` | Image it runs |
| `compose_file`, `compose_service` | Compose file and service that run it |

`[app]` (`[[app.services]]` and `[[app.databases]]`) is the canonical runtime configuration read across Fork, Replay, Verify, and Telemetry subsystems via `ForgewayConfig::effective_*` accessors. The older `[database]` and `[[services]]` keys remain supported as backwards-compatible fallbacks when `[app]` is unset; `init` never writes them.

## Without a `forgeway.toml`

Commands that need a configuration and find no `forgeway.toml` use the directory name as
the project name, `default_branch = "main"`, mode `ask`, and nothing else: no cloud, no
database, no overrides. This fallback applies only when `forgeway.toml` is absent; a
dangling symlink, directory, or unreadable `forgeway.toml` fails closed with an error naming
`forgeway.toml`.
