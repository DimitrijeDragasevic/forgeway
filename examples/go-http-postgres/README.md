# Go `net/http` + PostgreSQL Starter (`go-http-postgres`)

Minimal zero-dependency Go `net/http` orders API paired with PostgreSQL migrations, `docker-compose.yml`, `go test` verification, and a preconfigured [`forgeway.toml`](forgeway.toml).

## Run Locally

```bash
# 1. Run unit tests (no external modules required)
go test ./...

# 2. Start Postgres + API with Docker Compose (optional)
docker compose up --build

# 3. Validate with Forgeway (lint migrations & run live pg_locks proof against Postgres)
forgeway --root . status
forgeway --root . sql-prove migrations
forgeway --root . verify --auto \
  --migrations migrations \
  --live-db postgres://postgres:postgres@127.0.0.1:5432/orders
```

## What's Configured

- **`[[app.services]]` & `[[app.databases]]`:** Declares `api` (`Dockerfile` + `docker-compose.yml`) and `postgres` (`postgres:16-alpine`) using Forgeway's unified `[app]` schema.
- **SQL migration proving:** Checks `migrations/001_init.sql` statically and against live PostgreSQL `pg_locks` (`max_lock_ms = 250`).
- **Declarative invariant (`[[invariants]]`):** Enforces `SELECT COUNT(*) = 0 FROM orders WHERE amount_cents <= 0`.

See [docs/getting-started.md](../../docs/getting-started.md) for the complete walkthrough.
