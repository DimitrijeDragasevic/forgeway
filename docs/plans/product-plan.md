# Makefast product plan

Status: plan. Nothing described here is built yet. The product and its command are both `makefast`.

Research behind this plan (outside this repository):

- `~/Desktop/projects/reports/AI platform engineer product landscape.md`
- `~/Desktop/projects/reports/DevOps platform technology and business map.md`
- `~/Desktop/projects/research_notes/Platform architecture interface and naming/` (runner, interfaces, architecture, naming)
- `~/Desktop/projects/reports/Rust and Cpp alternatives per layer.md` (Rust and C++ alternatives to the Go tools, and which tools are worth an own version)

## 1. The product

**Makefast is a platform team in a product. It builds your path to production, tests every change the same way everywhere, and keeps the whole thing working.**

Every software company needs the same machinery between "the code is written" and "the code is running safely in production": cloud infrastructure, pipelines, tests, rollouts and monitoring. Building and maintaining it is a platform team's job. Startups have no such team and enterprises have one that cannot keep up, so the machinery is broken, barely working or missing, while AI coding tools produce changes faster than it can safely ship them.

Makefast does that team's job, for startups and enterprises, on AWS and GCP (Azure later):

1. **Builds it.** Pointed at a cloud account and a repository, it sets up the whole path: accounts, clusters, pipelines, delivery, rollouts, monitoring and test environments.
2. **Tests every change.** A run behaves the same on a laptop as in the cloud, and any run can be replayed.
3. **Keeps it working.** Agents watch the setup and fix, speed up, cut cost and update it through pull requests. The customer chooses how much sign-off those changes need.

Four rules follow from that:

1. **Everything is plain code in the customer's repository.** OpenTofu or Terraform, Kubernetes manifests, workflow files, dashboards and policies. No hidden state that only the platform understands.
2. **The customer sets the level of sign-off.** Agents change things only through pull requests and never hold write access to infrastructure. `makefast.toml` says whether Makefast merges its own changes or waits for a person (section 3.3).
3. **The same thing runs everywhere.** A pipeline or test runs on a laptop exactly as it runs in the cloud, and any run can be recorded and replayed.
4. **The customer owns the AI.** Model calls use the customer's own keys, inside their Bedrock or Vertex account or against a direct API.

The product has three kinds of parts:

- **The stack:** a curated, versioned set of open-source components, one per layer, each chosen for performance and for how well it is supported, wired together and kept current (section 4).
- **Own components:** written where open source has nothing usable, or where an own version performs measurably better than the existing tool (section 3).
- **One fork:** a deterministic test browser from Chromium (section 3.8).

## 2. How users interact with it

| Surface | Used for | Built with |
|---|---|---|
| **Command line** (primary) | Set up, generate, plan, run pipelines locally, replay, inspect. Shows a warning when an alarm is active. Interactive for people; JSON output, exit codes and a no-prompt flag for CI | Rust: clap, inquire, indicatif |
| **Terminal UI** | Live view of runs, replays, rollouts and agent sessions inside the terminal | Rust: ratatui |
| **Pull requests** | Where every proposed change, its plan, cost estimate and review appear. One summary comment per change, updated in place | GitHub App: required status check plus one comment. Forge adapter interface so GitLab can follow |
| **Web console** | Fleet view, run and replay viewer, change log, dashboards, alarms, policy, approvals. The same bundle is served three ways: by the CLI on localhost (`makefast ui`), by a self-hosted install, and hosted | React and TypeScript (Vite), built to static files and embedded in the Rust binary with rust-embed. No external CDN, so it works air-gapped |
| **Installable web app (PWA)** | The console installed on phone or desktop, with push notifications for alarms, approvals and run results | Same bundle plus a service worker and Web Push |
| **Tool server for AI clients (MCP)** | Lets the customer's own agents (Claude Code, Codex, Cursor) drive the platform with the same permissions as the CLI | Rust: rmcp, inside the same binary. Token header for CI, OAuth when hosted |
| **Chat** | Approvals and notifications where the team already talks | Slack app first |

No editor extension: the tool server covers editors and agents.

Approval of an agent's change happens in the pull request. The console, chat and PWA link to it and can record a decision, but the pull request holds the record.

## 3. Architecture

```
 developer laptop                      customer cloud account(s)
┌───────────────────────┐            ┌─────────────────────────────────┐
│ makefast binary       │            │ cluster agent (dials out only)  │
│  CLI · TUI · local UI │            │ runner pool (microVMs)          │
│  tool server (MCP)    │            │ the stack (section 4)           │
│  engine · agents      │            │ telemetry store · test browsers │
│  runner (microVM)     │            └───────────────▲─────────────────┘
└──────────┬────────────┘                            │ outbound only
           │                          ┌──────────────┴──────────────────┐
           │  pull requests           │ control plane (hosted or        │
           ▼                          │ self-hosted): API · console ·   │
     customer repository ◄────────────┤ AI review · change log ·        │
     (source of truth)     checks     │ job queue · Postgres            │
                                      └─────────────────────────────────┘
```

