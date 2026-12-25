#![allow(dead_code)]
//! Shared Multi-User Journey Matrix, Clean-Room Installer, FizzBuzz Polyglot Fixture,
//! Ephemeral PostgreSQL, and Obs/Eval/Opt Verification Framework.
//!
//! Every journey installs the real compiled `forgeway` binary into a clean-room
//! `$HOME/.local/bin/forgeway`, runs under `env_clear()` with only minimal real-user
//! environment variables, executes real apps (Python, Node.js, Go, FizzBuzz, PostgreSQL,
//! Chrome CDP, OTLP gateway, AWS emulator), and enforces zero-mock cross-surface parity
//! across CLI, MCP, Web Console UI, SQLite state, and signed Ed25519 DSSE receipts.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tempfile::TempDir;

pub const CARGO_BIN: &str = env!("CARGO_BIN_EXE_forgeway");

/// Mathematical ground-truth FizzBuzz oracle used across E2E journeys and property fuzzers.
pub fn canonical_fizzbuzz(n: i64) -> String {
    if n % 15 == 0 {
        "FizzBuzz".to_string()
    } else if n % 3 == 0 {
        "Fizz".to_string()
    } else if n % 5 == 0 {
        "Buzz".to_string()
    } else {
        n.to_string()
    }
}

/// Fault modes injected into FizzBuzz fixtures to prove positive & negative discrimination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FizzBuzzFault {
    Clean,
    MissingFizzBuzz15,
    SwappedFizzAndBuzz,
    OffByOne,
    SlowLatency,
    VisualShift,
}

/// SQL migration states for testing static linting and live SQLite/PostgreSQL lock proving.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SqlMigrationState {
    SafeInit,
    SafeConcurrentIndex,
    UnsafeLockingIndex,
    UnsafeDropColumn,
    UnsafeDoBlock,
}

/// Captures exit code, stdout, stderr, and wall duration for a CLI invocation.
#[derive(Debug, Clone)]
pub struct CmdResult {
    pub status_code: Option<i32>,
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
    pub duration_ms: u64,
}

impl CmdResult {
    pub fn from_output(out: Output, elapsed: Duration) -> Self {
        Self {
            status_code: out.status.code(),
            success: out.status.success(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            duration_ms: elapsed.as_millis() as u64,
        }
    }

    pub fn parse_json(&self, ctx: &str) -> Value {
        serde_json::from_str(&self.stdout).unwrap_or_else(|e| {
            panic!(
                "{ctx}: invalid JSON ({e})\ncode={:?}\nstdout:\n{}\nstderr:\n{}",
                self.status_code, self.stdout, self.stderr
            )
        })
    }
}

/// RAII child-process guard ensuring spawned daemons/servers are always killed and reaped.
pub struct ChildGuard {
    child: Option<Child>,
    label: String,
}

impl ChildGuard {
    pub fn new(child: Child, label: impl Into<String>) -> Self {
        Self {
            child: Some(child),
            label: label.into(),
        }
    }

    pub fn stop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Allocates a free ephemeral loopback TCP port on `127.0.0.1`.
pub fn alloc_free_port() -> u16 {
    let sock = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    sock.local_addr().expect("local_addr").port()
}

/// Structured cell result emitted to `FORGEWAY_JOURNEY_METRICS_FILE` (NDJSON) when configured.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MatrixCellRecord {
    pub cell_id: String,
    pub persona: String,
    pub stack: String,
    pub surface: String,
    pub fault_mode: String,
    pub obs_verified: bool,
    pub eval_verified: bool,
    pub opt_verified: bool,
    pub passed: bool,
    pub duration_ms: u64,
    pub notes: String,
}

/// Extended record including explicit sub-journey / sub-test counts for combinatorial matrix suites.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CombinatorialCellRecord {
    pub cell_id: String,
    pub persona: String,
    pub stack: String,
    pub surface: String,
    pub fault_mode: String,
    pub sub_tests: usize,
    pub obs_verified: bool,
    pub eval_verified: bool,
    pub opt_verified: bool,
    pub passed: bool,
    pub duration_ms: u64,
    pub notes: String,
}

/// Appends a combinatorial matrix cell verdict with its executed `sub_tests` count.
pub fn record_combinatorial_cell(record: &CombinatorialCellRecord) {
    if let Ok(path) = std::env::var("FORGEWAY_JOURNEY_METRICS_FILE") {
        if !path.trim().is_empty() {
            if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(&path) {
                if let Ok(line) = serde_json::to_string(record) {
                    let _ = writeln!(file, "{line}");
                }
            }
        }
    }
}

