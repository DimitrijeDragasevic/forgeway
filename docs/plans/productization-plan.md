# Makefast Productization Plan (Revised: Split-Plane Dual-Engine Architecture)

Status: approved blueprint (revised after adversarial red-team of deterministic hypervisor feasibility, codebase reality, and 2026 market shifts).
Replaces the earlier Milestone 2 custom-kernel/Chromium-fork approach with a **Split-Plane Twin Architecture** and **Compounding Dual-Engine Rollout**.

---

## 1. Product Thesis & Core Moat

> **Get the infra -> boot a base working app -> fork it with the new feature -> run tests & compare -> improve with empirical measurements behind every change.**

Our defensible moat is **not** competing as a generic coding agent, and **not** spending 18–24 months building an Antithesis-style deterministic hypervisor or a Chromium C++ fork. Our moat is the **Dual-Plane Empirical Proof Oracle**:

1. **Get the infra:** Discover a real AWS environment (read-only credentials and/or repo IaC/Compose) and materialize an isolated, **masked-by-default** local twin (topology, DB schema, PII-masked Postgres/S3 subset, orchestrated high-fidelity AWS local emulator, stubbed secrets, network-sealed egress).
2. **Have a base working app:** Boot and verify the baseline application locally against that cloned environment in seconds.
3. **Fork it with the new feature:** Copy-on-Write fork the live baseline (compute + database + state) and apply the feature branch.
4. **Run tests then compare (Split-Plane Proof):**
   - **Plane 1 — Functional, Data & Visual Correctness:** Sequential exact replay (`100/100`), 16-client concurrent semantic & multiset DB equivalence, live PostgreSQL `pg_locks`/`EXPLAIN` migration safety proof, and pixel-identical visual/animation regression diffs via stock `chrome-headless-shell --deterministic-mode`.
   - **Plane 2 — Unperturbed Multi-Core Performance & Honest Cost Proof:** Interleaved `A-B-B-A` paired trials on real multi-core execution (zero `ptrace`/`-icount`/virtual-clock distortion), real process RSS/CPU/SQL instrumentation, and transparent live AWS Pricing API / FOCUS 1.2 cost deltas with bootstrapped confidence intervals.
   - Both planes emit one cryptographically signed **Ed25519 DSSE (`in-toto` v1) proof receipt** rendered in the Web Console, GitHub PR comment, and MCP responses.
5. **Improve with empirical measurements behind every change:** Developers, external AI coding agents over MCP (Claude Code, Cursor, Codex, Devin), and Makefast's built-in BYOK `improve` loop iterate against the same unfakeable proof oracle—keeping only empirically proven wins.

---

## 2. Why Split-Plane (Resolving the Determinism-vs-Benchmark Paradox)

Our empirical measurements in `measurements/` proved that forcing functional determinism and performance benchmarking into the same 1-vCPU / virtual-clock execution destroys the performance signal:
- Request serialization (`c=1`) collapses Go 16-client throughput by **-91%** and inflates p99 by **+512%**.
- Syscall trapping (`runsc`/ptrace) cuts throughput by **-63%**; QEMU TCG `-icount` is **15x–100x slower** and not cycle-accurate.
- Even CoW storage itself alters raw write TPS by **-22% to -39%** (which paired `A-B-B-A` trials on identical CoW topology cancel out).
- Meanwhile, `measurements/real-app` Stage D and `measurements/browser-animation` already proved **stock `chrome-headless-shell --deterministic-mode`** (with CDP virtual time + `base`-anchored `HeadlessExperimental.beginFrame` + init-script RNG) achieves **100/100/1** on real Next.js pages and CSS `@keyframes` across 100 separate browser processes—eliminating the need for a 2–3 FTE Chromium C++ fork in Phase 1.

