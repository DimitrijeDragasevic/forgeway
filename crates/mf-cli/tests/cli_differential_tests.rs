//! Differential CLI test suite verifying:
//! 1. `--json` vs. human text mode exit codes and key semantic outcomes across
//!    `init`, `prove`, `rollout canary-eval`, `rollout focus-cost`, `drift`,
//!    `stack --audit`, `audit list`, and `changelog list`.
//! 2. `makefast --json up --engine opentofu` vs. `makefast --json up --engine terraform`
//!    across AWS, GCP, and Azure.
//! 3. Randomized property-based differential equivalence on `rollout canary-eval`.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::{json, Value};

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

fn parse_stdout_json(out: &Output, ctx: &str) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "{ctx}: invalid JSON ({e})\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    })
}

#[test]
fn diff_init_json_vs_text_produces_identical_config_and_exit_code() {
    let temp = tempfile::tempdir().unwrap();
    let repo_json = temp.path().join("repo-json");
    let repo_text = temp.path().join("repo-text");
    fs::create_dir_all(&repo_json).unwrap();
    fs::create_dir_all(&repo_text).unwrap();

    let args = [
        "init",
        "--name",
        "diff-service",
        "--cloud",
        "gcp",
        "--mode",
        "ask",
        "--default-branch",
        "main",
    ];
    let out_json = run_cli(&repo_json, true, &args);
    let out_text = run_cli(&repo_text, false, &args);

    assert_eq!(out_json.status.code(), out_text.status.code());
    assert!(out_json.status.success());

    let parsed = parse_stdout_json(&out_json, "init --json");
    assert!(parsed.is_object());

    let text = String::from_utf8_lossy(&out_text.stdout);
    assert!(
        text.contains("makefast.toml") || text.contains("diff-service"),
        "unexpected init human output:\n{text}"
    );

    let toml_json = fs::read_to_string(repo_json.join("makefast.toml")).unwrap();
    let toml_text = fs::read_to_string(repo_text.join("makefast.toml")).unwrap();
    assert_eq!(
        toml_json, toml_text,
        "`--json` and text mode `makefast init` must generate identical makefast.toml"
    );
}

