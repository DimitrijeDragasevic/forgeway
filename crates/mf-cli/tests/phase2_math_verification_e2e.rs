use std::fs;
use std::path::Path;
use std::process::Command;

use mf_cli::MakefastEngine;
use mf_protocol::CompareBranchRequest;
use rusqlite::Connection;
use tempfile::tempdir;

fn run_git(dir: &Path, args: &[&str]) {
    let st = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .status()
        .expect("git");
    assert!(st.success(), "git {:?} failed", args);
}

fn seed_voucher_db(path: &Path) {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(
        "CREATE TABLE vouchers (
             id TEXT PRIMARY KEY,
             claimed INTEGER NOT NULL,
             claim_count INTEGER NOT NULL
         );
         INSERT INTO vouchers (id, claimed, claim_count) VALUES ('v1', 0, 0);",
    )
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn compare_branch_auto_boots_plane1_cow_fork_and_catches_race_then_passes_when_atomic() {
    let dir = tempdir().unwrap();
    let root = dir.path();

    run_git(root, &["init"]);
    run_git(root, &["config", "user.email", "race@makefast.dev"]);
    run_git(root, &["config", "user.name", "Makefast Race Prover"]);

    seed_voucher_db(&root.join("vouchers.sqlite"));

    let toml = r#"[project]
name = "voucher-service"

[verify]
explore_properties = true
explore_cases = 8
prove_races = true
race_concurrency = 4

[[invariants]]
name = "voucher-claimed-at-most-once"
sql = "SELECT claim_count <= 1 FROM vouchers WHERE id = 'v1'"
"#;
    fs::write(root.join("makefast.toml"), toml).unwrap();

    // Baseline atomic Python server
    let atomic_py = r#"import http.server, json, os, sqlite3

PORT = int(os.environ.get("PORT", "8080"))
DB_PATH = os.path.join(os.path.dirname(__file__), "vouchers.sqlite")

class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path.startswith("/health") or self.path.startswith("/api/vouchers"):
            conn = sqlite3.connect(DB_PATH, timeout=5.0)
            cnt = conn.execute("SELECT claim_count FROM vouchers WHERE id = 'v1'").fetchone()[0]
            conn.close()
            raw = json.dumps({"ok": True, "claim_count": cnt}).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(raw)))
            self.end_headers()
            self.wfile.write(raw)
        else:
            self.send_response(404)
            self.end_headers()

    def do_POST(self):
        n = int(self.headers.get("Content-Length", "0"))
        if n > 0:
            _ = self.rfile.read(n)
        if self.path.startswith("/api/claim"):
            conn = sqlite3.connect(DB_PATH, timeout=5.0)
            cur = conn.execute("UPDATE vouchers SET claimed = 1, claim_count = claim_count + 1 WHERE id = 'v1' AND claimed = 0")
            conn.commit()
            updated = cur.rowcount
            conn.close()
            st = 200 if updated == 1 else 409
            raw = json.dumps({"claimed": updated == 1}).encode()
            self.send_response(st)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(raw)))
            self.end_headers()
            self.wfile.write(raw)
        else:
            self.send_response(404)
            self.end_headers()

    def log_message(self, *args):
        pass

if __name__ == "__main__":
    http.server.ThreadingHTTPServer(("127.0.0.1", PORT), H).serve_forever()
"#;
    fs::write(root.join("server.py"), atomic_py).unwrap();
    run_git(root, &["add", "."]);
    run_git(root, &["commit", "-m", "baseline atomic voucher server"]);

    // Candidate introduces a classic TOCTOU check-then-act race!
    let racy_py = r#"import http.server, json, os, sqlite3, time

PORT = int(os.environ.get("PORT", "8080"))
DB_PATH = os.path.join(os.path.dirname(__file__), "vouchers.sqlite")

