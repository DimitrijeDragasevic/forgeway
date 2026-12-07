# Makefast TTL Plan — Time-to-Live (Resource Lifecycle) & Time-to-Launch Schedule

**Date:** 2026-12-07

This document defines **both** halves of the TTL plan required to operate Makefast safely in production and reach first live launch without cost blowups or security incidents:
1. **Part I — Resource & Data Time-to-Live (TTL) / Garbage Collection Policy** (every ephemeral and persistent object Makefast creates).
2. **Part II — Time-to-Launch (TTL) Execution Schedule** (week-by-week critical path from current `main` to live production launch, validated on `reassistant-publish` AWS -> GCP).

---

## Part I: Resource & Data Time-to-Live (TTL) & Garbage Collection Policy

Every resource Makefast allocates **must** carry an immutable creation journal entry with `created_at_utc`, `expires_at_utc`, `owner_id`, and `gc_state` (`pending | active | expiring | destroyed`) written *before* the underlying OS/cloud resource is provisioned.

### 1. Authoritative TTL Matrix

| Resource Class | Default TTL | Hard Max TTL | Quota / Bound | Reaper / Enforcement Mechanism |
| :--- | :--- | :--- | :--- | :--- |
| **Local Laptop CoW Fork** (`btrfs`/`zfs`/`apfs`/`xfs_reflink`, DB + processes + `netns`) | `4h` (idle `1h`) | `24h` | Max `4` concurrent forks/host; max `20%` free disk | Pre-create journal in `state_dir/forks/<id>.journal.json`; startup + 5-min daemon reaper; cgroup v2 `cgroup.kill` on Linux, process-group + start-time verify on macOS |
| **PR Proof Ephemeral Fork** (CI / Cluster Agent) | `30m` | `2h` | Max `8` per fork-pool node | Destroyed immediately in `finally` guard on job end; 2-min worker orphan reaper deletes any fork whose lease expired or PID died |
| **Kubernetes Cluster Fork Namespace** (`mf-fork-*`, PVCs, `VolumeSnapshot`s, stand-in pod) | `2h` | `12h` | `ResourceQuota` + `LimitRange` per namespace; max `20` active fork namespaces/cluster | Annotate namespace `makefast.io/expires-at=<rfc3339>`; controller + Kubernetes `CronJob` reaper every 5 min deletes expired namespaces & orphaned `VolumeSnapshotContent`s |
| **Incident Reproduction Fork & Golden Snapshots** | Fork: `4h`; Golden snapshots: `72h` rolling (hourly) | Fork: `24h`; Snapshots: `7d` | Max `72` snapshots/service | `incident reproduce` destroys fork on exit unless `--keep-fork`; golden snapshot ring prunes oldest snapshots beyond `72h` |
| **Control Plane Job Leases** (`control_jobs`) | Lease: `5m` (heartbeat every `60s`) | Job total: `30m`, max `3` attempts | Queue depth cap `10,000` pending | Control plane background reaper every `30s` reclaims expired `running` leases -> `queued` or `dead_letter` |
| **Webhook Delivery Deduplication Cache** (`github`, `slack`, `incident`) | `7d` (GitHub), `24h` (Slack/alert nonces) | `30d` | Indexed by `(provider, delivery_id)` | Daily SQL `DELETE WHERE seen_at < now() - interval '7 days'` |
| **REAPI v2 Build Cache** (CAS blobs + Action Cache) | Blobs: `14d` LRU; Action Cache: `7d` | `30d` | Hard disk quota (default `50 GiB` node / `500 GiB` shared); max blob `64 MiB` | Background LRU sweeper runs at `85%` watermark down to `70%` + hourly orphan blob sweep |
| **Recorded HTTP Traffic Corpora & Egress Logs** | Corpora: `14d`; `egress-log.jsonl`: fork TTL | `30d` | Max `256 MiB` per corpus (spilled to disk, never unbounded RAM); `egress-log.jsonl` capped at `50 MiB` | Spill-to-disk writer with hard byte cap; daily TTL prune on `.makefast/corpora/` |
| **ClickHouse OTLP Telemetry** (Traces, Metrics, Logs) | Traces: `14d`; Logs: `30d`; Metrics: `90d` | Configurable up to `365d` | ClickHouse disk watermark `80%` + `async_insert=1` | Native ClickHouse `TTL Timestamp + INTERVAL N DAY DELETE` on `MergeTree` tables |
| **Local SQLite Telemetry & Operational WAL DBs** | Telemetry: `7d`; Alarms/Runs: `30d`; Flaky: `90d` | `90d` | Max `512 MiB` per local SQLite DB | Hourly retention `DELETE` + `PRAGMA wal_checkpoint(TRUNCATE)` when WAL > `32 MiB`; bypassed completely when ClickHouse/Postgres configured |
| **Signed Audit Receipts, Change Log & Action Audit** | **Hot DB:** `1y`; **Archive (S3/GCS Object Lock):** `7y` | Compliance immutable | Append-only; daily signed Merkle/bundle export to WORM bucket | Never deleted during hot window; exported daily to S3/GCS Object Lock (`GOVERNANCE`/`COMPLIANCE`) for SOC 2 / ISO 27001 |
| **OIDC / Worker Tokens & Ephemeral Fork CAs** | OIDC JWT: `15m`; Worker JWT: `1h`; Fork MITM CA: fork TTL | Max `24h` | Rotating `kid` TrustBundle (`90d` key rotation, immediate revocation list) | Fork CA private key lives only in memory/tmpfs and is destroyed with the fork |
| **Cloud Fork-Pool Spot/Preemptible Nodes** (Karpenter / GKE NAP / AKS NAP) | Idle consolidation: `5m` | Max node lifetime: `24h` (`expireAfter: 24h`) | `min_vcpus` / `max_vcpus` hard budget caps + FinOps daily alert | Native Karpenter `disruption.consolidateAfter` + `expireAfter`; GKE `ComputeClass` consolidation |

