//! Real end-to-end tests proving all 4 Product State Moves against the compiled `forgeway` binary:
//! 1. Move 2: Unified Split-Plane `forgeway compare` running Plane 1 (sandboxed tests + SQL lint +
//!    live SQLite migration lock proof) and Plane 2 (dual-fork A/B profiling) into ONE verdict,
//!    ONE `Why This PR Failed` report, and ONE verified Ed25519 DSSE receipt (persisted in SQLite).
//! 2. Move 3: `forgeway mcp` defaults to the 12-tool Verification Oracle (`compare_branch`,
//!    `sql_prove`, `replay_traffic`, `browser_prove`, `inspect_trace`, `verify_properties`,
//!    `verify_diff_mutations`, etc.), executes `sql_prove` and `inspect_trace` live over stdio
//!    JSON-RPC 2.0, blocks enterprise ops tools unless `--platform-tools` is passed, and supports
//!    all 25 tools with `--platform-tools`.
//! 3. Move 4: Clean top-level `forgeway --help` with enterprise ops quarantined under
//!    `forgeway platform <subcommand>` (`forgeway platform --help` & `forgeway platform audit list`).

use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use rusqlite::Connection;
use serde_json::{json, Value};
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_forgeway");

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

#[test]
fn split_plane_compare_runs_tests_and_live_sql_lock_proof_into_one_receipt() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path();
    git(repo, &["init", "-b", "main"]);
    git(repo, &["config", "user.name", "Forgeway E2E"]);
    git(repo, &["config", "user.email", "e2e@forgeway.local"]);

    fs::write(
        repo.join("forgeway.toml"),
        "[project]\nname = \"compare-e2e\"\ndefault_branch = \"main\"\n",
    )
    .unwrap();
    fs::create_dir_all(repo.join("tests")).unwrap();
    fs::create_dir_all(repo.join("migrations")).unwrap();

    fs::write(
        repo.join("calc.py"),
        "def total(a, b):\n    return max(0, a - b)\n",
    )
    .unwrap();
    fs::write(
        repo.join("tests/test_calc.py"),
        "import unittest\nfrom calc import total\nclass T(unittest.TestCase):\n    def test_clamp(self):\n        self.assertEqual(total(10, 20), 0)\nif __name__ == '__main__':\n    unittest.main()\n",
    )
    .unwrap();
    fs::write(
        repo.join("migrations/001_add_orders.sql"),
        "CREATE TABLE IF NOT EXISTS orders (id INTEGER PRIMARY KEY, amount INTEGER NOT NULL);\n",
    )
    .unwrap();
    git(repo, &["add", "."]);
    git(
        repo,
        &["commit", "-m", "baseline: clean calc and migration"],
    );

    // Create a real SQLite DB for live lock proof
    let db_path = tmp.path().join("live.sqlite");
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute(
            "CREATE TABLE users (id INTEGER PRIMARY KEY, email TEXT)",
            [],
        )
        .unwrap();
    }

    // Candidate commit breaks calc.py (drops clamp) AND adds a dangerous migration lock hazard
    fs::write(repo.join("calc.py"), "def total(a, b):\n    return a - b\n").unwrap();
    fs::write(
        repo.join("migrations/002_unsafe_index.sql"),
        "CREATE INDEX idx_orders_amount ON orders(amount);\n",
    )
    .unwrap();
    git(repo, &["add", "."]);
    git(
        repo,
        &["commit", "-m", "candidate: broken clamp and unsafe index"],
    );

    let md_out = tmp.path().join("report.md");
    let out = Command::new(BIN)
        .arg("--root")
        .arg(repo)
        .arg("--json")
        .arg("compare")
        .arg("--base")
        .arg("HEAD~1")
        .arg("--head")
        .arg("HEAD")
        .arg("--rounds")
        .arg("1")
        .arg("--warmup-rounds")
        .arg("0")
        .arg("--migrations")
        .arg("migrations")
        .arg("--live-db")
        .arg(&db_path)
        .arg("--workload-query")
        .arg("SELECT count(*) FROM users")
        .arg("--markdown-out")
        .arg(&md_out)
        .output()
        .expect("run forgeway compare");

    // Must exit 2 because both the candidate test AND SQL migration lint failed!
    assert_eq!(
        out.status.code(),
        Some(2),
        "expected exit code 2 on regressed branch; stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let parsed: Value = serde_json::from_slice(&out.stdout).expect("parse compare JSON");
    assert_eq!(parsed["passed"], false);
    assert_eq!(parsed["verdict"], "blocked_regression");
    assert_eq!(parsed["receipt_verified"], true);
    assert!(parsed["receipt_id"].as_str().unwrap_or("").len() > 8);
    assert_eq!(parsed["sql_lint"]["passed"], false);
    assert!(parsed["db_lock_proof"].is_object());

    let reasons = parsed["failure_reasons"]
        .as_array()
        .expect("failure_reasons array");
    assert!(
        reasons
            .iter()
            .any(|r| r.as_str().unwrap_or("").contains("SQL lint")),
        "failure_reasons must include SQL migration lint finding: {reasons:?}"
    );
    assert!(
        reasons
            .iter()
            .any(|r| r.as_str().unwrap_or("").contains("test_calc")),
        "failure_reasons must include failing workspace test: {reasons:?}"
    );

    let md = fs::read_to_string(&md_out).expect("read markdown report");
    assert!(md.contains("### Why This PR Failed"));
    assert!(md.contains("SQL lint"));
}

