//! Real-engine tests: the plan reader's summary against what OpenTofu and Terraform put in
//! their own JSON plan. They use only the built-in `terraform_data` resource, so no provider
//! is downloaded and no cloud account is needed.
//!
//! Point them at the binaries with `MAKEFAST_TEST_TOFU` and `MAKEFAST_TEST_TERRAFORM`.
//! When a variable is unset the test prints why and passes without running.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use mf_cloud::{read_plan_json, ChangeAction, IacEngineKind, IacWorkspaceDriver};
use serde_json::Value;

const V1: &str = r#"
resource "terraform_data" "updated" {
  input = "v1"
}

resource "terraform_data" "replaced" {
  triggers_replace = "v1"
}

resource "terraform_data" "deleted" {
  input = "gone soon"
}
"#;

const V2: &str = r#"
resource "terraform_data" "created" {
  input = "new"
}

resource "terraform_data" "updated" {
  input = "v2"
}

resource "terraform_data" "replaced" {
  triggers_replace = "v2"
}
"#;

fn engine_binary(var: &str, engine: IacEngineKind) -> Option<PathBuf> {
    match std::env::var_os(var) {
        Some(p) if !p.is_empty() => Some(PathBuf::from(p)),
        _ => {
            eprintln!("skipping: set {var} to the path of the {engine} binary to run this test");
            None
        }
    }
}

fn run(bin: &Path, dir: &Path, args: &[&str]) {
    let out = Command::new(bin)
        .args(args)
        .current_dir(dir)
        .env("CHECKPOINT_DISABLE", "1")
        .output()
        .expect("spawn engine");
    assert!(
        out.status.success(),
        "{} {}: {}",
        bin.display(),
        args.join(" "),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Applies V1 with the engine itself, changes the configuration to V2, then plans through
/// the driver and checks the summary against the engine's JSON.
async fn summary_matches_engine_json(engine: IacEngineKind, bin: &Path) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::write(dir.join("main.tf"), V1).unwrap();
    run(bin, dir, &["init", "-input=false", "-no-color"]);
    run(
        bin,
        dir,
        &["apply", "-auto-approve", "-input=false", "-no-color"],
    );
    fs::write(dir.join("main.tf"), V2).unwrap();

    let out = IacWorkspaceDriver::new(engine, bin, dir)
        .unwrap()
        .plan_json()
        .await
        .expect("plan");
    assert_eq!(out.engine, engine);

    let raw: Value = serde_json::from_str(&out.plan_json).unwrap();
    let engine_actions: BTreeMap<String, Vec<String>> = raw["resource_changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|rc| {
            (
                rc["address"].as_str().unwrap().to_string(),
                rc["change"]["actions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|a| a.as_str().unwrap().to_string())
                    .collect(),
            )
        })
        .collect();
    let summary = read_plan_json(&out.plan_json).unwrap();
    let ours: BTreeMap<&str, ChangeAction> = summary
        .resources
        .iter()
        .map(|r| (r.address.as_str(), r.action))
        .collect();

    let expected = [
        (
            "terraform_data.created",
            ChangeAction::Create,
            &["create"][..],
        ),
        (
            "terraform_data.updated",
            ChangeAction::Update,
            &["update"][..],
        ),
        (
            "terraform_data.replaced",
            ChangeAction::Replace,
            &["delete", "create"][..],
        ),
        (
            "terraform_data.deleted",
            ChangeAction::Delete,
            &["delete"][..],
        ),
    ];
    assert_eq!(ours.len(), expected.len(), "{ours:?}");
    for (address, action, json_actions) in expected {
        assert_eq!(ours.get(address), Some(&action), "{address}");
        let mut got = engine_actions[address].clone();
        let mut want: Vec<String> = json_actions.iter().map(|s| s.to_string()).collect();
        // Replace order depends on create_before_destroy; both mean replace.
        got.sort();
        want.sort();
        assert_eq!(got, want, "{address}: engine JSON");
    }
    assert_eq!(
        (
            summary.counts.create,
            summary.counts.update,
            summary.counts.replace,
            summary.counts.delete
        ),
        (1, 1, 1, 1)
    );
    assert_eq!(
        summary.engine_version.as_deref(),
        Some(out.engine_version.as_str())
    );

    let text = summary.render_text();
    assert!(text.contains("input: \"v1\" -> \"v2\""), "{text}");
    assert!(
        text.contains("triggers_replace: \"v1\" -> \"v2\"  (forces replacement)"),
        "{text}"
    );
    assert!(
        text.contains("delete (no longer in configuration)"),
        "{text}"
    );
    assert!(
        text.ends_with("Plan: 1 to create, 1 to update, 1 to replace, 1 to delete.\n"),
        "{text}"
    );
}

#[tokio::test]
async fn opentofu_plan_summary_matches_engine_json_for_create_update_replace_delete() {
    if let Some(bin) = engine_binary("MAKEFAST_TEST_TOFU", IacEngineKind::OpenTofu) {
        summary_matches_engine_json(IacEngineKind::OpenTofu, &bin).await;
    }
}

#[tokio::test]
async fn terraform_plan_summary_matches_engine_json_for_create_update_replace_delete() {
    if let Some(bin) = engine_binary("MAKEFAST_TEST_TERRAFORM", IacEngineKind::Terraform) {
        summary_matches_engine_json(IacEngineKind::Terraform, &bin).await;
    }
}