#[test]
fn diff_prove_json_vs_text_across_passing_and_self_approval_blocked() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("prove-diff");
    fs::create_dir_all(&repo).unwrap();
    fs::write(
        repo.join("makefast.toml"),
        "[project]\nname = \"prove-diff\"\n\n[approval]\nmode = \"ask\"\nrequire_distinct_approver = true\n",
    )
    .unwrap();

    let safe_sql = repo.join("safe.sql");
    fs::write(&safe_sql, "SET lock_timeout = '2s';\nSELECT 1;\n").unwrap();
    let safe_sql_str = safe_sql.to_string_lossy().to_string();

    // Case A: distinct approver -> exit 0 in both modes
    let pass_args = [
        "prove",
        "--repo",
        "acme/diff",
        "--pr",
        "10",
        "--actor",
        "alice",
        "--approver",
        "bob",
        "--migrations",
        &safe_sql_str,
    ];
    let pass_json = run_cli(&repo, true, &pass_args);
    let pass_text = run_cli(&repo, false, &pass_args);
    assert_eq!(pass_json.status.code(), Some(0));
    assert_eq!(pass_json.status.code(), pass_text.status.code());

    let pj = parse_stdout_json(&pass_json, "prove pass json");
    assert_eq!(pj["decision"]["action"], "auto_merge_allowed");
    let pt = String::from_utf8_lossy(&pass_text.stdout);
    assert!(pt.contains("acme/diff"));
    assert!(
        pt.contains("AutoMergeAllowed")
            || pt.contains("auto_merge_allowed")
            || pt.contains("Makefast")
    );

    // Case B: self-approval violation -> exit 2 in both modes
    let block_args = [
        "prove",
        "--repo",
        "acme/diff",
        "--pr",
        "11",
        "--actor",
        "alice",
        "--approver",
        "@Alice",
    ];
    let block_json = run_cli(&repo, true, &block_args);
    let block_text = run_cli(&repo, false, &block_args);
    assert_eq!(block_json.status.code(), Some(2));
    assert_eq!(block_json.status.code(), block_text.status.code());

    let bj = parse_stdout_json(&block_json, "prove blocked json");
    assert_eq!(bj["decision"]["distinct_approver_satisfied"], false);
    assert!(matches!(
        bj["decision"]["action"].as_str(),
        Some("blocked_self_approval" | "blocked_failed_checks")
    ));
    assert!(bj["ai_council"]["findings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|f| f["rule_id"] == "MF-SEC-001"));
    let bt = String::from_utf8_lossy(&block_text.stdout);
    assert!(
        bt.contains("MF-SEC-001") || bt.contains("Blocked") || bt.contains("self-approval"),
        "expected self-approval block explanation in text output:\n{bt}"
    );
}

#[test]
fn diff_rollout_canary_eval_json_vs_text_across_all_verdicts() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("canary-diff");
    fs::create_dir_all(&repo).unwrap();

    let cases = [
        (
            "promote",
            json!({
                "service": "api", "step_weight_pct": 25, "sample_count": 300,
                "min_required_samples": 100, "baseline_error_rate": 0.001,
                "canary_error_rate": 0.002, "max_error_rate_delta": 0.01,
                "baseline_p99_ms": 80.0, "canary_p99_ms": 84.0, "max_p99_ratio": 1.25
            }),
            0,
            "Promote",
        ),
        (
            "hold",
            json!({
                "service": "api", "step_weight_pct": 10, "sample_count": 20,
                "min_required_samples": 100, "baseline_error_rate": 0.001,
                "canary_error_rate": 0.001, "max_error_rate_delta": 0.01,
                "baseline_p99_ms": 80.0, "canary_p99_ms": 80.0, "max_p99_ratio": 1.25
            }),
            0,
            "Hold",
        ),
        (
            "rollback",
            json!({
                "service": "api", "step_weight_pct": 50, "sample_count": 400,
                "min_required_samples": 100, "baseline_error_rate": 0.001,
                "canary_error_rate": 0.09, "max_error_rate_delta": 0.01,
                "baseline_p99_ms": 80.0, "canary_p99_ms": 210.0, "max_p99_ratio": 1.25
            }),
            2,
            "Rollback",
        ),
    ];

    for (expected_json_decision, payload, expected_code, expected_text_marker) in cases {
        let win_path = temp.path().join(format!("{expected_json_decision}.json"));
        fs::write(&win_path, serde_json::to_vec_pretty(&payload).unwrap()).unwrap();

        let out_j = run_cli(
            &repo,
            true,
            &["rollout", "canary-eval", win_path.to_str().unwrap()],
        );
        let out_t = run_cli(
            &repo,
            false,
            &["rollout", "canary-eval", win_path.to_str().unwrap()],
        );

        assert_eq!(out_j.status.code(), Some(expected_code));
        assert_eq!(out_j.status.code(), out_t.status.code());

        let j = parse_stdout_json(&out_j, "canary-eval json");
        assert_eq!(j["decision"], expected_json_decision);
        let t = String::from_utf8_lossy(&out_t.stdout);
        assert!(
            t.contains(expected_text_marker),
            "expected `{expected_text_marker}` in text output:\n{t}"
        );
    }
}

#[test]
fn diff_rollout_focus_cost_json_vs_text() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("focus-diff");
    fs::create_dir_all(&repo).unwrap();

    let csv_path = temp.path().join("focus.csv");
    fs::write(
        &csv_path,
        "ProviderName,ServiceName,BilledCost,EffectiveCost,ResourceId,RegionId\n\
         AWS,Amazon EC2,120.50,100.25,arn:aws:ec2:us-east-1:1:instance/i-1,us-east-1\n\
         GCP,Compute Engine,80.00,70.75,projects/p1/instances/v1,us-central1\n\
         Microsoft,Virtual Machines,200.00,179.00,/subscriptions/s1/vm/v1,eastus2\n",
    )
    .unwrap();

    let out_j = run_cli(
        &repo,
        true,
        &["rollout", "focus-cost", csv_path.to_str().unwrap()],
    );
    let out_t = run_cli(
        &repo,
        false,
        &["rollout", "focus-cost", csv_path.to_str().unwrap()],
    );
    assert_eq!(out_j.status.code(), Some(0));
    assert_eq!(out_j.status.code(), out_t.status.code());

    let j = parse_stdout_json(&out_j, "focus-cost json");
    let t = String::from_utf8_lossy(&out_t.stdout);
    let expected_billed = format!("billed=${:.2}", j["total_billed_usd"].as_f64().unwrap());
    let expected_effective = format!(
        "effective=${:.2}",
        j["total_effective_usd"].as_f64().unwrap()
    );
    assert!(t.contains("3 records"), "text missing record count: {t}");
    assert!(
        t.contains(&expected_billed),
        "text `{t}` missing `{expected_billed}`"
    );
    assert!(
        t.contains(&expected_effective),
        "text `{t}` missing `{expected_effective}`"
    );
}

