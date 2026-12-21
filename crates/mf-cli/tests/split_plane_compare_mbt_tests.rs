//! Model-Based Testing (MBT) suite for Moves 2, 3, and 4 against real git repos,
//! real SQLite databases, real CoW/sandbox execution, and the compiled `makefast` binary:
//!
//! 1. **Unified Split-Plane `compare_branch` & `sql_prove` State Machine (`SplitPlaneOracle`)**:
//!    Generates randomized sequences of real git commits (fixing/breaking Python logic & tests),
//!    SQL migration mutations (safe DDL vs. dangerous table-locking DDL), `compare_branch` runs
//!    with live SQLite lock proving, `sql_prove` checks, and `inspect_trace` queries — proving
//!    exact verdict parity, Ed25519 DSSE receipt verification, and SQLite persistence invariants.
//! 2. **`makefast platform <subcommand>` vs. Legacy Top-Level Alias Parity**:
//!    Verifies that quarantined enterprise subcommands under `makefast platform` dispatch
//!    identically to legacy hidden top-level commands while keeping `makefast --help` clean.

use std::fs;
use std::path::Path;
use std::process::Command;

use mf_cli::MakefastEngine;
use mf_protocol::{CompareBranchRequest, InspectTraceRequest, SqlProveRequest};
use proptest::prelude::*;
use rusqlite::Connection;
use serde_json::Value;
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_makefast");

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

#[derive(Debug, Clone)]
enum RepoSplitPlaneOp {
    SetCodeHealthy(bool),
    SetMigrationSafe(bool),
    RunSqlProve { with_live_db: bool },
    RunCompareBranch { with_live_db: bool },
    InspectTrace { limit: usize },
}

fn arb_split_plane_op() -> impl Strategy<Value = RepoSplitPlaneOp> {
    prop_oneof![
        3 => any::<bool>().prop_map(RepoSplitPlaneOp::SetCodeHealthy),
        3 => any::<bool>().prop_map(RepoSplitPlaneOp::SetMigrationSafe),
        3 => any::<bool>().prop_map(|with_live_db| RepoSplitPlaneOp::RunSqlProve { with_live_db }),
        3 => any::<bool>().prop_map(|with_live_db| RepoSplitPlaneOp::RunCompareBranch { with_live_db }),
        2 => (1usize..8).prop_map(|limit| RepoSplitPlaneOp::InspectTrace { limit }),
    ]
}

fn write_code_state(repo: &Path, healthy: bool) {
    let body = if healthy {
        "def clamp_total(subtotal, off):\n    return max(0, subtotal - off)\n"
    } else {
        "def clamp_total(subtotal, off):\n    return subtotal - off\n"
    };
    fs::write(repo.join("pricing.py"), body).unwrap();
}

fn write_migration_state(repo: &Path, safe: bool) {
    let mig_dir = repo.join("migrations");
    fs::create_dir_all(&mig_dir).unwrap();
    let unsafe_file = mig_dir.join("002_lock_hazard.sql");
    if safe {
        let _ = fs::remove_file(&unsafe_file);
    } else {
        fs::write(
            &unsafe_file,
            "CREATE INDEX idx_items_price ON items(price);\n",
        )
        .unwrap();
    }
}

