//! End-to-end Phase 3 verification tests:
//! 1. Diff-Scoped Parallel CoW Mutation Gate (`--mutate` / `verify_diff_mutations`):
//!    - Catches a surviving boundary mutant (`>=` -> `<` / `==` -> `!=`) when a PR adds a guard
//!      with a weak test that never exercises the boundary.
//!    - Passes (`100%` killed) once a real boundary test is added, without dirtying `git status`.
//! 2. Sandboxed External Prover Attestation (`[[verify.suites]]`):
//!    - Executes configured property/formal suites inside Makefast's network-denied OS sandbox,
//!      records `output_sha256` in `prover_attestations`, binds it into the signed Ed25519 DSSE
//!      receipt, and blocks `compare_branch` if any suite exits non-zero.
//! 3. Live 12-Tool `makefast mcp` Verification Oracle:
//!    - Verifies `verify_properties` and `verify_diff_mutations` execute end-to-end over stdio
//!      JSON-RPC 2.0 against a real git repository and SQLite database.

use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use mf_cli::MakefastEngine;
use mf_protocol::{CompareBranchRequest, VerifyDiffMutationsRequest};
use rusqlite::Connection;
use serde_json::{json, Value};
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn diff_mutation_gate_catches_weak_test_and_prover_suites_bind_into_dsse_receipt() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path();
    git(repo, &["init", "-b", "main"]);
    git(repo, &["config", "user.name", "Makefast E2E"]);
    git(repo, &["config", "user.email", "e2e@makefast.local"]);

    fs::write(
        repo.join("makefast.toml"),
        r#"[project]
name = "mutation-e2e"
default_branch = "main"

[verify]
mutate_diff = true
max_mutants = 8
min_mutation_score_pct = 100.0

[[verify.suites]]
name = "algebraic-discount-check"
kind = "property"
command = "PYTHONPATH=. python3 -c 'import billing; assert all(billing.final_total(t, d) >= 0 for t in [0, 50, 100] for d in [0, 50, 200])'"
"#,
    )
    .unwrap();

    fs::create_dir_all(repo.join("tests")).unwrap();
    fs::write(
        repo.join("billing.py"),
        "def final_total(subtotal, discount):\n    return max(0, subtotal - discount)\n",
    )
    .unwrap();
    fs::write(
        repo.join("tests/test_billing.py"),
        "import unittest\nimport billing\n\nclass BillingTests(unittest.TestCase):\n    def test_basic(self):\n        self.assertEqual(billing.final_total(100, 20), 80)\n",
    )
    .unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "-m", "baseline billing"]);

    // Candidate adds a VIP cap branch (`if subtotal >= 1000 and vip:`) WITHOUT adding any VIP test!
    git(repo, &["checkout", "-b", "feat/vip-cap"]);
    fs::write(
        repo.join("billing.py"),
        "def final_total(subtotal, discount, vip=False):\n    if subtotal >= 1000 and vip:\n        return max(0, subtotal - discount - 50)\n    return max(0, subtotal - discount)\n",
    )
    .unwrap();
    git(repo, &["add", "billing.py"]);
    git(repo, &["commit", "-m", "add untested vip branch"]);

    let engine = MakefastEngine::open_or_default(repo).unwrap();

    // 1. `compare_branch` MUST fail because mutants on `if subtotal >= 1000 and vip:` survive!
    let weak_resp = engine
        .compare_branch_async(&CompareBranchRequest {
            baseline_ref: Some("main".to_string()),
            candidate_ref: Some("HEAD".to_string()),
            rounds: Some(1),
            warmup_rounds: Some(0),
            concurrency: Some(1),
            ..Default::default()
        })
        .await
        .expect("compare_branch with weak test");

    assert!(
        !weak_resp.passed,
        "expected compare_branch to block surviving diff mutants: {:?}",
        weak_resp.diff_mutations
    );
    assert_eq!(weak_resp.verdict, "blocked_regression");
    assert!(weak_resp.receipt_verified);

    let mut_rep = weak_resp
        .diff_mutations
        .as_ref()
        .expect("diff_mutations report");
    assert!(mut_rep.total_mutants >= 2);
    assert!(mut_rep.survived_mutants >= 1);
    assert!(
        weak_resp
            .failure_reasons
            .iter()
            .any(|r| r.contains("Surviving mutant") && r.contains("billing.py")),
        "failure_reasons must pinpoint surviving mutant file:line, got: {:?}",
        weak_resp.failure_reasons
    );

    // Prover suite ran inside the network-denied sandbox and recorded a SHA-256 digest!
    assert_eq!(weak_resp.prover_attestations.len(), 1);
    let att = &weak_resp.prover_attestations[0];
    assert_eq!(att.name, "algebraic-discount-check");
    assert!(att.passed);
    assert!(att.network_denied);
    assert_eq!(att.output_sha256.len(), 64);

    // 2. Now strengthen `tests/test_billing.py` to test exact boundary `1000`, `999`, and `vip=False/True`!
    fs::write(
        repo.join("tests/test_billing.py"),
        r#"import unittest
import billing

class BillingTests(unittest.TestCase):
    def test_basic_and_vip_boundaries(self):
        self.assertEqual(billing.final_total(100, 20, False), 80)
        self.assertEqual(billing.final_total(1000, 100, True), 850)
        self.assertEqual(billing.final_total(999, 100, True), 899)
        self.assertEqual(billing.final_total(1200, 100, False), 1100)
        self.assertEqual(billing.final_total(40, 10, True), 30)
"#,
    )
    .unwrap();
    git(repo, &["add", "tests/test_billing.py"]);
    git(repo, &["commit", "-m", "strengthen vip boundary tests"]);

    let strong_mut = engine
        .verify_diff_mutations_async(&VerifyDiffMutationsRequest {
            baseline_ref: Some("main".to_string()),
            candidate_ref: Some("HEAD".to_string()),
            max_mutants: Some(8),
            min_mutation_score_pct: Some(100.0),
            test_cmd: None,
        })
        .await
        .expect("verify_diff_mutations with strong tests");

    assert!(
        strong_mut.passed,
        "all diff mutants must be killed by boundary tests: {:?}",
        strong_mut.report
    );
    assert_eq!(strong_mut.report.survived_mutants, 0);
    assert_eq!(strong_mut.report.mutation_score_pct, 100.0);

    // Verify repository working tree stayed completely clean (ignoring `.makefast/`).
    let status = Command::new("git")
        .current_dir(repo)
        .args(["status", "--porcelain"])
        .output()
        .unwrap();
    let dirty: Vec<&str> = std::str::from_utf8(&status.stdout)
        .unwrap()
        .lines()
        .filter(|l| !l.contains(".makefast"))
        .collect();
    assert!(
        dirty.is_empty(),
        "CoW mutation forks must never dirty git working tree: {dirty:?}"
    );
}

