# Makefast product plan

Status: plan. Nothing described here is built yet. The product and its command are both `makefast`.

Research behind this plan (outside this repository):

- `~/Desktop/projects/reports/AI platform engineer product landscape.md`
- `~/Desktop/projects/reports/DevOps platform technology and business map.md`
- `~/Desktop/projects/research_notes/Platform architecture interface and naming/` (runner, interfaces, architecture, naming)
- `~/Desktop/projects/reports/Rust and Cpp alternatives per layer.md` (Rust and C++ alternatives to the Go tools, and which tools are worth an own version)
- `~/Desktop/projects/reports/Own versions of stack tools.md` (for each tool in the stack, whether an own version could be faster, more secure or better designed)

Related plan in this folder: `fork-replay-measurements.md` (the first measurements of fork and replay).

## 1. The product

**Makefast makes a running system something you can fork and replay, the way git did for source code. On that it does a platform team's job: it builds your path to production, proves every change on real traffic before it ships, and keeps the whole thing working.**

Every software company needs the same machinery between "the code is written" and "the code is running safely in production": cloud infrastructure, pipelines, tests, rollouts and monitoring. Building and maintaining it is a platform team's job. Startups have no such team and enterprises have one that cannot keep up, so the machinery is broken, barely working or missing, while AI coding tools produce changes faster than it can safely ship them.

The centre of the product is three capabilities (section 3.1):

1. **Fork.** One command gives a full copy of a running system: every service and its databases with their data. The copy shares storage with the original until something changes, so it takes seconds. Every pull request gets one, and so does every agent.
2. **Replay.** Real traffic and user sessions are recorded and replayed against any fork with the same clock, random numbers and network answers. Tests come from real use, a test that passed once passes every time, and a production failure reproduces on a laptop.
3. **Proof.** Every change, from a person or an agent, arrives with a measured before and after from replaying real traffic through a fork: changed responses, latency, errors and cost.

Fork and replay need the runner, the runtime, the browser and the telemetry to work together, which is why one product covers every layer.

With those, Makefast does the platform team's job, for startups and enterprises, on AWS and GCP (Azure later):

1. **Builds it.** Pointed at a cloud account and a repository, it sets up the whole path: accounts, clusters, pipelines, delivery, rollouts, monitoring and test environments.
2. **Proves every change.** Each pull request runs in its own fork against replayed traffic, the same way on a laptop as in the cloud.
3. **Keeps it working.** Agents watch the setup and fix, speed up, cut cost and update it through pull requests, each working in its own fork. An incident is reproduced from its recording and arrives with a fix proven against that replay. The customer chooses how much sign-off those changes need.

Five rules follow from that:

1. **Everything is plain code in the customer's repository.** OpenTofu or Terraform, Kubernetes manifests, workflow files, dashboards and policies. No hidden state that only the platform understands.
2. **The customer sets the level of sign-off.** Agents change things only through pull requests and never hold write access to infrastructure. `makefast.toml` says whether Makefast merges its own changes or waits for a person (section 3.4).
3. **The same thing runs everywhere.** A pipeline or test runs on a laptop exactly as it runs in the cloud, and any run can be recorded and replayed.
4. **A fork cannot reach the outside.** It has no route to real customers or third parties; calls that leave the system are answered from recordings or stand-ins.
5. **The customer owns the AI.** Model calls use the customer's own keys, inside their Bedrock or Vertex account or against a direct API.

The product has three kinds of parts:

- **The stack:** a curated, versioned set of open-source components, one per layer, each chosen for performance and for how well it is supported, wired together and kept current (section 4).
- **Own components:** written where open source has nothing usable, or where an own version performs measurably better than the existing tool (section 3).
- **A browser built from Chromium:** a deterministic test browser (section 3.9).

## 2. How users interact with it

| Surface | Used for | Built with |
|---|---|---|
| **Command line** (primary) | Set up, generate, plan, fork, run pipelines locally, replay, inspect. Shows a warning when an alarm is active. Interactive for people; JSON output, exit codes and a no-prompt flag for CI | Rust: clap, inquire, indicatif |
| **Terminal UI** | Live view of runs, replays, rollouts and agent sessions inside the terminal | Rust: ratatui |
| **Pull requests** | Where every proposed change, its plan, measured before and after, cost estimate and review appear. One summary comment per change, updated in place | GitHub App: required status check plus one comment. Forge adapter interface so GitLab can follow |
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
│  CLI · TUI · local UI │            │ runner pool and forks (microVMs)│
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

### 3.1 Fork, replay and proof

The three capabilities the rest of the product is built on. None is proven yet; the first measurements are planned in `fork-replay-measurements.md`, and their results settle the design below.

