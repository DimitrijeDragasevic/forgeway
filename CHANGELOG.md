# Changelog

All notable changes to Makefast are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [1.0.0] - 2026-12-22

### Added
- **Split-Plane PR Verification (`makefast compare` / `check`):** Runs deterministic behavior and mathematical/empirical proofs (sandboxed tests, SQL/PostgreSQL `pg_locks` migration lock proofs, HTTP traffic replay, post-state SQLite/PostgreSQL multiset & foreign-key diffing, fail-closed SQL/CEL/Wasm `[[invariants]]`, optional `--explore` choice-sequence API exploration with Bentley–Yao shortlex shrinking, `--prove-races` Adya DSG concurrency race proving, deterministic headless Chrome visual diffs & `--browser-fuzz` DOM boundary fuzzing, `--mutate` parallel CoW diff-scoped mutation testing, and `[[verify.suites]]` external prover attestations) separately from native-speed paired `A-B-B-A` statistical profiling (Hodges–Lehmann shift, Bootstrap CI, and Wald's SPRT), producing a unified verdict (`ship_ready`, `review_perf`, `blocked_regression`), a **Why This PR Failed** Markdown report, and an offline-verifiable Ed25519 DSSE receipt.
- **Copy-on-Write Sandbox & Database Forking (`makefast fork`):** Instant CoW forks on APFS (macOS) and Btrfs/ZFS/XFS (Linux), PK/FK-preserving PII masking, sealed egress networking (`HTTP 599` on unrecorded calls), 1% relational PostgreSQL subsetting (`fork subset`), and least-privilege AWS Aurora Fast Clones (`fork aurora-clone`).
- **Verification Oracle MCP Server (`makefast mcp`):** 12 focused stdio verification tools by default for Claude Code, Cursor, and Codex (`fork_create`, `fork_list`, `fork_destroy`, `compare_branch`, `sql_prove`, `replay_traffic`, `browser_prove`, `inspect_trace`, `verify_properties`, `verify_diff_mutations`, `receipt_verify`, `status_snapshot`), with `--platform-tools` exposing all 25 enterprise ops tools, workspace path confinement, and signed Ed25519 audit logging.
- **OpenTelemetry `gen_ai.*` Budget Gating:** Captures live OTLP spans across forked baseline and candidate runs to enforce LLM cost, token, guardrail, and handoff regression budgets with zero third-party API keys in Makefast.
- **Embedded Offline 3-Tab Web Dashboard (`makefast ui`):** Air-gapped React/Vite dashboard bundled directly into the single binary (**Changes**, **Sandboxes**, **Traces**), fail-closed auth (`--token` or local-only `--insecure-no-auth`), SSE updates, and CSRF origin checks.
- **Environment Preflight (`makefast doctor`):** Read-only host check reporting OS, hardware, CoW filesystem support, sandbox readiness (`sandbox-exec` / `bubblewrap` + Ubuntu AppArmor check), network isolation tools, PostgreSQL, OpenTofu/Terraform, and headless Chrome availability.
- **GitHub Actions Integration & Release Installer:** Composite [`action.yml`](action.yml) with automatic binary resolution, SHA-256 verified [`scripts/install.sh`](scripts/install.sh), and cross-platform Linux/macOS release packaging.
- **Enterprise & Platform Operations (`makefast platform`):** Control-plane server (`serve`), outbound-TLS workers (`worker`), OpenTofu/Terraform plans & cloud provisioning/drift detection (`plan`, `up`, `drift`), local 9-service AWS emulator (`aws-emulator`), OTLP telemetry/PromQL/alarms, incident replay, canary/$O(\log N)$ pairwise-bisecting merge-queue rollouts, Wasm policy checks, and local GitHub Actions workflow execution (`run-workflow`).
- **12-Stage Real-Software Self-Test Harness (`harness/`):** End-to-end verification across real git repos, PostgreSQL, CoW filesystems, bubblewrap, headless Chrome, K3s, OpenTofu, and Terraform.
