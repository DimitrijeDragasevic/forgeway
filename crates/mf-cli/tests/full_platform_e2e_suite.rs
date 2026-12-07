//! Full-Platform Vertical End-to-End Test Suite (`6` independent, hermetic `#[tokio::test]`
//! scenarios driving the real compiled `makefast` CLI binary across all platform capabilities).

use std::convert::Infallible;
use std::fs;
use std::io::{BufRead, BufReader, Write as _};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use chrono::Utc;
use http::{Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use mf_browser::discover_chromium_binary;
use mf_control::compute_github_signature;
use mf_forge_mcp::PROOF_COMMENT_MARKER;
use serde_json::{json, Value};
use tokio::net::{TcpListener, TcpStream};

const BIN: &str = env!("CARGO_BIN_EXE_makefast");

/// Drop guard guaranteeing spawned child processes are always terminated and reaped.
struct ChildGuard {
    child: Option<Child>,
}

impl ChildGuard {
    fn new(child: Child) -> Self {
        Self { child: Some(child) }
    }

    fn pid(&self) -> Option<u32> {
        self.child.as_ref().map(Child::id)
    }

    /// Sends `SIGINT` on Unix so `tokio::signal::ctrl_c()` runs graceful shutdown hooks
    /// (such as `AwsEmulatorServer::save_to_dir`), then waits for process exit.
    fn send_sigint_and_wait(&mut self, timeout: Duration) -> std::process::ExitStatus {
        let Some(mut child) = self.child.take() else {
            panic!("child already waited");
        };
        #[cfg(unix)]
        {
            let _ = Command::new("kill")
                .args(["-INT", &child.id().to_string()])
                .status();
        }
        #[cfg(not(unix))]
        {
            let _ = child.kill();
        }

        let deadline = Instant::now() + timeout;
        loop {
            if let Ok(Some(status)) = child.try_wait() {
                return status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                return child.wait().expect("reap timed-out child");
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Drop guard ensuring a local fork is destroyed even if an assertion fails mid-test.
struct ForkCleanupGuard {
    repo: PathBuf,
    fork_id: String,
    active: bool,
}

impl ForkCleanupGuard {
    fn new(repo: PathBuf, fork_id: impl Into<String>) -> Self {
        Self {
            repo,
            fork_id: fork_id.into(),
            active: true,
        }
    }

    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for ForkCleanupGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = Command::new(BIN)
                .args([
                    "--root",
                    self.repo.to_str().unwrap_or("."),
                    "fork",
                    "destroy",
                    &self.fork_id,
                ])
                .output();
        }
    }
}

fn run_mf(root: &Path, args: &[&str]) -> Output {
    Command::new(BIN)
        .arg("--root")
        .arg(root)
        .args(args)
        .output()
        .expect("spawn makefast binary")
}

fn run_mf_env(root: &Path, args: &[&str], envs: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.arg("--root").arg(root).args(args);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.output().expect("spawn makefast binary with env")
}

fn assert_ok(out: &Output, ctx: &str) {
    assert!(
        out.status.success(),
        "{ctx} failed (status={:?})\nstdout:\n{}\nstderr:\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn parse_json(out: &Output, ctx: &str) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "{ctx}: invalid JSON ({e})\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    })
}

/// Extracts `127.0.0.1:<port>` from a daemon startup log line containing `http://127.0.0.1:<port>`.
fn extract_loopback_addr(line: &str) -> Option<SocketAddr> {
    let idx = line.find("http://127.0.0.1:")?;
    let rest = &line[idx + "http://".len()..];
    let token: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == ':')
        .collect();
    token.parse::<SocketAddr>().ok()
}

/// Spawns a background `makefast` server subcommand with `--bind 127.0.0.1:0` and waits
/// until its stderr announces the bound ephemeral `SocketAddr`.
fn spawn_daemon_and_wait_addr(root: &Path, args: &[&str]) -> (ChildGuard, SocketAddr) {
    let mut child = Command::new(BIN)
        .arg("--root")
        .arg(root)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn makefast daemon");

    let stderr = child.stderr.take().expect("daemon stderr pipe");
    let (tx, rx) = mpsc::channel::<Result<SocketAddr, String>>();

    std::thread::spawn(move || {
        let reader = BufReader::new(stderr);
        let mut sent = false;
        let mut captured = String::new();
        for line in reader.lines().map_while(Result::ok) {
            captured.push_str(&line);
            captured.push('\n');
            if !sent {
                if let Some(addr) = extract_loopback_addr(&line) {
                    let _ = tx.send(Ok(addr));
                    sent = true;
                }
            }
        }
        if !sent {
            let _ = tx.send(Err(captured));
        }
    });

    let guard = ChildGuard::new(child);
    let addr = match rx.recv_timeout(Duration::from_secs(15)) {
        Ok(Ok(addr)) => addr,
        Ok(Err(logs)) => panic!("daemon exited before binding address; stderr:\n{logs}"),
        Err(_) => panic!(
            "timed out waiting for daemon startup address (pid={:?})",
            guard.pid()
        ),
    };
    (guard, addr)
}

async fn http_req(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> (u16, Bytes) {
    let stream = TcpStream::connect(addr)
        .await
        .unwrap_or_else(|e| panic!("connect {addr}: {e}"));
    let io = TokioIo::new(stream);
    let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
        .await
        .expect("http1 handshake");
    tokio::spawn(async move {
        let _ = conn.await;
    });

    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header("host", format!("127.0.0.1:{}", addr.port()));
    for (k, v) in headers {
        builder = builder.header(*k, *v);
    }
    let req = builder
        .body(Full::new(Bytes::copy_from_slice(body)))
        .expect("build request");
    let resp = sender.send_request(req).await.expect("send request");
    let status = resp.status().as_u16();
    let bytes = resp
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    (status, bytes)
}

#[derive(Clone, Debug)]
struct RecordedGitHubCall {
    method: String,
    path: String,
    body: String,
}

async fn spawn_mock_github_api() -> (
    String,
    Arc<Mutex<Vec<RecordedGitHubCall>>>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock github");
    let addr = listener.local_addr().expect("local addr");
    let calls = Arc::new(Mutex::new(Vec::<RecordedGitHubCall>::new()));
    let calls_ref = Arc::clone(&calls);

    let handle = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let calls_inner = Arc::clone(&calls_ref);
            tokio::spawn(async move {
                let io = TokioIo::new(stream);
                let svc = service_fn(move |req: Request<Incoming>| {
                    let calls_inner = Arc::clone(&calls_inner);
                    async move {
                        let method = req.method().clone();
                        let path = req.uri().path().to_string();
                        let body_bytes = req
                            .into_body()
                            .collect()
                            .await
                            .map(|c| c.to_bytes())
                            .unwrap_or_default();
                        let body_str = String::from_utf8_lossy(&body_bytes).into_owned();
                        calls_inner.lock().unwrap().push(RecordedGitHubCall {
                            method: method.as_str().to_string(),
                            path: path.clone(),
                            body: body_str,
                        });

                        let (code, payload) = match (method, path.as_str()) {
                            (Method::POST, p) if p.ends_with("/pulls") => (
                                StatusCode::CREATED,
                                json!({
                                    "number": 17,
                                    "html_url": "https://github.example/acme/cloud-e2e/pull/17",
                                    "head": { "sha": "abc1234567890" }
                                }),
                            ),
                            (Method::GET, p) if p.contains("/comments") => {
                                (StatusCode::OK, json!([]))
                            }
                            (Method::POST, p) if p.contains("/comments") => (
                                StatusCode::CREATED,
                                json!({
                                    "id": 9001,
                                    "html_url": "https://github.example/acme/checkout/issues/42#issuecomment-9001"
                                }),
                            ),
                            (Method::PUT, p) if p.ends_with("/merge") => (
                                StatusCode::OK,
                                json!({ "merged": true, "sha": "merged42abcdef" }),
                            ),
                            _ => (StatusCode::NOT_FOUND, json!({ "message": "not found" })),
                        };

                        Ok::<_, Infallible>(
                            Response::builder()
                                .status(code)
                                .header("content-type", "application/json")
                                .body(Full::new(Bytes::from(payload.to_string())))
                                .unwrap(),
                        )
                    }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(io, svc)
                    .await;
            });
        }
    });

    (format!("http://{addr}"), calls, handle)
}

async fn spawn_checkout_app(variant: &'static str) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind app");
    let addr = listener.local_addr().expect("addr");
    let seq = Arc::new(AtomicU64::new(1));

    let handle = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let seq = Arc::clone(&seq);
            tokio::spawn(async move {
                let io = TokioIo::new(stream);
                let svc = service_fn(move |req: Request<Incoming>| {
                    let seq = Arc::clone(&seq);
                    async move {
                        let path = req.uri().path().to_string();
                        let n = seq.fetch_add(1, Ordering::SeqCst);
                        let (status, body) = match (variant, path.as_str()) {
                            ("base_a", "/api/checkout") => (
                                StatusCode::OK,
                                json!({
                                    "request_id": format!("req-a-{n}"),
                                    "subtotal_cents": 1500,
                                    "total_cents": 1650
                                }),
                            ),
                            ("base_b", "/api/checkout") => (
                                StatusCode::OK,
                                json!({
                                    "request_id": format!("req-b-{n}-alt"),
                                    "subtotal_cents": 1500,
                                    "total_cents": 1650
                                }),
                            ),
                            ("candidate_safe", "/api/checkout") => (
                                StatusCode::OK,
                                json!({
                                    "request_id": format!("req-cand-{n}"),
                                    "subtotal_cents": 1500,
                                    "total_cents": 1650
                                }),
                            ),
                            ("deterministic_replay", "/api/checkout") => (
                                StatusCode::OK,
                                json!({
                                    "subtotal_cents": 1500,
                                    "total_cents": 1650,
                                    "currency": "USD"
                                }),
                            ),
                            _ => (StatusCode::NOT_FOUND, json!({ "error": "not_found" })),
                        };

                        Ok::<_, Infallible>(
                            Response::builder()
                                .status(status)
                                .header("content-type", "application/json")
                                .header("x-mf-sql-queries", "2")
                                .body(Full::new(Bytes::from(body.to_string())))
                                .unwrap(),
                        )
                    }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(io, svc)
                    .await;
            });
        }
    });

    (addr, handle)
}