/// Appends a matrix cell verdict when `FORGEWAY_JOURNEY_METRICS_FILE` is set by `harness/run-journeys.sh`.
pub fn record_matrix_cell(record: &MatrixCellRecord) {
    if let Ok(path) = std::env::var("FORGEWAY_JOURNEY_METRICS_FILE") {
        if !path.trim().is_empty() {
            if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(&path) {
                if let Ok(line) = serde_json::to_string(record) {
                    let _ = writeln!(file, "{line}");
                }
            }
        }
    }
}

/// Simulates a brand-new end user who installed `forgeway` into `$HOME/.local/bin/forgeway`
/// with a completely scrubbed environment (`env_clear()`), clean `HOME`, clean `TMPDIR`,
/// and a real git project workspace.
pub struct InstalledUserEnv {
    _root_tmp: TempDir,
    pub home_dir: PathBuf,
    pub tmp_dir: PathBuf,
    pub bin_dir: PathBuf,
    pub installed_bin: PathBuf,
    pub repo_dir: PathBuf,
    pub clean_path: String,
}

impl InstalledUserEnv {
    pub fn new(user_slug: &str) -> Self {
        let root_tmp = TempDir::new().expect("create clean-room user tempdir");
        let base = root_tmp.path().join(user_slug);
        let home_dir = base.join("home");
        let tmp_dir = base.join("tmp");
        let bin_dir = home_dir.join(".local/bin");
        let repo_dir = base.join("repo");

        fs::create_dir_all(&bin_dir).expect("create ~/.local/bin");
        fs::create_dir_all(&tmp_dir).expect("create clean TMPDIR");
        fs::create_dir_all(&repo_dir).expect("create repo dir");

        let bin_name = if cfg!(windows) {
            "forgeway.exe"
        } else {
            "forgeway"
        };
        let installed_bin = bin_dir.join(bin_name);
        fs::copy(CARGO_BIN, &installed_bin)
            .expect("install forgeway binary into clean ~/.local/bin");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(&installed_bin).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&installed_bin, perms).unwrap();
        }

        // Real-user minimal PATH: installed bin first, then standard system toolchains (no target/debug).
        let clean_path = format!(
            "{}:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin",
            bin_dir.display()
        );

        Self {
            _root_tmp: root_tmp,
            home_dir,
            tmp_dir,
            bin_dir,
            installed_bin,
            repo_dir,
            clean_path,
        }
    }

    /// Builds a `Command` executing the installed `forgeway` binary in a scrubbed real-user env.
    pub fn clean_command(&self) -> Command {
        let mut cmd = Command::new(&self.installed_bin);
        cmd.env_clear();
        cmd.env("HOME", &self.home_dir);
        cmd.env("TMPDIR", &self.tmp_dir);
        cmd.env("PATH", &self.clean_path);
        cmd.env("LANG", "C.UTF-8");
        cmd.env("LC_ALL", "C.UTF-8");
        cmd.env("USER", "forgeway-user");
        cmd
    }

    /// Runs `forgeway --root <repo> --no-prompt [--json] <args...>` as an installed user.
    pub fn run(&self, json: bool, args: &[&str]) -> CmdResult {
        let start = Instant::now();
        let mut cmd = self.clean_command();
        cmd.current_dir(&self.repo_dir);
        cmd.arg("--root").arg(&self.repo_dir).arg("--no-prompt");
        if json {
            cmd.arg("--json");
        }
        cmd.args(args);
        let out = cmd.output().expect("spawn installed forgeway binary");
        CmdResult::from_output(out, start.elapsed())
    }

    /// Runs `forgeway <args...>` directly (e.g., `--help`, `--version`, or current-dir invocation).
    pub fn run_raw(&self, cwd: &Path, args: &[&str]) -> CmdResult {
        let start = Instant::now();
        let mut cmd = self.clean_command();
        cmd.current_dir(cwd);
        cmd.args(args);
        let out = cmd.output().expect("spawn installed forgeway raw");
        CmdResult::from_output(out, start.elapsed())
    }

    /// Runs `forgeway` with a deliberately restricted PATH (simulating missing optional tools).
    pub fn run_with_restricted_path(&self, args: &[&str]) -> CmdResult {
        let start = Instant::now();
        let mut cmd = self.clean_command();
        cmd.current_dir(&self.repo_dir);
        cmd.env("PATH", format!("{}:/usr/bin:/bin", self.bin_dir.display()));
        cmd.arg("--root").arg(&self.repo_dir).arg("--no-prompt");
        cmd.args(args);
        let out = cmd.output().expect("spawn forgeway with restricted PATH");
        CmdResult::from_output(out, start.elapsed())
    }

    /// Spawns a long-running `forgeway` daemon (`ui`, `platform serve`, `platform telemetry gateway`,
    /// `platform aws-emulator`, `mcp --http`) and waits until it prints `http://127.0.0.1:<port>`.
    pub fn spawn_daemon(&self, args: &[&str], label: &str) -> (ChildGuard, SocketAddr) {
        let mut cmd = self.clean_command();
        cmd.arg("--root")
            .arg(&self.repo_dir)
            .arg("--no-prompt")
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = cmd
            .spawn()
            .unwrap_or_else(|e| panic!("spawn daemon `{label}` failed: {e}"));

        let stdout = child.stdout.take().expect("daemon stdout");
        let stderr = child.stderr.take().expect("daemon stderr");
        let (tx, rx) = mpsc::channel::<Result<SocketAddr, String>>();

        let spawn_reader = |stream: Box<dyn std::io::Read + Send>,
                            tx: mpsc::Sender<Result<SocketAddr, String>>,
                            stream_name: &'static str| {
            std::thread::spawn(move || {
                let reader = BufReader::new(stream);
                let mut lines = Vec::new();
                for line_res in reader.lines() {
                    let Ok(line) = line_res else { break };
                    if let Some(pos) = line.find("http://") {
                        let candidate = line[pos + "http://".len()..]
                            .split_whitespace()
                            .next()
                            .unwrap_or("")
                            .split('/')
                            .next()
                            .unwrap_or("")
                            .trim_end_matches([',', ')', '.', '"', '\'']);
                        if let Ok(addr) = candidate.parse::<SocketAddr>() {
                            let _ = tx.send(Ok(addr));
                            return;
                        }
                    }
                    if lines.len() < 25 {
                        lines.push(line);
                    }
                }
                let _ = tx.send(Err(format!(
                    "{stream_name} closed before URL (tail: {})",
                    lines.join(" | ")
                )));
            });
        };

        spawn_reader(Box::new(stdout), tx.clone(), "stdout");
        spawn_reader(Box::new(stderr), tx, "stderr");

        let guard = ChildGuard::new(child, label);
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut errors = Vec::new();
        while Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(remaining) {
                Ok(Ok(addr)) => return (guard, addr),
                Ok(Err(e)) => {
                    errors.push(e);
                    if errors.len() >= 2 {
                        panic!(
                            "daemon `{label}` exited before binding: {}",
                            errors.join("; ")
                        );
                    }
                }
                Err(_) => break,
            }
        }
        panic!(
            "timed out waiting for daemon `{label}` to bind (errors: {})",
            errors.join("; ")
        );
    }

    /// Runs `git <args...>` inside `self.repo_dir`.
    pub fn git(&self, args: &[&str]) {
        git_in(&self.repo_dir, args);
    }

    /// Verifies an Ed25519 receipt file passes `platform receipt-verify` AND a 1-byte tampered
    /// copy fails verification (positive + negative control).
    pub fn verify_receipt_with_tamper_control(&self, receipt_path: &Path) {
        let valid = self.run(
            true,
            &[
                "platform",
                "receipt-verify",
                &receipt_path.display().to_string(),
            ],
        );
        assert!(
            valid.success,
            "valid receipt failed verification: stdout={} stderr={}",
            valid.stdout, valid.stderr
        );
        let parsed = valid.parse_json("receipt-verify valid");
        assert_eq!(parsed["verified"], true, "expected verified=true: {parsed}");

        // Negative control: tamper with a payload byte inside the receipt JSON
        let raw = fs::read_to_string(receipt_path).expect("read receipt");
        let tampered = if raw.contains("payload") {
            raw.replacen("e", "f", 1)
        } else {
            format!("{raw} ")
        };
        let tampered_path = self.tmp_dir.join("tampered-receipt.json");
        fs::write(&tampered_path, tampered).expect("write tampered receipt");

        let bad = self.run(
            true,
            &[
                "platform",
                "receipt-verify",
                &tampered_path.display().to_string(),
            ],
        );
        assert!(
            !bad.success,
            "negative control FAILED: tampered receipt unexpectedly verified! stdout={}",
            bad.stdout
        );
    }

    /// Ensures clean-room `tmp_dir` does not accumulate leaked `forgeway-plan-*` scratch dirs.
    pub fn assert_clean_temp_hygiene(&self) {
        if let Ok(entries) = fs::read_dir(&self.tmp_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                assert!(
                    !name.starts_with("forgeway-plan-"),
                    "leaked forgeway-plan temp artifact in TMPDIR: {name}"
                );
            }
        }
    }
}

