//! "Makefast Tests Makefast" — zero-mock self-hosting E2E & differential test suite.
//!
//! Exercises the compiled `makefast` binary end-to-end against real OS hardware metrics,
//! real PostgreSQL migration linting (including fail-closed `DO $$` and unbounded
//! `lock_timeout = '0min'` controls), real Stack Catalogue anti-placeholder digest audits,
//! real loopback HTTP v1/v2 control-plane servers (`record` -> `replay` -> `profile compare`
//! -> `prove` -> `receipt-verify` -> `ui` live child process with Bearer auth, SSE, and
//! cross-port Origin CSRF enforcement), and `--json` vs human text differential checks.

use std::convert::Infallible;
use std::fs;
use std::net::{SocketAddr, TcpListener as StdTcpListener};
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::{header, Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::client::legacy::Client;
use hyper_util::rt::{TokioExecutor, TokioIo};
use mf_protocol::{FeatureComparisonProfile, HostHardwareProfile, SqlMigrationLintReport};
use mf_ui::ConsoleExtendedSnapshot;
use serde_json::Value;
use tokio::net::TcpListener;
use tokio::sync::oneshot;

const BIN: &str = env!("CARGO_BIN_EXE_makefast");

fn run_cli(root: &Path, json_mode: bool, args: &[&str]) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.arg("--root").arg(root).arg("--no-prompt");
    if json_mode {
        cmd.arg("--json");
    }
    cmd.args(args);
    cmd.output().expect("spawn makefast binary")
}

async fn run_cli_async(root: &Path, json_mode: bool, args: &[&str]) -> Output {
    let mut cmd = tokio::process::Command::new(BIN);
    cmd.arg("--root").arg(root).arg("--no-prompt");
    if json_mode {
        cmd.arg("--json");
    }
    cmd.args(args);
    cmd.output().await.expect("spawn makefast binary async")
}

fn parse_json(out: &Output, ctx: &str) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "{ctx}: invalid JSON ({e})\nstatus={:?}\nstdout:\n{}\nstderr:\n{}",
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    })
}

fn alloc_free_port_not(excluded: u16) -> u16 {
    loop {
        let sock = StdTcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let port = sock.local_addr().unwrap().port();
        drop(sock);
        if port != excluded {
            return port;
        }
    }
}

/// Ensures any spawned child process (`makefast record`, `makefast ui`) is always killed
/// and reaped even when a test assertion panics.
struct ChildGuard {
    child: Option<Child>,
}

impl ChildGuard {
    fn new(child: Child) -> Self {
        Self { child: Some(child) }
    }

    fn terminate_and_wait(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.terminate_and_wait();
    }
}

/// Starts a real local loopback HTTP/1.1 server simulating Makefast control-plane v1 or v2.
///
/// - `GET /healthz`: `200` on both v1 and v2
/// - `GET /api/v1/status`: `200` JSON with `v1` vs `v2` + added `feature_profiler` field on v2
/// - `GET /api/v1/profiles`: `404` on v1 vs `200` JSON on v2 (newly added endpoint)
async fn start_control_plane_sim(
    is_v2: bool,
) -> (SocketAddr, oneshot::Sender<()>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop_tx, mut stop_rx) = oneshot::channel::<()>();

    let task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut stop_rx => break,
                accepted = listener.accept() => {
                    let Ok((stream, _)) = accepted else { break };
                    tokio::spawn(async move {
                        let io = TokioIo::new(stream);
                        let svc = service_fn(move |req: Request<Incoming>| async move {
                            let (status, body) = match req.uri().path() {
                                "/healthz" => (
                                    StatusCode::OK,
                                    r#"{"status":"ok","service":"makefast-control"}"#.to_string(),
                                ),
                                "/api/v1/status" => {
                                    if is_v2 {
                                        (
                                            StatusCode::OK,
                                            r#"{"service":"makefast-control","version":"v1","feature_profiler":true}"#
                                                .to_string(),
                                        )
                                    } else {
                                        (
                                            StatusCode::OK,
                                            r#"{"service":"makefast-control","version":"v1"}"#
                                                .to_string(),
                                        )
                                    }
                                }
                                "/api/v1/profiles" => {
                                    if is_v2 {
                                        (StatusCode::OK, r#"{"profiles":[],"schema":"v2"}"#.to_string())
                                    } else {
                                        (StatusCode::NOT_FOUND, r#"{"error":"not_found"}"#.to_string())
                                    }
                                }
                                _ => (StatusCode::NOT_FOUND, r#"{"error":"unknown"}"#.to_string()),
                            };
                            Ok::<_, Infallible>(
                                Response::builder()
                                    .status(status)
                                    .header("content-type", "application/json")
                                    .header("x-mf-sql-queries", "1")
                                    .body(Full::new(Bytes::from(body)))
                                    .unwrap(),
                            )
                        });
                        let _ = http1::Builder::new().serve_connection(io, svc).await;
                    });
                }
            }
        }
    });

    (addr, stop_tx, task)
}

