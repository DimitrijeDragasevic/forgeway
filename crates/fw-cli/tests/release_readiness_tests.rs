use std::fs;
use std::path::PathBuf;
use std::process::Command;

use fw_browser::{BrowserError, BrowserSupervisor, BrowserSupervisorConfig};
use fw_protocol::{CiInitRequest, CiOptimizationRequest, CiProviderKind, ForgewayConfig};
use fw_runner::{init_ci_workflow, optimize_ci_pipeline};
use serde_json::Value;
use sha2::{Digest, Sha256};

fn forgeway_bin() -> &'static str {
    env!("CARGO_BIN_EXE_forgeway")
}

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates dir")
        .parent()
        .expect("workspace root")
        .to_path_buf()
}

#[test]
fn doctor_json_and_human_run_cleanly_without_creating_state_dir() {
    let dir = tempfile::tempdir().expect("tempdir");
    let json_out = Command::new(forgeway_bin())
        .args(["--root", dir.path().to_str().unwrap(), "--json", "doctor"])
        .output()
        .expect("run forgeway --json doctor");
    assert!(
        json_out.status.success(),
        "doctor --json failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&json_out.stdout),
        String::from_utf8_lossy(&json_out.stderr)
    );
    assert!(
        !dir.path().join(".forgeway").exists(),
        "doctor must stay read-only and never create .forgeway/"
    );

    let report: Value = serde_json::from_slice(&json_out.stdout).expect("parse doctor JSON");
    assert_eq!(report["ready"], Value::Bool(true));
    assert_eq!(
        report["version"],
        Value::String(env!("CARGO_PKG_VERSION").to_string())
    );
    assert!(report["logical_cores"].as_u64().unwrap_or(0) >= 1);
    assert!(report["total_ram_gib"].as_f64().unwrap_or(0.0) > 0.0);

    let checks = report["checks"].as_array().expect("checks array");
    let ids: Vec<&str> = checks.iter().filter_map(|c| c["id"].as_str()).collect();
    for required_id in [
        "git",
        "cow_filesystem",
        "sandbox",
        "network_isolation",
        "postgres",
        "iac_engine",
        "browser",
    ] {
        assert!(
            ids.contains(&required_id),
            "doctor missing check `{required_id}`; found {ids:?}"
        );
    }

    let human_out = Command::new(forgeway_bin())
        .args(["--root", dir.path().to_str().unwrap(), "doctor"])
        .output()
        .expect("run forgeway doctor");
    assert!(human_out.status.success());
    let stdout = String::from_utf8_lossy(&human_out.stdout);
    assert!(stdout.contains("Forgeway"));
    assert!(stdout.contains("Doctor"));
    assert!(stdout.contains("OS process sandbox"));
}

#[test]
fn profile_auto_accepts_canonical_and_legacy_ref_flags() {
    let dir = tempfile::tempdir().expect("tempdir");
    // Ensure clap accepts both `--baseline-ref`/`--candidate-ref` and aliases `--baseline`/`--candidate`.
    for (base_flag, cand_flag) in [
        ("--baseline-ref", "--candidate-ref"),
        ("--baseline", "--candidate"),
    ] {
        let out = Command::new(forgeway_bin())
            .args([
                "--root",
                dir.path().to_str().unwrap(),
                "--no-prompt",
                "profile",
                "auto",
                base_flag,
                "main",
                cand_flag,
                "HEAD",
                "--rounds",
                "1",
            ])
            .output()
            .expect("invoke profile auto");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !stderr.contains("unexpected argument"),
            "clap rejected `{base_flag}` / `{cand_flag}`: {stderr}"
        );
    }
}