impl Drop for InstalledUserEnv {
    fn drop(&mut self) {
        // Best-effort cleanup of any forks left active if a journey panicked mid-test,
        // guaranteeing detached `fork standin-server` daemons are always reaped.
        if self.installed_bin.exists() && self.repo_dir.join(".forgeway").exists() {
            if let Ok(out) = self
                .clean_command()
                .current_dir(&self.repo_dir)
                .args([
                    "--root",
                    &self.repo_dir.display().to_string(),
                    "--no-prompt",
                    "--json",
                    "fork",
                    "list",
                ])
                .output()
            {
                if let Ok(Value::Array(forks)) = serde_json::from_slice::<Value>(&out.stdout) {
                    for f in forks {
                        if let Some(fid) = f["fork_id"].as_str() {
                            let _ = self
                                .clean_command()
                                .current_dir(&self.repo_dir)
                                .args([
                                    "--root",
                                    &self.repo_dir.display().to_string(),
                                    "--no-prompt",
                                    "fork",
                                    "destroy",
                                    fid,
                                ])
                                .output();
                        }
                    }
                }
            }
        }
    }
}

pub fn git_in(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {:?} failed in {}: {}",
        args,
        dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Writes the Python FizzBuzz service (`app.py`), unit test suite (`tests/test_fizzbuzz.py`),
/// SQL migrations (`migrations/`), and synthetic PII fixture (`data/customers.json`).
pub fn write_python_fizzbuzz_files(repo: &Path, fault: FizzBuzzFault, sql: SqlMigrationState) {
    fs::create_dir_all(repo.join("tests")).unwrap();
    fs::create_dir_all(repo.join("migrations")).unwrap();
    fs::create_dir_all(repo.join("data")).unwrap();

    let logic_fn = match fault {
        FizzBuzzFault::Clean | FizzBuzzFault::SlowLatency | FizzBuzzFault::VisualShift => {
            r#"def fizzbuzz(n: int) -> str:
    if n % 15 == 0:
        return "FizzBuzz"
    if n % 3 == 0:
        return "Fizz"
    if n % 5 == 0:
        return "Buzz"
    return str(n)
"#
        }
        FizzBuzzFault::MissingFizzBuzz15 => {
            r#"def fizzbuzz(n: int) -> str:
    # BUG: forgot n % 15 == 0 before n % 3 == 0!
    if n % 3 == 0:
        return "Fizz"
    if n % 5 == 0:
        return "Buzz"
    return str(n)
"#
        }
        FizzBuzzFault::SwappedFizzAndBuzz => {
            r#"def fizzbuzz(n: int) -> str:
    if n % 15 == 0:
        return "FizzBuzz"
    if n % 3 == 0:
        return "Buzz"
    if n % 5 == 0:
        return "Fizz"
    return str(n)
"#
        }
        FizzBuzzFault::OffByOne => {
            r#"def fizzbuzz(n: int) -> str:
    m = n + 1
    if m % 15 == 0:
        return "FizzBuzz"
    if m % 3 == 0:
        return "Fizz"
    if m % 5 == 0:
        return "Buzz"
    return str(m)
"#
        }
    };

    let delay_ms = if fault == FizzBuzzFault::SlowLatency {
        "0.045"
    } else {
        "0.0"
    };

    let ui_css = if fault == FizzBuzzFault::VisualShift {
        "body { margin: 48px 0 0 64px; background: #3b0764; color: #fde047; font-family: monospace; } .badge { padding: 28px; border: 6px solid #f43f5e; }"
    } else {
        "body { margin: 16px; background: #0b0f14; color: #e2e8f0; font-family: monospace; } .badge { padding: 12px; border: 2px solid #10b981; }"
    };

    let app_py = format!(
        r#"import json
import os
import socketserver
import sys
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import urlparse, parse_qs

{logic_fn}

def fizzbuzz_range(start: int, end: int):
    if {delay_ms} > 0:
        time.sleep({delay_ms})
    return [{{"n": i, "value": fizzbuzz(i)}} for i in range(start, end + 1)]


class FizzBuzzHandler(BaseHTTPRequestHandler):
    def log_message(self, format, *args):
        return

    def _send_json(self, code: int, payload):
        body = json.dumps(payload, sort_keys=True).encode("utf-8")
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def _send_html(self, code: int, html: str):
        body = html.encode("utf-8")
        self.send_response(code)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        parsed = urlparse(self.path)
        if parsed.params:
            self._send_json(400, {{"error": "invalid path parameters"}})
            return
        if parsed.path in ("/health", "/healthz"):
            self._send_json(200, {{"ok": True, "service": "fizzbuzz-py"}})
            return
        if parsed.path == "/ui":
            items = "".join(f"<li>{{i}}: {{fizzbuzz(i)}}</li>" for i in range(1, 16))
            html = (
                "<!doctype html><html><head><meta charset='utf-8'><style>"
                "{ui_css}"
                "</style></head><body><div class='badge'><h1>FizzBuzz Console</h1>"
                f"<ul>{{items}}</ul></div></body></html>"
            )
            self._send_html(200, html)
            return
        if parsed.path == "/fizzbuzz/range":
            qs = parse_qs(parsed.query)
            try:
                start = int(qs.get("start", ["1"])[0])
                end = int(qs.get("end", ["15"])[0])
            except ValueError:
                self._send_json(400, {{"error": "invalid start/end"}})
                return
            if end < start or (end - start) > 500:
                self._send_json(400, {{"error": "range out of bounds"}})
                return
            self._send_json(200, {{"items": fizzbuzz_range(start, end)}})
            return
        if parsed.path.startswith("/fizzbuzz/"):
            raw = parsed.path[len("/fizzbuzz/"):]
            try:
                n = int(raw)
            except ValueError:
                self._send_json(400, {{"error": "invalid integer"}})
                return
            if {delay_ms} > 0:
                time.sleep({delay_ms})
            self._send_json(200, {{"n": n, "value": fizzbuzz(n)}})
            return
        self._send_json(404, {{"error": "not_found"}})

    def do_POST(self):
        parsed = urlparse(self.path)
        if parsed.path == "/fizzbuzz/batch":
            length = int(self.headers.get("Content-Length", "0"))
            raw = self.rfile.read(length)
            try:
                data = json.loads(raw.decode("utf-8"))
                nums = data.get("numbers", [])
                if not isinstance(nums, list) or len(nums) > 200:
                    raise ValueError("numbers must be list <= 200")
                results = [{{"n": int(x), "value": fizzbuzz(int(x))}} for x in nums]
            except Exception as exc:
                self._send_json(400, {{"error": str(exc)}})
                return
            self._send_json(200, {{"results": results}})
            return
        self._send_json(404, {{"error": "not_found"}})


class LocalFizzBuzzServer(ThreadingHTTPServer):
    allow_reuse_address = True

    def server_bind(self):
        # Bypass HTTPServer.server_bind()'s socket.getfqdn("127.0.0.1") reverse-DNS
        # lookup, which can block 30s+ on macOS CI runners with slow mDNS/DNS search.
        socketserver.TCPServer.server_bind(self)
        host, port = self.server_address[:2]
        self.server_name = host
        self.server_port = port


if __name__ == "__main__":
    port = int(os.environ.get("PORT", sys.argv[1] if len(sys.argv) > 1 else "8080"))
    server = LocalFizzBuzzServer(("127.0.0.1", port), FizzBuzzHandler)
    print(f"FIZZBUZZ_READY http://127.0.0.1:{{port}}", flush=True)
    server.serve_forever()
"#
    );

    fs::write(repo.join("app.py"), app_py).unwrap();

    fs::write(
        repo.join("tests/test_fizzbuzz.py"),
        r#"import unittest
from app import fizzbuzz, fizzbuzz_range


class FizzBuzzTests(unittest.TestCase):
    def test_canonical_values(self):
        self.assertEqual(fizzbuzz(1), "1")
        self.assertEqual(fizzbuzz(3), "Fizz")
        self.assertEqual(fizzbuzz(5), "Buzz")
        self.assertEqual(fizzbuzz(15), "FizzBuzz")
        self.assertEqual(fizzbuzz(30), "FizzBuzz")
        self.assertEqual(fizzbuzz(0), "FizzBuzz")
        self.assertEqual(fizzbuzz(-15), "FizzBuzz")

    def test_range_1_to_100(self):
        items = fizzbuzz_range(1, 100)
        self.assertEqual(len(items), 100)
        for item in items:
            n = item["n"]
            expected = (
                "FizzBuzz"
                if n % 15 == 0
                else ("Fizz" if n % 3 == 0 else ("Buzz" if n % 5 == 0 else str(n)))
            )
            self.assertEqual(item["value"], expected)


if __name__ == "__main__":
    unittest.main()
"#,
    )
    .unwrap();

    // Synthetic PII fixture (used to prove ShadowMasker scrubs real customer fields on fork)
    fs::write(
        repo.join("data/customers.json"),
        r#"[
  {"id": 1, "email": "alice.secret@acmecorp.io", "phone": "555-019-9988", "api_key": "sk_live_forgeway_journey_secret_12345"},
  {"id": 2, "email": "bob.private@acmecorp.io", "phone": "555-014-7766", "api_key": "sk_live_forgeway_journey_secret_67890"}
]
"#,
    )
    .unwrap();

    // Base safe migration always exists
    fs::write(
        repo.join("migrations/001_init.sql"),
        "CREATE TABLE IF NOT EXISTS fizzbuzz_logs (id INTEGER PRIMARY KEY, input_n INTEGER NOT NULL, result TEXT NOT NULL);\n",
    )
    .unwrap();

    let extra_mig = repo.join("migrations/002_change.sql");
    match sql {
        SqlMigrationState::SafeInit => {
            let _ = fs::remove_file(&extra_mig);
        }
        SqlMigrationState::SafeConcurrentIndex => {
            fs::write(
                &extra_mig,
                "SET lock_timeout = '2s';\nCREATE INDEX CONCURRENTLY IF NOT EXISTS idx_fb_input_n ON fizzbuzz_logs(input_n);\n",
            )
            .unwrap();
        }
        SqlMigrationState::UnsafeLockingIndex => {
            fs::write(
                &extra_mig,
                "CREATE INDEX idx_fb_input_n ON fizzbuzz_logs(input_n);\n",
            )
            .unwrap();
        }
        SqlMigrationState::UnsafeDropColumn => {
            fs::write(
                &extra_mig,
                "ALTER TABLE fizzbuzz_logs DROP COLUMN result;\n",
            )
            .unwrap();
        }
        SqlMigrationState::UnsafeDoBlock => {
            fs::write(
                &extra_mig,
                "DO $$ BEGIN LOCK TABLE fizzbuzz_logs IN ACCESS EXCLUSIVE MODE; END $$;\n",
            )
            .unwrap();
        }
    }
}