#[test]
fn live_makefast_mcp_stdio_executes_verify_properties_and_verify_diff_mutations() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path();
    git(repo, &["init", "-b", "main"]);
    git(repo, &["config", "user.name", "Makefast MCP"]);
    git(repo, &["config", "user.email", "mcp@makefast.local"]);

    fs::write(
        repo.join("makefast.toml"),
        r#"[project]
name = "mcp-math-oracle"
default_branch = "main"

[[invariants]]
name = "non-negative-ledger"
sql = "SELECT COUNT(*) = 0 FROM accounts WHERE balance < 0"
"#,
    )
    .unwrap();

    // Seed Base-A and Candidate SQLite DBs inside workspace
    {
        let c1 = Connection::open(repo.join("base.sqlite")).unwrap();
        c1.execute_batch(
            "CREATE TABLE accounts (id INTEGER PRIMARY KEY, balance INTEGER NOT NULL);
             INSERT INTO accounts (id, balance) VALUES (1, 500);",
        )
        .unwrap();

        let c2 = Connection::open(repo.join("cand.sqlite")).unwrap();
        c2.execute_batch(
            "CREATE TABLE accounts (id INTEGER PRIMARY KEY, balance INTEGER NOT NULL);
             INSERT INTO accounts (id, balance) VALUES (1, 500);",
        )
        .unwrap();
    }

    fs::create_dir_all(repo.join("tests")).unwrap();
    fs::write(
        repo.join("guard.py"),
        "def allow(amount):\n    return amount > 0\n",
    )
    .unwrap();
    fs::write(
        repo.join("tests/test_guard.py"),
        "import unittest, guard\nclass T(unittest.TestCase):\n    def test_g(self):\n        self.assertTrue(guard.allow(1))\n        self.assertFalse(guard.allow(0))\n        self.assertFalse(guard.allow(-1))\n",
    )
    .unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "-m", "base"]);

    git(repo, &["checkout", "-b", "feat/limit"]);
    fs::write(
        repo.join("guard.py"),
        "def allow(amount):\n    return amount > 0 and amount <= 1000\n",
    )
    .unwrap();
    fs::write(
        repo.join("tests/test_guard.py"),
        "import unittest, guard\nclass T(unittest.TestCase):\n    def test_g(self):\n        self.assertTrue(guard.allow(1))\n        self.assertTrue(guard.allow(1000))\n        self.assertFalse(guard.allow(1001))\n        self.assertFalse(guard.allow(0))\n",
    )
    .unwrap();
    git(repo, &["add", "guard.py", "tests/test_guard.py"]);
    git(repo, &["commit", "-m", "add upper bound"]);

    let mut child = Command::new(BIN)
        .args(["--root", &repo.display().to_string(), "mcp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn makefast mcp");
    {
        let stdin = child.stdin.as_mut().unwrap();
        for req in [
            json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}),
            json!({
                "jsonrpc":"2.0",
                "id":2,
                "method":"tools/call",
                "params":{
                    "name":"verify_properties",
                    "arguments":{
                        "base_a_db":"base.sqlite",
                        "candidate_db":"cand.sqlite"
                    }
                }
            }),
            json!({
                "jsonrpc":"2.0",
                "id":3,
                "method":"tools/call",
                "params":{
                    "name":"verify_diff_mutations",
                    "arguments":{
                        "baseline_ref":"main",
                        "candidate_ref":"HEAD",
                        "max_mutants":6,
                        "min_mutation_score_pct":100.0
                    }
                }
            }),
        ] {
            writeln!(stdin, "{req}").unwrap();
        }
    }

    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "makefast mcp failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let replies: Vec<Value> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(replies.len(), 3);

    assert_eq!(replies[0]["result"]["tools"].as_array().unwrap().len(), 12);

    assert_eq!(replies[1]["result"]["isError"], false);
    let vp: Value =
        serde_json::from_str(replies[1]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(vp["passed"], true);
    assert_eq!(vp["db_post_state_diff"]["passed"], true);
    assert_eq!(vp["invariants"]["passed"], true);
    assert_eq!(vp["invariants"]["passed_rules"], 1);

    assert_eq!(replies[2]["result"]["isError"], false);
    let vm: Value =
        serde_json::from_str(replies[2]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(vm["passed"], true);
    assert_eq!(vm["report"]["survived_mutants"], 0);
}