#[test]
fn ci_init_and_optimize_emit_canonical_baseline_ref_flag() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    )
    .expect("write Cargo.toml");

    let cfg = ForgewayConfig::named("demo");
    for provider in [CiProviderKind::GithubActions, CiProviderKind::GitlabCi] {
        let res = init_ci_workflow(
            dir.path(),
            &cfg,
            &CiInitRequest {
                provider: Some(provider),
                workflow_path: None,
                write: false,
                overwrite: false,
            },
        )
        .expect("init_ci_workflow");
        assert!(
            res.workflow_yaml.contains("--baseline-ref "),
            "{provider:?} workflow missing `--baseline-ref`: {}",
            res.workflow_yaml
        );
        assert!(
            !res.workflow_yaml.contains("--baseline "),
            "{provider:?} workflow emitted invalid `--baseline ` flag: {}",
            res.workflow_yaml
        );
    }

    fs::create_dir_all(dir.path().join(".github/workflows")).expect("mkdir workflows");
    fs::write(
        dir.path().join(".github/workflows/ci.yml"),
        "name: CI\non: [push]\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n      - run: cargo test\n",
    )
    .expect("write ci.yml");

    let opt = optimize_ci_pipeline(
        dir.path(),
        &cfg,
        &CiOptimizationRequest {
            workflow_path: Some(".github/workflows/ci.yml".to_string()),
            verify_in_forks: false,
            apply_mode: None,
            target_branch: None,
            output_path: None,
        },
    )
    .expect("optimize_ci_pipeline");
    assert!(
        opt.optimized_yaml.contains("--baseline-ref "),
        "optimized workflow missing `--baseline-ref`: {}",
        opt.optimized_yaml
    );
    assert!(
        !opt.optimized_yaml.contains("--baseline "),
        "optimized workflow emitted invalid `--baseline ` flag: {}",
        opt.optimized_yaml
    );
}

#[test]
fn action_yml_executes_real_auto_measure_and_populates_github_output() {
    let repo_dir = tempfile::tempdir().expect("tempdir");
    let repo = repo_dir.path();
    fs::write(
        repo.join("forgeway.toml"),
        "[project]\nname = \"action-e2e\"\ndefault_branch = \"main\"\n\n[approval]\nmode = \"ask\"\n",
    )
    .expect("write forgeway.toml");
    fs::write(
        repo.join("server.py"),
        r#"import http.server, json, os
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path == "/health":
            st, body = 200, {"ok": True, "v": 1}
        elif self.path == "/api/items":
            st, body = 200, {"items": [1, 2]}
        else:
            st, body = 404, {"error": "not_found"}
        raw = json.dumps(body).encode()
        self.send_response(st)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)
    def log_message(self, *args): pass
if __name__ == "__main__":
    p = int(os.environ.get("PORT", "8080"))
    http.server.ThreadingHTTPServer(("127.0.0.1", p), H).serve_forever()
"#,
    )
    .expect("write baseline server.py");

    let run_git = |args: &[&str]| {
        let status = Command::new("git")
            .current_dir(repo)
            .args(args)
            .status()
            .expect("git");
        assert!(status.success(), "git {args:?} failed");
    };
    run_git(&["init", "-q", "-b", "main"]);
    run_git(&["config", "user.name", "Forgeway Test"]);
    run_git(&["config", "user.email", "test@forgeway.local"]);
    run_git(&["add", "."]);
    run_git(&["commit", "-q", "-m", "base"]);
    run_git(&["checkout", "-q", "-b", "feat/add-route"]);
    fs::write(
        repo.join("server.py"),
        r#"import http.server, json, os
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path == "/health":
            st, body = 200, {"ok": True, "v": 2}
        elif self.path == "/api/items":
            st, body = 200, {"items": [1, 2], "v": 2}
        elif self.path == "/api/status":
            st, body = 200, {"ready": True}
        else:
            st, body = 404, {"error": "not_found"}
        raw = json.dumps(body).encode()
        self.send_response(st)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)
    def log_message(self, *args): pass
if __name__ == "__main__":
    p = int(os.environ.get("PORT", "8080"))
    http.server.ThreadingHTTPServer(("127.0.0.1", p), H).serve_forever()