/// Initializes a complete Python FizzBuzz git repo inside `env.repo_dir`.
pub fn init_python_fizzbuzz_repo(
    env: &InstalledUserEnv,
    fault: FizzBuzzFault,
    sql: SqlMigrationState,
) {
    env.git(&["init", "-b", "main"]);
    env.git(&["config", "user.name", "Journey User"]);
    env.git(&["config", "user.email", "journey@forgeway.local"]);
    write_python_fizzbuzz_files(&env.repo_dir, fault, sql);
    env.git(&["add", "."]);
    env.git(&["commit", "-m", "baseline: clean python fizzbuzz app"]);
}

/// Writes a real Node.js FizzBuzz app + `node --test` suite into `repo`.
pub fn write_node_fizzbuzz_files(repo: &Path, fault: FizzBuzzFault) {
    fs::create_dir_all(repo.join("tests")).unwrap();
    fs::write(
        repo.join("package.json"),
        r#"{
  "name": "fizzbuzz-node",
  "version": "1.0.0",
  "type": "module",
  "scripts": {
    "test": "node --test tests/fizzbuzz.test.mjs"
  }
}
"#,
    )
    .unwrap();

    let fn_body = match fault {
        FizzBuzzFault::MissingFizzBuzz15 => {
            r#"export function fizzbuzz(n) {
  if (n % 3 === 0) return 'Fizz';
  if (n % 5 === 0) return 'Buzz';
  return String(n);
}"#
        }
        _ => {
            r#"export function fizzbuzz(n) {
  if (n % 15 === 0) return 'FizzBuzz';
  if (n % 3 === 0) return 'Fizz';
  if (n % 5 === 0) return 'Buzz';
  return String(n);
}"#
        }
    };

    fs::write(repo.join("fizzbuzz.mjs"), format!("{fn_body}\n")).unwrap();

    fs::write(
        repo.join("tests/fizzbuzz.test.mjs"),
        r#"import test from 'node:test';
import assert from 'node:assert/strict';
import { fizzbuzz } from '../fizzbuzz.mjs';

test('node fizzbuzz canonical values', () => {
  assert.equal(fizzbuzz(1), '1');
  assert.equal(fizzbuzz(3), 'Fizz');
  assert.equal(fizzbuzz(5), 'Buzz');
  assert.equal(fizzbuzz(15), 'FizzBuzz');
  assert.equal(fizzbuzz(45), 'FizzBuzz');
});
"#,
    )
    .unwrap();
}