#[test]
fn self_test_hardware_profile_matches_os_ground_truth_and_differential_text() {
    let dir = tempfile::tempdir().unwrap();

    let json_out = run_cli(dir.path(), true, &["profile", "hardware"]);
    assert!(
        json_out.status.success(),
        "profile hardware --json failed: {}",
        String::from_utf8_lossy(&json_out.stderr)
    );
    let hw: HostHardwareProfile =
        serde_json::from_slice(&json_out.stdout).expect("parse HostHardwareProfile");

    assert_eq!(hw.os, std::env::consts::OS);
    assert_eq!(hw.arch, std::env::consts::ARCH);
    assert!(
        !hw.cpu_model.trim().is_empty(),
        "cpu_model must not be empty"
    );
    assert!(hw.physical_cores >= 1);
    assert!(hw.logical_cores >= hw.physical_cores);
    assert!(hw.total_ram_gib > 0.0 && hw.total_ram_gib.is_finite());
    assert!(hw.available_ram_gib >= 0.0 && hw.available_ram_gib <= hw.total_ram_gib + 0.01);
    assert!(hw.compute_power_index > 0.0 && hw.compute_power_index.is_finite());

    // Cross-check directly against OS ground truth.
    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = Command::new("sysctl")
            .args(["-n", "hw.physicalcpu"])
            .output()
        {
            if out.status.success() {
                if let Ok(phys) = String::from_utf8_lossy(&out.stdout).trim().parse::<u32>() {
                    assert_eq!(
                        hw.physical_cores, phys,
                        "physical_cores mismatch with sysctl"
                    );
                }
            }
        }
        if let Ok(out) = Command::new("sysctl")
            .args(["-n", "hw.logicalcpu"])
            .output()
        {
            if out.status.success() {
                if let Ok(logi) = String::from_utf8_lossy(&out.stdout).trim().parse::<u32>() {
                    assert_eq!(hw.logical_cores, logi, "logical_cores mismatch with sysctl");
                }
            }
        }
        if let Ok(out) = Command::new("sysctl").args(["-n", "hw.memsize"]).output() {
            if out.status.success() {
                if let Ok(bytes) = String::from_utf8_lossy(&out.stdout).trim().parse::<u64>() {
                    let expected_gib = (bytes as f64) / (1024.0 * 1024.0 * 1024.0);
                    assert!(
                        (hw.total_ram_gib - expected_gib).abs() < 0.25,
                        "total_ram_gib={} vs sysctl hw.memsize={expected_gib:.2} GiB",
                        hw.total_ram_gib
                    );
                }
            }
        }
    }

    #[cfg(target_os = "linux")]
    {
        if let Ok(meminfo) = fs::read_to_string("/proc/meminfo") {
            if let Some(line) = meminfo.lines().find(|l| l.starts_with("MemTotal:")) {
                if let Some(kib) = line
                    .split_whitespace()
                    .nth(1)
                    .and_then(|s| s.parse::<u64>().ok())
                {
                    let expected_gib = (kib as f64) / (1024.0 * 1024.0);
                    assert!(
                        (hw.total_ram_gib - expected_gib).abs() < 0.25,
                        "total_ram_gib={} vs /proc/meminfo={expected_gib:.2} GiB",
                        hw.total_ram_gib
                    );
                }
            }
        }
    }

    // Differential check: human text mode matches JSON values and exit code.
    let text_out = run_cli(dir.path(), false, &["profile", "hardware"]);
    assert_eq!(json_out.status.code(), text_out.status.code());
    let text = String::from_utf8_lossy(&text_out.stdout);
    assert!(
        text.contains(&hw.hostname),
        "text missing hostname:\n{text}"
    );
    assert!(
        text.contains(&hw.cpu_model),
        "text missing cpu_model:\n{text}"
    );
    assert!(
        text.contains(&format!(
            "{} physical / {} logical",
            hw.physical_cores, hw.logical_cores
        )),
        "text missing core counts:\n{text}"
    );
    assert!(
        text.contains(&hw.machine_tier),
        "text missing machine_tier:\n{text}"
    );
}