```text
                      Split-Plane Twin Architecture
        ┌──────────────────────────┴──────────────────────────┐
        ▼                                                     ▼
 Plane 1: Functional, Data & Visual            Plane 2: Unperturbed Multi-Core
 Correctness Proof                             Performance & Honest Cost Proof
 ┌──────────────────────────────────┐          ┌──────────────────────────────────┐
 │ - Btrfs/ZFS/XFS/APFS CoW DB fork │          │ - Interleaved A-B-B-A trials     │
 │ - Real Postgres PII masking      │          │ - Real multi-vCPU (no ptrace,    │
 │ - Wrapped AWS local emulator     │          │   no -icount, no virtual clock)  │
 │   (AWS Official / Floci /        │          │ - Real RSS, CPU, pg_stat_stmt    │
 │   LocalEmu + CoW snapshot layer) │          │ - Bootstrapped 95% CIs           │
 │ - Binary-safe HTTPS/H2 replay    │          │ - Honest AWS Pricing API +       │
 │ - 100/100 c=1 + 16c multiset DB  │          │   FOCUS 1.2 (zero rigged floors) │
 │ - Live Postgres pg_locks prover  │          └────────────────┬─────────────────┘
 │ - Stock chrome-headless-shell    │                           │
 │   --deterministic-mode (100/100) │                           │
 └────────────────┬─────────────────┘                           │
                  └──────────────────────┬──────────────────────┘
                                         ▼
                     Signed Ed25519 DSSE Proof Receipt
                   (Web Console · GitHub PR Gate · MCP)
```

---

## 3. AWS Emulator Strategy: Orchestrate & Snapshot, Don't Hand-Roll 130 APIs

Following LocalStack's March 2026 token-wall shift, AWS released its own Official AWS Local Emulator alongside MIT-licensed **Floci** and **LocalEmu** (130+ services, zero accounts/tokens). Rather than spending months manually re-implementing DynamoDB `Query`/GSI/PartiQL, S3 multipart/virtual-host/CORS, Lambda runtimes, and IAM evaluation across 130 services:
- **Orchestrate high-fidelity emulators** (AWS Official Local Emulator / Floci / LocalEmu) behind our CoW-snapshot, deterministic-seeding, and network-seal boundary for full AWS SDK v3 / `boto3` compatibility.
- Retain our built-in Rust lightweight emulator strictly as a zero-dependency offline fallback for minimal unit/air-gapped tests (clearly documenting its supported subset).

---

## 4. Compounding Dual-Engine Go-To-Market (Option 6)

### Open-Core Licensing
- **Apache-2.0 (free forever):** Local CLI, Split-Plane verification engine, single-node embedded Noir & Gold Web Console, MCP server, and GitHub Action.
- **Paid (Phase 2):**
  - **Hosted Cloud:** Managed control plane, hosted AWS Linux proof workers, team proof history, GitHub App, PR auto-merge policy gates, Slack approvals, usage/seat billing.
  - **Sovereign / Air-Gapped Enterprise (Self-Hosted):** Single-binary air-gapped OCI bundle leveraging the already-built `mf-control` (OIDC/JWKS + Postgres), `mf-worker` (dial-out TLS 1.3 VPC agent), `mf-drift` (WASI policy + OCI registry), `mf-runner` (REAPI/SLSA), `mf-telemetry` (OTLP/ClickHouse/PromQL), and embedded zero-CDN PWA (`$150k+` ACV regulated deployments).

### Phased Launch Sequence
1. **Wedge 1 (Weeks 1–4 — Honest PR Perf/Cost Lab + AWS Serverless Escape):**
   - Package the already-polished Feature Profile Lab, Feature Portfolio, and AWS Cloud & Edge views with **honest, unrigged AWS vs. Vercel/PaaS math**, real RSS/CPU/SQL measurement, and OpenTofu AWS serverless stack generation. Zero EMC/Meticulous patent surface; fastest bottom-up developer adoption.