async fn spawn_static_status_server(
    status: StatusCode,
    content_type: &'static str,
    body: &'static str,
) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind static");
    let addr = listener.local_addr().expect("addr");
    let handle = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let io = TokioIo::new(stream);
                let svc = service_fn(move |_req: Request<Incoming>| async move {
                    Ok::<_, Infallible>(
                        Response::builder()
                            .status(status)
                            .header("content-type", content_type)
                            .body(Full::new(Bytes::from_static(body.as_bytes())))
                            .unwrap(),
                    )
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(io, svc)
                    .await;
            });
        }
    });
    (addr, handle)
}

fn init_git_repo(repo: &Path) {
    assert!(Command::new("git")
        .args(["init", "-b", "main", repo.to_str().unwrap()])
        .status()
        .expect("git init")
        .success());
    for (k, v) in [
        ("user.name", "Makefast E2E"),
        ("user.email", "e2e@makefast.local"),
    ] {
        assert!(Command::new("git")
            .current_dir(repo)
            .args(["config", k, v])
            .status()
            .expect("git config")
            .success());
    }
    fs::write(repo.join("README.md"), "# E2E Repo\n").expect("write readme");
    assert!(Command::new("git")
        .current_dir(repo)
        .args(["add", "README.md"])
        .status()
        .expect("git add")
        .success());
    assert!(Command::new("git")
        .current_dir(repo)
        .args(["commit", "-m", "initial commit"])
        .status()
        .expect("git commit")
        .success());
}

// =============================================================================
// E2E 1: init -> up (AWS/GCP/Azure x OpenTofu/Terraform + K8s/Flux) -> open-pr
//        -> autoscale (3 clouds) -> drift (AWS & Azure)
// =============================================================================
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_1_init_plan_up_drift_multicloud() {
    let temp = tempfile::tempdir().expect("tempdir");
    let repo = temp.path().join("multicloud-e2e");
    fs::create_dir_all(&repo).expect("mkdir repo");
    init_git_repo(&repo);

    // 1. `makefast init`
    let init_out = run_mf(
        &repo,
        &[
            "--no-prompt",
            "--json",
            "init",
            "--name",
            "multicloud-e2e",
            "--default-branch",
            "main",
            "--mode",
            "ask",
        ],
    );
    assert_ok(&init_out, "makefast init");
    assert!(repo.join("makefast.toml").is_file());

    // 2. `makefast up` across aws, gcp, azure with BOTH `--engine opentofu` and `--engine terraform`
    for cloud in ["aws", "gcp", "azure"] {
        let tofu_dir = temp.path().join(format!("{cloud}-tofu"));
        let tf_dir = temp.path().join(format!("{cloud}-tf"));

        let tofu_out = run_mf(
            &repo,
            &[
                "--json",
                "up",
                "--cloud",
                cloud,
                "--engine",
                "opentofu",
                "--k8s",
                "--flux",
                "--out",
                tofu_dir.to_str().unwrap(),
            ],
        );
        assert_ok(&tofu_out, &format!("up {cloud} opentofu"));
        let tofu_json = parse_json(&tofu_out, "up opentofu json");
        assert_eq!(tofu_json["iac_engine"], "opentofu");
        assert_eq!(tofu_json["plan"]["provider"], cloud);

        let tf_out = run_mf(
            &repo,
            &[
                "--json",
                "up",
                "--cloud",
                cloud,
                "--engine",
                "terraform",
                "--k8s",
                "--flux",
                "--out",
                tf_dir.to_str().unwrap(),
            ],
        );
        assert_ok(&tf_out, &format!("up {cloud} terraform"));
        let tf_json = parse_json(&tf_out, "up terraform json");
        assert_eq!(tf_json["iac_engine"], "terraform");
        assert_eq!(tf_json["plan"]["provider"], cloud);

        let tofu_versions =
            fs::read_to_string(tofu_dir.join(format!("infra/{cloud}/versions.tf"))).unwrap();
        let tf_versions =
            fs::read_to_string(tf_dir.join(format!("infra/{cloud}/versions.tf"))).unwrap();
        let tofu_vars =
            fs::read_to_string(tofu_dir.join(format!("infra/{cloud}/variables.tf"))).unwrap();
        let tf_vars =
            fs::read_to_string(tf_dir.join(format!("infra/{cloud}/variables.tf"))).unwrap();

        // OpenTofu emits native `encryption {` + `state_encryption_passphrase`; Terraform omits both
        assert!(
            tofu_versions.contains("encryption {"),
            "expected encryption block in {cloud} OpenTofu versions.tf"
        );
        assert!(
            !tf_versions.contains("encryption {"),
            "Terraform versions.tf for {cloud} must not contain OpenTofu encryption block"
        );
        assert!(tofu_vars.contains("state_encryption_passphrase"));
        assert!(!tf_vars.contains("state_encryption_passphrase"));

        // Flux base stack emitted in both engines
        assert!(tofu_dir
            .join(mf_cloud::flux::FLUX_OCI_SYNC_REL_PATH)
            .is_file());
        assert!(tf_dir
            .join(mf_cloud::flux::FLUX_OCI_SYNC_REL_PATH)
            .is_file());
    }

    // 3. `makefast up --cloud gcp --open-pr` against local mock GitHub PR server
    let (gh_url, gh_calls, gh_task) = spawn_mock_github_api().await;
    let open_pr_out = run_mf_env(
        &repo,
        &[
            "--json",
            "up",
            "--cloud",
            "gcp",
            "--k8s",
            "--flux",
            "--open-pr",
            "--overwrite",
            "--github-repo",
            "acme/cloud-e2e",
            "--github-api-url",
            &gh_url,
        ],
        &[("GITHUB_TOKEN", "ghp_e2e_up_token")],
    );
    assert_ok(&open_pr_out, "up --cloud gcp --open-pr");
    let open_pr_json = parse_json(&open_pr_out, "up open-pr json");
    assert_eq!(open_pr_json["pull_request"]["number"], 17);

    // Verify clean branch creation and ZERO `.makefast/` files committed in git tree!
    let branch_out = Command::new("git")
        .current_dir(&repo)
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .output()
        .expect("git rev-parse branch");
    let branch_name = String::from_utf8_lossy(&branch_out.stdout)
        .trim()
        .to_string();
    assert!(
        branch_name.starts_with("makefast/up-gcp-"),
        "unexpected PR branch name: {branch_name}"
    );
    let tree_out = Command::new("git")
        .current_dir(&repo)
        .args(["ls-tree", "-r", "--name-only", "HEAD"])
        .output()
        .expect("git ls-tree");
    let committed_files: Vec<String> = String::from_utf8_lossy(&tree_out.stdout)
        .lines()
        .map(str::to_string)
        .collect();
    assert!(committed_files.iter().any(|p| p == "infra/gcp/versions.tf"));
    assert!(
        committed_files
            .iter()
            .all(|p| !p.starts_with(".makefast/") && !p.contains("/.makefast/")),
        "ZERO .makefast/ files may be committed: {committed_files:?}"
    );
    assert!(gh_calls
        .lock()
        .unwrap()
        .iter()
        .any(|c| c.method == "POST" && c.path == "/repos/acme/cloud-e2e/pulls"));

    // 4. `makefast autoscale` across all 3 clouds
    for (cloud, marker) in [
        ("aws", "kind: EC2NodeClass"),
        ("gcp", "nodePoolAutoCreation"),
        ("azure", "kind: AKSNodeClass"),
    ] {
        let auto_out = run_mf(
            &repo,
            &[
                "--json",
                "autoscale",
                "--cloud",
                cloud,
                "--pool-name",
                "e2e-nvme-pool",
            ],
        );
        assert_ok(&auto_out, &format!("autoscale {cloud}"));
        let auto_json = parse_json(&auto_out, "autoscale json");
        let yaml = auto_json["content"].as_str().expect("autoscale yaml");
        assert!(yaml.contains(marker), "expected `{marker}` in {cloud} YAML");
    }

    // 5. `makefast drift` for AWS & Azure generating `import` HCL
    let aws_inv = temp.path().join("aws_inv.json");
    fs::write(
        &aws_inv,
        r#"[{"resource_type":"aws_s3_bucket","resource_id":"e2e-prod-bucket","attributes":{"bucket":"e2e-prod-bucket"}}]"#,
    )
    .unwrap();
    let aws_import_hcl = temp.path().join("aws_imports.tf");
    let aws_drift = run_mf(
        &repo,
        &[
            "--json",
            "drift",
            "--cloud",
            "aws",
            "--inventory",
            aws_inv.to_str().unwrap(),
            "--import-out",
            aws_import_hcl.to_str().unwrap(),
        ],
    );
    assert_ok(&aws_drift, "drift aws");
    let aws_drift_json = parse_json(&aws_drift, "drift aws json");
    assert_eq!(aws_drift_json["zero_diff_ready"], true);
    assert!(fs::read_to_string(&aws_import_hcl)
        .unwrap()
        .contains("import {"));

    let azure_inv = temp.path().join("azure_inv.json");
    fs::write(
        &azure_inv,
        r#"{"value":[{"id":"/subscriptions/sub-e2e/resourceGroups/rg-e2e/providers/Microsoft.Storage/storageAccounts/ste2e01","name":"ste2e01","type":"Microsoft.Storage/storageAccounts","location":"eastus2"}]}"#,
    )
    .unwrap();
    let azure_import_hcl = temp.path().join("azure_imports.tf");
    let azure_drift = run_mf(
        &repo,
        &[
            "--json",
            "drift",
            "--cloud",
            "azure",
            "--inventory",
            azure_inv.to_str().unwrap(),
            "--import-out",
            azure_import_hcl.to_str().unwrap(),
        ],
    );
    assert_ok(&azure_drift, "drift azure");
    let azure_drift_json = parse_json(&azure_drift, "drift azure json");
    assert_eq!(azure_drift_json["zero_diff_ready"], true);
    assert!(fs::read_to_string(&azure_import_hcl)
        .unwrap()
        .contains("import {"));

    gh_task.abort();
}