#[test]
fn self_test_sql_lint_passes_safe_makefast_schema_and_fails_closed_on_do_and_zero_lock_timeout() {
    let dir = tempfile::tempdir().unwrap();

    // 1. Safe Makefast-style schema migration with bounded lock_timeout & CONCURRENTLY index.
    let safe_sql = dir.path().join("001_makefast_feature_profiles.sql");
    fs::write(
        &safe_sql,
        "SET lock_timeout = '2s';\n\
         CREATE TABLE IF NOT EXISTS makefast_feature_profiles (\n\
             profile_id TEXT PRIMARY KEY,\n\
             app_name TEXT NOT NULL,\n\
             feature_name TEXT NOT NULL,\n\
             created_at_utc TEXT NOT NULL\n\
         );\n\
         CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_mf_profiles_app\n\
             ON makefast_feature_profiles (app_name);\n",
    )
    .unwrap();

    let safe_out = run_cli(dir.path(), true, &["sql-lint", safe_sql.to_str().unwrap()]);
    assert_eq!(safe_out.status.code(), Some(0));
    let safe_report: SqlMigrationLintReport = serde_json::from_slice(&safe_out.stdout).unwrap();
    assert!(safe_report.passed);
    assert!(
        safe_report.findings.is_empty(),
        "expected zero findings for safe schema, got: {:?}",
        safe_report.findings
    );

    // 2. Negative control: anonymous DO $$ ... $$ block must fail closed with exit 2 and MF-SQL-006.
    let do_sql = dir.path().join("002_do_block.sql");
    fs::write(
        &do_sql,
        "SET lock_timeout = '2s';\n\
         DO $$\n\
         BEGIN\n\
             EXECUTE 'ALTER TABLE makefast_feature_profiles ADD COLUMN hidden text';\n\
         END $$;\n",
    )
    .unwrap();

    let do_out = run_cli(dir.path(), true, &["sql-lint", do_sql.to_str().unwrap()]);
    assert_eq!(
        do_out.status.code(),
        Some(2),
        "DO $$ block must fail closed with exit code 2"
    );
    let do_report: SqlMigrationLintReport = serde_json::from_slice(&do_out.stdout).unwrap();
    assert!(!do_report.passed);
    assert!(
        do_report.findings.iter().any(|f| f.rule_id == "MF-SQL-006"),
        "expected MF-SQL-006 finding for DO $$ block, got: {:?}",
        do_report.findings
    );

    // 3. Negative control: `SET lock_timeout = '0min'` disables lock timeout and must be flagged
    //    (MF-SQL-005), never accepted as a valid bounded lock_timeout guard.
    let zero_timeout_sql = dir.path().join("003_zero_lock_timeout.sql");
    fs::write(
        &zero_timeout_sql,
        "SET lock_timeout = '0min';\n\
         ALTER TABLE makefast_feature_profiles ADD COLUMN IF NOT EXISTS notes TEXT;\n",
    )
    .unwrap();

    let zt_out = run_cli(
        dir.path(),
        true,
        &["sql-lint", zero_timeout_sql.to_str().unwrap()],
    );
    let zt_report: SqlMigrationLintReport = serde_json::from_slice(&zt_out.stdout).unwrap();
    assert!(
        zt_report.findings.iter().any(|f| f.rule_id == "MF-SQL-005"),
        "lock_timeout = '0min' must trigger MF-SQL-005 (unguarded DDL), got: {:?}",
        zt_report.findings
    );
    assert_ne!(
        format!("{:?}", zt_report.risk_floor),
        "Low",
        "lock_timeout = '0min' must elevate risk_floor above Low"
    );
}