2. **Wedge 2 (Months 2–3 — AI Coding Agent Verification Oracle):**
   - Ship the curated 5-step hero CLI (`init`, `clone`/`base`, `fork`, `compare`, `improve`, `ui`, `mcp`) + GitHub Action PR proof gate targeting Claude Code / Cursor / Codex / Devin fleets. Differentiates vs. Signadot+Neon / mirrord via unfakeable dual-plane proof (Tri-Fork + PG `pg_locks` migration safety + Twin-Fork visual diff + perf/cost delta + signed DSSE receipt).
3. **Expansion (Months 4–6 — Full Masked AWS CoW Twins & Flagship Launch Kit):**
   - Complete live AWS discovery (RDS, ECS, DynamoDB, S3, SQS, Secrets/SSM, CloudFront), wrapped emulator seeding, signed `cargo-dist` + Homebrew releases, public docs site, landing page, and hosted read-only interactive Noir & Gold Web Console demo.
4. **Phase 2 (Post-Launch — Hosted Cloud & Sovereign Air-Gapped Enterprise):**
   - Multi-tenant Hosted Cloud + Sovereign Air-Gapped Enterprise distribution (gated on formal Class 9/42 trademark + patent review).
5. **Phase 3 (Optional Enterprise R&D):**
   - Strict deterministic microVM hypervisor / Chromium patch queue *only if* paying mission-critical customers prove willingness to pay beyond Split-Plane correctness.

---

## 5. Brand & Legal Posture (Selected Brand: **Warpgrid**)

- **Selected brand & theme:** **Warpgrid** (`warpgrid` CLI, `warpgrid.toml`, `.warpgrid/`, `wg-*` crates) with a futuristic Protoss-inspired **Gilded Void & Psionic Cyan** visual identity (`#050506` obsidian, `#f5c518` gilded alloy, `#00e5ff` psionic plasma cyan, `#a855f7` void violet, chamfered bevel geometry). Avoids `Warpgate` (collides with `warp-tech/warpgate` Rust bastion) and literal Blizzard/StarCraft IP.
- **Hold the 201k-LOC repo-wide rename** until Milestone B/C validates the core workflow and legal/trademark clearance confirms `Warpgrid` across Class 9/42.
- **Early legal review before scaling traffic-replay marketing:** Screen **US 11,379,559** (EMC — traffic replay against cloned app), **US 12,287,728** (Meticulous — deterministic browser session replay), Terraform external-binary BSL compliance, and Class 9/42 trademark clearance.

---

## 6. Phase 1 Ship Gate (Honest, Falsifiable, Shippable)

All 4 real-world targets (**Next.js/Node + Postgres + S3**, **FastAPI + RDS + SQS + DynamoDB**, **Go API + CloudFront**, and **self-hosting self-test**) must pass inside `harness/`:

1. **Sequential Replay Determinism:** `100/100` exact replays (`0` unexplained response or DB state diffs) on single-client / per-tenant flows against a fresh masked CoW Postgres fork (HTTPS + binary-safe).
2. **Concurrent Load Equivalence (`16` clients):** `100/100` runs with `0` unhandled errors, `0` unexplained canonical response diffs, `100%` multiset DB table-state equivalence, and real PostgreSQL `pg_locks` / `EXPLAIN` migration safety proof.
3. **Browser Visual & Animation Determinism:** `100/100` pixel-identical screenshots + DOM across separate stock `chrome-headless-shell --deterministic-mode` processes (including CSS `@keyframes`, `0` SPA stalls).
4. **Unperturbed Multi-Core Performance & Honest Cost Proof:** Interleaved `A-B-B-A` paired trials with `<5%` noise floor, real RSS/CPU/SQL instrumentation, honest live AWS pricing (zero artificial price floors), verified zero-raw-PII in Postgres/S3 forks, zero escaped egress packets, and **local `compare` completing in `<60 s` on Apple Silicon macOS**.

---

## 7. Immediate Execution Milestones