- **Fork.** `makefast fork` gives a full copy of a running system: every service and its databases with their data. Compute is restored from snapshots, and data is copied so that it shares storage with the original until something changes. Every pull request gets a fork, and so does every agent.
- **Isolation.** A fork has no route to real customers or third parties. Calls that leave the system are answered from recordings or from stand-ins such as the AWS emulator (section 3.8).
- **Record.** The platform records what a system takes from outside: requests, user sessions in the browser, answers from other systems, clock readings and random numbers. Where recording happens is an open decision (section 8).
- **Replay.** A recording is replayed against any fork with the same clock, random numbers and network answers, so the result is the same on every run. In the browser this is the test browser's job (section 3.9).
- **Proof.** Every pull request, from a person or an agent, carries a measured before and after from replaying recorded traffic through a fork: responses that changed, latency, errors and cost. It is evidence shown in the pull request; the approval mode still decides what happens to the change (section 3.4).
- **Tests from real use.** Recorded sessions become tests. Because replay is exact, a test that passed once passes every time.
- **Incidents.** When an alarm fires, the platform forks the system as it was just before, replays the traffic that broke it, and an agent opens a pull request with a fix proven against that replay.

**What exists today.** A check on 2026-11-24 found no product that does all three. Each capability is sold on its own, in a narrower form. The check read the vendors' own pages and tried none of the products; notes are in `~/Desktop/projects/research_notes/Fork and replay prior art/`.

| Nearest | What it does | What it lacks |
|---|---|---|
| Speedscale | Replays recorded production traffic against a pull request and reports changed responses, latency and failures | No fork: databases and other services are mocks built from the recording. Values that differ are rewritten by rules, not controlled. No browser |
| Keploy, Tusk Drift | Record traffic, replay it with the clock frozen and outbound calls answered from the recording, and fail a pull request on a changed response | One service at a time, with databases mocked |
| Upsun | Gives every git branch a copy of the whole environment with its data | Only for systems hosted on Upsun. No replay and no proof |
| Antithesis | Runs a whole multi-container system deterministically and branches from any moment of a run | Runs workloads the customer writes, not recorded traffic. Not a copy of a running system. Closed source |
| Signadot | Gives each pull request a sandbox and compares test results with the baseline | Replaces only the changed services inside a shared cluster. Data is shared or comes from a database-branching service. No replay |
| Meticulous | Replays real browser sessions deterministically against every commit | Browser only, with the backend mocked |

What Makefast adds is the combination: replay with a controlled clock, random numbers and network answers, against a fork that holds the real services and the real data, across backend and browser, in the customer's own cloud account.

### 3.2 Engine

Reads a repository and, read-only, a cloud account; builds a model of what exists; produces the files for what should exist.

- **Discover:** existing infrastructure, pipelines, manifests and telemetry.
- **Import and drift:** turns existing cloud resources into code and reports drift. Own component.
- **Generate:** landing zone, cluster, delivery, pipelines, monitoring and test setup as plain files.
- **Infrastructure engines:** OpenTofu and Terraform behind one interface. The platform installs OpenTofu by default and drives the customer's own Terraform binary when they choose it; it never ships or hosts Terraform. Generated code stays in the subset both engines accept, with per-engine output where a feature exists in only one.
- **Cloud layer:** one interface over the differences between AWS and GCP (workload identity, networking, managed cluster modes, node autoscaling, managed metrics, registries, keys, organisation structure).

Project configuration is a single `makefast.toml` in the repository.

### 3.3 Agent harness

- Agents run in a sandbox with network denied by default (Seatbelt on macOS, bubblewrap on Linux, or a runner microVM).
- Tools are typed and permissioned. No tool can write to a cloud account or cluster; the only output is a branch and a pull request.
- Instructions and policy are read from the base branch only. Files added in a pull request, including agent instruction files, are treated as untrusted data.
- Output of tools that read logs, pull requests or web pages is quarantined from the instructions the agent follows.
- Model access goes through one gateway interface: Bedrock, Vertex, or a direct API with the customer's key. Per-run cost and traces are recorded using the OpenTelemetry GenAI conventions.

### 3.4 Approval modes, AI review and change log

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

### 3.5 Runner: local, cloud and replay

One runner binary and one pinned machine image, identified by digest, used on the laptop, in the customer's cluster and in the cloud.

