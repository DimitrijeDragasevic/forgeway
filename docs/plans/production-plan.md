# Makefast Production Plan & `reassistant-publish` AWS -> GCP Migration Playbook

**Date:** 2026-12-07

---

## 1. Target Production Architecture

```
Developer Laptop / GitHub Actions                     Customer VPC (AWS EKS / GCP GKE)
┌──────────────────────────────────┐                  ┌─────────────────────────────────────────────┐
│ makefast CLI (init/plan/fork/    │                  │ Envoy Gateway (TLS 1.3 + OIDC)              │
│ record/replay/prove/gc/tui)      │                  │   ├── makefast serve (2+ replicas, stateless)│
│   └── Local CoW fork (APFS/Btrfs │                  │   │     ├── Embedded React/Vite Console+PWA │
│       + Seatbelt/netns + standin)│                  │   │     ├── GitHub & Slack Webhooks (HMAC)  │
└───────────────┬──────────────────┘                  │   │     ├── MCP Streamable HTTP (OAuth)     │
                │ HTTPS (OIDC JWT)                    │   │     └── PostgreSQL HA (pooled, TLS 1.3) │
                ▼                                     │   ├── makefast telemetry gateway (2+ reps)  │
        GitHub / GitLab / Slack                       │   │     └── ClickHouse (TTL 14d/30d/90d)    │
                                                      │   │           └── Perses Dashboards         │
                                                      │   └── makefast worker (outbound-only pool)  │
                                                      │         ├── Ed25519-verified job leases     │
                                                      │         ├── CoW / CSI VolumeSnapshot forks  │
                                                      │         ├── Tri-Fork / Chrome / SQL / IaC   │
                                                      │         └── REAPI v2 Cache (LRU-bounded)    │
                                                      └─────────────────────────────────────────────┘
```

### Non-Negotiable Production Invariants
1. **Zero Local State on Control Plane Replicas:** All control-plane state (jobs, leases, webhook deliveries, forks, proof runs, signed receipts, change log, alarms, push subscriptions, audit logs) lives in HA PostgreSQL with connection pooling (`deadpool-postgres`) and TLS 1.3 (`sslmode=verify-full`).
2. **Fail-Closed Everywhere:** Missing auth tokens/OIDC config, failed network sealing, missing required proof dimensions, or invalid Ed25519 signatures MUST abort/block — never fall back silently.
3. **Key Management & Domain Separation:** Ed25519 master seed loaded from AWS Secrets Manager / GCP Secret Manager / K8s Secret (projected `0400`, zeroized in memory), HKDF-derived per-domain keys (`audit-receipt`, `job-envelope`, `changelog`, `action-audit`), 90-day key rotation via `TrustBundle` with `kid` + revocation list.
4. **Network Zero-Trust:** Control plane behind Envoy Gateway TLS 1.3; workers dial outbound only (`443` + DNS `53`); fork namespaces apply default-deny Ingress + Egress `NetworkPolicy` and Pod Security Admission `restricted` *before* pod creation.
5. **Bounded Resources:** Every HTTP server drains `JoinSet` tasks with semaphore concurrency caps and timeouts; every fork/snapshot/cache/table enforces the TTLs in [ttl-plan.md](ttl-plan.md).

---

## 2. Production Readiness Checklist & Go/No-Go Gates

| Domain | Production Requirement | Verification Gate |
| :--- | :--- | :--- |
| **Security** | All `SEC-C1`..`SEC-C10` and `H-01`..`H-10` in [adversarial-review.md](adversarial-review.md) closed | Red-team regression test suite passes 100%; external/peer pentest sign-off before GA |
| **IaC & GitOps** | AWS, GCP, and Azure generated modules pass `tofu validate`, `terraform validate`, `tflint`, `checkov`/`trivy`, `kubeconform`; Flux reconciles cleanly on fresh EKS & GKE | Real cluster spin-up + teardown in AWS & GCP sandbox accounts |
| **HA & Failover** | 2+ `makefast serve` replicas, 2+ `telemetry gateway` replicas, RDS/CloudSQL Multi-AZ Postgres, ClickHouse replicated storage | Kill 1 control-plane pod + trigger RDS failover during active PR job -> zero dropped jobs, `/readyz` recovers automatically |
| **Observability** | Makefast instruments itself (OTLP traces/metrics -> ClickHouse -> Perses) with SLO alerts on job queue latency, fork failure rate, webhook 5xx, ClickHouse spool depth, disk usage | Synthetic alert triggers CLI banner + Web Console + Slack + PWA push within `60s` |
| **Backup & DR** | Postgres automated daily snapshots + PITR (35d), WORM S3/GCS archive for signed DSSE receipts & audit logs (7y), RPO `<= 5m`, RTO `<= 30m` | Quarterly restore drill into isolated cluster |
| **Supply Chain** | Reproducible signed binaries (`darwin/arm64`, `linux/arm64`, `linux/x86_64`), real SHA-256 OCI digests in `catalogue.rs`, SBOM (Syft) + Grype/Trivy zero-critical gate | `cosign verify-blob` & `makefast stack --audit` pass on release artifacts |

