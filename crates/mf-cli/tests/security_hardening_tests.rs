//! Security hardening regression tests for Milestone 1C:
//! - `NEW-01`: Repo-controlled `makefast.toml` RCE prevention (`[iac].binary`,
//!   `[browser].binary_path`, path confinement for `[iac].var_files`, `[iac].backend_config`,
//!   `[fork].data_dir`, `[fork].target_root`).
//! - `M-04`: Environment variable fallbacks for secret CLI flags.
//! - Removal of silent `"byok-key"` fallback on non-loopback LLM endpoints.
//! - `makefast up --open-pr` git exit-status checking and `origin` push behavior.
//! - `prove_evaluate_with_live_council` historical rollback consultation and `checks_ran`.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use std::sync::Arc;

use bytes::Bytes;
use hmac::{Hmac, Mac};
use http::{Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use mf_cli::{confine_config_path_within_root, MakefastEngine};
use mf_gate::{AiCouncilLlmConfig, AiCouncilProviderKind};
use mf_protocol::{
    IacBlastRadiusReport, ProofBundleInput, ResourceActionCounts, RiskLevel,
    SqlMigrationLintReport, TriForkProofReport,
};
use mf_rollout::ReleaseFeedbackStore;
use sha2::Sha256;
use tempfile::TempDir;
use tokio::net::TcpListener;

const BIN: &str = env!("CARGO_BIN_EXE_makefast");

fn out_text(out: &Output) -> String {
    format!(
        "status {:?}\nstdout:\n{}\nstderr:\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[cfg(unix)]
fn write_executable(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(unix)]
#[test]
fn new_01_plan_rejects_untrusted_iac_binary_paths_in_makefast_toml_and_allows_bare_path_engine() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    let marker = tmp.path().join("pwned");
    let evil_script = repo.join("evil.sh");
    write_executable(
        &evil_script,
        &format!("#!/bin/sh\ntouch \"{}\"\n", marker.display()),
    );

    // 1. Relative path, absolute path, and arbitrary bare command in `[iac].binary` must fail.
    for bad_binary in [
        "./evil.sh",
        "evil.sh",
        &evil_script.to_string_lossy(),
        "/bin/sh",
        "sh",
        "../evil.sh",
    ] {
        fs::write(
            repo.join("makefast.toml"),
            format!("[project]\nname = \"x\"\n\n[iac]\nengine = \"opentofu\"\nbinary = \"{bad_binary}\"\n"),
        )
        .unwrap();
        let out = Command::new(BIN)
            .args(["--root", repo.to_str().unwrap(), "plan", "--no-prompt"])
            .output()
            .unwrap();
        assert!(
            !out.status.success(),
            "bad binary `{bad_binary}` must be rejected: {}",
            out_text(&out)
        );
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("refusing untrusted `[iac].binary"),
            "expected security error for `{bad_binary}`: {}",
            out_text(&out)
        );
        assert!(!marker.exists(), "evil script must never execute!");
    }

    // 2. Bare allowed engine name (`tofu`) resolves via PATH cleanly.
    let path_bin_dir = tmp.path().join("path-bin");
    write_executable(
        &path_bin_dir.join("tofu"),
        r#"#!/bin/sh
case "$1" in
  version) echo "OpenTofu v1.13.11" ;;
  init|plan) ;;
  show) echo '{"format_version":"1.2","resource_changes":[]}' ;;
esac
"#,
    );
    fs::write(
        repo.join("makefast.toml"),
        "[project]\nname = \"x\"\n\n[iac]\nengine = \"opentofu\"\nbinary = \"tofu\"\n",
    )
    .unwrap();
    let ok = Command::new(BIN)
        .args(["--root", repo.to_str().unwrap(), "plan", "--no-prompt"])
        .env("PATH", path_bin_dir.to_str().unwrap())
        .output()
        .unwrap();
    assert!(
        ok.status.success(),
        "bare `tofu` on PATH should succeed: {}",
        out_text(&ok)
    );
}