/// Writes a real Go FizzBuzz package + `go test` suite into `repo`.
pub fn write_go_fizzbuzz_files(repo: &Path, fault: FizzBuzzFault) {
    fs::write(
        repo.join("go.mod"),
        "module example.com/fizzbuzzgo\n\ngo 1.21\n",
    )
    .unwrap();

    let fn_body = match fault {
        FizzBuzzFault::MissingFizzBuzz15 => {
            r#"func FizzBuzz(n int) string {
	if n%3 == 0 {
		return "Fizz"
	}
	if n%5 == 0 {
		return "Buzz"
	}
	return strconv.Itoa(n)
}"#
        }
        _ => {
            r#"func FizzBuzz(n int) string {
	if n%15 == 0 {
		return "FizzBuzz"
	}
	if n%3 == 0 {
		return "Fizz"
	}
	if n%5 == 0 {
		return "Buzz"
	}
	return strconv.Itoa(n)
}"#
        }
    };

    fs::write(
        repo.join("fizzbuzz.go"),
        format!("package fizzbuzzgo\n\nimport \"strconv\"\n\n{fn_body}\n"),
    )
    .unwrap();

    fs::write(
        repo.join("fizzbuzz_test.go"),
        r#"package fizzbuzzgo

import "testing"

func TestFizzBuzz(t *testing.T) {
	cases := []struct {
		n    int
		want string
	}{
		{1, "1"},
		{3, "Fizz"},
		{5, "Buzz"},
		{15, "FizzBuzz"},
		{30, "FizzBuzz"},
	}
	for _, tc := range cases {
		if got := FizzBuzz(tc.n); got != tc.want {
			t.Fatalf("FizzBuzz(%d) = %q, want %q", tc.n, got, tc.want)
		}
	}
}
"#,
    )
    .unwrap();
}