---

## 3. Service Level Objectives (SLOs)

| Service / Workflow | Target SLO | Alert Threshold |
| :--- | :--- | :--- |
| Control Plane API & Webhook Ingest | `99.9%` availability, `p99 < 300ms` | Error rate `> 0.5%` for 5m or `p99 > 500ms` |
| Ephemeral Fork Provisioning (CoW / CSI) | `99.5%` success, `p95 < 15s` (local CoW) / `< 45s` (CSI cluster fork) | Failure rate `> 2%` over 15m |
| PR Proof Turnaround (`makefast prove`) | `p95 < 5m` end-to-end | Queue wait `> 2m` or dead-letter count `> 0` |
| Telemetry Gateway OTLP Ingest | `99.9%` accepted (`2xx`), zero silent drops | Spool depth `> 70%` or ClickHouse insert lag `> 30s` |
| Orphaned Resource Leakage | `0` expired forks/namespaces older than `TTL + 15m` | Any orphan detected by `makefast gc` reaper |

---

## 4. Operational Runbooks Required Before Launch
1. **Signing Key Compromise / Rotation:** Publish new `kid` to `TrustBundle`, switch active signing key in Secret Manager, mark compromised `kid` revoked with cutoff timestamp, roll `serve` and `worker` pods.
2. **Fork-Pool Disk Pressure:** Run `makefast gc --force-expired`, inspect `btrfs filesystem du` / `zfs list` / `kubectl get ns -l makefast.io/managed-by=makefast`, auto-scale node pool or pause low-priority PR jobs.
3. **ClickHouse / Postgres Outage:** Verify telemetry spool buffering (no gateway crashes), verify Postgres pool auto-reconnection via `/readyz`, drain dead-letter queue once recovered.

---

## 5. Concrete Playbook: Migrating `reassistant-publish` (Vercel -> AWS -> GCP) Using Makefast

### Empirical Baseline Already Collected (2026-12-07)
We ran the built `makefast` release binary non-destructively against `/Users/dimitrijedragasevic/Desktop/projects/realestate/reassistant-publish`:
- **Stack Detected:** Next.js `16.3.6` + React `19.2.7` + TypeScript + PostgreSQL (`pg` 8.21, **2 DBs**: `CMS_DATABASE_URL` + `AUTH_DATABASE_URL` for `better-auth`) + `@vercel/blob` photo storage + `xmllint-wasm` feed validator + Playwright E2E + `.github/workflows/ci.yml`.
- **Vercel Coupling Found:**
  1. `vercel.json`: Frankfurt region (`fra1`) + 2 cron routes (`/api/cron/incoming-sweep` every 30m, `/api/cron/photo-purge` daily at `03:15`).
  2. `@vercel/blob` (`BLOB_READ_WRITE_TOKEN`, `BLOB_INCOMING_READ_WRITE_TOKEN`, `BLOB_HOST`, `@vercel/blob/client` `put()` + `handleUpload` in `src/app/api/listings/[id]/photos/upload/route.ts` and `src/components/photos/uploadTransport.ts`).
  3. `next.config.ts`: `Content-Security-Policy-Report-Only` binds `BLOB_HOST` and `VERCEL_BLOB_API_ORIGIN`, and `outputFileTracingIncludes` bundles `xmllint-wasm` `.js`/`.wasm` + portal `.xsd` schemas. Needs `output: "standalone"` for lean Docker images.
- **Real `makefast sql-lint` Audit Across All 41 Migrations (`db/migrations/`):**
  - Found **61 lock-hazard findings**: **25 `MF-SQL-001` (High)** non-concurrent `CREATE INDEX`, **5 `MF-SQL-004` (Medium)**, and **31 `MF-SQL-005` (Medium)** missing `SET lock_timeout`. Historical applied migrations stay frozen; **all new migration PRs going forward will be gated by `makefast sql-lint` + `migration-gov`**.
- **Real `tofu validate` & `terraform validate`:** Generated AWS, GCP, and Azure IaC modules for `reassistant` passed `fmt -check` and live provider `init -backend=false && validate` (after fixing Azure `aks.tf` `network_data_plane = "cilium"` in `2a3ad74`).

### Step-by-Step Execution Plan

