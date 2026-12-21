//! End-to-end tests proving 1% FK-preserving PostgreSQL relational subsetting
//! (`subset_postgres_database` and `subset_postgres_to_local_dir`) against real
//! local ephemeral PostgreSQL instances (`initdb` + `pg_ctl` + `pg_dump` + `psql`).
//! Zero mocked database servers.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use mf_fork::{
    allocate_free_loopback_port, clone_directory_cow, start_detached_postgres,
    stop_detached_postgres, subset_postgres_database, subset_postgres_to_local_dir, SubsetConfig,
};
use mf_protocol::StorageBackendPreference;
use tempfile::TempDir;
use tokio_postgres::NoTls;

fn find_pg_bin(name: &str) -> Option<PathBuf> {
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let cand = dir.join(name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    for dir in [
        "/opt/homebrew/bin",
        "/usr/local/bin",
        "/usr/lib/postgresql/18/bin",
        "/usr/lib/postgresql/17/bin",
        "/usr/lib/postgresql/16/bin",
    ] {
        let cand = Path::new(dir).join(name);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

struct EphemeralPg {
    _tmp: TempDir,
    data_dir: PathBuf,
    pg_ctl: PathBuf,
    port: u16,
    pid: u32,
}

impl EphemeralPg {
    fn start() -> Self {
        let initdb = find_pg_bin("initdb").expect("initdb must be installed for real PG E2E tests");
        let pg_ctl = find_pg_bin("pg_ctl").expect("pg_ctl must be installed for real PG E2E tests");
        let tmp = tempfile::tempdir().expect("tempdir");
        let data_dir = tmp.path().join("pgdata");
        let out = Command::new(&initdb)
            .args([
                "-D",
                data_dir.to_str().unwrap(),
                "-U",
                "postgres",
                "-A",
                "trust",
                "--encoding=UTF8",
                "--no-locale",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .expect("run initdb");
        assert!(
            out.status.success(),
            "initdb failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let port = allocate_free_loopback_port().expect("free port");
        let pg_info =
            start_detached_postgres(&data_dir, "ephemeral-pg", port, Some(pg_ctl.clone()), None)
                .expect("start pg");
        Self {
            _tmp: tmp,
            data_dir,
            pg_ctl,
            port,
            pid: pg_info.pid,
        }
    }

    fn url(&self) -> String {
        format!("postgresql://postgres@127.0.0.1:{}/postgres", self.port)
    }
}

impl Drop for EphemeralPg {
    fn drop(&mut self) {
        stop_detached_postgres(
            &self.data_dir,
            Some(self.pg_ctl.as_path()),
            Some(self.pid),
            None,
        );
    }
}

async fn connect(url: &str) -> tokio_postgres::Client {
    let (client, conn) = tokio_postgres::connect(url, NoTls)
        .await
        .expect("connect pg");
    tokio::spawn(async move {
        let _ = conn.await;
    });
    client
}

async fn seed_realistic_app_schema(client: &tokio_postgres::Client) {
    client
        .batch_execute(
            "
            -- Small lookup table (5 rows -> must be kept 100% intact)
            CREATE TABLE plans (
                id SERIAL PRIMARY KEY,
                code TEXT NOT NULL UNIQUE,
                monthly_cents INTEGER NOT NULL
            );

            -- Orgs (200 rows)
            CREATE TABLE orgs (
                id SERIAL PRIMARY KEY,
                slug TEXT NOT NULL UNIQUE,
                billing_email TEXT NOT NULL
            );

            -- Users referencing orgs (1,000 rows) with composite unique key + real PII
            CREATE TABLE users (
                id SERIAL PRIMARY KEY,
                org_id INTEGER NOT NULL REFERENCES orgs(id),
                email TEXT NOT NULL UNIQUE,
                api_key TEXT NOT NULL,
                UNIQUE (org_id, id)
            );

            -- Self-referencing employee hierarchy (500 rows, depth 4 chains)
            CREATE TABLE employees (
                id SERIAL PRIMARY KEY,
                org_id INTEGER NOT NULL REFERENCES orgs(id),
                manager_id INTEGER REFERENCES employees(id),
                full_name TEXT NOT NULL
            );

            -- Orders referencing users via composite FK (org_id, user_id) AND plans(id) (2,000 rows)
            CREATE TABLE orders (
                id SERIAL PRIMARY KEY,
                org_id INTEGER NOT NULL,
                user_id INTEGER NOT NULL,
                plan_id INTEGER NOT NULL REFERENCES plans(id),
                total_cents INTEGER NOT NULL,
                metadata JSONB NOT NULL,
                FOREIGN KEY (org_id, user_id) REFERENCES users(org_id, id)
            );

            -- Order line items referencing orders (3,000 rows)
            CREATE TABLE order_items (
                id SERIAL PRIMARY KEY,
                order_id INTEGER NOT NULL REFERENCES orders(id),
                sku TEXT NOT NULL,
                qty INTEGER NOT NULL
            );

            INSERT INTO plans (code, monthly_cents) VALUES
                ('free', 0), ('starter', 2900), ('pro', 9900), ('team', 29900), ('enterprise', 99900);

            INSERT INTO orgs (slug, billing_email)
            SELECT 'org-' || g, 'billing-' || g || '@realcustomer.example'
            FROM generate_series(1, 200) AS g;

            INSERT INTO users (org_id, email, api_key)
            SELECT ((g - 1) % 200) + 1,
                   'alice.' || g || '@realcustomer.example',
                   'sk_live_secretkeytoken' || lpad(g::text, 10, '0')
            FROM generate_series(1, 1000) AS g;

            -- Employees: 1..50 are top-level directors (manager_id NULL),
            -- 51..500 report to earlier employees creating multi-hop self-ref chains
            INSERT INTO employees (org_id, manager_id, full_name)
            SELECT ((g - 1) % 200) + 1,
                   CASE WHEN g <= 50 THEN NULL ELSE ((g - 1) / 3) END,
                   'Employee ' || g
            FROM generate_series(1, 500) AS g;

            INSERT INTO orders (org_id, user_id, plan_id, total_cents, metadata)
            SELECT u.org_id,
                   u.id,
                   ((g - 1) % 5) + 1,
                   (g * 17) % 50000,
                   jsonb_build_object('receipt_email', u.email, 'aws_key', 'AKIAIOSFODNN7EXAMPLE')
            FROM generate_series(1, 2000) AS g
            JOIN users u ON u.id = ((g - 1) % 1000) + 1;

            INSERT INTO order_items (order_id, sku, qty)
            SELECT ((g - 1) % 2000) + 1, 'SKU-' || (g % 40), (g % 5) + 1
            FROM generate_series(1, 3000) AS g;
            ",
        )
        .await
        .expect("seed realistic app schema");
}

#[tokio::test]
async fn one_percent_subset_preserves_fks_composite_keys_self_refs_sequences_and_masks_pii() {
    let source = EphemeralPg::start();
    let target = EphemeralPg::start();

    let src_client = connect(&source.url()).await;
    seed_realistic_app_schema(&src_client).await;

    let cfg = SubsetConfig {
        percent: 1.0,
        min_rows_keep_all: 100,
        seed: "e2e-1pct-seed".to_string(),
        mask_pii: true,
        ..SubsetConfig::default()
    };

    let report = subset_postgres_database(&source.url(), &target.url(), &cfg)
        .await
        .expect("1% subset should succeed");

    // 1. Verify significant row reduction while keeping small lookup table 100% intact.
    assert_eq!(report.total_source_rows, 5 + 200 + 1000 + 500 + 2000 + 3000);
    assert!(
        report.total_subset_rows > 0 && report.total_subset_rows < report.total_source_rows / 5,
        "expected drastic 1% reduction, got {} / {}",
        report.total_subset_rows,
        report.total_source_rows
    );
    let plans_rep = report
        .tables
        .iter()
        .find(|t| t.table == "plans")
        .expect("plans report");
    assert!(plans_rep.kept_full_lookup);
    assert_eq!(plans_rep.final_rows, 5);

    // 2. Verify zero FK violations (including composite FK + self-referencing manager_id).
    assert_eq!(report.fk_violations, 0);
    assert!(report.fk_constraints_checked >= 6);
    assert!(report.sequences_reset >= 6);
    assert!(report.masked);

    // 3. Verify directly on target DB that zero raw PII emails/Stripe/AWS keys survived.
    let dst_client = connect(&target.url()).await;
    let leaked_users: i64 = dst_client
        .query_one(
            "SELECT COUNT(*) FROM users WHERE email LIKE '%@realcustomer.example' OR api_key LIKE 'sk_live_%'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(
        leaked_users, 0,
        "real emails and Stripe keys must be scrubbed"
    );

    let leaked_orders: i64 = dst_client
        .query_one(
            "SELECT COUNT(*) FROM orders WHERE metadata::text LIKE '%@realcustomer.example%' OR metadata::text LIKE '%AKIAIOSFODNN7EXAMPLE%'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(leaked_orders, 0, "JSONB PII and AWS keys must be scrubbed");

    // 4. Verify every self-referencing employee chain has a valid parent in target DB.
    let orphan_emps: i64 = dst_client
        .query_one(
            "SELECT COUNT(*) FROM employees e WHERE e.manager_id IS NOT NULL AND NOT EXISTS (SELECT 1 FROM employees m WHERE m.id = e.manager_id)",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(orphan_emps, 0);

    // 5. Verify sequences were synced: inserting a brand-new org + user succeeds without PK collision.
    let new_org_id: i32 = dst_client
        .query_one(
            "INSERT INTO orgs (slug, billing_email) VALUES ('new-post-subset-org', 'new@test.invalid') RETURNING id",
            &[],
        )
        .await
        .expect("insert after subset must not collide on sequence")
        .get(0);
    assert!(new_org_id > 0);

    // 6. Verify determinism: running again with the same seed picks the exact same row counts.
    let target2 = EphemeralPg::start();
    let report2 = subset_postgres_database(&source.url(), &target2.url(), &cfg)
        .await
        .expect("second deterministic 1% subset");
    assert_eq!(report.total_subset_rows, report2.total_subset_rows);
    for (a, b) in report.tables.iter().zip(report2.tables.iter()) {
        assert_eq!(a.table, b.table);
        assert_eq!(a.final_rows, b.final_rows);
    }
}

#[tokio::test]
async fn subset_to_local_dir_creates_ready_to_fork_cow_golden_parent() {
    let source = EphemeralPg::start();
    let src_client = connect(&source.url()).await;
    seed_realistic_app_schema(&src_client).await;

    let work = tempfile::tempdir().expect("work dir");
    let golden_dir = work.path().join("golden-1pct");
    let cfg = SubsetConfig {
        percent: 1.0,
        min_rows_keep_all: 100,
        mask_pii: true,
        ..SubsetConfig::default()
    };

    let golden = subset_postgres_to_local_dir(&source.url(), &golden_dir, &cfg)
        .await
        .expect("subset to local PGDATA dir");
    assert!(golden.target_dir.join("PG_VERSION").is_file());
    assert_eq!(golden.subset.fk_violations, 0);

    // Prove we can immediately CoW-clone the 1% golden directory and boot Postgres on the clone.
    let fork_dir = work.path().join("fork-pr-99");
    let (_backend, logical_bytes, _phys) =
        clone_directory_cow(&golden_dir, &fork_dir, StorageBackendPreference::Auto)
            .expect("CoW clone of 1% golden dir");
    assert!(logical_bytes > 0);

    let pg_ctl = find_pg_bin("pg_ctl").unwrap();
    let fork_port = allocate_free_loopback_port().unwrap();
    let fork_pg = start_detached_postgres(
        &fork_dir,
        "fork-pr-99",
        fork_port,
        Some(pg_ctl.clone()),
        None,
    )
    .expect("boot Postgres on CoW fork of 1% golden dir");

    let fork_client = connect(&format!(
        "postgresql://postgres@127.0.0.1:{fork_port}/postgres"
    ))
    .await;
    let order_cnt: i64 = fork_client
        .query_one("SELECT COUNT(*) FROM orders", &[])
        .await
        .unwrap()
        .get(0);
    assert!(order_cnt >= 20, "forked 1% DB should hold subsetted orders");

    stop_detached_postgres(&fork_dir, Some(pg_ctl.as_path()), Some(fork_pg.pid), None);
}
