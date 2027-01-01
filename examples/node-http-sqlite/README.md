# Node.js HTTP + SQLite Starter (`node-http-sqlite`)

Zero-dependency Node.js (`>= 22.5`) HTTP API backed by built-in `node:sqlite`, with SQL migrations, `node --test` integration tests, and a ready-to-run [`forgeway.toml`](forgeway.toml) including `[verify]` and a SQL `[[invariants]]` rule.

## Run Locally

```bash
# 1. Run tests (no npm install required)
node --test

# 2. Start the API locally
PORT=3000 node src/server.mjs
curl -s http://127.0.0.1:3000/accounts

# 3. Verify with Forgeway (initialize a git repo first if copying this folder standalone)
forgeway --root . status
forgeway --root . verify --auto --migrations migrations
```

## What's Verified

- **SQL migration safety:** `migrations/001_init.sql` is checked automatically by Forgeway's DDL linter and lock prover (`forgeway sql-prove migrations`).
- **Post-state DB diffing (`[verify].post_state_db_diff = true`):** Captures and diffs post-workload SQLite table state across baseline and candidate forks.
- **Domain invariant (`[[invariants]]`):** Enforces `SELECT COUNT(*) = 0 FROM accounts WHERE balance_cents < 0` on every candidate database snapshot.
- **Opt-in deep proofs:** Run `forgeway --root . verify --explore --prove-races --mutate` to add stateful API fuzzing, concurrent double-spend race proving, and diff-scoped mutation testing.

See [docs/getting-started.md](../../docs/getting-started.md) for the complete walkthrough.