#### Phase A — Pre-Migration Portability Prep (in a `reassistant-publish` feature branch)
1. **Storage Abstraction (`@vercel/blob` -> S3/GCS):** Extract a thin `PhotoBlobAdapter` interface behind `src/lib/photos/storeContract.mjs`:
   - `vercel` driver (existing `@vercel/blob` — keeps current prod untouched during prep)
   - `s3` driver (presigned `PUT` + CloudFront/S3 URL for AWS; testable locally with `makefast aws-emulator`!)
   - `gcs` driver (GCS signed URLs or S3-compatible XML API HMAC for GCP)
   - Update `next.config.ts` CSP `img-src`/`connect-src` to allow configured `PHOTO_STORAGE_ORIGIN` instead of hardcoding `VERCEL_BLOB_API_ORIGIN`.
2. **Container & Local Compose:** Add `output: "standalone"` to `next.config.ts`, a multi-stage `Dockerfile` (Node 22 Alpine, preserving `data/portals/*/feed.xsd` and `xmllint-wasm`), and `compose.yaml` (`app` + `postgres:16-alpine` for CMS + Auth DBs).
3. **Makefast Onboarding:** Run `makefast init --cloud aws` (writes `makefast.toml` with `[[app.services]]` and `[[app.databases]]`, `mode = "ask"`).
4. **Baseline Corpus Capture:** Run `reassistant-publish` locally -> capture scrubbed HTTP corpus via `makefast record` across listing CRUD, portal feed XML (`/feeds/[portal]/[file]`), photo upload flow, and Better Auth sessions -> verify `makefast replay --runs 3` is `3/3` identical and `makefast fork create` boots an isolated copy with stand-ins.

#### Phase B — Deploy & Prove on AWS (`eu-central-1`, matching `fra1`)
1. Close the AWS P0 items from [adversarial-review.md](adversarial-review.md) (`REL-C1`, `REL-C2`, `REL-C3`, `SEC-C5`).
2. Run `makefast up --cloud aws --engine opentofu --project reassistant --region eu-central-1 --k8s --flux --open-pr`.
3. Add app-specific manifests under `k8s/`:
   - `Deployment` + `Service` + Envoy `HTTPRoute` (TLS via `cert-manager`) for `reassistant-publish`
   - 2 Kubernetes `CronJob`s replacing `vercel.json` crons (`/api/cron/incoming-sweep`, `/api/cron/photo-purge` with `CRON_SECRET` from AWS Secrets Manager)
   - RDS PostgreSQL 16 (or CloudNativePG) with `reassistant_publish` + `reassistant_auth` databases + S3 bucket + CloudFront for photos.
4. **Live AWS Verification Gate:**
   - Migrate DBs (`npm run db:migrate && npm run db:migrate:check`), run `reassistant`'s full Playwright suite against AWS staging.
   - Run `makefast fork create --cluster` on EKS -> verify real EBS CSI `VolumeSnapshot` clone, sealed egress `NetworkPolicy`, and stand-in capture.
   - Open a test PR in `reassistant-publish` -> verify live `makefast prove` Tri-Fork comment, 3-role AI Review Council, `sql-lint` gate, and signed DSSE receipt.
   - Verify OTLP spans from Next.js flow through `makefast telemetry gateway` -> ClickHouse -> Perses, and trigger/ack a synthetic alarm.
   - Run `makefast drift --cloud aws` and `makefast rollout focus-cost` against real AWS CUR FOCUS 1.2 export.

#### Phase C — Migrate AWS -> GCP (`europe-west3`, Frankfurt) & Cross-Cloud Proof
1. Close the GCP P0 items (`REL-C2`, `REL-C3`).
2. Run `makefast up --cloud gcp --engine opentofu --project reassistant --region europe-west3 --k8s --flux --open-pr`.
3. Provision GKE Dataplane V2 + Cloud SQL PostgreSQL 16 (or CNPG) + GCS bucket for photos (sync S3 -> GCS via Storage Transfer Service / `rclone`), deploy the identical `k8s/` app + `CronJob` manifests.
4. **Cross-Cloud Tri-Fork Cutover Gate:**
   - Record live production/staging traffic on **AWS** (`makefast record`).
   - Run `makefast prove --base-a https://<aws-a> --base-b https://<aws-b> --candidate https://<gcp-staging> --corpus aws-corpus.json` to prove zero status/JSON/XML-feed/SQL regressions and compare p50/p95/p99 latencies between AWS and GCP.
   - Run `makefast fork create --cluster` on GKE (PD CSI snapshot), `makefast drift --cloud gcp`, and GCP FOCUS 1.2 cost comparison vs. AWS.
5. **Zero-Downtime Cutover:** Shorten DNS TTL to `60s`, enable read-only maintenance window or logical replication (`pglogical` / DMS) from AWS PG -> GCP PG, sync final S3 -> GCS delta, flip DNS to GCP Envoy Gateway, monitor via Perses & `makefast alarm list` for 48h before decommissioning AWS.