#[test]
fn self_test_stack_audit_enforces_zero_placeholder_digests() {
    let dir = tempfile::tempdir().unwrap();

    let out = run_cli(dir.path(), true, &["stack", "--audit"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stack --audit failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let entries = parse_json(&out, "stack --audit");
    let arr = entries.as_array().expect("stack catalogue JSON array");
    assert!(!arr.is_empty(), "stack catalogue must not be empty");

    let forbidden = [
        "deadbeef", "cafebabe", "01234567", "12345678", "abcdef01", "00000000", "11111111",
        "aaaaaaaa", "ffffffff",
    ];
    for entry in arr {
        let name = entry["name"].as_str().expect("component name");
        let digest = entry["oci_digest"].as_str().expect("oci_digest");
        let hex_part = digest.strip_prefix("sha256:").unwrap_or_else(|| {
            panic!("component `{name}` digest missing sha256: prefix: {digest}")
        });
        assert_eq!(
            hex_part.len(),
            64,
            "component `{name}` digest must be 64 hex chars: {digest}"
        );
        assert!(
            hex_part
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
            "component `{name}` digest must be lowercase hex: {digest}"
        );
        for pat in forbidden {
            assert!(
                !hex_part.contains(pat),
                "component `{name}` digest contains forbidden placeholder `{pat}`: {digest}"
            );
        }
        assert!(
            !entry["spdx_license"].as_str().unwrap_or("").is_empty(),
            "component `{name}` missing spdx_license"
        );
    }
}

#[tokio::test]
async fn self_test_full_makefast_pipeline_record_replay_profile_prove_verify_and_live_ui() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("makefast-self-repo");
    fs::create_dir_all(&repo).unwrap();
    fs::write(
        repo.join("makefast.toml"),
        "[project]\nname = \"makefast-self\"\n\n[approval]\nmode = \"ask\"\nrequire_distinct_approver = true\n",
    )
    .unwrap();

    let (base_addr, base_stop, base_task) = start_control_plane_sim(false).await;
    let (cand_addr, cand_stop, cand_task) = start_control_plane_sim(true).await;
    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build_http();

    // -----------------------------------------------------------------------
    // 1. `makefast record` captures 2 live HTTP exchanges from control-plane v1
    // -----------------------------------------------------------------------
    let rec_port = alloc_free_port_not(3000);
    let corpus_path = dir.path().join("self-corpus.json");
    let rec_child = Command::new(BIN)
        .args([
            "--root",
            repo.to_str().unwrap(),
            "record",
            "--upstream",
            &format!("http://{base_addr}"),
            "--bind",
            &format!("127.0.0.1:{rec_port}"),
            "--corpus-out",
            corpus_path.to_str().unwrap(),
            "--corpus-id",
            "makefast-self-v1",
            "--max-requests",
            "2",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn makefast record");
    let mut rec_guard = ChildGuard::new(rec_child);

    // Wait for recorder proxy to accept the first request (`/healthz`), then send `/api/v1/status`.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let req = Request::builder()
            .method(Method::GET)
            .uri(format!("http://127.0.0.1:{rec_port}/healthz"))
            .body(Full::new(Bytes::new()))
            .unwrap();
        if let Ok(resp) = client.request(req).await {
            if resp.status() == StatusCode::OK {
                break;
            }
        }
        assert!(
            Instant::now() < deadline,
            "makefast record proxy did not become ready"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let status_resp = client
        .request(
            Request::builder()
                .method(Method::GET)
                .uri(format!("http://127.0.0.1:{rec_port}/api/v1/status"))
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .expect("send second recorded request");
    assert_eq!(status_resp.status(), StatusCode::OK);

    // Wait for `makefast record` to finish writing `corpus.json` and exit cleanly.
    let wait_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(child) = rec_guard.child.as_mut() {
            if let Ok(Some(st)) = child.try_wait() {
                assert!(st.success(), "makefast record exited with {st:?}");
                rec_guard.child = None;
                break;
            }
        }
        assert!(
            Instant::now() < wait_deadline,
            "makefast record did not exit after max-requests"
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert!(corpus_path.is_file(), "recorded corpus.json must exist");

    // -----------------------------------------------------------------------
    // 2. `makefast replay --runs 2` verifies 2/2 deterministic identical runs
    // -----------------------------------------------------------------------
    let replay_out = run_cli_async(
        &repo,
        true,
        &[
            "replay",
            "--corpus",
            corpus_path.to_str().unwrap(),
            "--target",
            &format!("http://{base_addr}"),
            "--runs",
            "2",
            "--fixed-clock",
            "2026-12-07T12:00:00Z",
        ],
    )
    .await;
    assert_eq!(replay_out.status.code(), Some(0));
    let replay_json = parse_json(&replay_out, "replay --runs 2");
    assert_eq!(replay_json["runs"], 2);
    assert_eq!(replay_json["identical_runs"], 2);
    assert_eq!(replay_json["all_identical"], true);

    // -----------------------------------------------------------------------
    // 3. `makefast profile compare` benchmarks v1 vs v2 + differential `profile list`
    // -----------------------------------------------------------------------
    let profile_file = dir.path().join("self-profile.json");
    let self_pid = std::process::id().to_string();
    let cmp_out = run_cli_async(
        &repo,
        true,
        &[
            "profile",
            "compare",
            "--app",
            "makefast-self",
            "--feature",
            "profiler-v2",
            "--baseline-ref",
            "v1",
            "--candidate-ref",
            "v2",
            "--baseline-url",
            &format!("http://{base_addr}"),
            "--candidate-url",
            &format!("http://{cand_addr}"),
            "--baseline-pid",
            &self_pid,
            "--candidate-pid",
            &self_pid,
            "--endpoint",
            "GET:/healthz",
            "--endpoint",
            "GET:/api/v1/status",
            "--endpoint",
            "GET:/api/v1/profiles",
            "--rounds",
            "4",
            "--concurrency",
            "2",
            "--baseline-build-cmd",
            "echo build-v1",
            "--candidate-build-cmd",
            "echo build-v2",
            "--fork-ms",
            "9",
            "--ci-step",
            "self-e2e:passed:250",
            "--out",
            profile_file.to_str().unwrap(),
        ],
    )
    .await;
    assert_eq!(
        cmp_out.status.code(),
        Some(0),
        "profile compare failed: {}",
        String::from_utf8_lossy(&cmp_out.stderr)
    );
    let profile: FeatureComparisonProfile =
        serde_json::from_slice(&cmp_out.stdout).expect("parse FeatureComparisonProfile");
    assert!(profile.receipt_verified, "DSSE receipt must be verified");
    assert!(profile.receipt_id.is_some(), "receipt_id must be present");
    assert!(
        profile.baseline_workload.peak_rss_mb > 0.0,
        "expected real OS RSS captured via --baseline-pid, got {}",
        profile.baseline_workload.peak_rss_mb
    );
    assert!(
        profile.candidate_workload.peak_rss_mb > 0.0,
        "expected real OS RSS captured via --candidate-pid, got {}",
        profile.candidate_workload.peak_rss_mb
    );
    assert_eq!(profile.baseline_workload.endpoints.len(), 3);
    assert_eq!(profile.candidate_workload.endpoints.len(), 3);
    for ep in profile
        .baseline_workload
        .endpoints
        .iter()
        .chain(profile.candidate_workload.endpoints.iter())
    {
        assert!(
            ep.p50_ms >= 0.0 && ep.p50_ms <= ep.p95_ms && ep.p95_ms <= ep.p99_ms,
            "non-monotonic percentiles on {}: p50={} p95={} p99={}",
            ep.path,
            ep.p50_ms,
            ep.p95_ms,
            ep.p99_ms
        );
    }
    let new_ep = profile
        .candidate_workload
        .endpoints
        .iter()
        .find(|e| e.path == "/api/v1/profiles")
        .expect("missing /api/v1/profiles endpoint");
    assert_eq!(new_ep.baseline_status, Some(404));
    assert_eq!(new_ep.candidate_status, Some(200));
    assert!(new_ep.body_changed);

    let status_ep = profile
        .candidate_workload
        .endpoints
        .iter()
        .find(|e| e.path == "/api/v1/status")
        .expect("missing /api/v1/status endpoint");
    assert!(status_ep.body_changed);
    assert!(status_ep.json_diff_summary.is_some());

    assert_eq!(profile.recommendations.len(), 4);
    let tier_names: Vec<&str> = profile
        .recommendations
        .iter()
        .map(|r| r.tier_name.as_str())
        .collect();
    assert_eq!(
        tier_names,
        vec!["Dev / Preview", "Staging", "Production 1x", "Peak 5x"]
    );
    for w in profile.recommendations.windows(2) {
        assert!(
            w[0].target_rpm < w[1].target_rpm,
            "target_rpm must be strictly monotonic: {} vs {}",
            w[0].target_rpm,
            w[1].target_rpm
        );
        let cap0 = w[0].compute_vcpus * w[0].replicas;
        let cap1 = w[1].compute_vcpus * w[1].replicas;
        assert!(
            cap0 <= cap1,
            "total vCPU capacity must be monotonically non-decreasing: {} vs {}",
            cap0,
            cap1
        );
    }

    // Differential check: `makefast --json profile list` vs text `makefast profile list`
    let list_json_out = run_cli_async(&repo, true, &["profile", "list"]).await;
    let list_text_out = run_cli_async(&repo, false, &["profile", "list"]).await;
    assert_eq!(list_json_out.status.code(), Some(0));
    assert_eq!(list_json_out.status.code(), list_text_out.status.code());

    let listed: Vec<FeatureComparisonProfile> =
        serde_json::from_slice(&list_json_out.stdout).expect("parse profile list JSON");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].profile_id, profile.profile_id);

    let list_text = String::from_utf8_lossy(&list_text_out.stdout);
    assert!(
        list_text.contains(&profile.profile_id),
        "text:\n{list_text}"
    );
    assert!(list_text.contains("makefast-self"), "text:\n{list_text}");
    assert!(
        list_text.contains(&profile.delta.verdict),
        "text:\n{list_text}"
    );
    if let Some(ref rid) = profile.receipt_id {
        assert!(
            list_text.contains(rid),
            "text missing receipt_id:\n{list_text}"
        );
    }

    // -----------------------------------------------------------------------
    // 4. `makefast prove` + `makefast receipt-verify` (+ empty prove negative control)
    // -----------------------------------------------------------------------
    let safe_mig = dir.path().join("safe.sql");
    fs::write(&safe_mig, "SET lock_timeout = '2s';\nSELECT 1;\n").unwrap();
    let receipt_path = dir.path().join("self-receipt.json");
    let comment_path = dir.path().join("self-pr-comment.md");

    let prove_out = run_cli_async(
        &repo,
        true,
        &[
            "prove",
            "--corpus",
            corpus_path.to_str().unwrap(),
            "--base-a",
            &format!("http://{base_addr}"),
            "--base-b",
            &format!("http://{base_addr}"),
            "--candidate",
            &format!("http://{cand_addr}"),
            "--migrations",
            safe_mig.to_str().unwrap(),
            "--repo",
            "makefast/makefast",
            "--pr",
            "100",
            "--actor",
            "alice",
            "--approver",
            "bob",
            "--receipt-out",
            receipt_path.to_str().unwrap(),
            "--comment-out",
            comment_path.to_str().unwrap(),
        ],
    )
    .await;
    assert_eq!(
        prove_out.status.code(),
        Some(0),
        "makefast prove failed: {}\nstderr: {}",
        String::from_utf8_lossy(&prove_out.stdout),
        String::from_utf8_lossy(&prove_out.stderr)
    );
    assert!(receipt_path.is_file());
    assert!(comment_path.is_file());

    let verify_out = run_cli_async(
        &repo,
        true,
        &["receipt-verify", receipt_path.to_str().unwrap()],
    )
    .await;
    assert_eq!(verify_out.status.code(), Some(0));
    let verify_json = parse_json(&verify_out, "receipt-verify");
    assert_eq!(verify_json["verified"], true);

    // Negative control (SEC-C10): empty prove with zero proof inputs must fail closed.
    let empty_prove_out = run_cli_async(
        &repo,
        true,
        &[
            "prove",
            "--repo",
            "makefast/makefast",
            "--pr",
            "101",
            "--actor",
            "alice",
        ],
    )
    .await;
    assert_eq!(empty_prove_out.status.code(), Some(2));
    let empty_json = parse_json(&empty_prove_out, "empty prove");
    assert_eq!(empty_json["decision"]["action"], "blocked_failed_checks");
    assert_eq!(empty_json["decision"]["checks_passed"], false);

    // -----------------------------------------------------------------------
    // 5. Boot REAL `makefast ui --token <tok>` child process and verify HTTP APIs
    // -----------------------------------------------------------------------
    let ui_port = alloc_free_port_not(3000);
    let ui_token = "self-test-ui-bearer-token";
    let ui_child = Command::new(BIN)
        .args([
            "--root",
            repo.to_str().unwrap(),
            "ui",
            "--bind",
            &format!("127.0.0.1:{ui_port}"),
            "--token",
            ui_token,
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn makefast ui");
    let mut ui_guard = ChildGuard::new(ui_child);

    let ui_deadline = Instant::now() + Duration::from_secs(6);
    loop {
        let req = Request::builder()
            .method(Method::GET)
            .uri(format!("http://127.0.0.1:{ui_port}/healthz"))
            .body(Full::new(Bytes::new()))
            .unwrap();
        if let Ok(resp) = client.request(req).await {
            if resp.status() == StatusCode::OK {
                break;
            }
        }
        assert!(
            Instant::now() < ui_deadline,
            "makefast ui did not become ready"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // 5a. Unauthenticated `/api/v1/profiles` must fail closed with 401.
    let unauth_resp = client
        .request(
            Request::builder()
                .method(Method::GET)
                .uri(format!("http://127.0.0.1:{ui_port}/api/v1/profiles"))
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauth_resp.status(), StatusCode::UNAUTHORIZED);

    // 5b. Authenticated `/api/v1/profiles` returns persisted profile.
    let prof_resp = client
        .request(
            Request::builder()
                .method(Method::GET)
                .uri(format!("http://127.0.0.1:{ui_port}/api/v1/profiles"))
                .header(header::AUTHORIZATION, format!("Bearer {ui_token}"))
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(prof_resp.status(), StatusCode::OK);
    let prof_json: Value =
        serde_json::from_slice(&prof_resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(
        prof_json["profiles"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["profile_id"] == profile.profile_id),
        "expected persisted profile in /api/v1/profiles: {prof_json}"
    );

    // 5c. Authenticated `/api/extended-snapshot` returns persisted `feature_profiles`.
    let snap_resp = client
        .request(
            Request::builder()
                .method(Method::GET)
                .uri(format!("http://127.0.0.1:{ui_port}/api/extended-snapshot"))
                .header(header::AUTHORIZATION, format!("Bearer {ui_token}"))
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(snap_resp.status(), StatusCode::OK);
    let snap: ConsoleExtendedSnapshot =
        serde_json::from_slice(&snap_resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(
        snap.feature_profiles
            .iter()
            .any(|p| p.profile_id == profile.profile_id),
        "expected persisted profile in /api/extended-snapshot"
    );

    // 5d. Authenticated `/api/v1/events?once=true` returns 200 SSE stream with connected event.
    let sse_resp = client
        .request(
            Request::builder()
                .method(Method::GET)
                .uri(format!(
                    "http://127.0.0.1:{ui_port}/api/v1/events?once=true"
                ))
                .header(header::AUTHORIZATION, format!("Bearer {ui_token}"))
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), StatusCode::OK);
    let ct = sse_resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        ct.contains("text/event-stream"),
        "expected text/event-stream, got `{ct}`"
    );
    let sse_body =
        String::from_utf8_lossy(&sse_resp.into_body().collect().await.unwrap().to_bytes())
            .to_string();
    assert!(
        sse_body.contains("event: makefast"),
        "SSE body:\n{sse_body}"
    );
    assert!(sse_body.contains("\"connected\""), "SSE body:\n{sse_body}");

    // 5e. Cross-port Origin CSRF on POST `/api/actions/ack-alarm` must be rejected with 403.
    let csrf_resp = client
        .request(
            Request::builder()
                .method(Method::POST)
                .uri(format!("http://127.0.0.1:{ui_port}/api/actions/ack-alarm"))
                .header(header::ORIGIN, "http://localhost:3000")
                .header(header::AUTHORIZATION, format!("Bearer {ui_token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Full::new(Bytes::from(
                    r#"{"alarm_id":"alm-1","actor":"alice"}"#,
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(csrf_resp.status(), StatusCode::FORBIDDEN);

    // Cleanly shut down UI child process and loopback servers.
    ui_guard.terminate_and_wait();
    let _ = base_stop.send(());
    let _ = cand_stop.send(());
    let _ = base_task.await;
    let _ = cand_task.await;
}

#[test]
fn self_test_sandbox_run_reports_honest_enforcement_status() {
    let dir = tempfile::tempdir().unwrap();

    // Native host sandbox-run: `enforced` must be true ONLY for kernel cgroup v2 modes.
    let host_out = run_cli(
        dir.path(),
        true,
        &[
            "profile",
            "sandbox-run",
            "--target",
            "aws-fargate-nano",
            "--",
            "sh",
            "-c",
            "echo ok",
        ],
    );
    assert_eq!(
        host_out.status.code(),
        Some(0),
        "sandbox-run failed: {}",
        String::from_utf8_lossy(&host_out.stderr)
    );
    let host_json = parse_json(&host_out, "sandbox-run --json");
    let mode = host_json["plan"]["enforcement_mode"]
        .as_str()
        .expect("plan.enforcement_mode");
    let expected_enforced = matches!(mode, "linux-cgroup-v2" | "lima-vm-cgroup-v2");
    assert_eq!(
        host_json["plan"]["enforced"].as_bool(),
        Some(expected_enforced),
        "plan.enforced mismatch for mode `{mode}`: {host_json}"
    );
    assert_eq!(
        host_json["emulated_target"]["enforced"].as_bool(),
        Some(expected_enforced),
        "emulated_target.enforced mismatch for mode `{mode}`: {host_json}"
    );

    // Lima VM dry-run: real kernel cgroup v2 inside Lima VM reports `enforced == true`.
    let lima_out = run_cli(
        dir.path(),
        true,
        &[
            "profile",
            "sandbox-run",
            "--target",
            "aws-t4g-micro",
            "--lima-vm",
            "makefast-vm",
            "--dry-run",
            "--",
            "node",
            "server.js",
        ],
    );
    assert_eq!(lima_out.status.code(), Some(0));
    let lima_json = parse_json(&lima_out, "sandbox-run --lima-vm --dry-run");
    assert_eq!(lima_json["enforcement_mode"], "lima-vm-cgroup-v2");
    assert_eq!(lima_json["enforced"], true);
}