"#,
    )
    .expect("write candidate server.py");
    run_git(&["add", "server.py"]);
    run_git(&["commit", "-q", "-m", "add /api/status"]);

    // Parse the real action.yml and run both composite bash steps end-to-end.
    let action_raw =
        fs::read_to_string(workspace_root().join("action.yml")).expect("read action.yml");
    let action_doc: serde_yaml_ng::Value =
        serde_yaml_ng::from_str(&action_raw).expect("parse action.yml");
    let steps = action_doc["runs"]["steps"]
        .as_sequence()
        .expect("action.yml runs.steps");
    assert_eq!(
        steps.len(),
        2,
        "action.yml should have resolve_bin + auto_measure steps"
    );

    let resolve_script = steps[0]["run"].as_str().expect("resolve_bin script");
    let measure_script = steps[1]["run"].as_str().expect("auto_measure script");

    let gh_out_1 = repo_dir.path().join("github_output_1");
    fs::write(&gh_out_1, "").expect("touch gh_out_1");
    let step1 = Command::new("bash")
        .args(["-c", resolve_script])
        .env("INPUT_BIN", forgeway_bin())
        .env("INPUT_VERSION", "latest")
        .env("ACTION_PATH", workspace_root())
        .env("GITHUB_OUTPUT", &gh_out_1)
        .output()
        .expect("run action.yml resolve_bin");
    assert!(
        step1.status.success(),
        "action.yml resolve_bin failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&step1.stdout),
        String::from_utf8_lossy(&step1.stderr)
    );
    let out1 = fs::read_to_string(&gh_out_1).expect("read gh_out_1");
    let resolved_bin = out1
        .lines()
        .find_map(|l| l.strip_prefix("bin="))
        .expect("bin= in GITHUB_OUTPUT");
    assert_eq!(resolved_bin, forgeway_bin());

    let gh_out_2 = repo_dir.path().join("github_output_2");
    fs::write(&gh_out_2, "").expect("touch gh_out_2");
    let step2 = Command::new("bash")
        .args(["-c", measure_script])
        .env("INPUT_ROOT", repo)
        .env("INPUT_BASELINE", "main")
        .env("INPUT_CANDIDATE", "HEAD")
        .env("INPUT_ROUNDS", "2")
        .env("INPUT_WARMUP", "0")
        .env("INPUT_CONCURRENCY", "1")
        .env("INPUT_EMULATE", "")
        .env("INPUT_EXPORT_DIR", "exported-action-tests")
        .env("INPUT_OPTIMIZE_CI", "true")
        .env("INPUT_BIN", resolved_bin)
        .env("GITHUB_OUTPUT", &gh_out_2)
        .output()
        .expect("run action.yml auto_measure");
    assert!(
        step2.status.success(),
        "action.yml auto_measure failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&step2.stdout),
        String::from_utf8_lossy(&step2.stderr)
    );

    let out2 = fs::read_to_string(&gh_out_2).expect("read gh_out_2");
    let profile_id = out2
        .lines()
        .find_map(|l| l.strip_prefix("profile_id="))
        .expect("missing profile_id in GITHUB_OUTPUT");
    assert!(
        profile_id.starts_with("prof-"),
        "unexpected profile_id `{profile_id}`"
    );
    assert!(
        out2.lines().any(|l| l == "receipt_verified=true"),
        "missing receipt_verified=true in GITHUB_OUTPUT:\n{out2}"
    );
    assert!(
        out2.lines()
            .any(|l| l == "verdict=ship_ready" || l == "verdict=review_perf"),
        "unexpected verdict in GITHUB_OUTPUT:\n{out2}"
    );

    // Verify `action.yml`'s `export-tests-dir` actually invoked `forgeway profile export-tests`
    // and wrote the generated replay corpus artifact into the repository-relative folder.
    let exported_corpus = repo
        .join("exported-action-tests")
        .join(format!("auto-{profile_id}.json"));
    assert!(
        exported_corpus.is_file(),
        "expected action.yml export-tests-dir to write {}",
        exported_corpus.display()
    );

    // Also verify `forgeway --json profile export-tests` rejects path traversal (`../escape`).
    let bad_export = Command::new(forgeway_bin())
        .args([
            "--root",
            repo.to_str().unwrap(),
            "--no-prompt",
            "--json",
            "profile",
            "export-tests",
            "--profile-id",
            profile_id,
            "--target-dir",
            "../escape-dir",
        ])
        .output()
        .expect("run profile export-tests traversal check");
    assert!(
        !bad_export.status.success(),
        "profile export-tests must reject parent traversal"
    );
}