#[test]
fn diff_drift_json_vs_text_for_aws_and_azure() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("drift-diff");
    fs::create_dir_all(&repo).unwrap();

    let aws_inv = temp.path().join("aws.json");
    fs::write(
        &aws_inv,
        r#"[{"resource_type":"aws_s3_bucket","resource_id":"diff-bkt","attributes":{"bucket":"diff-bkt"}}]"#,
    )
    .unwrap();
    let azure_inv = temp.path().join("azure.json");
    fs::write(
        &azure_inv,
        r#"{"value":[{"id":"/subscriptions/s1/resourceGroups/rg1/providers/Microsoft.Storage/storageAccounts/st1","name":"st1","type":"Microsoft.Storage/storageAccounts","location":"eastus2"}]}"#,
    )
    .unwrap();

    for (cloud, inv_path) in [("aws", &aws_inv), ("azure", &azure_inv)] {
        let args = [
            "drift",
            "--cloud",
            cloud,
            "--inventory",
            inv_path.to_str().unwrap(),
        ];
        let out_j = run_cli(&repo, true, &args);
        let out_t = run_cli(&repo, false, &args);
        assert_eq!(out_j.status.code(), Some(0));
        assert_eq!(out_j.status.code(), out_t.status.code());

        let j = parse_stdout_json(&out_j, "drift json");
        let t = String::from_utf8_lossy(&out_t.stdout);
        let scanned = j["scanned_resources"].as_u64().unwrap();
        let findings = j["findings"].as_array().unwrap().len();
        let ready = j["zero_diff_ready"].as_bool().unwrap();
        assert!(t.contains(&format!("scanned: {scanned}")), "text:\n{t}");
        assert!(t.contains(&format!("findings: {findings}")), "text:\n{t}");
        assert!(
            t.contains(&format!("zero_diff_ready: {ready}")),
            "text:\n{t}"
        );
        assert!(j["generated_import_hcl"]
            .as_str()
            .unwrap()
            .contains("import {"));
        assert!(t.contains("import {"));
    }
}

#[test]
fn diff_stack_audit_json_vs_text() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("stack-diff");
    fs::create_dir_all(&repo).unwrap();

    let out_j = run_cli(&repo, true, &["stack", "--audit"]);
    let out_t = run_cli(&repo, false, &["stack", "--audit"]);
    assert_eq!(out_j.status.code(), Some(0));
    assert_eq!(out_j.status.code(), out_t.status.code());

    let j = parse_stdout_json(&out_j, "stack json");
    let entries = j.as_array().expect("stack catalogue array");
    assert!(!entries.is_empty());

    let t = String::from_utf8_lossy(&out_t.stdout);
    assert!(t.contains(&format!("({} digest-pinned components)", entries.len())));
    for entry in entries {
        let name = entry["name"].as_str().unwrap();
        assert!(
            t.contains(name),
            "text output missing stack component `{name}`"
        );
    }
}

