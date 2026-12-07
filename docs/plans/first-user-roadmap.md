# Makefast First-User Roadmap (Day 0 to Day 90)

**Date:** 2026-12-07

---

## 1. Ideal First User (ICP)

Do **not** pitch "replace your entire cloud, CI, observability, and rollout stack on Day 1." The highest-leverage entry wedge is **one painful, undeniable 10-minute win**:

- **Profile:** 5–40 engineer product team running **PostgreSQL + 1–5 web/API services + OpenTofu/Terraform + GitHub Actions** on **AWS or GCP**, frustrated by:
  1. Broken staging environments & slow/flaky PR reviews on DB migrations and IaC plans.
  2. Inability to reproduce production bugs or test migrations safely against realistic data.
  3. Cloud/CI lock-in and noisy, manual infrastructure PRs.
- **Anti-ICP for v1:** Large regulated enterprises demanding custom air-gapped on-prem installs, multi-region active-active ClickHouse, or Windows-native workers on Day 1.

---

## 2. Progressive Adoption Ladder (Zero-Risk Wedge -> Full Platform)

| Stage | Time to Value | User Runs | Approval Mode | Risk to Customer Prod |
| :--- | :--- | :--- | :--- | :--- |
| **Step 1: Read-Only Visibility** | **5 minutes** | `makefast init` + `makefast plan --github-pr` + `makefast sql-lint` | `propose` | **Zero** (read-only) |
| **Step 2: Local Safe Forks** | **15 minutes** | `makefast fork create` (CoW DB + sealed stand-in egress) + `makefast record` / `replay` | `propose` | **Zero** (local laptop only) |
| **Step 3: PR Proof Gate** | **Day 2–3** | `makefast prove` in GitHub Actions (Tri-Fork + 3-role AI Council + SQL lint + signed DSSE receipt) | `ask` | **Zero** (advisory PR comment, human merges) |
| **Step 4: Self-Hosted Team Control Plane & Cluster Forks** | **Week 2** | `makefast up --cloud aws\|gcp --k8s --flux --open-pr` + `makefast serve` + `makefast worker` + Console/PWA | `ask` (opt-in `auto` for staging only) | **Low** (isolated staging/fork VPC) |
| **Step 5: Telemetry, Alarms, Rollouts & Incident Repro** | **Weeks 3–6** | OTLP -> ClickHouse -> Perses, Canary SLO webhook, Merge Queue, Incident Repro, Drift/FOCUS FinOps | `ask` prod / `auto` staging | **Controlled** (SLO-gated rollbacks) |

---

## 3. 90-Day First-User Execution Roadmap

### Phase 0: Internal Dogfood (`reassistant-publish`, Days 1–21)
- **Objective:** Prove every step of the ladder on our own real production app (`reassistant-publish`, Vercel -> AWS -> GCP) *before* inviting an external user.
- **Deliverables:**
  - All P0 security & IaC blockers from [adversarial-review.md](adversarial-review.md) fixed and covered by automated regression tests.
  - Signed macOS (`arm64`) and Linux (`arm64`, `x86_64`) binaries published via Homebrew tap (`brew install makefast`) and curl/checksum installer.
  - 1-page Quickstart + recorded 3-minute terminal/console demo showing `reassistant-publish` `init -> fork -> record -> replay -> prove -> up (AWS -> GCP)`.
- **Exit Gate:** `reassistant-publish` live on AWS and migrated to GCP via Makefast with zero manual hotfixes outside git.

### Phase 1: Design Partners — 3 to 5 Founding Teams (Days 22–50)
- **Objective:** Put real external engineers on Steps 1–3 (`init`, `plan`, `sql-lint`, local `fork`, `prove` on GitHub PRs) with white-glove onboarding (30-min pairing call + dedicated Slack channel).
- **Onboarding Runbook (First 30 Minutes):**
  1. `brew install makefast` -> `makefast init` in their repo (verify zero unwanted files created, clean `makefast.toml`).
  2. Run `makefast plan` against an open IaC PR and `makefast sql-lint` against their `migrations/` directory (immediate "aha" moment when real lock hazards or secret-redacted plans appear).
  3. Boot a local `makefast fork create` against their dev Postgres database -> prove write isolation + stand-in egress blocking.
  4. Add the GitHub Action step for `makefast prove` in `mode = "ask"` on one repo.
- **Metrics Tracked Weekly:**
  - Time to first passing `makefast init` + `plan` (target: `< 10 min`).
  - Time to first local `makefast fork` (target: `< 20 min`).
  - False-positive rate on `sql-lint` & Tri-Fork diffs (target: `< 5%`).
  - Weekly active PRs evaluated by `makefast prove` per team.
- **Kill / Pivot Criteria:** If > 2 of 5 teams hit friction on the same step (e.g., Compose/Dockerfile detection, Postgres auth quirks, or noisy Tri-Fork diffs), pause new onboarding and fix that root cause immediately.

### Phase 2: Self-Hosted Control Plane & Cloud Pilot (Days 51–75)
- **Objective:** Graduate 2+ design partners to Steps 4–5 (self-hosted `makefast serve` + `worker` in their AWS or GCP VPC, cluster forks with real CSI snapshots, OTLP telemetry + Perses + alarms, and MCP integration for their coding agents).
- **Deliverables:**
  - Hardened Helm chart / Flux bundle for self-hosted `makefast serve` + `telemetry gateway` + `worker`.
  - OIDC login (GitHub / Google / Okta) + RBAC roles + Slack approval webhook live in customer VPCs.
  - Published FinOps FOCUS 1.2 & Drift PR automation running weekly on partner accounts.
- **Exit Gate:** >= 2 external teams running self-hosted control plane + cluster forks for 14 consecutive days with `> 99.5%` job success and zero orphaned cloud resources (`makefast gc` verified).

### Phase 3: Public Beta & Self-Serve Launch (Days 76–90)
- **Objective:** Open self-serve adoption for Steps 1–4 with zero sales call required.
- **Deliverables:**
  - Public docs site (`init`, `plan`, `fork`, `prove`, `up` for AWS/GCP, security model, self-hosting guide, troubleshooting).
  - Public benchmark & honesty report (real fork latency, storage delta, replay determinism, and transparent scope table).
  - Issue templates, public roadmap, and Apache-2.0 contributor guide.
- **90-Day Success Criteria:**
  - `>= 10` active external repositories running `makefast prove` weekly.
  - `>= 3` teams running self-hosted VPC control planes on AWS or GCP.
  - Zero critical security advisories or customer data/egress leaks.
  - Clear conversion signal on which Layer 2 feature (PR proof gate, cluster forks, cross-cloud `up`, or incident reproduction) pulls teams deepest into the platform.
