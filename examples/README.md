# Forgeway Starter Examples

Runnable starter projects demonstrating `forgeway.toml`, SQL migrations, `[verify]`, and declarative `[[invariants]]` across Node.js, Go, and Rust:

| Starter | Stack | Highlights |
| :--- | :--- | :--- |
| **[`node-http-sqlite/`](node-http-sqlite/README.md)** | Node.js `>= 22.5` (`node:http` + `node:sqlite`) | Zero external npm deps, `node --test`, SQLite migrations, `[verify]`, non-negative balance `[[invariants]]`. |
| **[`go-http-postgres/`](go-http-postgres/README.md)** | Go `1.22+` (`net/http`) + PostgreSQL 16 | Zero external Go modules, `go test ./...`, `docker-compose.yml`, unified `[[app.services]]`/`[[app.databases]]`, positive order `[[invariants]]`. |
| **[`rust-axum-postgres/`](rust-axum-postgres/README.md)** | Rust (`axum`) + PostgreSQL 16 | Standalone Cargo workspace, `cargo test`, `docker-compose.yml`, unified `[app]`, positive catalog price `[[invariants]]`. |

See [docs/getting-started.md](../docs/getting-started.md) for installation, Docker usage, and MCP plugin setup, or try the [Live Interactive Demos](https://dimitrijedragasevic.github.io/forgeway/).