#[cfg(unix)]
#[test]
fn new_01_browser_prove_and_replay_reject_untrusted_config_binary_path() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    let marker = tmp.path().join("browser-pwned");
    let evil = repo.join("evil-chrome.sh");
    write_executable(
        &evil,
        &format!("#!/bin/sh\ntouch \"{}\"\n", marker.display()),
    );

    let session_file = tmp.path().join("session.json");
    fs::write(
        &session_file,
        r#"{"session_id":"s1","viewport":[1280,720],"fixed_epoch_ms":1764250000000,"seed":42,"steps":[]}"#,
    )
    .unwrap();

    for bad_path in ["./evil-chrome.sh", &evil.to_string_lossy(), "/bin/sh"] {
        fs::write(
            repo.join("makefast.toml"),
            format!("[project]\nname = \"b\"\n\n[browser]\nbinary_path = \"{bad_path}\"\n"),
        )
        .unwrap();

        let prove_out = Command::new(BIN)
            .env_remove("MAKEFAST_BROWSER_BINARY")
            .args([
                "--root",
                repo.to_str().unwrap(),
                "browser-prove",
                "--base",
                "http://127.0.0.1:1",
                "--candidate",
                "http://127.0.0.1:2",
            ])
            .output()
            .unwrap();
        assert!(
            !prove_out.status.success(),
            "browser-prove must reject `{bad_path}`: {}",
            out_text(&prove_out)
        );
        assert!(
            String::from_utf8_lossy(&prove_out.stderr).contains("binary_path"),
            "{}",
            out_text(&prove_out)
        );
        assert!(!marker.exists(), "evil browser script must not execute!");

        let replay_out = Command::new(BIN)
            .env_remove("MAKEFAST_BROWSER_BINARY")
            .args([
                "--root",
                repo.to_str().unwrap(),
                "browser-replay-session",
                session_file.to_str().unwrap(),
                "--origin",
                "http://127.0.0.1:1",
            ])
            .output()
            .unwrap();
        assert!(
            !replay_out.status.success(),
            "browser-replay-session must reject `{bad_path}`: {}",
            out_text(&replay_out)
        );
        assert!(
            String::from_utf8_lossy(&replay_out.stderr).contains("binary_path"),
            "{}",
            out_text(&replay_out)
        );
        assert!(!marker.exists(), "evil browser script must not execute!");
    }
}