#[test]
fn diff_audit_list_and_changelog_list_json_vs_text() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("audit-changelog-diff");
    fs::create_dir_all(&repo).unwrap();

    assert!(run_cli(
        &repo,
        true,
        &["init", "--name", "audit-diff", "--mode", "auto"]
    )
    .status
    .success());

    // 1. Empty state parity for both `audit list` and `changelog list`
    for subcmd in [["audit", "list"], ["changelog", "list"]] {
        let j_out = run_cli(&repo, true, &subcmd);
        let t_out = run_cli(&repo, false, &subcmd);
        assert_eq!(j_out.status.code(), Some(0));
        assert_eq!(j_out.status.code(), t_out.status.code());
        assert!(parse_stdout_json(&j_out, "empty list")
            .as_array()
            .unwrap()
            .is_empty());
        assert!(String::from_utf8_lossy(&t_out.stdout).contains("No signed"));
    }

    // 2. Populate changelog via `prove` and verify `changelog list` JSON vs text parity
    let audit_sql = repo.join("audit_safe.sql");
    fs::write(&audit_sql, "SET lock_timeout = '2s';\nSELECT 1;\n").unwrap();
    let audit_sql_str = audit_sql.to_string_lossy().to_string();
    assert!(run_cli(
        &repo,
        true,
        &[
            "prove",
            "--repo",
            "acme/audit-diff",
            "--pr",
            "19",
            "--actor",
            "dev",
            "--migrations",
            &audit_sql_str,
        ]
    )
    .status
    .success());
    let cl_j = run_cli(&repo, true, &["changelog", "list"]);
    let cl_t = run_cli(&repo, false, &["changelog", "list"]);
    assert_eq!(cl_j.status.code(), Some(0));
    assert_eq!(cl_j.status.code(), cl_t.status.code());
    let cl_arr = parse_stdout_json(&cl_j, "changelog list json");
    let cl_text = String::from_utf8_lossy(&cl_t.stdout);
    assert!(!cl_arr.as_array().unwrap().is_empty());
    for entry in cl_arr.as_array().unwrap() {
        let id = entry["entry_id"].as_str().unwrap();
        let repo_name = entry["repo"].as_str().unwrap();
        assert!(cl_text.contains(id), "changelog text missing `{id}`");
        assert!(
            cl_text.contains(repo_name),
            "changelog text missing `{repo_name}`"
        );
    }

    // 3. Populate audit log via MCP stdio tool call and verify `audit list` JSON vs text parity
    let mut mcp = Command::new(BIN)
        .args(["--root", repo.to_str().unwrap(), "mcp"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    {
        use std::io::Write as _;
        let stdin = mcp.stdin.as_mut().unwrap();
        writeln!(
            stdin,
            "{}",
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"status_snapshot","arguments":{}}})
        )
        .unwrap();
    }
    assert!(mcp.wait_with_output().unwrap().status.success());

    let au_j = run_cli(&repo, true, &["audit", "list"]);
    let au_t = run_cli(&repo, false, &["audit", "list"]);
    assert_eq!(au_j.status.code(), Some(0));
    assert_eq!(au_j.status.code(), au_t.status.code());
    let au_arr = parse_stdout_json(&au_j, "audit list json");
    let au_text = String::from_utf8_lossy(&au_t.stdout);
    assert!(!au_arr.as_array().unwrap().is_empty());
    for entry in au_arr.as_array().unwrap() {
        let id = entry["audit_id"].as_str().unwrap();
        let action = entry["action"].as_str().unwrap();
        assert!(au_text.contains(id), "audit text missing `{id}`");
        assert!(au_text.contains(action), "audit text missing `{action}`");
    }
}

