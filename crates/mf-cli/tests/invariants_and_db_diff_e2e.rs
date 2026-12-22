use std::fs;
use std::path::Path;
use std::process::Command;

use mf_cli::MakefastEngine;
use mf_protocol::{sha256_hex, CompareBranchRequest};
use rusqlite::Connection;
use tempfile::tempdir;

/// Minimal valid zero-import WebAssembly 1.0 binary exporting `memory` (1 page) and
/// `check(ptr: i32, len: i32) -> i32` returning `1` (compliant).
fn minimal_passing_wasm_module() -> Vec<u8> {
    vec![
        0x00, 0x61, 0x73, 0x6d, // \0asm
        0x01, 0x00, 0x00, 0x00, // version 1
        // Section 1 (Type): 1 func type (i32, i32) -> i32
        0x01, 0x07, 0x01, 0x60, 0x02, 0x7f, 0x7f, 0x01, 0x7f,
        // Section 3 (Function): 1 func using type 0
        0x03, 0x02, 0x01, 0x00, // Section 5 (Memory): 1 memory with min=1, max=2 pages
        0x05, 0x04, 0x01, 0x01, 0x01, 0x02,
        // Section 7 (Export): "memory" (mem 0) and "check" (func 0) -> 1 + 9 + 8 = 18 (0x12) bytes
        0x07, 0x12, 0x02, 0x06, b'm', b'e', b'm', b'o', b'r', b'y', 0x02, 0x00, 0x05, b'c', b'h',
        b'e', b'c', b'k', 0x00, 0x00, // Section 10 (Code): body returning i32.const 1
        0x0a, 0x06, 0x01, 0x04, 0x00, 0x41, 0x01, 0x0b,
    ]
}

fn run_git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .status()
        .expect("git command");
    assert!(status.success(), "git {:?} failed", args);
}