#[test]
fn install_script_verifies_sha256_extracts_binary_and_rejects_tampered_checksum() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let script = workspace_root().join("scripts/install.sh");

    let target_out = Command::new("sh")
        .arg(&script)
        .env("FORGEWAY_PRINT_TARGET", "1")
        .output()
        .expect("run install.sh --print-target");
    assert!(target_out.status.success());
    let target = String::from_utf8_lossy(&target_out.stdout)
        .trim()
        .to_string();
    assert!(
        target.contains("apple-darwin") || target.contains("unknown-linux-gnu"),
        "unexpected target `{target}`"
    );

    // Package the real compiled forgeway binary into a local release archive + SHA256SUMS.
    let stage = tmp.path().join("stage");
    let mirror = tmp.path().join("mirror");
    let install_dir = tmp.path().join("bin");
    fs::create_dir_all(&stage).expect("mkdir stage");
    fs::create_dir_all(&mirror).expect("mkdir mirror");
    fs::copy(forgeway_bin(), stage.join("forgeway")).expect("copy forgeway bin");

    let asset = format!("forgeway-{target}.tar.gz");
    let archive_path = mirror.join(&asset);
    let tar_status = Command::new("tar")
        .args([
            "-czf",
            archive_path.to_str().unwrap(),
            "-C",
            stage.to_str().unwrap(),
            "forgeway",
        ])
        .status()
        .expect("tar -czf");
    assert!(tar_status.success());

    let archive_bytes = fs::read(&archive_path).expect("read archive");
    let digest = hex::encode(Sha256::digest(&archive_bytes));
    fs::write(mirror.join("SHA256SUMS"), format!("{digest}  {asset}\n")).expect("write SHA256SUMS");

    let file_url = format!("file://{}", mirror.display());
    let ok_install = Command::new("sh")
        .arg(&script)
        .env("FORGEWAY_DOWNLOAD_BASE_URL", &file_url)
        .env("FORGEWAY_INSTALL_DIR", &install_dir)
        .output()
        .expect("run install.sh happy path");
    assert!(
        ok_install.status.success(),
        "install.sh failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&ok_install.stdout),
        String::from_utf8_lossy(&ok_install.stderr)
    );
    let installed_bin = install_dir.join("forgeway");
    assert!(installed_bin.is_file());
    let ver_out = Command::new(&installed_bin)
        .arg("--version")
        .output()
        .expect("run installed forgeway --version");
    assert!(ver_out.status.success());
    assert!(
        String::from_utf8_lossy(&ver_out.stdout).contains(env!("CARGO_PKG_VERSION")),
        "installed binary version mismatch"
    );

    // Tamper with SHA256SUMS and confirm install.sh fails closed.
    fs::write(
        mirror.join("SHA256SUMS"),
        format!("{}  {asset}\n", "0".repeat(64)),
    )
    .expect("write tampered SHA256SUMS");
    let bad_dir = tmp.path().join("bin-tampered");
    let bad_install = Command::new("sh")
        .arg(&script)
        .env("FORGEWAY_DOWNLOAD_BASE_URL", &file_url)
        .env("FORGEWAY_INSTALL_DIR", &bad_dir)
        .output()
        .expect("run install.sh tampered");
    assert!(
        !bad_install.status.success(),
        "install.sh must reject mismatched SHA-256"
    );
    assert!(
        String::from_utf8_lossy(&bad_install.stderr).contains("SHA-256 mismatch"),
        "expected SHA-256 mismatch error, got: {}",
        String::from_utf8_lossy(&bad_install.stderr)
    );
    assert!(!bad_dir.join("forgeway").exists());
}

#[tokio::test]
async fn missing_browser_error_gives_actionable_hint() {
    let cfg = BrowserSupervisorConfig {
        binary_path: Some(PathBuf::from("/nonexistent/forgeway-missing-chrome-bin")),
        viewport: (1280, 720),
        no_sandbox: true,
    };
    match BrowserSupervisor::spawn_with_config(&cfg).await {
        Err(BrowserError::BinaryNotFound(msg)) => {
            assert!(msg.contains("does not exist"), "unexpected message: {msg}");
            assert!(
                msg.contains("FORGEWAY_CHROME_BIN"),
                "expected actionable hint in message: {msg}"
            );
        }
        Err(other) => panic!("expected BinaryNotFound, got {other:?}"),
        Ok(_) => panic!("nonexistent binary should fail"),
    }
}