### 2. Implementation Requirements for TTL Enforcement
1. **Write-Ahead Journal Before Allocation:** Every `fork create` (local or cluster) writes a `Pending` journal row with `expires_at_utc` *before* calling `btrfs`/`zfs`/`cp`/`ip netns`/`kubectl`. Any `Pending` row older than `5m` whose creator PID is dead is swept by the orphan reaper.
2. **Process Ownership Verification:** Store `(pid, start_time_ticks)` and/or place Linux fork processes inside a dedicated systemd scope / cgroup v2 (`makefast-fork-<id>.scope`) so teardown uses `cgroup.kill` and never risks killing reused PIDs.
3. **CLI & Config Surface:** Add `[ttl]` to `makefast.toml` (`fork_default`, `fork_max`, `cluster_fork_default`, `reapi_cache_max_gb`, `telemetry_days`) and `makefast gc [--dry-run] [--force-expired]` plus automatic reaper loops in `makefast serve` and `makefast worker`.

---

## Part II: Time-to-Launch (TTL) Execution Schedule (6 Weeks to First Production Users)

Every week has a hard exit gate. **No phase advances until its exit gate passes with real artifacts.**

### Week 1 — Security & Fail-Closed Stop-Ship Fixes (P0)
- **Scope:** Close `SEC-C1`..`SEC-C10` and `H-01`, `H-03`, `H-05`, `H-09`:
  - Move `zfs_clone.json` and `seatbelt.sb` out of writable `fork_dir`; fix Linux `netns` UID drop (`setpriv`) + helper privilege drop; restrict macOS Seatbelt to default-deny.
  - Lock down `.git/` read-only in agent sandbox + harden `GitBranchDriver` flags + allowlist verification commands.
  - Require auth by default on `mf-control`, `mf-ui`, `mf-forge-mcp --http`, `reapi-cache`, `telemetry gateway`, and `rollout slo-serve`; wire `--oauth-issuer` to `OidcJwksVerifier`; add `Host`/`Origin` checks; derive approval `actor` from verified OIDC identity.
  - Separate Ed25519 signing keys/DSSE `payloadType`s across Job Envelopes vs. PR Audit Receipts; make `evaluate_gate` fail closed on empty proof bundles (`BlockedMissingProof`).
  - Fix K8s `cluster.rs`: apply default-deny Ingress+Egress `NetworkPolicy` + PSA `restricted` *before* pod creation; strip `hostNetwork`/`privileged`; replace inline Python stand-in with digest-pinned Rust `makefast fork standin-server`; fix cross-namespace CSI `VolumeSnapshot` flow.
- **Exit Gate:** Dedicated security regression test suite proving every `SEC-C1`..`SEC-C10` exploit fails closed + zero clippy warnings.

