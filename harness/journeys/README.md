# Multi-User Journey Matrix, Fuzzing & FizzBuzz Ship Gate

This suite verifies Makefast the way real users install and operate it—not just isolated unit calls.
Every journey installs the compiled `makefast` binary into a clean-room `$HOME/.local/bin/makefast` under `env_clear()`, runs against real applications, databases, headless Chrome, MCP clients, and telemetry servers, and asserts invariants across **Observability**, **Evaluation**, and **Optimization** layers.

## Running

```bash
# Quick gate: Multi-User Journey Matrix (J01..J10) + Fuzzing & FizzBuzz (FUZZ01..FUZZ04)
bash harness/run-journeys.sh --quick

# Full release gate: adds Split-Plane E2E/MBT, Live Chrome Console E2E, and UI Vitest MBT
bash harness/run-journeys.sh --full

# Compare against a prior baseline report and save JSON + Markdown scorecards
bash harness/run-journeys.sh --full --baseline /path/to/prev/matrix-report.json --out-dir /tmp/mf-matrix
```

## Coverage Matrix

| Suite / Cell | Persona | Stack | Surfaces & Layers Verified |
| :--- | :--- | :--- | :--- |
| `J01` | Solo Developer | Python FizzBuzz + SQLite | Clean-room install, `--version`, `--help`, `init`, `compare` (faulted FizzBuzz-15 + locking SQL -> exit 2 + Markdown PR report + Ed25519 receipt verify & 1-byte tamper negative control -> fixed -> pass) |
| `J02` | Polyglot Developer | Python + Node.js + Go FizzBuzz | Cross-language detection & regression catching + CoW `fork create/list/destroy` + `ShadowMasker` zero-PII/secret verification |
| `J03` | AI Coding Agent | Python FizzBuzz | `makefast mcp` default 10-tool oracle stdio + `--platform-tools` 23-tool HTTP + Bearer auth `401`/`200` & fail-closed checks |
| `J04` | Web Console User | Python FizzBuzz | Fail-closed `makefast ui` auth, `--token` 401 + cross-origin 403 CSRF, real headless Chrome CDP across Changes/Sandboxes/Traces, 0 JS/fetch errors, PNG screenshot, CLI == UI snapshot parity |
| `J05` | QA / Release Engineer | Python FizzBuzz HTTP + HTML | `makefast record` (Authorization header scrubbed), `replay`, Tri-Fork `prove` (clean passes, FizzBuzz-15 diff caught), `platform browser-prove` (0px identical vs >100px CSS shift caught) |
| `J06` | Database Engineer | Live PostgreSQL (`pg_ctl`) + FizzBuzz | Real `pg_locks` live migration proof (safe additive vs unsafe `DO $$` lock), 10% FK-preserving PII-masked `makefast fork subset` |
| `J07` | Platform / SRE | OTLP + Alarms + Local AWS | OTLP `/v1/traces` nested HTTP+SQL spans, Perses generation, SLO alarm fire/ack/resolve on 30% 5xx spike, AWS S3 emulator, Ed25519 audit & changelog verify |
| `J08` | Optimization Engineer | Python FizzBuzz + CI + Rollout | `profile hardware`, A/B `profile compare` (+45ms latency catch + sizing recommendations), `platform ci init`/`optimize`, canary `Promote`/`Rollback`, flaky quarantine, merge queue, headless `tui --once` |
| `J09` | 4-User Concurrent Fleet + Attacker | Python FizzBuzz | Parallel CLI + MCP + Web UI API + Adversarial actor (path-traversal fork IDs blocked, prompt-injection & PII quarantine verified, 0 SQLite lock errors) |
| `J10` | Degraded Host User | Minimal / Restricted `PATH` | Empty dir, corrupted `makefast.toml`, missing files, restricted `/usr/bin:/bin` PATH, SQLite state persistence across restarts |
| `FUZZ01` | Property Fuzzer | Canonical FizzBuzz | 128 `proptest` algebraic FizzBuzz invariants |
| `FUZZ02` | Differential + Mutation Fuzzer | Live Python FizzBuzz HTTP | 40 single + 40 batch randomized HTTP differential tests, malformed input 4xx guards, 100% mutation kill (`MissingFizzBuzz15`, `SwappedFizzAndBuzz`, `OffByOne`) |
| `FUZZ03` | Stateful Journey MBT Fuzzer | Python FizzBuzz + SQLite | Randomized multi-step sequences (`proptest` + shrinker) across CLI + MCP vs in-memory Reference `WorldModel` |
| `FUZZ04` | Adversarial Protocol Fuzzer | CLI + MCP + SQL + PromQL | 32 fuzzed SQL strings, malformed JSON-RPC 2.0 frames + recovery probe, path-traversal MCP params, malformed PromQL — 0 panics |