The binary works alone on a laptop with an embedded SQLite store. The control plane adds teams, history, approvals and fleet features. Git is the source of truth for desired state; Postgres holds run history, recordings' metadata and the change log.

### 3.1 Engine

Reads a repository and, read-only, a cloud account; builds a model of what exists; produces the files for what should exist.

- **Discover:** existing infrastructure, pipelines, manifests and telemetry.
- **Import and drift:** turns existing cloud resources into code and reports drift. Own component.
- **Generate:** landing zone, cluster, delivery, pipelines, monitoring and test setup as plain files.
- **Infrastructure engines:** OpenTofu and Terraform behind one interface. The platform installs OpenTofu by default and drives the customer's own Terraform binary when they choose it; it never ships or hosts Terraform. Generated code stays in the subset both engines accept, with per-engine output where a feature exists in only one.
- **Cloud layer:** one interface over the differences between AWS and GCP (workload identity, networking, managed cluster modes, node autoscaling, managed metrics, registries, keys, organisation structure).

Project configuration is a single `makefast.toml` in the repository.

### 3.2 Agent harness

- Agents run in a sandbox with network denied by default (Seatbelt on macOS, bubblewrap on Linux, or a runner microVM).
- Tools are typed and permissioned. No tool can write to a cloud account or cluster; the only output is a branch and a pull request.
- Instructions and policy are read from the base branch only. Files added in a pull request, including agent instruction files, are treated as untrusted data.
- Output of tools that read logs, pull requests or web pages is quarantined from the instructions the agent follows.
- Model access goes through one gateway interface: Bedrock, Vertex, or a direct API with the customer's key. Per-run cost and traces are recorded using the OpenTelemetry GenAI conventions.

### 3.3 Approval modes, AI review and change log

How much sign-off a change needs is the customer's choice, set in `makefast.toml` and asked once during `makefast init`:

```toml
[approval]
mode = "ask"            # default for everything

[approval.overrides]
dependencies = "auto"   # by kind of change
staging      = "auto"   # by environment
production   = "ask"
```

| Mode | What Makefast does |
|---|---|
| `auto` | Opens the pull request and merges it itself once the checks pass |
| `ask` | Opens the pull request and waits for a person to approve |
| `propose` | Reports what it would change and opens nothing until told to |

- **Checks run in every mode:** plan, policy rules (CEL), tests, scans and cost difference. A failing check stops a change whatever the mode.
- **AI review:** a council of model reviewers with different roles reviews pull requests, Makefast's own and people's, and posts its findings in the pull request.
- **Change log:** every change Makefast makes is recorded with what changed, why, the checks that ran and who or what approved it. Entries are signed, so the log can serve as an audit record.

### 3.4 Runner: local, cloud and replay

One runner binary and one pinned machine image, identified by digest, used on the laptop, in the customer's cluster and in the cloud.

- **Isolation:** a microVM per job. Cloud Hypervisor on Linux, Apple's Virtualization framework on macOS, behind one interface.
- **Compatibility:** runs GitHub Actions workflow files by running GitHub's open-source runner worker against local stand-ins for the services a step expects (cache, artifacts, results, identity tokens).
- **Recording:** each run stores the commit, image digest, inputs, environment, references to secrets, cache state and network responses (through a recording proxy).
- **Replay:** re-runs any recorded job anywhere with the same inputs, and resumes from a snapshot at a chosen step.
- **Cloud identity when local:** the runner issues tokens in the same shape CI uses. GCP accepts the issuer's uploaded key; AWS needs the issuer at a public address, which the control plane provides.
- **Provenance:** a recorded run is the source for the build's SLSA provenance.

### 3.5 Control plane and cluster agent

- One Rust server: API (HTTP with an OpenAPI description, server-sent events for live streams), console, AI review, job queue.
- Durable jobs run on a Postgres-backed queue, so a self-hosted install needs only the binary and Postgres.
- The cluster agent runs in the customer's cluster and only dials out. The control plane holds no cluster or cloud credentials.
- Self-hosted and air-gapped installs ship as one bundle of OCI artifacts.
- Sign-in through the customer's identity provider (OIDC). Every action in the console, CLI and tool server is written to the audit log.

### 3.6 Extensions