#[test]
fn diff_up_opentofu_vs_terraform_across_all_three_clouds() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("up-engine-diff");
    fs::create_dir_all(&repo).unwrap();
    assert!(run_cli(
        &repo,
        true,
        &["init", "--name", "engine-diff", "--mode", "ask"]
    )
    .status
    .success());

    for cloud in ["aws", "gcp", "azure"] {
        let tofu_dir = temp.path().join(format!("{cloud}-opentofu"));
        let tf_dir = temp.path().join(format!("{cloud}-terraform"));

        let tofu_out = run_cli(
            &repo,
            true,
            &[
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
        let tf_out = run_cli(
            &repo,
            true,
            &[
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
        assert!(tofu_out.status.success());
        assert!(tf_out.status.success());

        let tj = parse_stdout_json(&tofu_out, "up opentofu");
        let fj = parse_stdout_json(&tf_out, "up terraform");
        assert_eq!(tj["iac_engine"], "opentofu");
        assert_eq!(fj["iac_engine"], "terraform");
        assert_eq!(tj["plan"]["provider"], fj["plan"]["provider"]);
        assert_eq!(tj["plan"]["region"], fj["plan"]["region"]);
        assert_eq!(
            tj["plan"]["estimated_base_monthly_usd"],
            fj["plan"]["estimated_base_monthly_usd"]
        );

        // Relative file set must match 1-to-1 between OpenTofu and Terraform
        let rel_paths = |root: &Path, val: &Value| -> BTreeSet<String> {
            val["written_paths"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| {
                    Path::new(p.as_str().unwrap())
                        .strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .into_owned()
                })
                .collect()
        };
        let tofu_rel = rel_paths(&tofu_dir, &tj);
        let tf_rel = rel_paths(&tf_dir, &fj);
        assert_eq!(
            tofu_rel, tf_rel,
            "file set mismatch between opentofu and terraform for {cloud}"
        );

        for rel in &tofu_rel {
            let a = fs::read_to_string(tofu_dir.join(rel)).unwrap();
            let b = fs::read_to_string(tf_dir.join(rel)).unwrap();
            if rel.ends_with("/versions.tf") {
                assert!(a.contains("encryption {") && !b.contains("encryption {"));
                assert!(a.contains("makefast-opentofu") || a.contains("OpenTofu"));
                assert!(b.contains("makefast-terraform") || b.contains("Terraform"));
            } else if rel.ends_with("/variables.tf") {
                assert!(
                    a.contains("state_encryption_passphrase")
                        && !b.contains("state_encryption_passphrase")
                );
            } else {
                // Non-engine-specific modules and Flux YAML manifests must be byte-for-byte identical
                assert_eq!(
                    a, b,
                    "unexpected divergence in engine-agnostic file `{rel}` for {cloud}"
                );
            }
        }
    }
}

#[test]
fn diff_canary_eval_randomized_and_boundary_windows_json_vs_text_agree() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("prop-repo");
    fs::create_dir_all(&repo).unwrap();
    let win_path = temp.path().join("window.json");

    // Deterministic xorshift64 stream + explicit boundary points covering Hold / Promote / Rollback.
    let mut state: u64 = 0x5EED_CAFE_1234_5678;
    let mut next_u64 = || -> u64 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };

    let mut cases: Vec<(u64, u64, u32, u32, u32, u32)> = vec![
        (0, 1, 0, 0, 100, 100),        // zero samples -> Hold
        (99, 100, 10, 500, 100, 500),  // just below min_required -> Hold despite bad metrics
        (100, 100, 10, 110, 100, 125), // exact error delta & p99 boundary -> Promote
        (100, 100, 10, 111, 100, 125), // error delta exceeded by 0.0001 -> Rollback
        (100, 100, 10, 10, 100, 126),  // p99 ratio exceeded -> Rollback
    ];
    for _ in 0..15 {
        cases.push((
            next_u64() % 400,
            1 + (next_u64() % 200),
            (next_u64() % 50) as u32,
            (next_u64() % 300) as u32,
            20 + (next_u64() % 180) as u32,
            20 + (next_u64() % 380) as u32,
        ));
    }

    for (idx, (sample_count, min_required, base_err_bps, cand_err_bps, base_p99, cand_p99)) in
        cases.into_iter().enumerate()
    {
        let payload = json!({
            "service": format!("prop-svc-{idx}"),
            "step_weight_pct": 25,
            "sample_count": sample_count,
            "min_required_samples": min_required,
            "baseline_error_rate": f64::from(base_err_bps) / 10_000.0,
            "canary_error_rate": f64::from(cand_err_bps) / 10_000.0,
            "max_error_rate_delta": 0.01,
            "baseline_p99_ms": f64::from(base_p99),
            "canary_p99_ms": f64::from(cand_p99),
            "max_p99_ratio": 1.25
        });
        fs::write(&win_path, serde_json::to_vec(&payload).unwrap()).unwrap();

        let out_j = run_cli(
            &repo,
            true,
            &["rollout", "canary-eval", win_path.to_str().unwrap()],
        );
        let out_t = run_cli(
            &repo,
            false,
            &["rollout", "canary-eval", win_path.to_str().unwrap()],
        );
        assert_eq!(
            out_j.status.code(),
            out_t.status.code(),
            "exit code mismatch on case #{idx}: {payload}"
        );

        let j: Value = serde_json::from_slice(&out_j.stdout).unwrap();
        let t = String::from_utf8_lossy(&out_t.stdout);
        match j["decision"].as_str().unwrap() {
            "promote" => {
                assert_eq!(out_j.status.code(), Some(0));
                assert!(t.contains("Promote"), "case #{idx} text:\n{t}");
            }
            "hold" => {
                assert_eq!(out_j.status.code(), Some(0));
                assert!(t.contains("Hold"), "case #{idx} text:\n{t}");
            }
            "rollback" => {
                assert_eq!(out_j.status.code(), Some(2));
                assert!(t.contains("Rollback"), "case #{idx} text:\n{t}");
            }
            other => panic!("unexpected decision `{other}` on case #{idx}"),
        }
    }
}