// =============================================================================
// E2E 2: record -> replay (3/3) -> prove (ask, propose, MF-SEC-001, auto+merge)
//        -> receipt-verify -> changelog list/verify -> mock GitHub assertions
// =============================================================================
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_2_record_replay_prove_council_changelog_github_merge() {
    let temp = tempfile::tempdir().expect("tempdir");
    let repo = temp.path().join("checkout-e2e");
    fs::create_dir_all(&repo).expect("mkdir repo");

    let (base_a, t_a) = spawn_checkout_app("base_a").await;
    let (base_b, t_b) = spawn_checkout_app("base_b").await;
    let (cand_safe, t_c) = spawn_checkout_app("candidate_safe").await;
    let (det_target, t_d) = spawn_checkout_app("deterministic_replay").await;
    let (gh_url, gh_calls, t_gh) = spawn_mock_github_api().await;

    // 1. `makefast record` capturing 2 live requests with auth header scrubbing
    let corpus_path = temp.path().join("checkout-corpus.json");
    let (mut rec_guard, rec_addr) = spawn_daemon_and_wait_addr(
        &repo,
        &[
            "--json",
            "record",
            "--upstream",
            &format!("http://{base_a}"),
            "--bind",
            "127.0.0.1:0",
            "--corpus-out",
            corpus_path.to_str().unwrap(),
            "--corpus-id",
            "e2e-checkout",
            "--max-requests",
            "2",
        ],
    );
    for _ in 0..2 {
        let (st, _) = http_req(
            rec_addr,
            "GET",
            "/api/checkout",
            &[("authorization", "Bearer super-secret-prod-jwt")],
            b"",
        )
        .await;
        assert_eq!(st, 200);
    }
    let rec_status = rec_guard
        .child
        .take()
        .unwrap()
        .wait()
        .expect("wait record exit");
    assert!(rec_status.success(), "makefast record must exit 0");
    let corpus_val: Value =
        serde_json::from_str(&fs::read_to_string(&corpus_path).unwrap()).unwrap();
    assert_eq!(corpus_val["exchanges"].as_array().unwrap().len(), 2);
    assert!(
        corpus_val["exchanges"][0]["inbound_request"]["headers"]["authorization"]
            .as_str()
            .unwrap()
            .starts_with("REDACTED-SHA256:")
    );

    // 2. `makefast replay --runs 3` verifying 3/3 identical runs
    let replay_out = run_mf(
        &repo,
        &[
            "--json",
            "replay",
            "--corpus",
            corpus_path.to_str().unwrap(),
            "--target",
            &format!("http://{det_target}"),
            "--runs",
            "3",
        ],
    );
    assert_ok(&replay_out, "makefast replay");
    let replay_json = parse_json(&replay_out, "replay json");
    assert_eq!(replay_json["runs"], 3);
    assert_eq!(replay_json["identical_runs"], 3);
    assert_eq!(replay_json["all_identical"], true);

    // 3. `makefast prove` across `ask`, `propose`, self-approval rejection (`MF-SEC-001`), and `auto`
    let safe_sql = repo.join("safe_check.sql");
    fs::write(&safe_sql, "SET lock_timeout = '2s';\nSELECT 1;\n").unwrap();
    let safe_sql_str = safe_sql.to_string_lossy().to_string();

    // 3a. `ask` mode without approver -> AwaitHumanApproval
    fs::write(
        repo.join("makefast.toml"),
        "[project]\nname = \"checkout-e2e\"\n\n[approval]\nmode = \"ask\"\nrequire_distinct_approver = true\n",
    )
    .unwrap();
    let ask_out = run_mf(
        &repo,
        &[
            "--json",
            "prove",
            "--repo",
            "acme/checkout",
            "--pr",
            "42",
            "--actor",
            "alice",
            "--migrations",
            &safe_sql_str,
        ],
    );
    assert_ok(&ask_out, "prove ask");
    let ask_json = parse_json(&ask_out, "prove ask json");
    assert_eq!(ask_json["decision"]["action"], "await_human_approval");

    // 3b. `propose` mode -> ProposeOnly
    fs::write(
        repo.join("makefast.toml"),
        "[project]\nname = \"checkout-e2e\"\n\n[approval]\nmode = \"propose\"\n",
    )
    .unwrap();
    let prop_out = run_mf(
        &repo,
        &[
            "--json",
            "prove",
            "--repo",
            "acme/checkout",
            "--pr",
            "42",
            "--actor",
            "alice",
            "--migrations",
            &safe_sql_str,
        ],
    );
    assert_ok(&prop_out, "prove propose");
    let prop_json = parse_json(&prop_out, "prove propose json");
    assert_eq!(prop_json["decision"]["action"], "propose_only");

    // 3c. Self-approval rejection (`MF-SEC-001`) -> exit 2 + BlockedSelfApproval
    fs::write(
        repo.join("makefast.toml"),
        "[project]\nname = \"checkout-e2e\"\n\n[approval]\nmode = \"ask\"\nrequire_distinct_approver = true\n",
    )
    .unwrap();
    let self_out = run_mf(
        &repo,
        &[
            "--json",
            "prove",
            "--repo",
            "acme/checkout",
            "--pr",
            "42",
            "--actor",
            "alice",
            "--approver",
            "@Alice",
            "--migrations",
            &safe_sql_str,
        ],
    );
    assert_eq!(self_out.status.code(), Some(2));
    let self_json = parse_json(&self_out, "prove self-approval json");
    assert_eq!(self_json["decision"]["distinct_approver_satisfied"], false);
    assert!(matches!(
        self_json["decision"]["action"].as_str(),
        Some("blocked_self_approval" | "blocked_failed_checks")
    ));
    let findings = self_json["ai_council"]["findings"].as_array().unwrap();
    assert!(
        findings.iter().any(|f| f["rule_id"] == "MF-SEC-001"),
        "expected MF-SEC-001 finding in ai_council: {findings:?}"
    );

    // 3d. `auto` mode with live Tri-Fork replay + `--github-pr 42 --apply-merge`
    fs::write(
        repo.join("makefast.toml"),
        "[project]\nname = \"checkout-e2e\"\n\n[approval]\nmode = \"auto\"\n",
    )
    .unwrap();
    let receipt_path = temp.path().join("pr42-receipt.json");
    let auto_out = run_mf_env(
        &repo,
        &[
            "--json",
            "prove",
            "--corpus",
            corpus_path.to_str().unwrap(),
            "--base-a",
            &format!("http://{base_a}"),
            "--base-b",
            &format!("http://{base_b}"),
            "--candidate",
            &format!("http://{cand_safe}"),
            "--repo",
            "acme/checkout",
            "--pr",
            "42",
            "--actor",
            "makefast-bot",
            "--github-pr",
            "42",
            "--github-repo",
            "acme/checkout",
            "--github-api-url",
            &gh_url,
            "--apply-merge",
            "--receipt-out",
            receipt_path.to_str().unwrap(),
        ],
        &[("GITHUB_TOKEN", "ghp_e2e_merge_token")],
    );
    assert_ok(&auto_out, "prove auto + merge");
    let auto_json = parse_json(&auto_out, "prove auto json");
    assert_eq!(auto_json["decision"]["action"], "auto_merge_allowed");
    assert_eq!(auto_json["merged_pr"], true);

    // 4. Verify DSSE receipt via `makefast receipt-verify` (+ tamper rejection)
    let verify_ok = run_mf(
        &repo,
        &["--json", "receipt-verify", receipt_path.to_str().unwrap()],
    );
    assert_ok(&verify_ok, "receipt-verify");
    assert_eq!(parse_json(&verify_ok, "verify json")["verified"], true);

    let mut tampered: Value =
        serde_json::from_str(&fs::read_to_string(&receipt_path).unwrap()).unwrap();
    tampered["receipt_id"] = json!("rcpt-tampered");
    let tampered_path = temp.path().join("tampered-receipt.json");
    fs::write(
        &tampered_path,
        serde_json::to_vec_pretty(&tampered).unwrap(),
    )
    .unwrap();
    let verify_bad = run_mf(
        &repo,
        &["--json", "receipt-verify", tampered_path.to_str().unwrap()],
    );
    assert_eq!(verify_bad.status.code(), Some(2));
    assert_eq!(parse_json(&verify_bad, "tampered json")["verified"], false);

    // 5. Verify signed Change Log via `changelog list` & `changelog verify`
    let cl_list = run_mf(&repo, &["--json", "changelog", "list"]);
    assert_ok(&cl_list, "changelog list");
    let entries = parse_json(&cl_list, "changelog list json");
    let arr = entries.as_array().expect("changelog array");
    assert!(!arr.is_empty());
    let cl_entry_path = temp.path().join("changelog-entry.json");
    fs::write(&cl_entry_path, serde_json::to_vec_pretty(&arr[0]).unwrap()).unwrap();
    let cl_verify = run_mf(
        &repo,
        &[
            "--json",
            "changelog",
            "verify",
            cl_entry_path.to_str().unwrap(),
        ],
    );
    assert_ok(&cl_verify, "changelog verify");
    assert_eq!(parse_json(&cl_verify, "changelog verify")["verified"], true);

    // 6. Verify mock GitHub received both PR proof comment and merge call
    let recorded = gh_calls.lock().unwrap().clone();
    assert!(
        recorded.iter().any(|c| {
            c.method == "POST"
                && c.path == "/repos/acme/checkout/issues/42/comments"
                && c.body.contains(PROOF_COMMENT_MARKER)
        }),
        "expected PR proof comment POST, got: {recorded:?}"
    );
    assert!(
        recorded
            .iter()
            .any(|c| c.method == "PUT" && c.path == "/repos/acme/checkout/pulls/42/merge"),
        "expected PR merge PUT, got: {recorded:?}"
    );

    t_a.abort();
    t_b.abort();
    t_c.abort();
    t_d.abort();
    t_gh.abort();
}

