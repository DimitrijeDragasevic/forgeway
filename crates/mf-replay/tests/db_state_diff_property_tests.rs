use mf_replay::{
    diff_database_post_state_async, evaluate_sql_invariant_async, validate_readonly_sql_invariant,
};
use proptest::prelude::*;
use rusqlite::Connection;
use tempfile::tempdir;

fn build_ledger_sqlite(path: &std::path::Path, rows: &[(String, i64, String)], orphan_fk: bool) {
    let conn = Connection::open(path).expect("open sqlite");
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         CREATE TABLE accounts (
             account_id TEXT PRIMARY KEY,
             balance_cents INTEGER NOT NULL,
             updated_at TEXT NOT NULL
         );
         CREATE TABLE audit_log (
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             account_id TEXT NOT NULL REFERENCES accounts(account_id),
             note TEXT NOT NULL
         );",
    )
    .expect("create tables");

    for (acct, bal, ts) in rows {
        conn.execute(
            "INSERT INTO accounts (account_id, balance_cents, updated_at) VALUES (?1, ?2, ?3)",
            rusqlite::params![acct, bal, ts],
        )
        .expect("insert account");
        conn.execute(
            "INSERT INTO audit_log (account_id, note) VALUES (?1, ?2)",
            rusqlite::params![acct, "seeded"],
        )
        .expect("insert audit");
    }

    if orphan_fk {
        conn.execute_batch(
            "PRAGMA foreign_keys = OFF;
             INSERT INTO audit_log (account_id, note) VALUES ('nonexistent-acct', 'orphan');
             PRAGMA foreign_keys = ON;",
        )
        .expect("insert orphan fk");
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    #[test]
    fn multiset_diff_is_permutation_invariant_and_masks_volatile_columns(
        balances in proptest::collection::vec(-100_000i64..=100_000i64, 2..8),
        corrupt_delta in 1i64..=5000i64,
    ) {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        let dir = tempdir().unwrap();
        let ba_path = dir.path().join("base_a.db");
        let bb_path = dir.path().join("base_b.db");
        let cand_clean_path = dir.path().join("cand_clean.db");
        let cand_corrupt_path = dir.path().join("cand_corrupt.db");

        let rows_a: Vec<(String, i64, String)> = balances
            .iter()
            .enumerate()
            .map(|(i, &b)| (format!("acct-{i}"), b, format!("2026-12-22T10:00:{i:02}Z")))
            .collect();
        // Base-B has different volatile `updated_at` timestamps and reversed insertion order
        // (causing different `audit_log.id` auto-increment IDs as well!).
        let mut rows_b: Vec<(String, i64, String)> = balances
            .iter()
            .enumerate()
            .map(|(i, &b)| (format!("acct-{i}"), b, format!("2026-12-22T11:30:{i:02}Z")))
            .collect();
        rows_b.reverse();

        // Candidate clean has a third timestamp set and rotated insertion order, but identical business state.
        let mut rows_cand_clean: Vec<(String, i64, String)> = balances
            .iter()
            .enumerate()
            .map(|(i, &b)| (format!("acct-{i}"), b, format!("2026-12-22T12:45:{i:02}Z")))
            .collect();
        rows_cand_clean.rotate_left(1);

        // Candidate corrupt silently alters one account balance.
        let mut rows_cand_corrupt = rows_cand_clean.clone();
        rows_cand_corrupt[0].1 += corrupt_delta;

        build_ledger_sqlite(&ba_path, &rows_a, false);
        build_ledger_sqlite(&bb_path, &rows_b, false);
        build_ledger_sqlite(&cand_clean_path, &rows_cand_clean, false);
        build_ledger_sqlite(&cand_corrupt_path, &rows_cand_corrupt, false);

        let clean_report = rt
            .block_on(diff_database_post_state_async(
                ba_path.to_str().unwrap(),
                Some(bb_path.to_str().unwrap()),
                cand_clean_path.to_str().unwrap(),
            ))
            .unwrap();
        prop_assert!(clean_report.passed, "expected clean multiset match: {:?}", clean_report);
        prop_assert_eq!(clean_report.tables_changed, 0);
        prop_assert!(clean_report.auto_masked_columns_total >= 1);

        let corrupt_report = rt
            .block_on(diff_database_post_state_async(
                ba_path.to_str().unwrap(),
                Some(bb_path.to_str().unwrap()),
                cand_corrupt_path.to_str().unwrap(),
            ))
            .unwrap();
        prop_assert!(!corrupt_report.passed, "expected corrupted balance to be caught");
        prop_assert!(corrupt_report.tables_changed >= 1);
    }
}

#[tokio::test]
async fn catches_foreign_key_orphans_and_enforces_readonly_nonvacuous_sql_invariants() {
    let dir = tempdir().unwrap();
    let base_db = dir.path().join("base.db");
    let fk_bad_db = dir.path().join("fk_bad.db");

    let rows = vec![
        (
            "acct-1".to_string(),
            500,
            "2026-12-22T00:00:00Z".to_string(),
        ),
        (
            "acct-2".to_string(),
            -500,
            "2026-12-22T00:00:00Z".to_string(),
        ),
    ];
    build_ledger_sqlite(&base_db, &rows, false);
    build_ledger_sqlite(&fk_bad_db, &rows, true);

    let fk_diff = diff_database_post_state_async(
        base_db.to_str().unwrap(),
        None,
        fk_bad_db.to_str().unwrap(),
    )
    .await
    .unwrap();
    assert!(!fk_diff.passed);
    assert_eq!(fk_diff.foreign_key_violations, 1);

    // Double-entry conservation invariant holds on `base_db` (500 + -500 == 0).
    let inv_ok = evaluate_sql_invariant_async(
        base_db.to_str().unwrap(),
        "zero-sum-ledger",
        "SELECT COALESCE(SUM(balance_cents), 0) = 0 FROM accounts",
        false,
    )
    .await
    .unwrap();
    assert!(inv_ok.passed);
    assert!(!inv_ok.vacuous);
    assert_eq!(inv_ok.evaluations, 1);

    // Vacuous SQL query returning 0 rows fails closed unless `allow_vacuous = true`.
    let vac_fail = evaluate_sql_invariant_async(
        base_db.to_str().unwrap(),
        "empty-filter",
        "SELECT balance_cents = 0 FROM accounts WHERE account_id = 'does-not-exist'",
        false,
    )
    .await
    .unwrap();
    assert!(vac_fail.vacuous);
    assert!(!vac_fail.passed);

    let vac_allowed = evaluate_sql_invariant_async(
        base_db.to_str().unwrap(),
        "empty-filter",
        "SELECT balance_cents = 0 FROM accounts WHERE account_id = 'does-not-exist'",
        true,
    )
    .await
    .unwrap();
    assert!(vac_allowed.vacuous);
    assert!(vac_allowed.passed);

    // Mutating SQL is rejected fail-closed before touching SQLite.
    assert!(validate_readonly_sql_invariant("DELETE FROM accounts").is_err());
    assert!(validate_readonly_sql_invariant("SELECT 1; DROP TABLE accounts").is_err());
}
