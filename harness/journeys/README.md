# Exhaustive Multi-User Journey Matrix, Fuzzing & FizzBuzz Ship Gate

This suite verifies Forgeway the way real users install and operate it across **every user-facing surface**—CLI, Platform subcommands, all 25 MCP tools (12-tool Verification Oracle default + 13 enterprise `--platform-tools`), all `fw-ui` & `fw-control` HTTP/SSE/CSRF/auth routes, every Web Console UI interactive control, 4-viewport real Headless Chrome CDP, live PostgreSQL 17, OTLP telemetry/PromQL/alarms, local AWS emulator, polyglot FizzBuzz apps, and multi-layer fuzzing.

## Running

```bash
# Default exhaustive combinatorial matrix (3,600+ Rust sub-tests + 900+ UI DOM interactions + 4-viewport Chrome CDP)
bash harness/run-journeys.sh --matrix

# Fast core gate (J01..J10 + FUZZ01..FUZZ04)
bash harness/run-journeys.sh --quick

# Complete release ship gate (adds Split-Plane E2E/MBT, Live Chrome Console E2E, and entire UI Vitest suite)
bash harness/run-journeys.sh --full --out-dir /tmp/forgeway-ship-gate

# Compare against a prior baseline scorecard
bash harness/run-journeys.sh --matrix --baseline /tmp/prev/matrix-report.json --out-dir /tmp/curr
```

## Suites & Coverage Matrix

### 1. Core Clean-Room Real-Install Matrix (`user_journey_matrix_e2e.rs`, `J01`–`J10`)
- `J01` Solo Dev clean install + Python FizzBuzz + SQLite + Ed25519 receipt tamper control
- `J02` Polyglot Dev (Python + Node.js ESM `.test.mjs` + Go FizzBuzz) + CoW Fork `ShadowMasker` PII verification
- `J03` AI Coding Agent MCP Oracle (stdio 12-tool + HTTP Bearer auth `401`/`200` + `--platform-tools`)
- `J04` Live Chrome Console CDP (Changes/Sandboxes/Traces, `0` JS/fetch errors, PNG screenshot, CLI == UI parity, `403` CSRF)
- `J05` Real HTTP Record (JWT header scrub) + Replay + Tri-Fork `prove` + Chrome `browser-prove` (`0`px vs CSS shift)
- `J06` Live Ephemeral PostgreSQL 17 (`pg_ctl`): `pg_locks` safe vs `DO $$` lock proof + 10% FK-preserving `fork subset`
- `J07` Full Observability Layer: OTLP `/v1/traces` nested HTTP→SQL spans, Perses, SLO alarm fire/ack/resolve, AWS S3 emulator, Ed25519 audit/changelog verify
- `J08` Optimization Layer: `profile hardware`, A/B `profile compare` (+45ms catch + sizing), `ci init`/`optimize`, canary `Promote`/`Rollback`, flaky quarantine, merge queue, `tui --once`
- `J09` 4-User Concurrent Fleet (CLI + MCP + Web API + Adversarial path-traversal & prompt-injection quarantine)
- `J10` Degraded Host Resilience (empty dir, corrupt TOML, restricted `PATH`, restart SQLite persistence)

### 2. Exhaustive Combinatorial CLI & Platform Matrix (`journey_matrix_cli_platform_100.rs`, `J011`–`J020`, 1,200+ sub-tests)
- `J011` `init` matrix: 4 clouds × 3 approval modes × 3 IaC engines × `--ci` + duplicate no-force refusals (`108` sub-tests)
- `J012` `sql-lint` & `migration-gov`: 40 safe + 50 hazardous DDL + 20 `pgroll`/`gh-ost` plans + 10 CLI runs (`120` sub-tests)
- `J013` `fork` & `ShadowMasker`: 100 PII/secret salt-determinism cases + 10 traversal refusals + 10 fork lifecycles (`120` sub-tests)
- `J014` `prove` Gate & Ed25519 DSSE: 96 mode×risk×signal×approver combinations + wrong-key `Ok(false)` + 24 tamper controls (`120` sub-tests)
- `J015` `platform rollout`: 45 canary SLO cells + 30 TIA + 30 flaky SQLite transitions + 30 merge-queue bisections + 25 `flagd` evals (`160` sub-tests)
- `J016` Multi-Cloud & Policy: 40 CEL policies + 30 AWS/GCP/Azure drift imports + 18 `up` IaC + 12 `autoscale` + 20 `stack --audit` (`120` sub-tests)
- `J017` `platform telemetry` PromQL: 70 valid PromQL queries + 50 malformed PromQL negative tests (`120` sub-tests)
- `J018` Live Local AWS Emulator: 100 live S3 bucket/object ops + 5 STS + 5 SQS (`110` sub-tests)
- `J019` Security, TUI & Parity: 40 prompt-injection quarantines + 25 TUI tab×size renders + 20 `sandbox-run` presets + 15 `browser-config` + 20 `platform` alias parity checks (`120` sub-tests)
- `J020` CI & Split-Plane Compare: 40 `ci init` + 30 `ci optimize` + 30 `compare`/`check`/`profile` runs (`100` sub-tests)