// =============================================================================
// E2E 3: serve (SPA + PWA + OpenAPI + /api/snapshot) -> signed webhook ->
//        worker --once -> /api/v1/state -> mcp stdio (16 tools) -> audit verify
// =============================================================================
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_3_control_plane_worker_spa_mcp_and_audit() {
    let temp = tempfile::tempdir().expect("tempdir");
    let repo = temp.path().join("control-e2e-app");
    fs::create_dir_all(&repo).expect("mkdir repo");

    let init_out = run_mf(
        &repo,
        &[
            "--no-prompt",
            "--json",
            "init",
            "--name",
            "control-e2e-app",
            "--mode",
            "auto",
        ],
    );
    assert_ok(&init_out, "init control-e2e-app");

    // 1. Start `makefast serve`
    let webhook_secret = "e2e-cp-webhook-secret";
    let agent_token = "e2e-cp-agent-token";
    let (mut cp_guard, cp_addr) = spawn_daemon_and_wait_addr(
        &repo,
        &[
            "serve",
            "--bind",
            "127.0.0.1:0",
            "--webhook-secret",
            webhook_secret,
            "--agent-token",
            agent_token,
        ],
    );

    // 2. Verify embedded React SPA, PWA manifest, OpenAPI 3.1, and `/api/snapshot`
    let (spa_st, spa_body) = http_req(cp_addr, "GET", "/", &[], b"").await;
    assert_eq!(spa_st, 200);
    assert!(String::from_utf8_lossy(&spa_body)
        .to_ascii_lowercase()
        .contains("<!doctype html>"));

    let (man_st, man_body) = http_req(cp_addr, "GET", "/manifest.webmanifest", &[], b"").await;
    assert_eq!(man_st, 200);
    let man_json: Value = serde_json::from_slice(&man_body).expect("manifest json");
    assert!(man_json.get("name").and_then(Value::as_str).is_some());

    let (oa_st, oa_body) = http_req(cp_addr, "GET", "/openapi.json", &[], b"").await;
    assert_eq!(oa_st, 200);
    let oa_json: Value = serde_json::from_slice(&oa_body).expect("openapi json");
    assert_eq!(oa_json["openapi"], "3.1.0");

    let (snap_st, snap_body) = http_req(cp_addr, "GET", "/api/snapshot", &[], b"").await;
    assert_eq!(snap_st, 200);
    let snap_json: Value = serde_json::from_slice(&snap_body).expect("snapshot json");
    assert_eq!(snap_json["project_name"], "control-e2e-app");

    // 3. Post signed GitHub webhook to enqueue a job
    let wh_payload = serde_json::to_vec(&json!({
        "action": "opened",
        "number": 73,
        "repository": { "full_name": "acme/control-e2e-app" },
        "pull_request": {
            "number": 73,
            "head": { "sha": "deadbeef0073", "ref": "feat/e2e" },
            "base": { "sha": "base00000001", "ref": "main" },
            "user": { "login": "dev-author" }
        }
    }))
    .unwrap();
    let wh_sig = compute_github_signature(webhook_secret.as_bytes(), &wh_payload);
    let (wh_st, _) = http_req(
        cp_addr,
        "POST",
        "/webhooks/github",
        &[
            ("X-GitHub-Event", "pull_request"),
            ("X-GitHub-Delivery", "deliv-e2e-73"),
            ("X-Hub-Signature-256", &wh_sig),
            ("Content-Type", "application/json"),
        ],
        &wh_payload,
    )
    .await;
    assert_eq!(wh_st, 202);

    // 4. Run `makefast worker --once` to claim, verify Ed25519 envelope, execute, and report
    let cp_origin = format!("http://{cp_addr}");
    let repo_clone = repo.clone();
    let worker_out = tokio::task::spawn_blocking(move || {
        run_mf(
            &repo_clone,
            &[
                "--json",
                "worker",
                "--control-plane",
                &cp_origin,
                "--token",
                agent_token,
                "--worker-id",
                "e2e-vpc-worker",
                "--once",
            ],
        )
    })
    .await
    .expect("join worker");
    assert_ok(&worker_out, "makefast worker --once");
    let worker_json = parse_json(&worker_out, "worker json");
    assert_eq!(worker_json["envelope_verified"], true);
    assert_eq!(worker_json["succeeded"], true);
    let job_id = worker_json["job_id"]
        .as_str()
        .expect("worker job_id")
        .to_string();

    // 5. Verify completed job `result_summary` in `/api/v1/state`
    let (state_st, state_body) = http_req(cp_addr, "GET", "/api/v1/state", &[], b"").await;
    assert_eq!(state_st, 200);
    let state_json: Value = serde_json::from_slice(&state_body).expect("state json");
    let completed = state_json["completed_job_results"]
        .as_array()
        .expect("completed_job_results");
    assert!(
        completed
            .iter()
            .any(|r| r["job_id"] == job_id && r["result_summary"].is_object()),
        "expected job `{job_id}` with result_summary in /api/v1/state: {state_json}"
    );
    cp_guard.stop();

    // 6. Run `makefast mcp` over stdio (initialize, 16 tools, `status_snapshot`)
    let mut mcp_child = Command::new(BIN)
        .args(["--root", repo.to_str().unwrap(), "mcp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn makefast mcp");
    {
        let stdin = mcp_child.stdin.as_mut().expect("mcp stdin");
        writeln!(
            stdin,
            "{}",
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}})
        )
        .unwrap();
        writeln!(
            stdin,
            "{}",
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}})
        )
        .unwrap();
        writeln!(
            stdin,
            "{}",
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"status_snapshot","arguments":{}}})
        )
        .unwrap();
    }
    let mcp_out = mcp_child.wait_with_output().expect("wait mcp output");
    assert_ok(&mcp_out, "makefast mcp stdio");
    let lines: Vec<Value> = String::from_utf8_lossy(&mcp_out.stdout)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<Value>(l).expect("parse mcp jsonrpc line"))
        .collect();
    assert_eq!(lines.len(), 3, "expected 3 JSON-RPC replies: {lines:?}");
    assert_eq!(lines[0]["result"]["protocolVersion"], "2026-07-28");
    assert_eq!(lines[1]["result"]["tools"].as_array().unwrap().len(), 16);
    assert_eq!(lines[2]["result"]["isError"], false);
    assert!(lines[2]["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("control-e2e-app"));

    // 7. Verify recorded MCP audit entry via `audit list` + `audit verify`
    let audit_list = run_mf(&repo, &["--json", "audit", "list"]);
    assert_ok(&audit_list, "audit list");
    let audit_entries = parse_json(&audit_list, "audit list json");
    let mcp_entry = audit_entries
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["action"] == "mcp.status_snapshot")
        .expect("expected mcp.status_snapshot audit entry");
    let audit_entry_path = temp.path().join("mcp-audit-entry.json");
    fs::write(
        &audit_entry_path,
        serde_json::to_vec_pretty(mcp_entry).unwrap(),
    )
    .unwrap();
    let audit_verify = run_mf(
        &repo,
        &[
            "--json",
            "audit",
            "verify",
            audit_entry_path.to_str().unwrap(),
        ],
    );
    assert_ok(&audit_verify, "audit verify");
    assert_eq!(
        parse_json(&audit_verify, "audit verify json")["verified"],
        true
    );
}