### Milestone A — Credibility & Correctness Hardening (Completed)
1. **Honest Profiler & Cost Engine (`mf-telemetry/src/profiler.rs`, `mf-cli/src/profile_cmd.rs`):**
   - Remove the rigged Vercel price floor (`monthly_total_usd * 1.25 + 5.0`) so AWS vs. Vercel comparisons reflect pure, verifiable published pricing (even when Vercel is cheaper at low traffic).
   - Fix macOS `sandbox-run` to honestly report `enforced: false` when only language-runtime env vars are set without OS cgroups/VM limits.
   - Replace hardcoded `peak_rss_mb: 0.0` and mislabeled Little's-Law CPU estimates with honest process telemetry and clear concurrency vs. CPU metrics.
2. **Real PostgreSQL PII Masking (`mf-fork`, `mf-cli/src/fork_cmd.rs`, `harness/stages/s2.sh`):**
   - Implement PK/FK-preserving `ShadowMasker` masking directly against forked PostgreSQL databases (never mutating raw binary `PGDATA` pages; masking cleanly via SQL over the fork's isolated local socket/port with post-mask verification).
   - Prove masked PostgreSQL forks in `crates/mf-fork/tests/` and `harness/stages/s2.sh`.
3. **Production-Grade Replay & Postgres Lock Prover (`mf-replay`):**
   - Make recording, stubbing, and Tri-Fork replay **binary-safe** (preserve exact raw bytes without `String::from_utf8_lossy` corruption on gzip/protobuf/images while retaining UTF-8 previews for JSON/text).
   - Support **HTTPS/TLS** upstreams and `CONNECT` tunneling in `mf-replay` (`http_client.rs`, `stub_server.rs`).
   - Add real **PostgreSQL migration lock & `EXPLAIN` prover** (`pg_locks` / `ACCESS EXCLUSIVE` / `lock_timeout` verification) alongside SQLite.
4. **Harness Integrity:** Raise `harness/proven` to `12` and eliminate fake stubs as real capabilities land.

### Milestone B — Curated Hero CLI, Split-Plane Wiring & Console Re-Centering (In Progress — Core Landed)
- **Done:** Unified Split-Plane `makefast compare` (alias `check`) combining Plane 1 (sandboxed tests, SQL lint + live SQLite/PostgreSQL `pg_locks` migration proof, optional Tri-Fork replay & Chrome visual diff) and Plane 2 (A/B latency, RSS, SQL & CPU traces) into one verdict, one **Why This PR Failed** report, and one verified Ed25519 DSSE receipt (`crates/mf-cli/src/compare_engine.rs`, `compare_cmd.rs`).
- **Done:** Wired live PostgreSQL `pg_locks` migration proving into both `makefast compare` and `makefast prove --live-db postgres://...`.
- **Done:** Re-centered the local Web Console into 3 crisp tabs (**Changes**, **Sandboxes**, **Traces**) with zero API-key setup and inline **Why this PR failed** + code/sandbox inspection.
- **Done:** Upgraded `makefast mcp` to default to the **10-tool Verification Oracle** (`fork_*`, `compare_branch`, `sql_prove`, `replay_traffic`, `browser_prove`, `inspect_trace`, `receipt_verify`, `status_snapshot`), with `--platform-tools` exposing all 23 tools, and quarantined enterprise operations under `makefast platform <subcommand>` (covered by 4 new MBT suites + harness `S7`).
- **Remaining:** Wrap high-fidelity AWS local emulator (AWS Official / Floci / LocalEmu) behind our CoW-snapshot & seeding orchestrator and expand AWS live discovery to RDS, ECS, DynamoDB, Secrets/SSM, KMS, EventBridge, and ALB; finish `mf-browser` SPA settling enhancements.

### Milestone C — Real-World AWS Proving Gate (4 Targets)
- Prove Next.js+Postgres+S3, FastAPI+RDS+SQS+DynamoDB, Go+CloudFront, and self-hosting end-to-end in `harness/`.

### Milestone D — Final Brand Lock, Packaging & Flagship Launch Kit
- Execute single clean brand rename (once domain/trademark is locked), `cargo-dist` signed releases, Homebrew tap, GitHub Action, docs site, landing page, and hosted read-only interactive Noir & Gold Web Console demo.