### 3. Exhaustive MCP (All 25 Tools) & HTTP/Control-Plane Matrix (`journey_matrix_mcp_api_100.rs`, `J041`–`J045`, 590+ live calls)
- `J041` 12-Tool Oracle MCP HTTP: all 13 enterprise tools blocked, CSRF/auth/405 guards, batch sizes 1..10 & >32 cap, 80+ live oracle calls (`115+` sub-tests)
- `J042` 25-Tool Full Platform MCP (`--platform-tools`): 130+ live parameterized calls across every enterprise & oracle tool (`131+` sub-tests)
- `J043` All 26 `fw-ui` HTTP/SSE/Action routes × no-auth `401` / bad-origin `403` / wrong-port `403` / `415` / `400` / `405` / `200` (`116` sub-tests)
- `J044` `fw-control` Control Plane: 15 valid GitHub HMAC webhooks + 15 invalid HMAC `401` + 45 job claim/complete/409-conflict transitions + 24 APIs + real `worker --once` (`110` sub-tests)
- `J045` MCP Stdio Pipe Stress: 40 valid + 20 notifications + 60 malformed/traversal error frames + liveness probe (`121` sub-tests)

### 4. Exhaustive Web Console UI & 4-Viewport Chrome CDP Matrix (`ExhaustiveUserJourneysMatrix.test.tsx` + `journey_matrix_chrome_100.rs`, `J071`–`J077`, 1,000+ interactions)
- `J071`–`J076` Vitest exhaustive DOM matrix: Topbar/Settings/Theme/Token, Command Palette keyboard nav, FeatureProfileView multi-profile/sub-tabs/routes/sizing/charts/RunCheck, ForksView filters/SVG graph/drawers/Destroy Confirm+Cancel, ProofRunsView trace waterfall/protocol filters/stepper/runs, Empty states + 10-seed × 40-step (400-transition) stateful UI interaction fuzzer (`900+` interactions)
- `J077` Real Headless Google Chrome CDP across Desktop (`1728×1117`), Laptop (`1280×800`), Tablet (`768×1024`), and Mobile (`390×844`) viewports (`108` live browser interactions, decoded PNGs, `0` JS/network errors)

### 5. Exhaustive FizzBuzz & Multi-Layer Fuzzing Matrix (`journey_fuzz_and_fizzbuzz_tests.rs` + `journey_matrix_fizzbuzz_fuzz_100.rs`, `FUZZ01`–`FUZZ04` & `J101`–`J104`, 1,350+ sub-tests)
- `FUZZ01`–`FUZZ04` Algebraic FizzBuzz `proptest`, live HTTP differential + mutation kill, stateful CLI+MCP `WorldModel` shrinker, adversarial SQL/JSON-RPC/PromQL fuzzer
- `J101` 360 live FizzBuzz HTTP differential sub-journeys (16 concurrent clients, 100 sliding ranges, 100 batches, 30 malformed payloads)
- `J102` 600-case multi-layer grammar/security fuzzer (150 SQL DDL + 150 PromQL + 150 PII/Quarantine + 150 CEL policy)
- `J103` 105-step deep stateful CLI `WorldModel` fuzzer
- `J104` 100 adversarial TOML config & CLI argument parser fuzz runs (0 panics)
