---
name: makefast-verify
description: >-
  Verify code, database migrations, API routes, concurrency races, and latency
  regressions on isolated Copy-on-Write sandboxes using Makefast's MCP tools and
  native interactive MCP App UI (Changes, Sandboxes, Traces). Activate before
  merging or opening a PR, after editing SQL migrations or hot backend/frontend
  routes, or whenever the user asks to benchmark, prove, fork, or open the
  Makefast UI.
---

# Makefast Pre-Merge Verification & Native UI Workflow

Makefast runs real behavior and native-speed A/B checks on isolated, air-gapped Copy-on-Write forks of the app and database—and renders an interactive 3-tab verification UI (**Changes**, **Sandboxes**, **Traces**) directly inside **Antigravity**, **Claude App**, and **Codex** via MCP Apps (`ui://makefast/console.html`).

## Core Workflow

1. **Full Pre-Merge Branch Proof (`compare_branch`)**
   - Call `compare_branch` (with optional `baseline_ref`, `candidate_ref`, `migrations_dir`, `explore_properties`, `prove_races`, `mutate_diff`) after implementing a feature, refactor, or bug fix.
   - Makefast runs Plane 1 (deterministic correctness, post-state DB diff, invariants, SQL lock checks) separately from Plane 2 (paired `A-B-B-A` native-speed latency, memory, and CPU/SQL profiling), signs an Ed25519 proof receipt, and opens the interactive **Changes** report automatically in the host UI.
   - If `passed` is `false` or `verdict` is `"blocked_regression"`, inspect `failure_reasons`, fix the root cause, and re-run `compare_branch` before asking the user to merge.

2. **SQL & PostgreSQL Migration Lock Proving (`sql_prove`)**
   - Whenever adding or modifying SQL migrations (`ALTER TABLE`, `CREATE INDEX`, `ADD CONSTRAINT`), call `sql_prove` pointing `migrations_dir` at the migration folder or file (and `live_db` when a local SQLite or PostgreSQL DSN is available).

3. **Deep Property, Race & Diff-Mutation Proving (`verify_properties`, `verify_diff_mutations`)**
   - For stateful API endpoints, financial/inventory mutations, or tricky conditionals, call `verify_properties` (`prove_races: true`) to catch parallel race anomalies and shrunk minimal counterexamples, and `verify_diff_mutations` to verify tests actually kill mutations on touched lines.

4. **Opening the Interactive Makefast Console (`inspect_trace`, `fork_list`, `status_snapshot`)**
   - When the user asks to open the Makefast dashboard, view traces/hot functions, or inspect running Copy-on-Write sandboxes, call `inspect_trace` (with `{}`) or `fork_list` — do **not** ask the user to manually start `makefast ui` on a local port unless they are in a terminal-only environment without MCP Apps UI support.
