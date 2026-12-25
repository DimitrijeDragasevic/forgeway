use std::path::{Path, PathBuf};

use fw_replay::{prove_sqlite_migrations_under_replay, ReplayError};
use rusqlite::Connection;
use tempfile::TempDir;

fn create_seeded_sqlite_fork(dir: &TempDir, file_name: &str) -> PathBuf {
    let db_path = dir.path().join(file_name);
    seed_database(&db_path);
    db_path
}

fn seed_database(db_path: &Path) {
    let conn = Connection::open(db_path).expect("open sqlite db");
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA foreign_keys = ON;
         CREATE TABLE customers (
             id INTEGER PRIMARY KEY,
             email TEXT NOT NULL UNIQUE,
             region TEXT NOT NULL
         );
         CREATE TABLE orders (
             id INTEGER PRIMARY KEY,
             customer_email TEXT NOT NULL REFERENCES customers(email),
             status TEXT NOT NULL,
             total_cents INTEGER NOT NULL
         );
         CREATE INDEX idx_orders_customer_email ON orders (customer_email);",
    )
    .expect("create schema");

    let tx = conn.unchecked_transaction().expect("begin seed tx");
    for i in 1..=250 {
        let email = format!("u_{i:06}@masked.invalid");
        let region = if i % 2 == 0 { "us-east" } else { "eu-west" };
        tx.execute(
            "INSERT INTO customers (id, email, region) VALUES (?1, ?2, ?3)",
            rusqlite::params![i, email, region],
        )
        .expect("insert customer");

        let status = if i % 5 == 0 { "pending" } else { "settled" };
        tx.execute(
            "INSERT INTO orders (id, customer_email, status, total_cents) VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![i * 10, email, status, 1500 + i],
        )
        .expect("insert order");
    }
    tx.commit().expect("commit seed tx");
}

#[tokio::test]
async fn live_migration_prover_passes_safe_index_creation_and_improves_query_plan() {
    let ws = TempDir::new().expect("tempdir");
    let db_path = create_seeded_sqlite_fork(&ws, "fork_safe_idx.db");

    let migrations = vec![(
        "20261128_01_add_status_index.sql".to_string(),
        "SET LOCAL lock_timeout = '2s';\n\
         ALTER TABLE orders ADD COLUMN settlement_batch TEXT DEFAULT 'batch_0'::text;\n\
         CREATE INDEX CONCURRENTLY idx_orders_status ON orders (status);"
            .to_string(),
    )];

    let workload = vec![
        "SELECT id, total_cents FROM orders WHERE customer_email = 'u_000042@masked.invalid'"
            .to_string(),
        "SELECT id, total_cents FROM orders WHERE status = 'pending'".to_string(),
    ];

    let proof = prove_sqlite_migrations_under_replay(&db_path, &migrations, &workload, 1_000, 4)
        .await
        .expect("prove safe migration");

    assert!(
        proof.db_lock_proof.passed,
        "expected safe additive migration + index creation to pass: {proof:?}"
    );
    assert_eq!(proof.db_lock_proof.migration_files_applied, 1);
    assert_eq!(proof.statements_executed, 2);
    assert!(proof.reader_queries_executed >= 8);
    assert!(proof.db_lock_proof.max_access_exclusive_ms <= 1_000);
    assert!(proof.plan_regressions.is_empty());
    assert_eq!(proof.foreign_key_violations, 0);
    assert!(proof.integrity_ok);

    // Query 2 (`WHERE status = 'pending'`) must improve from full-table SCAN -> indexed SEARCH!
    assert!(proof.before_plans[1].has_full_table_scan);
    assert!(!proof.before_plans[1].uses_index_search);
    assert!(proof.after_plans[1].uses_index_search);
    assert!(!proof.after_plans[1].has_full_table_scan);
}

#[tokio::test]
async fn live_migration_prover_catches_dropped_index_search_to_scan_regression() {
    let ws = TempDir::new().expect("tempdir");
    let db_path = create_seeded_sqlite_fork(&ws, "fork_drop_idx.db");

    let migrations = vec![(
        "20261128_02_drop_customer_email_idx.sql".to_string(),
        "SET LOCAL lock_timeout = '2s';\n\
         DROP INDEX CONCURRENTLY idx_orders_customer_email;"
            .to_string(),
    )];

    let workload = vec![
        "SELECT id, status, total_cents FROM orders WHERE customer_email = 'u_000042@masked.invalid'"
            .to_string(),
    ];

    let proof = prove_sqlite_migrations_under_replay(&db_path, &migrations, &workload, 1_000, 4)
        .await
        .expect("run prover on index-dropping migration");

    assert!(
        !proof.db_lock_proof.passed,
        "dropping an active workload index must fail DbLockProof"
    );
    assert!(proof.integrity_ok);
    assert_eq!(proof.plan_regressions.len(), 1);

    let reg = &proof.plan_regressions[0];
    assert_eq!(reg.regressed_tables, vec!["orders".to_string()]);
    assert!(reg
        .before_plan
        .iter()
        .any(|s| s.contains("SEARCH") && s.contains("idx_orders_customer_email")));
    assert!(reg.after_plan.iter().any(|s| s.starts_with("SCAN")));
}

#[tokio::test]
async fn live_migration_prover_catches_foreign_key_integrity_break_and_rejects_symlinks() {
    let ws = TempDir::new().expect("tempdir");
    let db_path = create_seeded_sqlite_fork(&ws, "fork_fk_break.db");

    // Insert an orphan order referencing a non-existent customer while FK enforcement is off on writer.
    let bad_data_migration = vec![(
        "20261128_03_orphan_row.sql".to_string(),
        "INSERT INTO orders (id, customer_email, status, total_cents) \
         VALUES (999999, 'missing_parent@masked.invalid', 'pending', 500);"
            .to_string(),
    )];

    let workload = vec!["SELECT id FROM customers WHERE id = 1".to_string()];
    let proof =
        prove_sqlite_migrations_under_replay(&db_path, &bad_data_migration, &workload, 1_000, 2)
            .await
            .expect("run prover on FK-breaking migration");

    assert!(!proof.integrity_ok);
    assert_eq!(proof.foreign_key_violations, 1);
    assert!(!proof.db_lock_proof.passed);

    #[cfg(unix)]
    {
        let sym_path = ws.path().join("symlink_fork.db");
        std::os::unix::fs::symlink(&db_path, &sym_path).expect("create symlink");
        let sym_err = prove_sqlite_migrations_under_replay(&sym_path, &[], &workload, 1_000, 1)
            .await
            .expect_err("symlinked DB path must fail");
        assert!(matches!(sym_err, ReplayError::InvalidInput(_)));
    }
}
