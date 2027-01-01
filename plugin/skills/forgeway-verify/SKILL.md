---
name: forgeway-verify
description: >-
  Run pre-merge runtime verification and before-vs-after system telemetry X-ray
  on isolated copies of the app and database using Forgeway's MCP tools and
  native interactive report UI (Changes, Sandboxes, Traces). Activate before
  merging or opening a PR, after editing SQL migrations or hot backend/frontend
  routes, or whenever the user asks to verify changes, check regressions, manage
  sandboxes, or open the Forgeway report.
---

# Forgeway Pre-Merge Verification & Interactive Report Workflow

Forgeway tests your branch against the base branch on isolated copies of your app and database, compares before-vs-after runtime behavior and system telemetry (API latency, SQL queries, downstream calls, memory), and opens an interactive 3-tab report (**Changes**, **Sandboxes**, **Traces**) directly inside **Antigravity**, **Claude App**, and **Codex** via MCP Apps (`ui://forgeway/console.html`).

## Default 2-Tool Workflow (`forgeway mcp --ui-apps`)

By default, Forgeway exposes two focused tools to coding agents plus five interactive UI tools:

1. **Verify Current Changes (`verify_change`)**
   - Call `verify_change` with optional `base_ref`, `head_ref`, `focus` (`["sql", "races", "mutations", "ui", "telemetry"]`), and `scope` (`"auto"` | `"fast"` | `"deep"`).
   - `"auto"` (default) routes checks automatically from your git diff. `"fast"` runs a quick 1-round check with 0 warmup. `"deep"` enables stateful API property checks, concurrency race proving, and touched-line mutation testing.
   - Read the terse plain-English verdict summary (pass/fail, exact failure reasons, surviving `file:line` mutants, and before-vs-after system diff regressions), fix any reported issues, and re-run `verify_change` before merging.

2. **Manage Isolated Sandboxes (`sandbox`)**
   - Call `sandbox` with `action: "create"` (optional `name`, `source_dir`, `mask_pii`), `action: "list"`, or `action: "destroy"` (with `name`).
   - Workspace defaults (`source_dir: "."`, automatic backend selection, deterministic PII masking) are applied automatically.

## Verification Oracle Workflow (Optional 12-Tool Surface: `forgeway mcp --oracle-tools`)

When connected with `--oracle-tools`, you can also invoke the granular proof tools directly:

1. **Full Pre-Merge Branch Comparison (`compare_branch`)**
   - Call `compare_branch` (with optional `baseline_ref`, `candidate_ref`, `migrations_dir`, `explore_properties`, `prove_races`, `mutate_diff`, `browser_boundary_fuzz`) after implementing a feature, refactor, or bug fix.
   - Forgeway separates functional correctness checks from paired before-vs-after speed and telemetry measurement, signs an audit receipt, and opens the interactive **Changes** report in the host UI.
   - If `passed` is `false` or `verdict` is `"blocked_regression"`, inspect `failure_reasons`, fix the root cause, and re-run `compare_branch` before asking the user to merge.

2. **SQL & PostgreSQL Migration Lock Proving (`sql_prove`)**
   - Whenever adding or modifying SQL migrations (`ALTER TABLE`, `CREATE INDEX`, `ADD CONSTRAINT`), call `sql_prove` pointing `migrations_dir` at the migration folder or file (and `live_db` when a local SQLite or PostgreSQL DSN is available).

3. **Deep Property, Race & Touched-Line Mutation Checks (`verify_properties`, `verify_diff_mutations`)**
   - For stateful API endpoints, financial/inventory mutations, or tricky conditionals, enable `explore_properties: true` / `prove_races: true` inside `compare_branch` (or `verify_change` with `scope: "deep"`), or call standalone `verify_properties` with `target_url` plus `routes` or `openapi_path` (and `prove_races: true`, plus optional `candidate_db`/`base_a_db`/`baseline_url`) to catch parallel race anomalies and minimal counterexamples.
   - Call `verify_diff_mutations` to confirm tests catch semantic mutations on touched lines.

4. **Frontend Visual Diffs, Traffic Replay, Sandboxes & Receipts (`browser_prove`, `replay_traffic`, `fork_create`, `fork_destroy`, `receipt_verify`)**
   - After editing frontend routes or CSS, call `browser_prove` (`base_url`, `candidate_url`, optional `routes`) for deterministic headless Chrome visual and DOM diffs.
   - To run differential HTTP replay against recorded traffic, call `replay_traffic` (`corpus_path`, `base_a`, `base_b`, `candidate`).
   - Use `fork_create` and `fork_destroy` to spin up or tear down isolated sandboxes, and `receipt_verify` (`receipt`, `public_key_hex`) to verify signed proof receipts offline.

5. **Opening the Interactive Forgeway Report (`inspect_trace`, `fork_list`, `status_snapshot`)**
   - When the user asks to open the Forgeway report, inspect before-vs-after system telemetry and hot functions, or view active sandboxes, call `inspect_trace` (with `{}`), `fork_list`, or `status_snapshot` — do **not** ask the user to manually start `forgeway ui --token <tok>` (or `--insecure-no-auth` on localhost) unless they are in a terminal-only environment without MCP Apps UI support.