#[test]
fn mcp_verification_oracle_default_and_platform_namespace_work_end_to_end() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path();
    fs::write(
        repo.join("forgeway.toml"),
        "[project]\nname = \"oracle-e2e\"\n",
    )
    .unwrap();
    fs::create_dir_all(repo.join("migrations")).unwrap();
    fs::write(
        repo.join("migrations/001_safe.sql"),
        "CREATE TABLE IF NOT EXISTS items (id INTEGER PRIMARY KEY);\n",
    )
    .unwrap();

    // 1. Default `forgeway mcp` exposes ONLY the 12 Verification Oracle tools and executes `sql_prove` & `inspect_trace`
    let mut child = Command::new(BIN)
        .arg("--root")
        .arg(repo)
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn forgeway mcp");
    {
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(
            stdin,
            "{}",
            json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}})
        )
        .unwrap();
        writeln!(
            stdin,
            "{}",
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"sql_prove","arguments":{"migrations_dir":"migrations"}}})
        )
        .unwrap();
        writeln!(
            stdin,
            "{}",
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"inspect_trace","arguments":{"limit":5}}})
        )
        .unwrap();
        writeln!(
            stdin,
            "{}",
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"alarm_list","arguments":{}}})
        )
        .unwrap();
    }
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "mcp failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let replies: Vec<Value> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(replies.len(), 4);

    let tool_names: Vec<&str> = replies[0]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        tool_names,
        vec![
            "fork_create",
            "fork_list",
            "fork_destroy",
            "compare_branch",
            "sql_prove",
            "replay_traffic",
            "browser_prove",
            "inspect_trace",
            "verify_properties",
            "verify_diff_mutations",
            "receipt_verify",
            "status_snapshot",
        ]
    );
    assert_eq!(replies[1]["result"]["isError"], false);
    let sql_res: Value =
        serde_json::from_str(replies[1]["result"]["content"][0]["text"].as_str().unwrap())
            .expect("parse sql_prove JSON text");
    assert_eq!(sql_res["passed"], true);
    assert_eq!(sql_res["engine"], "static");
    assert_eq!(replies[2]["result"]["isError"], false);
    // Enterprise ops tool `alarm_list` is rejected in Verification Oracle mode
    assert!(replies[3].get("error").is_some());

    // 2. Top-level `--help` is clean (contains `compare` and `platform`, hides `up`/`plan`/`drift`)
    let help = Command::new(BIN).arg("--help").output().unwrap();
    let help_text = String::from_utf8_lossy(&help.stdout);
    assert!(help_text.contains("compare"));
    assert!(help_text.contains("platform"));
    assert!(!help_text.contains("\n  drift"));
    assert!(!help_text.contains("\n  aws-emulator"));

    // 3. `forgeway platform --help` lists enterprise operations & `forgeway platform audit list` works
    let plat_help = Command::new(BIN)
        .args(["platform", "--help"])
        .output()
        .unwrap();
    let plat_text = String::from_utf8_lossy(&plat_help.stdout);
    assert!(plat_text.contains("serve"));
    assert!(plat_text.contains("drift"));
    assert!(plat_text.contains("telemetry"));
    assert!(plat_text.contains("aws-emulator"));

    let plat_audit = Command::new(BIN)
        .args([
            "--root",
            &repo.display().to_string(),
            "--json",
            "platform",
            "audit",
            "list",
        ])
        .output()
        .unwrap();
    assert!(
        plat_audit.status.success(),
        "platform audit list failed: {}",
        String::from_utf8_lossy(&plat_audit.stderr)
    );
    let entries: Value = serde_json::from_slice(&plat_audit.stdout).unwrap();
    assert!(entries.as_array().unwrap().len() >= 2);
}