- **Isolation:** a microVM per job. Cloud Hypervisor on Linux, Apple's Virtualization framework on macOS, behind one interface.
- **Compatibility:** runs GitHub Actions workflow files by running GitHub's open-source runner worker against local stand-ins for the services a step expects (cache, artifacts, results, identity tokens).
- **Recording:** each run stores the commit, image digest, inputs, environment, references to secrets, cache state and network responses (through a recording proxy).
- **Replay:** re-runs any recorded job anywhere with the same inputs, and resumes from a snapshot at a chosen step.
- **Cloud identity when local:** the runner issues tokens in the same shape CI uses. GCP accepts the issuer's uploaded key; AWS needs the issuer at a public address, which the control plane provides.
- **Provenance:** a recorded run is the source for the build's SLSA provenance.
- **Shared with forks:** the microVM, its snapshots and the recording are the same mechanism a fork uses for its services (section 3.1), so a pipeline run and a forked system are isolated, recorded and replayed in one way.

### 3.6 Control plane and cluster agent

- One Rust server: API (HTTP with an OpenAPI description, server-sent events for live streams), console, AI review, job queue.
- Durable jobs run on a Postgres-backed queue, so a self-hosted install needs only the binary and Postgres.
- The cluster agent runs in the customer's cluster and only dials out. The control plane holds no cluster or cloud credentials.
- Self-hosted and air-gapped installs ship as one bundle of OCI artifacts.
- Sign-in through the customer's identity provider (OIDC). Every action in the console, CLI and tool server is written to the audit log.

### 3.7 Extensions

Checks, cloud adapters and integrations are WebAssembly components run with wasmtime and distributed as OCI artifacts. Tool servers (MCP) can be attached as agent tools.

### 3.8 Other own components