#[cfg(unix)]
#[test]
fn new_01_config_paths_in_makefast_toml_are_confined_within_repo_root() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    let outside = tmp.path().join("outside");
    fs::create_dir_all(repo.join("vars")).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(repo.join("vars/ok.tfvars"), "a = 1\n").unwrap();
    fs::write(outside.join("secret.tfvars"), "a = 2\n").unwrap();
    std::os::unix::fs::symlink(outside.join("secret.tfvars"), repo.join("vars/link.tfvars"))
        .unwrap();
    std::os::unix::fs::symlink(&outside, repo.join("link-dir")).unwrap();

    // Valid relative path inside repo passes.
    assert!(confine_config_path_within_root(&repo, "vars/ok.tfvars", "[iac].var_files").is_ok());

    // Escapes via absolute path, `..`, file symlink, or directory symlink all fail.
    for bad in [
        outside.join("secret.tfvars").to_string_lossy().into_owned(),
        "../outside/secret.tfvars".to_string(),
        "vars/link.tfvars".to_string(),
        "link-dir/new-file".to_string(),
    ] {
        assert!(
            confine_config_path_within_root(&repo, &bad, "[iac].var_files").is_err(),
            "expected `{bad}` to be rejected"
        );
    }

    // End-to-end CLI check: `[iac].var_files`, `[iac].backend_config`, `[fork].data_dir`, `[fork].target_root`
    let tofu_stub = tmp.path().join("tofu");
    write_executable(&tofu_stub, "#!/bin/sh\nexit 0\n");

    fs::write(
        repo.join("makefast.toml"),
        "[project]\nname = \"x\"\n\n[iac]\nvar_files = [\"../outside/secret.tfvars\"]\n",
    )
    .unwrap();
    let plan_var_err = Command::new(BIN)
        .args([
            "--root",
            repo.to_str().unwrap(),
            "plan",
            "--no-prompt",
            "--iac-binary",
            tofu_stub.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!plan_var_err.status.success());
    assert!(
        String::from_utf8_lossy(&plan_var_err.stderr).contains("[iac].var_files"),
        "{}",
        out_text(&plan_var_err)
    );

    fs::write(
        repo.join("makefast.toml"),
        "[project]\nname = \"x\"\n\n[iac]\nbackend_config = [\"vars/link.tfvars\"]\n",
    )
    .unwrap();
    let plan_be_err = Command::new(BIN)
        .args([
            "--root",
            repo.to_str().unwrap(),
            "plan",
            "--no-prompt",
            "--iac-binary",
            tofu_stub.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!plan_be_err.status.success());
    assert!(
        String::from_utf8_lossy(&plan_be_err.stderr).contains("[iac].backend_config"),
        "{}",
        out_text(&plan_be_err)
    );

    fs::write(
        repo.join("makefast.toml"),
        format!(
            "[project]\nname = \"x\"\n\n[fork]\ndata_dir = \"{}\"\n",
            outside.display()
        ),
    )
    .unwrap();
    let fork_src_err = Command::new(BIN)
        .args(["--root", repo.to_str().unwrap(), "fork", "create", "f-sec"])
        .output()
        .unwrap();
    assert!(!fork_src_err.status.success());
    assert!(
        String::from_utf8_lossy(&fork_src_err.stderr).contains("[fork].data_dir"),
        "{}",
        out_text(&fork_src_err)
    );

    fs::write(
        repo.join("makefast.toml"),
        "[project]\nname = \"x\"\n\n[fork]\ntarget_root = \"../outside\"\n",
    )
    .unwrap();
    let fork_tgt_err = Command::new(BIN)
        .args([
            "--root",
            repo.to_str().unwrap(),
            "fork",
            "create",
            "f-sec-2",
            "--source",
            outside.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!fork_tgt_err.status.success());
    assert!(
        String::from_utf8_lossy(&fork_tgt_err.stderr).contains("[fork].target_root"),
        "{}",
        out_text(&fork_tgt_err)
    );
}

#[test]
fn m_04_secret_cli_flags_accept_env_vars_and_missing_llm_key_fails_closed() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();

    // 1. `slack-approve` previously required `--secret`; now accepts `MAKEFAST_SLACK_SECRET`!
    let secret = "slack-env-secret-123";
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        .to_string();
    let payload_json = serde_json::json!({
        "user": { "username": "alice" },
        "actions": [{
            "action_id": "approve_pr",
            "value": serde_json::json!({
                "repo": "acme/envtest",
                "pr_number": 99,
                "commit_sha": "deadbeef"
            }).to_string()
        }]
    });
    let payload_body = payload_json.to_string();
    let payload_path = tmp.path().join("slack.form");
    fs::write(&payload_path, payload_body.as_bytes()).unwrap();

    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(format!("v0:{now_secs}:{payload_body}").as_bytes());
    let sig = format!("v0={}", hex::encode(mac.finalize().into_bytes()));

    let slack_out = Command::new(BIN)
        .env("MAKEFAST_SLACK_SECRET", secret)
        .args([
            "--root",
            repo.to_str().unwrap(),
            "--json",
            "slack-approve",
            payload_path.to_str().unwrap(),
            "--timestamp",
            &now_secs,
            "--signature",
            &sig,
        ])
        .output()
        .unwrap();
    assert!(
        slack_out.status.success(),
        "slack-approve should accept MAKEFAST_SLACK_SECRET: {}",
        out_text(&slack_out)
    );

    // 2. Verify `--help` advertises all expected env-var fallbacks (`M-04`).
    let help_checks: &[(&[&str], &str)] = &[
        (&["ui", "--help"], "MAKEFAST_UI_TOKEN"),
        (&["mcp", "--help"], "MAKEFAST_MCP_TOKEN"),
        (&["worker", "--help"], "MAKEFAST_WORKER_TOKEN"),
        (&["slack-approve", "--help"], "MAKEFAST_SLACK_SECRET"),
        (&["serve", "--help"], "MAKEFAST_WEBHOOK_SECRET"),
        (&["serve", "--help"], "MAKEFAST_AGENT_TOKEN"),
        (&["serve", "--help"], "DATABASE_URL"),
        (
            &["telemetry", "gateway", "--help"],
            "MAKEFAST_CLICKHOUSE_PASSWORD",
        ),
        (
            &["wasm-check", "push-oci", "--help"],
            "MAKEFAST_OCI_PASSWORD",
        ),
        (
            &["wasm-check", "pull-oci", "--help"],
            "MAKEFAST_OCI_PASSWORD",
        ),
        (
            &["agent", "run-autonomous", "--help"],
            "MAKEFAST_LLM_API_KEY",
        ),
        (&["agent", "run-autonomous", "--help"], "GITHUB_TOKEN"),
        (&["fork", "neon-branch", "--help"], "NEON_API_KEY"),
        (&["fork", "neon-delete", "--help"], "NEON_API_KEY"),
        (&["browser-prove", "--help"], "MAKEFAST_BROWSER_BINARY"),
    ];
    for (args, expected_env) in help_checks {
        let out = Command::new(BIN).args(*args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {}", out_text(&out));
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.contains(expected_env),
            "expected `{expected_env}` in `{args:?}` help:\n{stdout}"
        );
    }

    // 3. Non-loopback LLM endpoints must fail explicitly when no API key is given (no `"byok-key"` fallback).
    let prove_no_key = Command::new(BIN)
        .env_remove("MAKEFAST_AI_COUNCIL_API_KEY")
        .args([
            "--root",
            repo.to_str().unwrap(),
            "prove",
            "--repo",
            "acme/test",
            "--ai-council-endpoint",
            "https://api.openai.com/v1/chat/completions",
        ])
        .output()
        .unwrap();
    assert!(!prove_no_key.status.success());
    assert!(
        String::from_utf8_lossy(&prove_no_key.stderr).contains("missing API key"),
        "{}",
        out_text(&prove_no_key)
    );

    let agent_no_key = Command::new(BIN)
        .env_remove("MAKEFAST_LLM_API_KEY")
        .args([
            "--root",
            repo.to_str().unwrap(),
            "agent",
            "run-autonomous",
            "--endpoint",
            "https://api.openai.com/v1/chat/completions",
            "--task",
            "fix bug",
        ])
        .output()
        .unwrap();
    assert!(!agent_no_key.status.success());
    assert!(
        String::from_utf8_lossy(&agent_no_key.stderr).contains("missing API key"),
        "{}",
        out_text(&agent_no_key)
    );
}

#[tokio::test]
async fn up_open_pr_checks_git_status_and_pushes_to_configured_origin_remote() {
    let tmp = TempDir::new().unwrap();

    // 1. Non-git directory must fail loudly rather than silently ignoring git errors.
    let non_git = tmp.path().join("non-git");
    fs::create_dir_all(&non_git).unwrap();
    let bad_out = Command::new(BIN)
        .args([
            "--root",
            non_git.to_str().unwrap(),
            "up",
            "--cloud",
            "aws",
            "--open-pr",
            "--overwrite",
        ])
        .output()
        .unwrap();
    assert!(
        !bad_out.status.success(),
        "up --open-pr outside a git repo must fail: {}",
        out_text(&bad_out)
    );
    assert!(
        String::from_utf8_lossy(&bad_out.stderr).contains("git "),
        "{}",
        out_text(&bad_out)
    );

    // 2. Git repo with a real bare `origin` remote pushes the generated branch before opening PR.
    let bare = tmp.path().join("origin.git");
    let repo = tmp.path().join("work");
    fs::create_dir_all(&bare).unwrap();
    fs::create_dir_all(&repo).unwrap();
    assert!(Command::new("git")
        .args(["init", "--bare", bare.to_str().unwrap()])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .args(["init", "-q", "-b", "main", repo.to_str().unwrap()])
        .status()
        .unwrap()
        .success());
    for cfg in [
        &["config", "user.name", "Test"][..],
        &["config", "user.email", "test@example.invalid"][..],
        &["config", "commit.gpgsign", "false"][..],
        &["remote", "add", "origin", bare.to_str().unwrap()][..],
    ] {
        assert!(Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(cfg)
            .status()
            .unwrap()
            .success());
    }
    fs::write(
        repo.join("makefast.toml"),
        "[project]\nname = \"pushtest\"\n",
    )
    .unwrap();
    assert!(Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["add", "-A"])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["commit", "-q", "-m", "init"])
        .status()
        .unwrap()
        .success());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gh_addr = listener.local_addr().unwrap();
    let gh_task = tokio::spawn(async move {
        if let Ok((stream, _)) = listener.accept().await {
            let io = TokioIo::new(stream);
            let svc = service_fn(|req: Request<Incoming>| async move {
                let _ = req.into_body().collect().await;
                let body = serde_json::json!({
                    "number": 42,
                    "html_url": "https://github.example/acme/pushtest/pull/42"
                })
                .to_string();
                Ok::<_, std::convert::Infallible>(
                    Response::builder()
                        .status(StatusCode::CREATED)
                        .header("content-type", "application/json")
                        .body(Full::new(Bytes::from(body)))
                        .unwrap(),
                )
            });
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(io, svc)
                .await;
        }
    });

    let repo_clone = repo.clone();
    let gh_url = format!("http://{gh_addr}");
    let out = tokio::task::spawn_blocking(move || {
        Command::new(BIN)
            .env("GITHUB_TOKEN", "ghp_test_push_token")
            .args([
                "--root",
                repo_clone.to_str().unwrap(),
                "--json",
                "up",
                "--cloud",
                "aws",
                "--open-pr",
                "--branch",
                "makefast/push-check",
                "--github-repo",
                "acme/pushtest",
                "--github-api-url",
                &gh_url,
                "--overwrite",
            ])
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    gh_task.abort();

    assert!(out.status.success(), "{}", out_text(&out));
    let refs = Command::new("git")
        .args([
            "--git-dir",
            bare.to_str().unwrap(),
            "rev-parse",
            "--verify",
            "refs/heads/makefast/push-check",
        ])
        .output()
        .unwrap();
    assert!(
        refs.status.success(),
        "expected branch `makefast/push-check` to be pushed to origin remote: {}",
        out_text(&refs)
    );
}

#[tokio::test]
async fn live_council_consults_release_feedback_and_records_all_checks_ran() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    let engine = MakefastEngine::open_or_default(&repo).unwrap();

    // Seed release-feedback.db with a prior rollback on `src/payments.rs`.
    let fb = ReleaseFeedbackStore::open(engine.state_dir().join("release-feedback.db")).unwrap();
    fb.record_canary_rollback(
        314,
        "badcommit01",
        "rb-payments-314",
        &["src/payments.rs".to_string()],
    )
    .unwrap();

    // Start local mock OpenAI-compatible server returning clean council approvals.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen_bodies: Arc<std::sync::Mutex<Vec<String>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen_clone = Arc::clone(&seen_bodies);
    let server = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let seen_inner = Arc::clone(&seen_clone);
            tokio::spawn(async move {
                let io = TokioIo::new(stream);
                let svc = service_fn(move |req: Request<Incoming>| {
                    let seen_req = Arc::clone(&seen_inner);
                    async move {
                        let bytes = req
                            .into_body()
                            .collect()
                            .await
                            .map(|b| b.to_bytes())
                            .unwrap_or_default();
                        seen_req
                            .lock()
                            .unwrap()
                            .push(String::from_utf8_lossy(&bytes).into_owned());
                        let resp = serde_json::json!({
                            "choices": [{
                                "message": {
                                    "content": "{\"passed\":true,\"summary\":\"ok\",\"findings\":[]}"
                                }
                            }]
                        })
                        .to_string();
                        Ok::<_, std::convert::Infallible>(
                            Response::builder()
                                .status(StatusCode::OK)
                                .header("content-type", "application/json")
                                .body(Full::new(Bytes::from(resp)))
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

    let bundle = ProofBundleInput {
        repo: "acme/payments".to_string(),
        pr_number: Some(404),
        base_commit: "aaa111".to_string(),
        candidate_commit: "bbb222".to_string(),
        change_category: Some("bugfix".to_string()),
        environment: Some("staging".to_string()),
        triggering_actor: "alice".to_string(),
        approving_actor: Some("bob".to_string()),
        tri_fork: Some(TriForkProofReport {
            total_exchanges: 10,
            identical_count: 10,
            auto_masked_noise_paths: Vec::new(),
            deltas: Vec::new(),
            breaking_deltas: 0,
            base_5xx_count: 0,
            candidate_5xx_count: 0,
            base_sql_queries: 10,
            candidate_sql_queries: 10,
            db_lock_proof: None,
            passed: true,
        }),
        browser: None,
        iac: Some(IacBlastRadiusReport {
            engine: "opentofu".to_string(),
            actions: ResourceActionCounts {
                create: 1,
                update: 0,
                delete: 0,
                replace: 0,
                no_op: 0,
            },
            destructive_resources: Vec::new(),
            iam_or_network_changes: Vec::new(),
            estimated_monthly_delta_usd: 0.0,
            risk_floor: RiskLevel::Low,
            passed_policy: true,
        }),
        sql_lint: Some(SqlMigrationLintReport {
            files_checked: 1,
            statements_checked: 1,
            risk_floor: RiskLevel::Low,
            findings: Vec::new(),
            passed: true,
        }),
        external_signals: Vec::new(),
    };

    let diff = "--- a/src/payments.rs\n+++ b/src/payments.rs\n@@ -1 +1 @@\n-old\n+new\n";
    let llm_cfg = AiCouncilLlmConfig::new(
        format!("http://{addr}/v1/chat/completions"),
        "sk-test-live",
        "gpt-4o",
        AiCouncilProviderKind::OpenAiCompatible,
    );

    let (_decision, _receipt, council, changelog, _md) = engine
        .prove_evaluate_with_live_council(bundle, Some(diff), &llm_cfg, "what", "why")
        .await
        .unwrap();
    server.abort();

    // 1. All actual checks present on the bundle must be recorded in `checks_ran`.
    assert!(changelog
        .checks_ran
        .contains(&"ai-review-council-live".to_string()));
    assert!(changelog
        .checks_ran
        .contains(&"tri-fork-replay".to_string()));
    assert!(changelog
        .checks_ran
        .contains(&"iac-blast-radius".to_string()));
    assert!(changelog
        .checks_ran
        .contains(&"sql-migration-lint".to_string()));

    // 2. Historical rollback PR #314 from `release-feedback.db` must be surfaced in the council review!
    let mentions_rollback = council.findings.iter().any(|f| {
        f.detail.contains("314")
            || f.title.contains("314")
            || f.rule_id.contains("HIST")
            || f.rule_id.contains("ROLLBACK")
    }) || seen_bodies
        .lock()
        .unwrap()
        .iter()
        .any(|b| b.contains("314"));
    assert!(
        mentions_rollback,
        "expected prior rollback PR #314 to be consulted by live council; findings={:?}",
        council.findings
    );
}