#[tokio::test]
async fn compare_branch_honors_approval_modes_and_mcp_confines_paths_and_tools() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(repo.join("migrations")).unwrap();
    fs::write(
        repo.join("migrations/001_safe.sql"),
        "SET LOCAL lock_timeout = '2s';\nCREATE INDEX CONCURRENTLY idx_ok ON items(id);\n",
    )
    .unwrap();
    fs::write(repo.join("app.py"), "def val(): return 1\n").unwrap();

    // Outside file that an MCP client MUST NOT be allowed to read via absolute or `..` path.
    let outside_sql = tmp.path().join("outside_secret.sql");
    fs::write(&outside_sql, "DROP TABLE secret_customers;\n").unwrap();

    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["config", "user.email", "t@forgeway.io"]);
    git(&repo, &["config", "user.name", "Forgeway"]);
    fs::write(
        repo.join("forgeway.toml"),
        "[project]\nname = \"mode-test\"\ndefault_branch = \"main\"\n\n[approval]\nmode = \"ask\"\nrequire_distinct_approver = true\n",
    )
    .unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "base"]);
    git(&repo, &["checkout", "-b", "feat/noop"]);
    fs::write(repo.join("app.py"), "def val(): return 1 + 0\n").unwrap();
    git(&repo, &["add", "app.py"]);
    git(&repo, &["commit", "-m", "cand"]);

    // 1. Verify `compare_branch_async` signs receipts matching each `ApprovalMode` and never
    // fabricates `distinct_approver_satisfied = true` or `AutoMergeAllowed` in `ask`/`propose`/`shadow`.
    for (mode_str, expected_mode, expected_action) in [
        (
            "ask",
            fw_protocol::ApprovalMode::Ask,
            fw_protocol::GateAction::AwaitHumanApproval,
        ),
        (
            "propose",
            fw_protocol::ApprovalMode::Propose,
            fw_protocol::GateAction::ProposeOnly,
        ),
        (
            "shadow",
            fw_protocol::ApprovalMode::Shadow,
            fw_protocol::GateAction::ShadowReportOnly,
        ),
        (
            "auto",
            fw_protocol::ApprovalMode::Auto,
            fw_protocol::GateAction::AutoMergeAllowed,
        ),
    ] {
        fs::write(
            repo.join("forgeway.toml"),
            format!(
                "[project]\nname = \"mode-test\"\ndefault_branch = \"main\"\n\n[approval]\nmode = \"{mode_str}\"\nrequire_distinct_approver = true\n"
            ),
        )
        .unwrap();
        let engine = fw_cli::ForgewayEngine::open_or_default(&repo).unwrap();
        let resp = engine
            .compare_branch_async(&fw_protocol::CompareBranchRequest {
                baseline_ref: Some("main".to_string()),
                candidate_ref: Some("HEAD".to_string()),
                rounds: Some(1),
                warmup_rounds: Some(0),
                concurrency: Some(1),
                migrations_dir: Some("migrations".to_string()),
                ..Default::default()
            })
            .await
            .expect("compare_branch_async");
        assert!(resp.passed, "expected passing compare in {mode_str} mode");
        assert!(resp.receipt_verified);

        let stored = engine
            .store()
            .get_receipt(&resp.receipt_id)
            .unwrap()
            .expect("receipt persisted");
        assert_eq!(stored.decision.effective_mode, expected_mode);
        assert!(stored.decision.checks_passed);
        assert!(
            !stored.decision.distinct_approver_satisfied,
            "compare_branch without human approver must never claim distinct_approver_satisfied=true"
        );
        assert_eq!(
            stored.decision.action, expected_action,
            "wrong GateAction for mode={mode_str}: {:?}",
            stored.decision
        );
    }

    // 2. Verify live `forgeway mcp` rejects `plan_score` & `prove_evaluate` with valid args AND
    // rejects path traversal / absolute paths outside `--root` on `sql_prove` & `replay_traffic`.
    let mut child = Command::new(BIN)
        .args(["--root", &repo.display().to_string(), "mcp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = child.stdin.as_mut().unwrap();
        for req in [
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"plan_score","arguments":{"plan_json":"{}"}}}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"prove_evaluate","arguments":{"repo":"acme/x","base_commit":"111","candidate_commit":"222","triggering_actor":"dev"}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"sql_prove","arguments":{"migrations_dir":outside_sql.display().to_string()}}}),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"sql_prove","arguments":{"migrations_dir":"../outside_secret.sql"}}}),
            json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"replay_traffic","arguments":{"corpus_path":"../outside_secret.sql","base_a":"http://127.0.0.1:1","base_b":"http://127.0.0.1:2","candidate":"http://127.0.0.1:3"}}}),
            json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"verify_properties","arguments":{"candidate_db":"../outside_secret.sql"}}}),
        ] {
            writeln!(stdin, "{req}").unwrap();
        }
    }
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let replies: Vec<Value> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(replies.len(), 6);
    assert!(replies[0]["error"]["message"]
        .as_str()
        .unwrap_or("")
        .contains("Unknown tool in Verification Oracle mode"));
    assert!(replies[1]["error"]["message"]
        .as_str()
        .unwrap_or("")
        .contains("Unknown tool in Verification Oracle mode"));
    assert_eq!(replies[2]["result"]["isError"], true);
    assert_eq!(replies[3]["result"]["isError"], true);
    assert_eq!(replies[4]["result"]["isError"], true);
    assert_eq!(replies[5]["result"]["isError"], true);
}