fn create_ledger_db(path: &Path, debit: i64, credit: i64) {
    let conn = Connection::open(path).expect("open sqlite");
    conn.execute_batch(
        "CREATE TABLE ledger_entries (
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             debit_cents INTEGER NOT NULL,
             credit_cents INTEGER NOT NULL
         );",
    )
    .expect("create table");
    conn.execute(
        "INSERT INTO ledger_entries (debit_cents, credit_cents) VALUES (?1, ?2)",
        rusqlite::params![debit, credit],
    )
    .expect("insert ledger row");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn compare_branch_verifies_sql_cel_wasm_invariants_and_post_state_db_diff() {
    let dir = tempdir().unwrap();
    let root = dir.path();

    run_git(root, &["init"]);
    run_git(root, &["config", "user.email", "test@makefast.dev"]);
    run_git(root, &["config", "user.name", "Makefast Test"]);

    let wasm_bytes = minimal_passing_wasm_module();
    let wasm_sha = sha256_hex(&wasm_bytes);
    fs::create_dir_all(root.join("policies")).unwrap();
    fs::write(root.join("policies/check.wasm"), &wasm_bytes).unwrap();

    fs::create_dir_all(root.join("tests")).unwrap();
    fs::write(
        root.join("tests/test_app.py"),
        "import unittest\n\nclass LedgerTest(unittest.TestCase):\n    def test_ok(self):\n        self.assertEqual(2 + 2, 4)\n\nif __name__ == '__main__':\n    unittest.main()\n",
    )
    .unwrap();

    let toml = format!(
        r#"[project]
name = "ledger-service"

[[invariants]]
name = "double-entry-balanced"
sql = "SELECT COALESCE(SUM(debit_cents) - SUM(credit_cents), 0) = 0 FROM ledger_entries"

[[invariants]]
name = "db-diff-clean-cel"
cel = "db_diff.passed == true && db_diff.foreign_key_violations == 0"

[[invariants]]
name = "hermetic-wasm-guard"
wasm_module = "policies/check.wasm"
wasm_sha256 = "{wasm_sha}"
"#
    );
    fs::write(root.join("makefast.toml"), toml).unwrap();

    let base_db = root.join("base_state.sqlite");
    let cand_clean_db = root.join("cand_clean.sqlite");
    let cand_corrupt_db = root.join("cand_corrupt.sqlite");
    create_ledger_db(&base_db, 10_000, 10_000);
    create_ledger_db(&cand_clean_db, 10_000, 10_000);
    create_ledger_db(&cand_corrupt_db, 10_000, 9_500); // 500 cents leaked!

    run_git(root, &["add", "."]);
    run_git(root, &["commit", "-m", "initial baseline"]);

    // Modify source file slightly on WORKTREE so TIA runs test_app.py
    fs::write(
        root.join("tests/test_app.py"),
        "import unittest\n\nclass LedgerTest(unittest.TestCase):\n    def test_ok(self):\n        self.assertEqual(3 + 3, 6)\n\nif __name__ == '__main__':\n    unittest.main()\n",
    )
    .unwrap();

    let engine = MakefastEngine::open_or_default(root).unwrap();

    // 1. Clean candidate DB + balanced ledger passes all SQL, CEL, Wasm invariants & DB diff!
    let clean_resp = engine
        .compare_branch_async(&CompareBranchRequest {
            feature_name: Some("ledger-clean".to_string()),
            rounds: Some(2),
            warmup_rounds: Some(0),
            base_a_db: Some("base_state.sqlite".to_string()),
            candidate_db: Some("cand_clean.sqlite".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();

    assert!(
        clean_resp.passed,
        "expected clean compare to pass, failures: {:?}",
        clean_resp.failure_reasons
    );
    assert!(clean_resp.receipt_verified);
    assert!(clean_resp.db_post_state_diff.as_ref().unwrap().passed);
    let inv = clean_resp.invariants.as_ref().unwrap();
    assert!(inv.passed);
    assert_eq!(inv.total_rules, 3);
    assert_eq!(inv.passed_rules, 3);
    assert!(clean_resp
        .markdown_report
        .contains("Mathematical & Data Verification"));

    // 2. Corrupted candidate DB (even though unit tests still pass!) is caught by BOTH
    //    `db-post-state-diff` AND `double-entry-balanced` + `db-diff-clean-cel` invariants!
    let bad_resp = engine
        .compare_branch_async(&CompareBranchRequest {
            feature_name: Some("ledger-corrupt".to_string()),
            rounds: Some(2),
            warmup_rounds: Some(0),
            base_a_db: Some("base_state.sqlite".to_string()),
            candidate_db: Some("cand_corrupt.sqlite".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();

    assert!(!bad_resp.passed);
    assert_eq!(bad_resp.verdict, "blocked_regression");
    assert!(!bad_resp.db_post_state_diff.as_ref().unwrap().passed);
    assert!(!bad_resp.invariants.as_ref().unwrap().passed);
    assert!(
        bad_resp
            .failure_reasons
            .iter()
            .any(|r| r.contains("double-entry-balanced")),
        "expected SQL invariant failure in Why This PR Failed: {:?}",
        bad_resp.failure_reasons
    );

    // 3. Vacuous route invariant fails closed when route was never exercised.
    let vacuous_toml = r#"[project]
name = "ledger-service"

[[invariants]]
name = "unexercised-checkout-route"
route = "POST /api/unexercised-checkout"
cel = "response.status == 200"
"#;
    fs::write(root.join("makefast.toml"), vacuous_toml).unwrap();
    let vac_engine = MakefastEngine::open_or_default(root).unwrap();
    let vac_resp = vac_engine
        .compare_branch_async(&CompareBranchRequest {
            feature_name: Some("vacuous-check".to_string()),
            rounds: Some(1),
            warmup_rounds: Some(0),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(!vac_resp.passed, "vacuous invariant must fail closed");
    assert_eq!(vac_resp.invariants.as_ref().unwrap().vacuous_rules, 1);
}