### Week 2 — Cloud/IaC, Flux & Control-Plane Durability Fixes (P0)
- **Scope:** Close `REL-C1`..`REL-C5`, `H1`–`H7`:
  - Fix AWS (`dns` port 53 egress, secondary subnet NAT route, initial EKS system nodegroup, Karpenter controller IAM/Helm, `aws_eks_access_entry`), GCP (priority-65534 deny-all egress, `master_authorized_networks_config`, `create_before_destroy`, valid `ComputeClass` CRD, parameterized WIF/SA IDs), Azure (`admin_ssh_key`, non-blocking NSG rules, AKS RBAC, PR-compatible OIDC subject), and remote state backends (S3/GCS/AzureRM).
  - Fix Flux manifests (`provider: generic` or cloud ECR/GAR/ACR, tenant Namespace/SA, EKS-only Cilium, non-Bitnami ClickHouse Operator, wired OTel -> Gateway -> ClickHouse -> Perses).
  - Fix cloud-init to install verified `makefast` binary and invoke real `makefast worker` flags with cloud Secret Manager credentials; fix `makefast up --open-pr` to run `git push`.
  - Replace single Postgres client with `deadpool-postgres` pool + `/readyz` DB check; unify all control-plane state into Postgres; drain `JoinSet` across all 11 HTTP servers + add connection caps/timeouts; wire stale-lease reaper + resilient worker loop; bypass SQLite on ClickHouse telemetry hot path with `async_insert=1` + bounded retry queue.
- **Exit Gate:** `tofu validate`, `terraform validate`, `tflint`, and `kubeconform` pass on AWS, GCP, and Azure outputs; 24-hour soak test of `makefast serve` + `telemetry gateway` + `worker` shows flat RSS memory and zero leaked FDs/leases.

### Week 3 — TTL Reapers, Real Runner Isolation & Signed Releases
- **Scope:**
  - Implement write-ahead fork journals, `[ttl]` config, `makefast gc`, startup/periodic orphan reapers, REAPI CAS LRU quota, corpus disk spill, and SQLite retention + WAL truncation.
  - Enforce real Linux isolation in `mf-runner` (`bwrap`/OCI `crun` or Cloud Hypervisor — fail closed if unavailable); replace placeholder digests in `crates/mf-drift/src/catalogue.rs` with real verified OCI digests; wire `POST /webhooks/slack` into `mf-control`.
  - Set up signed release pipeline (`darwin/arm64`, `linux/arm64`, `linux/x86_64`) with cosign/SLSA provenance, Homebrew tap, and install script.
- **Exit Gate:** Chaos test (`SIGKILL` mid-fork, Postgres failover, ClickHouse outage) recovers automatically with zero orphaned snapshots/namespaces/processes; signed release tarballs verify cleanly.

### Week 4 — Dogfood #1: `reassistant-publish` Live Migration to AWS
- **Scope:** Execute full AWS migration of `reassistant-publish` (see [production-plan.md §5](production-plan.md)):
  - Containerize Next.js 16 standalone + swap `@vercel/blob` -> S3 + move Vercel crons to K8s `CronJob`s + resolve `sql-lint` lock hazards on new migrations.
  - Deploy via `makefast up --cloud aws --k8s --flux --open-pr` -> real EKS + CloudNativePG/RDS + EBS CSI `VolumeSnapshot` cluster forks + live GitHub PR Tri-Fork proof + real ClickHouse/Perses + alarms.
- **Exit Gate:** `reassistant-publish` runs live on AWS EKS with real GitHub PRs gated by `makefast prove`, real EBS CSI cluster forks passing isolation probes, and real OTLP traces/alarms flowing into ClickHouse + Perses.

### Week 5 — Dogfood #2: `reassistant-publish` Live Migration AWS -> GCP + Cross-Cloud Proof
- **Scope:**
  - Deploy `makefast up --cloud gcp --k8s --flux --open-pr` -> real GKE Dataplane V2 + GCS + PD CSI snapshots.
  - Replay the **AWS-recorded `reassistant-publish` traffic corpus** against the **GCP deployment** via `makefast prove` (Tri-Fork cross-cloud behavioral & latency proof) before DNS cutover.
  - Verify live AWS + GCP brownfield drift detection and FOCUS 1.2 cost reconciliation.
- **Exit Gate:** Zero behavioral regressions on cross-cloud Tri-Fork replay; live cutover of `reassistant-publish` from AWS to GCP with signed DSSE receipt and zero downtime.

### Week 6 — First External Users (Private Beta Launch)
- **Scope:** Onboard 3–5 design-partner teams (see [first-user-roadmap.md](first-user-roadmap.md)) starting in `mode = "propose"` / `"ask"` on their own repos & AWS/GCP accounts.
- **Exit Gate:** >= 3 external teams running `makefast plan` + `makefast fork` + `makefast prove` on live PRs with zero P0/P1 incidents over 14 days.