class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path.startswith("/health") or self.path.startswith("/api/vouchers"):
            conn = sqlite3.connect(DB_PATH, timeout=5.0)
            cnt = conn.execute("SELECT claim_count FROM vouchers WHERE id = 'v1'").fetchone()[0]
            conn.close()
            raw = json.dumps({"ok": True, "claim_count": cnt}).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(raw)))
            self.end_headers()
            self.wfile.write(raw)
        else:
            self.send_response(404)
            self.end_headers()

    def do_POST(self):
        n = int(self.headers.get("Content-Length", "0"))
        if n > 0:
            _ = self.rfile.read(n)
        if self.path.startswith("/api/claim"):
            conn = sqlite3.connect(DB_PATH, timeout=5.0)
            claimed = conn.execute("SELECT claimed FROM vouchers WHERE id = 'v1'").fetchone()[0]
            conn.close()
            if claimed != 0:
                raw = b'{"claimed":false}'
                self.send_response(409)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(raw)))
                self.end_headers()
                self.wfile.write(raw)
                return
            time.sleep(0.03)
            conn2 = sqlite3.connect(DB_PATH, timeout=5.0)
            conn2.execute("UPDATE vouchers SET claimed = 1, claim_count = claim_count + 1 WHERE id = 'v1'")
            conn2.commit()
            conn2.close()
            raw = b'{"claimed":true}'
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(raw)))
            self.end_headers()
            self.wfile.write(raw)
        else:
            self.send_response(404)
            self.end_headers()

    def log_message(self, *args):
        pass

if __name__ == "__main__":
    http.server.ThreadingHTTPServer(("127.0.0.1", PORT), H).serve_forever()
"#;
    fs::write(root.join("server.py"), racy_py).unwrap();

    let engine = MakefastEngine::open_or_default(root).unwrap();
    let racy_resp = engine
        .compare_branch_async(&CompareBranchRequest {
            feature_name: Some("racy-voucher-claim".to_string()),
            rounds: Some(2),
            warmup_rounds: Some(0),
            concurrency: Some(1),
            start_cmd: Some("python3 server.py".to_string()),
            health_path: Some("/health".to_string()),
            extra_endpoints: vec![
                "GET /api/vouchers".to_string(),
                "POST /api/claim".to_string(),
            ],
            ..Default::default()
        })
        .await
        .unwrap();

    assert!(
        !racy_resp.passed,
        "expected racy server to fail compare_branch: {:?}",
        racy_resp.failure_reasons
    );
    assert_eq!(racy_resp.verdict, "blocked_regression");
    assert!(racy_resp.receipt_verified);
    let rp = racy_resp.race_proof.as_ref().expect("race_proof attached");
    assert!(!rp.passed);
    assert!(!rp.anomalies.is_empty());

    // Ensure the user's real working-tree SQLite DB was NEVER mutated (`claim_count` is still 0)!
    let ws_conn = Connection::open(root.join("vouchers.sqlite")).unwrap();
    let ws_count: i64 = ws_conn
        .query_row(
            "SELECT claim_count FROM vouchers WHERE id = 'v1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        ws_count, 0,
        "Plane 1 CoW fork must leave workspace DB untouched"
    );

    // Restore atomic SQL implementation -> compare_branch passes!
    fs::write(root.join("server.py"), atomic_py).unwrap();
    let clean_resp = engine
        .compare_branch_async(&CompareBranchRequest {
            feature_name: Some("atomic-voucher-claim".to_string()),
            rounds: Some(2),
            warmup_rounds: Some(0),
            concurrency: Some(1),
            start_cmd: Some("python3 server.py".to_string()),
            health_path: Some("/health".to_string()),
            extra_endpoints: vec![
                "GET /api/vouchers".to_string(),
                "POST /api/claim".to_string(),
            ],
            ..Default::default()
        })
        .await
        .unwrap();

    assert!(
        clean_resp.passed,
        "expected atomic server to pass: {:?}",
        clean_resp.failure_reasons
    );
    assert!(clean_resp.race_proof.as_ref().unwrap().passed);
    assert!(clean_resp.property_exploration.as_ref().unwrap().passed);
}