// =============================================================================
// E2E 4: telemetry gateway + OTLP spans + generate/query/promql + alarm
//        eval/list/ack/resolve + incident reproduce + aws-emulator persistence
// =============================================================================
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_4_telemetry_alarms_incident_repro_and_aws_emulator_persistence() {
    let temp = tempfile::tempdir().expect("tempdir");
    let repo = temp.path().join("telemetry-e2e-svc");
    fs::create_dir_all(&repo).expect("mkdir repo");

    assert_ok(
        &run_mf(
            &repo,
            &[
                "--no-prompt",
                "--json",
                "init",
                "--name",
                "telemetry-e2e-svc",
                "--mode",
                "ask",
            ],
        ),
        "init telemetry repo",
    );

    // 1. Start `makefast telemetry gateway` and post 6 OTLP JSON error spans
    let (mut gw_guard, gw_addr) =
        spawn_daemon_and_wait_addr(&repo, &["telemetry", "gateway", "--bind", "127.0.0.1:0"]);

    let now_ns = (Utc::now().timestamp_millis() as u64) * 1_000_000;
    let spans: Vec<Value> = (0..6u64)
        .map(|i| {
            json!({
                "traceId": format!("4400000000000000000000000000{:04x}", i),
                "spanId": format!("000000000004{:04x}", i + 1),
                "name": "GET /api/fail",
                "startTimeUnixNano": (now_ns + i * 1_000_000).to_string(),
                "endTimeUnixNano": (now_ns + i * 1_000_000 + 400_000_000).to_string(),
                "status": { "code": 2, "message": "HTTP 500" }
            })
        })
        .collect();
    let otlp_payload = serde_json::to_vec(&json!({
        "resourceSpans": [{
            "resource": {
                "attributes": [
                    { "key": "service.name", "value": { "stringValue": "telemetry-e2e-svc" } }
                ]
            },
            "scopeSpans": [{ "spans": spans }]
        }]
    }))
    .unwrap();
    let (otlp_st, _) = http_req(
        gw_addr,
        "POST",
        "/v1/traces",
        &[("Content-Type", "application/json")],
        &otlp_payload,
    )
    .await;
    assert_eq!(otlp_st, 200);
    gw_guard.stop();

    // 2. `telemetry generate`, `telemetry query`, `telemetry promql`
    let gen_out = run_mf(&repo, &["--json", "telemetry", "generate", "--overwrite"]);
    assert_ok(&gen_out, "telemetry generate");
    let gen_json = parse_json(&gen_out, "telemetry generate json");
    assert!(!gen_json["written_paths"].as_array().unwrap().is_empty());

    let query_out = run_mf(
        &repo,
        &[
            "--json",
            "telemetry",
            "query",
            "--service",
            "telemetry-e2e-svc",
        ],
    );
    assert_ok(&query_out, "telemetry query");
    let query_json = parse_json(&query_out, "telemetry query json");
    assert_eq!(query_json["total_spans"], 6);
    assert_eq!(query_json["error_spans"], 6);

    let promql_out = run_mf(&repo, &["telemetry", "promql", "sum(http_requests_total)"]);
    assert_ok(&promql_out, "telemetry promql");
    let promql_json = parse_json(&promql_out, "telemetry promql json");
    assert_eq!(promql_json["status"], "success");
    assert!(!promql_json["data"]["result"].as_array().unwrap().is_empty());

    // 3. `alarm eval` -> `alarm list` -> `alarm ack` -> `alarm resolve`
    let eval_out = run_mf(&repo, &["--json", "alarm", "eval"]);
    assert_ok(&eval_out, "alarm eval");
    let eval_alarms = parse_json(&eval_out, "alarm eval json");
    let alarm_id = eval_alarms
        .as_array()
        .expect("alarms array")
        .first()
        .expect("at least 1 firing alarm")["alarm_id"]
        .as_str()
        .unwrap()
        .to_string();

    let list_out = run_mf(&repo, &["--json", "alarm", "list"]);
    assert_ok(&list_out, "alarm list");
    assert!(parse_json(&list_out, "alarm list json")
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a["alarm_id"] == alarm_id && a["state"] == "firing"));

    let ack_out = run_mf(
        &repo,
        &["--json", "alarm", "ack", &alarm_id, "--by", "@oncall-sre"],
    );
    assert_ok(&ack_out, "alarm ack");
    let ack_json = parse_json(&ack_out, "alarm ack json");
    assert_eq!(ack_json["state"], "acknowledged");
    assert_eq!(ack_json["acknowledged_by"], "@oncall-sre");

    let resolve_out = run_mf(&repo, &["--json", "alarm", "resolve", &alarm_id]);
    assert_ok(&resolve_out, "alarm resolve");
    assert_eq!(
        parse_json(&resolve_out, "alarm resolve json")["state"],
        "resolved"
    );
    let list_after = run_mf(&repo, &["--json", "alarm", "list"]);
    assert!(parse_json(&list_after, "alarm list after resolve")
        .as_array()
        .unwrap()
        .is_empty());

    // 4. Golden snapshot + `incident reproduce` against live broken (500) & fix (200) servers
    let golden_dir = temp.path().join("golden-snap");
    fs::create_dir_all(&golden_dir).unwrap();
    fs::write(
        golden_dir.join("seed.sql"),
        "INSERT INTO users VALUES ('ops@acme.io', 'sk_live_incident_999999');\n",
    )
    .unwrap();
    let reg_out = run_mf(
        &repo,
        &[
            "--json",
            "incident",
            "snapshot-register",
            "snap-e2e-4",
            "--path",
            golden_dir.to_str().unwrap(),
            "--commit",
            "abc1111",
            "--created-at",
            "2020-01-01T00:00:00Z",
        ],
    );
    assert_ok(&reg_out, "incident snapshot-register");

    let (broken_addr, t_broken) = spawn_static_status_server(
        StatusCode::INTERNAL_SERVER_ERROR,
        "application/json",
        r#"{"error":"panic"}"#,
    )
    .await;
    let (fix_addr, t_fix) =
        spawn_static_status_server(StatusCode::OK, "application/json", r#"{"ok":true}"#).await;

    let alert_path = temp.path().join("alert.json");
    fs::write(
        &alert_path,
        serde_json::to_vec_pretty(&json!({
            "incident_id": "inc-e2e-4",
            "source": "open_telemetry",
            "service": "telemetry-e2e-svc",
            "title": "500 spike on /api/fail",
            "triggered_at_utc": "2026-12-04T12:00:00Z",
            "failing_route": "/api/fail",
            "raw_summary": "error_rate=100%"
        }))
        .unwrap(),
    )
    .unwrap();
    let corpus_path = temp.path().join("inc-corpus.json");
    fs::write(
        &corpus_path,
        serde_json::to_vec_pretty(&json!({
            "corpus_id": "inc-burst",
            "created_at_utc": "2026-12-04T12:00:00Z",
            "pii_scrubbed": true,
            "exchanges": [{
                "exchange_id": "ex-fail-1",
                "recorded_at_utc": "2026-12-04T12:00:00Z",
                "inbound_request": { "method": "GET", "path": "/api/fail", "headers": {} },
                "recorded_response": { "status": 500, "headers": {} },
                "outbound_calls": [],
                "sql_query_count": 1
            }]
        }))
        .unwrap(),
    )
    .unwrap();

    let repro_out = run_mf(
        &repo,
        &[
            "--json",
            "incident",
            "reproduce",
            "--alert",
            alert_path.to_str().unwrap(),
            "--corpus",
            corpus_path.to_str().unwrap(),
            "--broken",
            &format!("http://{broken_addr}"),
            "--fix",
            &format!("http://{fix_addr}"),
            "--fix-commit",
            "fix2222",
            "--repo",
            "acme/telemetry-e2e-svc",
        ],
    );
    assert_ok(&repro_out, "incident reproduce");
    let repro_json = parse_json(&repro_out, "incident reproduce json");
    assert_eq!(repro_json["incident"]["status"], "fix_proven");
    assert_eq!(repro_json["incident"]["before_5xx_count"], 1);
    assert_eq!(repro_json["incident"]["after_5xx_count"], 0);
    assert!(repro_json["receipt"].is_object());

    let inc_rcpt_path = temp.path().join("incident-receipt.json");
    fs::write(
        &inc_rcpt_path,
        serde_json::to_vec_pretty(&repro_json["receipt"]).unwrap(),
    )
    .unwrap();
    let verify_inc = run_mf(
        &repo,
        &["--json", "receipt-verify", inc_rcpt_path.to_str().unwrap()],
    );
    assert_ok(&verify_inc, "verify incident receipt");
    assert_eq!(parse_json(&verify_inc, "inc verify")["verified"], true);

    // 5. `makefast aws-emulator --state-dir` S3 PUT/GET + STS + SIGINT graceful save + restart reload
    let aws_state_dir = temp.path().join("aws-emu-state");
    fs::create_dir_all(&aws_state_dir).unwrap();
    let (mut emu1, emu1_addr) = spawn_daemon_and_wait_addr(
        &repo,
        &[
            "aws-emulator",
            "--bind",
            "127.0.0.1:0",
            "--state-dir",
            aws_state_dir.to_str().unwrap(),
        ],
    );
    let (bkt_st, _) = http_req(emu1_addr, "PUT", "/persist-bkt", &[], b"").await;
    assert_eq!(bkt_st, 200);
    let payload = br#"{"persisted":true,"version":42}"#;
    let (put_st, _) = http_req(
        emu1_addr,
        "PUT",
        "/persist-bkt/state.json",
        &[("content-type", "application/json")],
        payload,
    )
    .await;
    assert_eq!(put_st, 200);
    let (get1_st, get1_body) =
        http_req(emu1_addr, "GET", "/persist-bkt/state.json", &[], b"").await;
    assert_eq!(get1_st, 200);
    assert_eq!(get1_body.as_ref(), payload);

    let (sts_st, sts_body) = http_req(
        emu1_addr,
        "POST",
        "/",
        &[("content-type", "application/x-www-form-urlencoded")],
        b"Action=GetCallerIdentity&Version=2011-06-15",
    )
    .await;
    assert_eq!(sts_st, 200);
    assert!(String::from_utf8_lossy(&sts_body).contains("GetCallerIdentityResponse"));

    // Send SIGINT so `tokio::signal::ctrl_c()` triggers `save_to_dir`
    let emu1_exit = emu1.send_sigint_and_wait(Duration::from_secs(10));
    assert!(
        emu1_exit.success(),
        "aws-emulator SIGINT exit: {emu1_exit:?}"
    );
    assert!(
        aws_state_dir.join("s3_manifest.json").is_file(),
        "expected s3_manifest.json after graceful SIGINT shutdown"
    );

    // Restart against the same `--state-dir` and verify S3 object survived restart
    let (mut emu2, emu2_addr) = spawn_daemon_and_wait_addr(
        &repo,
        &[
            "aws-emulator",
            "--bind",
            "127.0.0.1:0",
            "--state-dir",
            aws_state_dir.to_str().unwrap(),
        ],
    );
    let (get2_st, get2_body) =
        http_req(emu2_addr, "GET", "/persist-bkt/state.json", &[], b"").await;
    assert_eq!(get2_st, 200);
    assert_eq!(get2_body.as_ref(), payload);
    emu2.stop();

    t_broken.abort();
    t_fix.abort();
}