/// Spawns the Python FizzBuzz HTTP server from `repo/app.py` on a free port and waits for readiness.
pub fn spawn_python_fizzbuzz_server(repo: &Path) -> (ChildGuard, SocketAddr) {
    let port = alloc_free_port();
    let mut child = Command::new("python3")
        .arg("-u")
        .arg(repo.join("app.py"))
        .arg(port.to_string())
        .env("PORT", port.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn python3 fizzbuzz server");

    let stdout = child.stdout.take().expect("python server stdout");
    let (tx, rx) = mpsc::channel::<Result<SocketAddr, String>>();
    std::thread::spawn(move || {
        let reader = BufReader::new(stdout);
        for line in reader.lines().map_while(Result::ok) {
            if let Some(pos) = line.find("http://") {
                if let Ok(addr) = line[pos + "http://".len()..].trim().parse::<SocketAddr>() {
                    let _ = tx.send(Ok(addr));
                    return;
                }
            }
        }
        let _ = tx.send(Err("python fizzbuzz server exited before ready".to_string()));
    });

    let guard = ChildGuard::new(child, "python-fizzbuzz");
    let addr = rx
        .recv_timeout(Duration::from_secs(30))
        .expect("timeout waiting for python fizzbuzz server")
        .expect("python fizzbuzz server startup error");
    (guard, addr)
}

/// Ephemeral real local PostgreSQL instance managed via `initdb` and `pg_ctl`.
/// Automatically shuts down cleanly in `Drop`.
pub struct EphemeralPostgres {
    _tmp: TempDir,
    pub pgdata: PathBuf,
    pub port: u16,
    pub user: String,
    pub db_name: String,
    pub dsn: String,
}

impl EphemeralPostgres {
    pub fn start_if_available() -> Option<Self> {
        let initdb = which_binary("initdb")?;
        let pg_ctl = which_binary("pg_ctl")?;
        let psql = which_binary("psql")?;

        let tmp = TempDir::new().expect("pg tempdir");
        let pgdata = tmp.path().join("pgdata");
        let log_file = tmp.path().join("postgres.log");
        let port = alloc_free_port();
        let user = "fw_journey".to_string();
        let db_name = "fizzbuzz_prod".to_string();

        let init_out = Command::new(&initdb)
            .args([
                "-D",
                &pgdata.display().to_string(),
                "-U",
                &user,
                "--auth=trust",
                "--no-locale",
                "-E",
                "UTF8",
            ])
            .output()
            .ok()?;
        if !init_out.status.success() {
            return None;
        }

        // Configure loopback-only ephemeral port & unix_socket_directories inside tmp
        let sock_dir = tmp.path().join("sock");
        fs::create_dir_all(&sock_dir).ok()?;
        let pg_conf = format!(
            "\nlisten_addresses = '127.0.0.1'\nport = {port}\nunix_socket_directories = '{}'\nfsync = off\n",
            sock_dir.display()
        );
        fs::OpenOptions::new()
            .append(true)
            .open(pgdata.join("postgresql.conf"))
            .ok()?
            .write_all(pg_conf.as_bytes())
            .ok()?;

        let start_out = Command::new(&pg_ctl)
            .args([
                "-D",
                &pgdata.display().to_string(),
                "-l",
                &log_file.display().to_string(),
                "-w",
                "start",
            ])
            .output()
            .ok()?;
        if !start_out.status.success() {
            return None;
        }

        let create_db = Command::new(&psql)
            .args([
                "-h",
                "127.0.0.1",
                "-p",
                &port.to_string(),
                "-U",
                &user,
                "-d",
                "postgres",
                "-c",
                &format!("CREATE DATABASE {db_name};"),
            ])
            .output()
            .ok()?;
        if !create_db.status.success() {
            let _ = Command::new(&pg_ctl)
                .args(["-D", &pgdata.display().to_string(), "-m", "fast", "stop"])
                .output();
            return None;
        }

        let dsn = format!("postgres://{user}@127.0.0.1:{port}/{db_name}");
        Some(Self {
            _tmp: tmp,
            pgdata,
            port,
            user,
            db_name,
            dsn,
        })
    }

    pub fn exec_sql(&self, sql: &str) {
        let psql = which_binary("psql").expect("psql binary");
        let out = Command::new(psql)
            .args([
                "-h",
                "127.0.0.1",
                "-p",
                &self.port.to_string(),
                "-U",
                &self.user,
                "-d",
                &self.db_name,
                "-v",
                "ON_ERROR_STOP=1",
                "-c",
                sql,
            ])
            .output()
            .expect("run psql");
        assert!(
            out.status.success(),
            "psql failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

impl Drop for EphemeralPostgres {
    fn drop(&mut self) {
        if let Some(pg_ctl) = which_binary("pg_ctl") {
            let _ = Command::new(pg_ctl)
                .args([
                    "-D",
                    &self.pgdata.display().to_string(),
                    "-m",
                    "immediate",
                    "stop",
                ])
                .output();
        }
    }
}

pub fn which_binary(name: &str) -> Option<PathBuf> {
    let candidates = [
        format!("/opt/homebrew/bin/{name}"),
        format!("/opt/homebrew/opt/postgresql@16/bin/{name}"),
        format!("/usr/local/bin/{name}"),
        format!("/usr/bin/{name}"),
        format!("/bin/{name}"),
    ];
    for c in candidates {
        let p = PathBuf::from(c);
        if p.exists() {
            return Some(p);
        }
    }
    if let Ok(entries) = std::fs::read_dir("/usr/lib/postgresql") {
        let mut pg_bins: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path().join("bin").join(name))
            .filter(|p| p.exists())
            .collect();
        pg_bins.sort();
        if let Some(latest) = pg_bins.pop() {
            return Some(latest);
        }
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let p = dir.join(name);
            if p.exists() {
                return Some(p);
            }
        }
    }
    None
}