| Component | What it does |
|---|---|
| Generated observability | Dashboards, alerts and service-level targets produced from service specs, manifests and live telemetry |
| Alarms | Raises an alarm when an alert fires: a banner and sound in the console, a push notification from the installed web app, a warning in the CLI and terminal UI, and a message in chat. Includes acknowledgement, schedules and escalation |
| Flaky-test and test-selection engine | Detects and quarantines flaky tests; runs only the tests a change affects; works across languages |
| Environment data | The data side of a fork (section 3.1): copies of databases and object storage that share storage with the original until something changes |
| Merge queue | Works across languages and is not tied to one code host |
| Migration governance | Policy and safety checks around schema changes, on pgroll and gh-ost |
| Release feedback | Links incidents and rollbacks back to the pull request that caused them and feeds that into later reviews |
| Cost layer | One cost model across AWS and GCP from their FOCUS billing exports |
| Node autoscaling adapter | One scaling behaviour across AWS and GCP |
| Telemetry gateway | Receives OpenTelemetry data from the collectors on the nodes and writes it to the store. Takes the place of the Go collector in that role, where a comparable Rust gateway measured about 3.4 times the throughput per core (its maintainers' own test) |
| AWS emulator | Stands in for AWS services in local runs and tests, so they need no cloud account. LocalStack's open-source repository, which held this place, is archived |
| Stack catalogue | The versioned list of stack components with licences and digests; replaces components that are abandoned or relicensed |

### 3.9 Test browser (built from Chromium)

- A small, justified patch queue on Chromium's eight-week channel for embedders.
- Adds determinism: virtual time, frame-by-frame control, network record and replay, fixed sources of randomness.
- Presents itself to Playwright as a browser channel, so existing tests run unchanged.
- Runs inside the runner's microVMs, with warm snapshots for fast start.
- Carries its own name; ships without the proprietary codecs and Google-specific services.

### 3.10 Telemetry

- OpenTelemetry is the only telemetry path. Metrics, logs and traces are collected on each node by the OpenTelemetry Collector and its eBPF agent, sent over the OpenTelemetry protocol to the platform's telemetry gateway (section 3.8), and written into one store, ClickHouse.
- There is no Prometheus server. Components that expose metrics in the Prometheus text format (Kubernetes itself, existing exporters, customers' services) are read by the collector.
- Generated dashboards and alerts are queries against that one store.

## 4. The stack

One default per layer, adopted or wrapped. The default is the best-performing component that is well supported; where an own component performs measurably better, it takes that place (section 3.8). Full table with licence consequences: section "Summary of choices per layer" in the technology report.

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
| CLI, TUI, engine, fork, recording and replay, agent harness, AI review, change log, runner, control plane, cluster agent, tool server, telemetry gateway, AWS emulator | **Rust** | One static binary; mature Kubernetes, AWS and Google Cloud libraries; the microVM projects and the official MCP library are Rust; the owner's strongest language |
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

Each slice ends with something a user can run. Status is updated here as slices land. The measurements in `fork-replay-measurements.md` come first; their results settle the design of slices 2 to 4.

| # | Slice | Done when | Status |
|---|---|---|---|
| 1 | Foundation: workspace, CLI, project file, engine interface for OpenTofu and Terraform, plan reader, GitHub adapter | `makefast init` in a repository detects what exists and `makefast plan` shows a readable plan from either engine | not started |
| 2 | Fork: a full copy of a running system, services and data, that cannot reach the outside | `makefast fork` gives a working copy of a running system with its database and data, on a laptop and in a cluster, and calls that leave the copy are answered by stand-ins | not started |
| 3 | Runner: local and cloud parity, recording, replay | A workflow gives the same result locally and in the cloud, and a failed cloud run replays on a laptop | not started |
| 4 | Record, replay and proof | Recorded traffic replays against a fork with the same result on every run, and a pull request shows the measured before and after | not started |
| 5 | Generate for AWS and GCP: landing zone, cluster, delivery and base stack | `makefast up` opens a pull request that, once merged, yields a working cluster with delivery on each cloud | not started |
| 6 | Approval modes, AI review and change log | `makefast.toml` controls whether Makefast's changes merge on their own or wait for a person, pull requests get an AI review, and every change is in the log | not started |
| 7 | Control plane, cluster agent, console, PWA, tool server | A self-hosted install shows runs, forks, replays, the change log and approvals for a team, and an AI client can drive the platform | not started |
| 8 | Observability and incidents: OpenTelemetry collection through the telemetry gateway into one store, generated dashboards and alerts, alarms, incident reproduction | A deployed service gets dashboards and alerts with no hand-written configuration, a firing alert raises an alarm in the console, the installed web app and the CLI, and the incident is reproduced in a fork with a pull request for the fix | not started |
| 9 | Testing: tests from recorded sessions, test browser, flaky-test and test-selection engine, AWS emulator | Recorded sessions run as tests, browser tests give the same result on every run, and tests that call AWS run locally without a cloud account | not started |
| 10 | Rollouts, release feedback, cost, import and drift, merge queue, migration governance | A release rolls out progressively, a rollback is traced to its pull request, and drift and cost changes arrive as pull requests | not started |
| 11 | Azure | Slices 2 to 10 work on Azure | not started |

## 8. Open decisions

- Argo CD or Flux as the first delivery default.
- Whether GitLab support follows directly after GitHub.
- Whether the telemetry gateway also takes over the collector's job on the nodes. The Go collector is the best-supported choice there and reads the most formats; the OpenTelemetry project's own incubating Rust engine used about 6.5% CPU where the Go collector used 92.5% at 200,000 logs per second (its maintainers' test, which needs the Arrow format end to end), and no independent measurement exists. The eBPF agent stays either way, because it has no Rust equivalent.
- Three own versions with no measured speed gain, whose case is compatibility or licence: an endpoint that answers the Prometheus query language from the store, a flagd-compatible flag evaluator, and a remote build cache.
- The object store for air-gapped production installs. RustFS is not yet proven in production, and the alternatives have not been compared.
- Which own versions and swaps to take on from the own-versions report. Recommended: an own collector on the nodes, an own dashboard read side and an own Ansible engine; and Flux, the clouds' own secret drivers, Tetragon and the built-in admission policies in place of Argo CD, External Secrets Operator, Falco and Kyverno.
- Where recording for replay happens: at the network gateway, in the eBPF agent, or inside the sandbox a service runs in. The measurements decide.
- How a fork treats personal data: under the same access rules as production, or masked when the fork is made.
- Which stack components fork and replay replace. Keploy and vCluster stay in section 4 until the measurements show what the own components cover.

Unverified points that need a check before they are relied on: that no existing product combines fork, replay and proof (the check behind the table in section 3.1 read vendors' pages, tried no product and left about 30 named products unexamined); what two patents cover and whether they are in force, which needs legal review: US 11,379,559 (EMC, filed 2018, granted 2022: replaying recorded traffic against a cloned application and comparing the answers; its listed status reads as lapsed for unpaid fees, which is not confirmed) and US 12,287,728 (Meticulous, granted 2025: deterministic replay of recorded user sessions); how rollout analysis (Argo Rollouts) and autoscaling triggers (KEDA) read metrics when there is no Prometheus endpoint (two candidate answers, neither tested: Argo Rollouts' web metric pointed at a platform endpoint, or a Prometheus-query endpoint over the store), and whether Perses can query ClickHouse; whether crun can be added to managed EKS and GKE nodes (neither cloud's documentation describes it); that Agent Sandbox resources run on GKE Sandbox microVMs and on EKS Nitro Sandboxes, and where Nitro Sandboxes is available (documentation read, nothing tried); stand-ins for GCP services in local runs (not researched); that driving a customer's own Terraform binary stays outside the "embedded" clause of Terraform's licence (legal review); Widevine and codec terms for the test browser; a trademark search for the name Makefast (makefast.com belongs to a marine hardware company, and an unrelated Python package uses the name on PyPI).