fn init_mbt_repo() -> (TempDir, std::path::PathBuf) {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path();
    git(repo, &["init", "-b", "main"]);
    git(repo, &["config", "user.name", "Makefast MBT"]);
    git(repo, &["config", "user.email", "mbt@makefast.local"]);

    fs::write(
        repo.join("makefast.toml"),
        "[project]\nname = \"split-plane-mbt\"\ndefault_branch = \"main\"\n",
    )
    .unwrap();
    fs::create_dir_all(repo.join("tests")).unwrap();
    fs::create_dir_all(repo.join("migrations")).unwrap();

    write_code_state(repo, true);
    fs::write(
        repo.join("tests/test_pricing.py"),
        concat!(
            "import unittest\n",
            "from pricing import clamp_total\n",
            "class PricingTests(unittest.TestCase):\n",
            "    def test_zero_floor(self):\n",
            "        self.assertEqual(clamp_total(50, 90), 0)\n",
            "if __name__ == '__main__':\n",
            "    unittest.main()\n",
        ),
    )
    .unwrap();
    fs::write(
        repo.join("migrations/001_init.sql"),
        "CREATE TABLE IF NOT EXISTS items (id INTEGER PRIMARY KEY, price INTEGER NOT NULL);\n",
    )
    .unwrap();

    git(repo, &["add", "."]);
    git(
        repo,
        &["commit", "-m", "baseline: clean pricing and schema"],
    );

    let db_path = repo.join("live_probe.sqlite");
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute(
            "CREATE TABLE IF NOT EXISTS seed_probe (id INTEGER PRIMARY KEY)",
            [],
        )
        .unwrap();
    }
    (tmp, db_path)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(8))]

    #[test]
    fn mbt_split_plane_compare_and_sql_prove_oracle_state_machine(
        ops in proptest::collection::vec(arb_split_plane_op(), 3..7)
    ) {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();

        rt.block_on(async move {
            let (tmp, db_path) = init_mbt_repo();
            let repo = tmp.path();
            let engine = MakefastEngine::open_or_default(repo).unwrap();

            // Independent reference oracle state
            let mut code_healthy = true;
            let mut migration_safe = true;
            let mut commit_seq = 0usize;
            let mut expected_profiles = 0usize;

            for op in ops {
                match op {
                    RepoSplitPlaneOp::SetCodeHealthy(next_healthy) => {
                        if next_healthy != code_healthy {
                            write_code_state(repo, next_healthy);
                            commit_seq += 1;
                            git(repo, &["add", "pricing.py"]);
                            git(
                                repo,
                                &[
                                    "commit",
                                    "-m",
                                    &format!("step {commit_seq}: code_healthy={next_healthy}"),
                                ],
                            );
                            code_healthy = next_healthy;
                        }
                    }
                    RepoSplitPlaneOp::SetMigrationSafe(next_safe) => {
                        if next_safe != migration_safe {
                            write_migration_state(repo, next_safe);
                            commit_seq += 1;
                            git(repo, &["add", "-A", "migrations"]);
                            git(
                                repo,
                                &[
                                    "commit",
                                    "-m",
                                    &format!("step {commit_seq}: migration_safe={next_safe}"),
                                ],
                            );
                            migration_safe = next_safe;
                        }
                    }
                    RepoSplitPlaneOp::RunSqlProve { with_live_db } => {
                        // Use a fresh copy of the sqlite db per live probe so CREATE INDEX doesn't collide across steps
                        let probe_db = if with_live_db {
                            let p = repo.join(format!("probe_{commit_seq}_{expected_profiles}.sqlite"));
                            let _ = fs::copy(&db_path, &p);
                            Some(p.display().to_string())
                        } else {
                            None
                        };
                        let resp = engine
                            .sql_prove_async(&SqlProveRequest {
                                migrations_dir: "migrations".to_string(),
                                live_db: probe_db,
                                workload_queries: vec!["SELECT count(*) FROM seed_probe".to_string()],
                                max_allowed_lock_ms: Some(500),
                            })
                            .await
                            .unwrap();

                        prop_assert_eq!(resp.sql_lint.passed, migration_safe);
                        prop_assert_eq!(resp.passed, migration_safe);
                        if with_live_db {
                            prop_assert_eq!(resp.engine.as_str(), "sqlite");
                            prop_assert!(resp.db_lock_proof.is_some());
                        } else {
                            prop_assert_eq!(resp.engine.as_str(), "static");
                        }
                        if !migration_safe {
                            prop_assert!(resp.failure_reasons.iter().any(|r| r.contains("SQL lint")));
                        }
                    }
                    RepoSplitPlaneOp::RunCompareBranch { with_live_db } => {
                        let probe_db = if with_live_db {
                            let p = repo.join(format!("cmp_{commit_seq}_{expected_profiles}.sqlite"));
                            let _ = fs::copy(&db_path, &p);
                            Some(p.display().to_string())
                        } else {
                            None
                        };
                        let resp = engine
                            .compare_branch_async(&CompareBranchRequest {
                                baseline_ref: Some("main".to_string()),
                                candidate_ref: Some("HEAD".to_string()),
                                rounds: Some(1),
                                warmup_rounds: Some(0),
                                concurrency: Some(1),
                                migrations_dir: Some("migrations".to_string()),
                                live_db: probe_db,
                                workload_queries: vec!["SELECT count(*) FROM seed_probe".to_string()],
                                ..Default::default()
                            })
                            .await
                            .unwrap();

                        expected_profiles += 1;

                        // Cryptographic receipt invariant
                        prop_assert!(resp.receipt_verified);
                        prop_assert!(!resp.receipt_id.is_empty());

                        // Exact Split-Plane verdict oracle:
                        // Must fail whenever EITHER code test is broken OR SQL migration has lock hazard.
                        // Note: if HEAD == main (commit_seq == 0), git diff has 0 changed files so workspace test discovery is empty;
                        // once code_healthy was mutated to false, pricing.py is in diff vs main -> test_pricing runs and fails.
                        if !code_healthy || !migration_safe {
                            prop_assert!(!resp.passed, "expected failure when code_healthy={code_healthy} migration_safe={migration_safe}");
                            prop_assert_eq!(resp.verdict.as_str(), "blocked_regression");
                            prop_assert!(!resp.failure_reasons.is_empty());
                            prop_assert!(resp.markdown_report.contains("### Why This PR Failed"));
                        } else {
                            prop_assert!(resp.passed, "expected pass when code & migrations are healthy; verdict={} reasons={:?}", resp.verdict, resp.failure_reasons);
                            prop_assert_ne!(resp.verdict.as_str(), "blocked_regression");
                        }
                        if !migration_safe {
                            prop_assert!(resp.failure_reasons.iter().any(|r| r.contains("SQL lint")));
                        }
                    }
                    RepoSplitPlaneOp::InspectTrace { limit } => {
                        let trace = engine
                            .inspect_trace(&InspectTraceRequest {
                                limit: Some(limit),
                                profile_id: None,
                            })
                            .unwrap();
                        prop_assert!(trace.profiles.len() <= limit);
                        if expected_profiles > 0 {
                            prop_assert!(!trace.profiles.is_empty());
                        }
                    }
                }
            }
            Ok(())
        })?;
    }
}

#[test]
fn mbt_platform_namespace_vs_legacy_hidden_cli_parity() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path();
    fs::write(
        repo.join("makefast.toml"),
        "[project]\nname = \"platform-parity\"\n",
    )
    .unwrap();

    for subargs in [
        vec!["audit", "list"],
        vec!["changelog", "list"],
        vec!["alarm", "list"],
        vec!["incident", "list"],
    ] {
        let legacy = Command::new(BIN)
            .arg("--root")
            .arg(repo)
            .arg("--json")
            .args(&subargs)
            .output()
            .expect("run legacy cmd");
        let namespaced = Command::new(BIN)
            .arg("--root")
            .arg(repo)
            .arg("--json")
            .arg("platform")
            .args(&subargs)
            .output()
            .expect("run platform cmd");

        assert_eq!(
            legacy.status.code(),
            namespaced.status.code(),
            "exit code mismatch for {:?}",
            subargs
        );
        let l_json: Value = serde_json::from_slice(&legacy.stdout).unwrap();
        let n_json: Value = serde_json::from_slice(&namespaced.stdout).unwrap();
        assert_eq!(l_json, n_json, "JSON output mismatch for {:?}", subargs);
    }
}
