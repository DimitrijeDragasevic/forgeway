# Rust Axum + PostgreSQL Starter (`rust-axum-postgres`)

Minimal standalone Rust `axum` HTTP service paired with PostgreSQL migrations, `docker-compose.yml`, unit tests, and a ready-to-run [`forgeway.toml`](forgeway.toml).

> Note: This template declares its own `[workspace]` table in [`Cargo.toml`](Cargo.toml) so it remains completely standalone when copied out of the Forgeway repository.

## Run Locally

```bash
# 1. Run Rust unit tests
cargo test

# 2. Start Postgres + API with Docker Compose (optional)
docker compose up --build

# 3. Validate with Forgeway
forgeway --root . status
forgeway --root . sql-prove migrations
forgeway --root . verify --auto \
  --migrations migrations \
  --live-db postgres://postgres:postgres@127.0.0.1:5432/catalog
```

## What's Configured

- **`[[app.services]]` & `[[app.databases]]`:** Declares `api` (`Dockerfile` + `docker-compose.yml`) and `postgres` (`postgres:16-alpine`) using Forgeway's unified `[app]` schema.
- **SQL migration proving:** Checks `migrations/001_init.sql` statically and against live PostgreSQL `pg_locks` (`max_lock_ms = 250`).
- **Declarative invariant (`[[invariants]]`):** Enforces `SELECT COUNT(*) = 0 FROM items WHERE price_cents <= 0`.

See [docs/getting-started.md](../../docs/getting-started.md) for the complete walkthrough.