Checks, cloud adapters and integrations are WebAssembly components run with wasmtime and distributed as OCI artifacts. Tool servers (MCP) can be attached as agent tools.

### 3.7 Other own components

| Component | What it does |
|---|---|
| Generated observability | Dashboards, alerts and service-level targets produced from service specs, manifests and live telemetry |
| Alarms | Raises an alarm when an alert fires: a banner and sound in the console, a push notification from the installed web app, a warning in the CLI and terminal UI, and a message in chat. Includes acknowledgement, schedules and escalation |
| Flaky-test and test-selection engine | Detects and quarantines flaky tests; runs only the tests a change affects; works across languages |
| Environment data | Branches and seeds stateful data for per-PR and per-agent environments |
| Merge queue | Works across languages and is not tied to one code host |
| Migration governance | Policy and safety checks around schema changes, on pgroll and gh-ost |
| Release feedback | Links incidents and rollbacks back to the pull request that caused them and feeds that into later reviews |
| Cost layer | One cost model across AWS and GCP from their FOCUS billing exports |
| Node autoscaling adapter | One scaling behaviour across AWS and GCP |
| Telemetry gateway | Receives OpenTelemetry data from the collectors on the nodes and writes it to the store. Takes the place of the Go collector in that role, where a comparable Rust gateway measured about 3.4 times the throughput per core (its maintainers' own test) |
| AWS emulator | Stands in for AWS services in local runs and tests, so they need no cloud account. LocalStack's open-source repository, which held this place, is archived |
| Stack catalogue | The versioned list of stack components with licences and digests; replaces components that are abandoned or relicensed |

### 3.8 Test browser (Chromium fork)

- A small, justified patch queue on Chromium's eight-week channel for embedders.
- Adds determinism: virtual time, frame-by-frame control, network record and replay, fixed sources of randomness.
- Presents itself to Playwright as a browser channel, so existing tests run unchanged.
- Runs inside the runner's microVMs, with warm snapshots for fast start.
- Carries its own name; ships without the proprietary codecs and Google-specific services.

### 3.9 Telemetry

- OpenTelemetry is the only telemetry path. Metrics, logs and traces are collected on each node by the OpenTelemetry Collector and its eBPF agent, sent over the OpenTelemetry protocol to the platform's telemetry gateway (section 3.7), and written into one store, ClickHouse.
- There is no Prometheus server. Components that expose metrics in the Prometheus text format (Kubernetes itself, existing exporters, customers' services) are read by the collector.
- Generated dashboards and alerts are queries against that one store.

## 4. The stack

One default per layer, adopted or wrapped. The default is the best-performing component that is well supported; where an own component performs measurably better, it takes that place (section 3.7). Full table with licence consequences: section "Summary of choices per layer" in the technology report.

| Layer | Default |
|---|---|
| Infrastructure code | OpenTofu or Terraform; Crossplane v2 and kro for cloud resources from the cluster; Ansible for machines |
| CI | GitHub Actions workflow files on the platform's runner; Tekton or Dagger where a customer wants an in-cluster engine |
| Builds | BuildKit, Buildpacks, remote cache |
| Supply chain | cosign, Syft, Grype, Trivy, Zot or Harbor; every tool pinned by digest |
| Delivery | Argo CD or Flux; Kargo for promotion |
| Rollouts and flags | Argo Rollouts on Gateway API; OpenFeature with flagd |
| Networking | Cilium, Envoy Gateway, agentgateway for agent and model traffic, cert-manager, external-dns |
| Policy and runtime security | Kubernetes admission policies in CEL, Kyverno, Falco or Tetragon |
| Container runtime | crun in the runner's virtual machines and on machines the platform images itself; managed cluster nodes keep the runtime of their cloud's node image |
| Sandboxes | Agent Sandbox resources on each cloud's own sandbox: GKE Sandbox (gVisor for fast start, Kata microVMs for a full kernel) and Nitro Sandboxes on EKS; Kata's Rust runtime on Cloud Hypervisor on machines the platform runs itself |
| Secrets and identity | External Secrets Operator, OpenBao, SOPS |
| Data services | CloudNativePG, Valkey, NATS, Strimzi, Velero; the cloud's object storage, with RustFS for local and test use |
| Telemetry | OpenTelemetry Collector with its eBPF agent on the nodes; the platform's telemetry gateway in front of the store |
| Metrics, logs and traces | ClickHouse, Jaeger |
| Dashboards | Perses |
| Testing | Playwright, vCluster, mirrord, Keploy |

## 5. Languages

| Part | Language | Why |
|---|---|---|
| CLI, TUI, engine, agent harness, AI review, change log, runner, control plane, cluster agent, tool server, telemetry gateway, AWS emulator | **Rust** | One static binary; mature Kubernetes, AWS and Google Cloud libraries; the microVM projects and the official MCP library are Rust; the owner's strongest language |
| Web console and PWA | **TypeScript, React** | Every comparable console uses React or Svelte; Rust web UI frameworks have far smaller ecosystems |
| Test browser | **C++** | Chromium's language; changes are kept as patches |
| Plugins for upstream tools (rollout plugins, providers) | **Go** | Their extension points are Go |
| Generated output | **HCL, YAML, CEL** | What customers already read and review |
| Extensions | **Any language that compiles to WebAssembly** | |

Parts to write in Rust because no usable library exists: a reader for OpenTofu and Terraform plan output, a complete evaluator for GitHub workflow expressions, signed change-log entries, and model clients for direct APIs.

## 6. Repositories and licensing

- **This repository:** Cargo workspace for all Rust code, the console, generated-file templates, the stack catalogue and docs.
- **Separate repository:** the Chromium patch queue, following its upstream.
- **Licence:** Apache-2.0 for all own code, with DCO sign-off. AGPL components are used unmodified as separate services. Terraform, Vault and Packer are never shipped or hosted.
- **Releases:** signed binaries for macOS, Linux and Windows with provenance; Homebrew, apt, winget and cargo-binstall.

## 7. Build order

Each slice ends with something a user can run. Status is updated here as slices land.

| # | Slice | Done when | Status |
|---|---|---|---|
| 1 | Foundation: workspace, CLI, project file, engine interface for OpenTofu and Terraform, plan reader, GitHub adapter | `makefast init` in a repository detects what exists and `makefast plan` shows a readable plan from either engine | not started |
| 2 | Generate for AWS and GCP: landing zone, cluster, delivery and base stack | `makefast up` opens a pull request that, once merged, yields a working cluster with delivery on each cloud | not started |
| 3 | Approval modes, AI review and change log | `makefast.toml` controls whether Makefast's changes merge on their own or wait for a person, pull requests get an AI review, and every change is in the log | not started |
| 4 | Runner: local and cloud parity, recording, replay | A workflow gives the same result locally and in the cloud, and a failed cloud run replays on a laptop | not started |
| 5 | Control plane, cluster agent, console, PWA, tool server | A self-hosted install shows runs, the change log and approvals for a team, and an AI client can drive the platform | not started |
| 6 | Observability: OpenTelemetry collection through the telemetry gateway into one store, generated dashboards and alerts, alarms | A deployed service gets dashboards and alerts with no hand-written configuration, and a firing alert raises an alarm in the console, the installed web app and the CLI | not started |
| 7 | Testing: per-PR environments with data, flaky-test and test-selection engine, test browser, AWS emulator | A pull request gets its own environment with data, browser tests run deterministically and replay, and tests that call AWS run locally without a cloud account | not started |
| 8 | Rollouts, release feedback, cost, import and drift, merge queue, migration governance | A release rolls out progressively, a rollback is traced to its pull request, and drift and cost changes arrive as pull requests | not started |
| 9 | Azure | Slices 2 to 8 work on Azure | not started |

## 8. Open decisions

- Argo CD or Flux as the first delivery default.
- Whether GitLab support follows directly after GitHub.
- Whether the telemetry gateway also takes over the collector's job on the nodes. The Go collector is the best-supported choice there and reads the most formats; the only numbers showing a Rust or C agent using less CPU are vendor-published. The eBPF agent stays either way, because it has no Rust equivalent.
- Three own versions with no measured speed gain, whose case is compatibility or licence: an endpoint that answers the Prometheus query language from the store, a flagd-compatible flag evaluator, and a remote build cache.
- The object store for air-gapped production installs. RustFS is not yet proven in production, and the alternatives have not been compared.

Unverified points that need a check before they are relied on: how rollout analysis (Argo Rollouts) and autoscaling triggers (KEDA) read metrics when there is no Prometheus endpoint (two candidate answers, neither tested: Argo Rollouts' web metric pointed at a platform endpoint, or a Prometheus-query endpoint over the store), and whether Perses can query ClickHouse; whether crun can be added to managed EKS and GKE nodes (neither cloud's documentation describes it); that Agent Sandbox resources run on GKE Sandbox microVMs and on EKS Nitro Sandboxes, and where Nitro Sandboxes is available (documentation read, nothing tried); stand-ins for GCP services in local runs (not researched); that driving a customer's own Terraform binary stays outside the "embedded" clause of Terraform's licence (legal review); Widevine and codec terms for the test browser; a trademark search for the name Makefast (makefast.com belongs to a marine hardware company, and an unrelated Python package uses the name on PyPI).