// =============================================================================
// E2E 5: rollout (canary-eval, feedback-record, merge-queue, tia-run + flaky
//        list/release, flagd-eval, focus-cost) + migration-gov + stack --audit
//        + run-workflow -> replay-workflow offline parity + browser replay/export
// =============================================================================
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_5_rollout_merge_queue_tia_flaky_flagd_focus_migration_workflow_and_browser() {
    let temp = tempfile::tempdir().expect("tempdir");
    let repo = temp.path().join("rollout-e2e");
    fs::create_dir_all(&repo).expect("mkdir repo");

    assert_ok(
        &run_mf(
            &repo,
            &[
                "--no-prompt",
                "--json",
                "init",
                "--name",
                "rollout-e2e",
                "--mode",
                "ask",
            ],
        ),
        "init rollout repo",
    );

    // 1. `rollout canary-eval` (`Promote` & `Rollback`)
    let promote_win = temp.path().join("canary-promote.json");
    fs::write(
        &promote_win,
        serde_json::to_vec_pretty(&json!({
            "service": "checkout",
            "step_weight_pct": 25,
            "sample_count": 500,
            "min_required_samples": 100,
            "baseline_error_rate": 0.002,
            "canary_error_rate": 0.0025,
            "max_error_rate_delta": 0.01,
            "baseline_p99_ms": 100.0,
            "canary_p99_ms": 108.0,
            "max_p99_ratio": 1.25
        }))
        .unwrap(),
    )
    .unwrap();
    let prom_out = run_mf(
        &repo,
        &[
            "--json",
            "rollout",
            "canary-eval",
            promote_win.to_str().unwrap(),
        ],
    );
    assert_ok(&prom_out, "canary-eval promote");
    assert_eq!(parse_json(&prom_out, "promote json")["decision"], "promote");

    let rollback_win = temp.path().join("canary-rollback.json");
    fs::write(
        &rollback_win,
        serde_json::to_vec_pretty(&json!({
            "service": "checkout",
            "step_weight_pct": 25,
            "sample_count": 500,
            "min_required_samples": 100,
            "baseline_error_rate": 0.002,
            "canary_error_rate": 0.08,
            "max_error_rate_delta": 0.01,
            "baseline_p99_ms": 100.0,
            "canary_p99_ms": 260.0,
            "max_p99_ratio": 1.25
        }))
        .unwrap(),
    )
    .unwrap();
    let rb_out = run_mf(
        &repo,
        &[
            "--json",
            "rollout",
            "canary-eval",
            rollback_win.to_str().unwrap(),
        ],
    );
    assert_eq!(rb_out.status.code(), Some(2));
    assert_eq!(parse_json(&rb_out, "rollback json")["decision"], "rollback");

    // 2. `rollout feedback-record`
    let fb_out = run_mf(
        &repo,
        &[
            "--json",
            "rollout",
            "feedback-record",
            "--pr",
            "55",
            "--commit",
            "sha0055",
            "--service",
            "checkout",
            "--reason",
            "5xx canary breach",
            "--files",
            "src/checkout.rs,src/tax.rs",
        ],
    );
    assert_ok(&fb_out, "feedback-record");
    assert_eq!(
        parse_json(&fb_out, "feedback json")["rollback_id"],
        "rollback-checkout-pr55"
    );

    // 3. `rollout merge-queue enqueue/run` (evicts bad PR #102, merges good PRs #101 & #103)
    for (pr, sha, author) in [
        ("101", "sha101", "dev-a"),
        ("102", "sha102", "dev-b"),
        ("103", "sha103", "dev-c"),
    ] {
        assert_ok(
            &run_mf(
                &repo,
                &[
                    "--json",
                    "rollout",
                    "merge-queue",
                    "enqueue",
                    "--pr",
                    pr,
                    "--commit",
                    sha,
                    "--author",
                    author,
                ],
            ),
            "merge-queue enqueue",
        );
    }
    let mq_run = run_mf(
        &repo,
        &[
            "--json",
            "rollout",
            "merge-queue",
            "run",
            "--failing-prs",
            "102",
        ],
    );
    assert_ok(&mq_run, "merge-queue run");
    let mq_json = parse_json(&mq_run, "merge-queue run json");
    assert_eq!(mq_json["evicted_prs"], json!([102]));
    assert_eq!(mq_json["merged_prs"], json!([101, 103]));

    // 4. `rollout tia-run` (auto-quarantines same-SHA flake) + `flaky list` + `flaky release`
    let tia_pass = run_mf(
        &repo,
        &[
            "--json",
            "rollout",
            "tia-run",
            "--commit",
            "same-sha-flake",
            "--cmd",
            "flaky_e2e_test=exit 0",
        ],
    );
    assert_ok(&tia_pass, "tia-run pass");

    let tia_fail = run_mf(
        &repo,
        &[
            "--json",
            "rollout",
            "tia-run",
            "--commit",
            "same-sha-flake",
            "--cmd",
            "flaky_e2e_test=exit 1",
        ],
    );
    assert_ok(&tia_fail, "tia-run auto-quarantine flake");
    let tia_fail_json = parse_json(&tia_fail, "tia-run flake json");
    assert!(tia_fail_json["quarantined_tests"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t == "flaky_e2e_test"));

    let flaky_list = run_mf(&repo, &["--json", "rollout", "flaky", "list"]);
    assert_ok(&flaky_list, "flaky list");
    assert!(parse_json(&flaky_list, "flaky list json")
        .as_array()
        .unwrap()
        .iter()
        .any(|q| q["test_id"] == "flaky_e2e_test"));

    let flaky_rel = run_mf(
        &repo,
        &["--json", "rollout", "flaky", "release", "flaky_e2e_test"],
    );
    assert_ok(&flaky_rel, "flaky release");
    assert_eq!(parse_json(&flaky_rel, "flaky release")["released"], true);
    let flaky_after = run_mf(&repo, &["--json", "rollout", "flaky", "list"]);
    assert!(parse_json(&flaky_after, "flaky list empty")
        .as_array()
        .unwrap()
        .is_empty());

    // 5. `rollout flagd-eval`
    let flags_path = temp.path().join("flags.json");
    fs::write(
        &flags_path,
        serde_json::to_vec_pretty(&json!({
            "flags": {
                "new-checkout": {
                    "state": "ENABLED",
                    "variants": { "on": true, "off": false },
                    "defaultVariant": "off",
                    "targeting": {
                        "if": [
                            { "==": [{ "var": "tier" }, "enterprise"] },
                            "on",
                            "off"
                        ]
                    }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let flag_out = run_mf(
        &repo,
        &[
            "--json",
            "rollout",
            "flagd-eval",
            flags_path.to_str().unwrap(),
            "--flag",
            "new-checkout",
            "--context",
            r#"{"tier":"enterprise"}"#,
        ],
    );
    assert_ok(&flag_out, "flagd-eval");
    let flag_json = parse_json(&flag_out, "flagd-eval json");
    assert_eq!(flag_json["value"], true);
    assert_eq!(flag_json["variant"], "on");

    // 6. `rollout focus-cost` (AWS + GCP + Azure CSV)
    let focus_csv = temp.path().join("focus-tricloud.csv");
    fs::write(
        &focus_csv,
        "ProviderName,ServiceName,BilledCost,EffectiveCost,ResourceId,RegionId\n\
         AWS,Amazon EC2,150.00,120.00,arn:aws:ec2:us-east-1:1:instance/i-1,us-east-1\n\
         GCP,Compute Engine,200.00,175.50,projects/p1/instances/g1,us-central1\n\
         Microsoft,Virtual Machines,300.00,254.50,/subscriptions/s1/vm/v1,eastus2\n",
    )
    .unwrap();
    let focus_out = run_mf(
        &repo,
        &[
            "--json",
            "rollout",
            "focus-cost",
            focus_csv.to_str().unwrap(),
        ],
    );
    assert_ok(&focus_out, "focus-cost");
    let focus_json = parse_json(&focus_out, "focus-cost json");
    assert_eq!(focus_json["records_ingested"], 3);
    assert!((focus_json["total_billed_usd"].as_f64().unwrap() - 650.0).abs() < 1e-6);
    assert!((focus_json["total_effective_usd"].as_f64().unwrap() - 550.0).abs() < 1e-6);

    // 7. `migration-gov` & `stack --audit`
    let safe_sql = temp.path().join("001_safe.sql");
    fs::write(
        &safe_sql,
        "SET LOCAL lock_timeout = '200ms';\nCREATE INDEX CONCURRENTLY idx_orders_id ON orders (id);\n",
    )
    .unwrap();
    let pgroll_out = temp.path().join("pgroll-plan.json");
    let mig_ok = run_mf(
        &repo,
        &[
            "--json",
            "migration-gov",
            safe_sql.to_str().unwrap(),
            "--pgroll-out",
            pgroll_out.to_str().unwrap(),
            "--ghost-table",
            "orders",
            "--ghost-alter",
            "ADD COLUMN note TEXT",
        ],
    );
    assert_ok(&mig_ok, "migration-gov safe");
    let mig_json = parse_json(&mig_ok, "migration-gov safe json");
    assert_eq!(mig_json["governance"]["passed"], true);
    assert!(mig_json["ghost_plan"].is_object());
    assert!(pgroll_out.is_file());

    let stack_out = run_mf(&repo, &["--json", "stack", "--audit"]);
    assert_ok(&stack_out, "stack --audit");
    assert!(!parse_json(&stack_out, "stack json")
        .as_array()
        .unwrap()
        .is_empty());

    // 8. `run-workflow` -> `replay-workflow` offline parity with upstream stopped
    let (up_addr, up_task) = spawn_static_status_server(
        StatusCode::OK,
        "application/json",
        r#"{"release":"2026.12","parity":"e2e-ok"}"#,
    )
    .await;
    let wf_ws = temp.path().join("wf-ws");
    fs::create_dir_all(&wf_ws).unwrap();
    let wf_yaml = format!(
        r#"name: e2e-parity-wf
jobs:
  build:
    runs-on: ubuntu-latest
    steps:
      - id: fetch
        name: Fetch release metadata via HTTP_PROXY
        run: curl -fsS "http://{up_addr}/release.json" > fetched.json
      - id: verify
        name: Verify fetched payload
        run: grep -q 'e2e-ok' fetched.json
"#
    );
    let wf_path = temp.path().join("parity.yml");
    fs::write(&wf_path, wf_yaml).unwrap();
    let bundle_path = temp.path().join("recorded-workflow.json");
    let wf_snap_root = temp.path().join("wf-snaps");

    let run_wf_out = run_mf(
        &repo,
        &[
            "--json",
            "run-workflow",
            wf_path.to_str().unwrap(),
            "--job",
            "build",
            "--workspace",
            wf_ws.to_str().unwrap(),
            "--snapshot-root",
            wf_snap_root.to_str().unwrap(),
            "--commit",
            "abc1234567890",
            "--record-bundle",
            bundle_path.to_str().unwrap(),
        ],
    );
    assert_ok(&run_wf_out, "run-workflow --record-bundle");
    assert!(bundle_path.is_file());

    // Stop upstream server completely before offline replay!
    up_task.abort();
    let _ = up_task.await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        TcpStream::connect(up_addr).await.is_err(),
        "upstream server must be stopped before offline workflow replay"
    );

    let replay_ws = temp.path().join("wf-replay-ws");
    let replay_snaps = temp.path().join("wf-replay-snaps");
    let replay_wf_out = run_mf(
        &repo,
        &[
            "--json",
            "replay-workflow",
            bundle_path.to_str().unwrap(),
            "--workspace",
            replay_ws.to_str().unwrap(),
            "--snapshot-root",
            replay_snaps.to_str().unwrap(),
        ],
    );
    assert_ok(&replay_wf_out, "replay-workflow offline");
    let replay_wf_json = parse_json(&replay_wf_out, "replay-workflow json");
    assert_eq!(replay_wf_json["deterministic_match"], true);
    assert_eq!(replay_wf_json["step_outcomes_matched"], true);
    assert_eq!(replay_wf_json["workspace_digest_matched"], true);

    // 9. `browser-export-playwright` + `browser-replay-session --runs 2` (when Chrome available)
    let session_path = temp.path().join("browser-session.json");
    fs::write(
        &session_path,
        serde_json::to_vec_pretty(&json!({
            "session_id": "e2e-checkout-session",
            "seed": 42,
            "fixed_epoch_ms": 1_764_250_000_000i64,
            "viewport": [800, 600],
            "steps": [
                { "kind": "navigate", "path": "/" },
                { "kind": "assert_text", "selector": "h1", "expected_substring": "Makefast Deterministic UI" },
                { "kind": "screenshot", "label": "home" }
            ],
            "recorded_network": []
        }))
        .unwrap(),
    )
    .unwrap();
    let pw_out_path = temp.path().join("checkout.spec.ts");
    let pw_export = run_mf(
        &repo,
        &[
            "--json",
            "browser-export-playwright",
            session_path.to_str().unwrap(),
            "--out",
            pw_out_path.to_str().unwrap(),
        ],
    );
    assert_ok(&pw_export, "browser-export-playwright");
    let pw_ts = fs::read_to_string(&pw_out_path).unwrap();
    assert!(pw_ts.contains("@playwright/test"));
    assert!(pw_ts.contains("Makefast Deterministic UI"));

    let chrome_bin = discover_chromium_binary(None).or_else(|| {
        let mac_chrome =
            PathBuf::from("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome");
        mac_chrome.is_file().then_some(mac_chrome)
    });
    if let Some(chrome) = chrome_bin {
        let html = "<!doctype html><html><body style='margin:0;background:#101828;color:#f8fafc;font-family:monospace'><h1>Makefast Deterministic UI</h1></body></html>";
        let (html_addr, html_task) =
            spawn_static_status_server(StatusCode::OK, "text/html; charset=utf-8", html).await;
        let br_out = run_mf(
            &repo,
            &[
                "--json",
                "browser-replay-session",
                session_path.to_str().unwrap(),
                "--origin",
                &format!("http://{html_addr}"),
                "--runs",
                "2",
                "--binary",
                chrome.to_str().unwrap(),
            ],
        );
        assert_ok(&br_out, "browser-replay-session --runs 2");
        let br_json = parse_json(&br_out, "browser-replay-session json");
        assert_eq!(br_json["runs"], 2);
        assert_eq!(br_json["all_dom_identical"], true);
        assert_eq!(br_json["all_png_identical"], true);
        assert_eq!(br_json["passed"], true);
        html_task.abort();
    }
}

// =============================================================================
// E2E 6: local CoW fork create -> list -> custom stand-in egress logging ->
//        probe-isolation -> destroy
// =============================================================================
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_6_local_cow_fork_isolation_and_standin_lifecycle() {
    let temp = tempfile::tempdir().expect("tempdir");
    let repo = temp.path().join("cow-fork-e2e");
    let src_data = temp.path().join("golden-data");
    let fork_root = temp.path().join("forks");
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&src_data).unwrap();
    fs::create_dir_all(&fork_root).unwrap();

    fs::write(
        repo.join("makefast.toml"),
        "[project]\nname = \"cow-fork-e2e\"\n\n[approval]\nmode = \"ask\"\n",
    )
    .unwrap();

    // Seed golden data with PII + secret to verify CoW isolation and masking
    fs::write(
        src_data.join("customers.sql"),
        "INSERT INTO customers VALUES ('cfo@acme.io', 'sk_live_9876543210abcdef');\n",
    )
    .unwrap();

    // Tiny Python HTTP service calling an outbound URL through the fork's HTTP_PROXY stand-in
    fs::write(
        repo.join("svc.py"),
        r#"
import http.server, json, os, urllib.request
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path == '/healthz':
            self.send_response(200); self.end_headers(); self.wfile.write(b'{"ok":true}')
        elif self.path == '/outbound':
            proxy = os.environ.get('HTTP_PROXY', '')
            opener = urllib.request.build_opener(urllib.request.ProxyHandler({'http': proxy}))
            with opener.open('http://billing.example.test/v1/quote', timeout=4) as r:
                body = r.read().decode()
                self.send_response(200)
                self.send_header('Content-Type', 'application/json')
                self.end_headers()
                self.wfile.write(json.dumps({
                    'status': r.status,
                    'standin': r.headers.get('x-makefast-standin') == 'true',
                    'body': json.loads(body),
                }).encode())
        else:
            self.send_response(404); self.end_headers()
    def log_message(self, *args): pass
http.server.HTTPServer((os.environ.get('HOST', '127.0.0.1'), int(os.environ['PORT'])), H).serve_forever()
"#,
    )
    .unwrap();

    // Custom local HTTP stand-in rule
    let rules_path = temp.path().join("standin-rules.json");
    fs::write(
        &rules_path,
        serde_json::to_vec_pretty(&json!([
            {
                "host_pattern": "billing.example.test",
                "path_prefix": "/v1/quote",
                "status": 200,
                "content_type": "application/json",
                "body": "{\"quote_cents\":4242,\"rule\":\"e2e-standin\"}"
            }
        ]))
        .unwrap(),
    )
    .unwrap();

    let mut cleanup = ForkCleanupGuard::new(repo.clone(), "e2e-cow-1");
    let create_out = run_mf(
        &repo,
        &[
            "--json",
            "fork",
            "create",
            "e2e-cow-1",
            "--source",
            src_data.to_str().unwrap(),
            "--target-root",
            fork_root.to_str().unwrap(),
            "--service-cmd",
            "python3 svc.py",
            "--health-path",
            "/healthz",
            "--standin-rules",
            rules_path.to_str().unwrap(),
        ],
    );

    if !create_out.status.success() {
        #[cfg(not(target_os = "macos"))]
        {
            let stderr = String::from_utf8_lossy(&create_out.stderr);
            if stderr.contains("Copy-on-Write") || stderr.contains("network namespace") {
                cleanup.disarm();
                eprintln!(
                    "skipping local CoW fork E2E on non-CoW/unprivileged Linux tempdir: {stderr}"
                );
                return;
            }
        }
        assert_ok(&create_out, "fork create");
    }

    let created = parse_json(&create_out, "fork create json");
    assert_eq!(created["fork_id"], "e2e-cow-1");
    assert_eq!(created["network_sealed"], true);
    assert_eq!(created["runtime"]["state"], "running");

    // Verify PII/secret masked in fork while source remains untouched
    let forked_sql = fs::read_to_string(fork_root.join("e2e-cow-1/customers.sql")).unwrap();
    assert!(!forked_sql.contains("cfo@acme.io"));
    assert!(!forked_sql.contains("sk_live_9876543210abcdef"));
    assert!(fs::read_to_string(src_data.join("customers.sql"))
        .unwrap()
        .contains("cfo@acme.io"));

    // Verify custom stand-in rule responds AND logs outbound egress
    let svc_url = created["runtime"]["services"][0]["url"]
        .as_str()
        .expect("service url");
    let svc_addr: SocketAddr = svc_url
        .trim_start_matches("http://")
        .parse()
        .expect("parse svc addr");
    let (out_st, out_bytes) = http_req(svc_addr, "GET", "/outbound", &[], b"").await;
    assert_eq!(out_st, 200);
    let out_json: Value = serde_json::from_slice(&out_bytes).expect("outbound json");
    assert_eq!(out_json["standin"], true);
    assert_eq!(out_json["body"]["quote_cents"], 4242);
    assert_eq!(out_json["body"]["rule"], "e2e-standin");

    let standin_log = created["runtime"]["standin_log_path"]
        .as_str()
        .expect("standin log path");
    let log_text = fs::read_to_string(standin_log).expect("read standin egress log");
    assert!(
        log_text.contains("billing.example.test") && log_text.contains("/v1/quote"),
        "expected custom stand-in egress log entry, got:\n{log_text}"
    );

    // `fork list` reports running fork
    let list_out = run_mf(&repo, &["--json", "fork", "list"]);
    assert_ok(&list_out, "fork list");
    let listed = parse_json(&list_out, "fork list json");
    assert_eq!(listed.as_array().unwrap().len(), 1);
    assert_eq!(listed[0]["fork_id"], "e2e-cow-1");
    assert_eq!(listed[0]["runtime"]["state"], "running");

    // `fork probe-isolation` confirms TCP/UDP/DNS blocked
    let probe_out = run_mf(&repo, &["--json", "fork", "probe-isolation", "e2e-cow-1"]);
    assert_ok(&probe_out, "fork probe-isolation");
    let probe = parse_json(&probe_out, "fork probe json");
    assert_eq!(probe["tcp_blocked"], true);
    assert_eq!(probe["udp_blocked"], true);
    assert_eq!(probe["dns_blocked"], true);

    // `fork destroy` cleanly tears down processes & removes directory
    let destroy_out = run_mf(&repo, &["--json", "fork", "destroy", "e2e-cow-1"]);
    assert_ok(&destroy_out, "fork destroy");
    assert_eq!(parse_json(&destroy_out, "destroy json")["removed"], true);
    cleanup.disarm();
    assert!(!fork_root.join("e2e-cow-1").exists());

    let list_after = run_mf(&repo, &["--json", "fork", "list"]);
    assert_ok(&list_after, "fork list after destroy");
    assert!(parse_json(&list_after, "fork list empty")
        .as_array()
        .unwrap()
        .is_empty());
}
