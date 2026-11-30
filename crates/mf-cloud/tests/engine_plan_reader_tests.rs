//! The plan reader against plans made by real OpenTofu and Terraform.
//!
//! Each scenario is a pair of configurations: the first is applied, the second is planned
//! against the resulting state. They use only built-ins (`terraform_data`,
//! `terraform_remote_state`, `import`/`moved`/`removed` blocks), so no provider is
//! downloaded and no cloud account is needed.
//!
//! Two kinds of test share the scenarios:
//! - fixture tests read the plans the engines made when the fixtures in
//!   `tests/fixtures/plans/` were last regenerated (engine versions in `versions.txt`
//!   there), and always run;
//! - live tests make the same plans with the engines named by `MAKEFAST_TEST_TOFU` and
//!   `MAKEFAST_TEST_TERRAFORM`, through `IacWorkspaceDriver`. When a variable is unset they
//!   print why and pass, unless `MAKEFAST_REQUIRE_ENGINES=1`, which CI sets, makes them fail.
//!
//! Regenerate the fixtures with both variables set:
//! `cargo test -p mf-cloud --test engine_plan_reader_tests -- --ignored regenerate_plan_fixtures`

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use mf_cloud::{read_plan_json, IacEngineKind, IacWorkspaceDriver, PlanSummary};
use serde_json::Value;

/// Every value the `sensitive` scenario marks sensitive, on either side of its change,
/// contains this; no rendered output may.
const SECRET_MARKER: &str = "SECRET";

struct Scenario {
    name: &'static str,
    /// Applied first; empty means nothing is applied.
    before: &'static [(&'static str, &'static str)],
    /// Planned against the state `before` left.
    after: &'static [(&'static str, &'static str)],
    /// Adds a deposed copy of each managed instance to the state before planning, as a
    /// replacement that failed halfway would leave it.
    depose: bool,
    /// The summary's full text rendering, the same for both engines.
    expected_text: &'static str,
}

const CHILD_MODULE: &str = r#"
variable "value" { type = string }
resource "terraform_data" "inner" { input = var.value }
"#;

const CHANGES_BEFORE: &str = r#"
resource "terraform_data" "updated" { input = "v1" }
resource "terraform_data" "replaced" {
  triggers_replace = "v1"
  input            = "kept"
}
resource "terraform_data" "deleted" {
  input = { name = "gone", ports = [80, 443] }
}
resource "terraform_data" "tags" { input = ["a", "b", "c"] }
resource "terraform_data" "long" { input = "${join("", [for i in range(120) : "x"])}A" }
resource "terraform_data" "old_name" { input = "m" }
resource "terraform_data" "forgotten" { input = "f" }
module "child" {
  source = "./child"
  value  = "c1"
}
"#;

const CHANGES_AFTER: &str = r#"
resource "terraform_data" "created" {
  input = { name = "new", ports = [80] }
}
resource "terraform_data" "updated" { input = "v2" }
resource "terraform_data" "replaced" {
  triggers_replace = "v2"
  input            = "kept"
}
resource "terraform_data" "tags" { input = ["b", "c"] }
resource "terraform_data" "long" { input = "${join("", [for i in range(120) : "x"])}B" }
moved {
  from = terraform_data.old_name
  to   = terraform_data.new_name
}
resource "terraform_data" "new_name" { input = "m" }
removed {
  from = terraform_data.forgotten
  lifecycle { destroy = false }
}
import {
  to = terraform_data.imported
  id = "imported-id"
}
resource "terraform_data" "imported" {}
data "terraform_remote_state" "deferred" {
  backend = "local"
  config  = { path = "${terraform_data.created.id}.tfstate" }
}
module "child" {
  source = "./child"
  value  = "c2"
}
"#;

const SENSITIVE_BEFORE: &str = r#"
variable "rotating" {
  type      = string
  default   = "SECRET-rotating-v1"
  sensitive = true
}
variable "becomes" {
  type    = string
  default = "SECRET-becomes-v1"
}
variable "stops" {
  type      = string
  default   = "SECRET-stops-v1"
  sensitive = true
}
resource "terraform_data" "rotated" { input = var.rotating }
resource "terraform_data" "becomes_sensitive" { input = var.becomes }
resource "terraform_data" "stops_being_sensitive" { input = var.stops }
resource "terraform_data" "nested" {
  input = { token = "SECRET-nested-v1", name = "visible-name" }
}
resource "terraform_data" "parent" {
  input = { token = "SECRET-parent-token", name = "SECRET-parent-name" }
}
resource "terraform_data" "list_element" { input = ["visible-a", "SECRET-list-v1"] }
resource "terraform_data" "deleted_sensitive" {
  input = { token = sensitive("SECRET-deleted"), name = "visible-deleted" }
}
output "rotating" {
  value     = var.rotating
  sensitive = true
}
"#;

const SENSITIVE_AFTER: &str = r#"
variable "rotating" {
  type      = string
  default   = "SECRET-rotating-v2"
  sensitive = true
}
variable "becomes" {
  type      = string
  default   = "SECRET-becomes-v2"
  sensitive = true
}
variable "stops" {
  type    = string
  default = "SECRET-stops-v2"
}
resource "terraform_data" "rotated" { input = var.rotating }
resource "terraform_data" "becomes_sensitive" { input = var.becomes }
resource "terraform_data" "stops_being_sensitive" { input = var.stops }
resource "terraform_data" "nested" {
  input = { token = sensitive("SECRET-nested-v2"), name = "visible-name" }
}
resource "terraform_data" "parent" {
  input = sensitive({ token = "SECRET-parent-token", name = "SECRET-parent-name" })
}
resource "terraform_data" "list_element" { input = ["visible-a", sensitive("SECRET-list-v2")] }
resource "terraform_data" "created_sensitive" {
  input = { token = sensitive("SECRET-created"), name = "visible-created" }
}
output "rotating" {
  value     = var.rotating
  sensitive = true
}
"#;

const DEPOSED: &str = r#"
resource "terraform_data" "db" {
  input = "v1"
  lifecycle { create_before_destroy = true }
}
"#;

const REPLACE_FORGET_BEFORE: &str = r#"
resource "terraform_data" "kept" {
  triggers_replace = "v1"
  lifecycle { destroy = false }
}
resource "terraform_data" "kept_create_first" {
  triggers_replace = "v1"
  lifecycle {
    destroy               = false
    create_before_destroy = true
  }
}
"#;

const REPLACE_FORGET_AFTER: &str = r#"
resource "terraform_data" "kept" {
  triggers_replace = "v2"
  lifecycle { destroy = false }
}
resource "terraform_data" "kept_create_first" {
  triggers_replace = "v2"
  lifecycle {
    destroy               = false
    create_before_destroy = true
  }
}
"#;

const IMPORT_ONLY: &str = r#"
import {
  to = terraform_data.imported
  id = "imported-id"
}
resource "terraform_data" "imported" {}
"#;

const NO_CHANGES: &str = r#"
resource "terraform_data" "same" { input = "same" }
"#;

const SCENARIOS: &[Scenario] = &[
    Scenario {
        name: "changes",
        before: &[("main.tf", CHANGES_BEFORE), ("child/main.tf", CHILD_MODULE)],
        after: &[("main.tf", CHANGES_AFTER), ("child/main.tf", CHILD_MODULE)],
        depose: false,
        expected_text: r#"   <= data.terraform_remote_state.deferred  read (configuration depends on values known after apply)
    + terraform_data.created                create
        id: (known after apply)
        input.name: "new"
        input.ports[0]: 80
        output: (known after apply)
    - terraform_data.deleted                delete (no longer in configuration)
        id: "<id>"
        input.name: "gone"
        input.ports[0]: 80
        input.ports[1]: 443
        output.name: "gone"
        output.ports[0]: 80
        output.ports[1]: 443
    . terraform_data.forgotten              forget (removed from state, the object stays in the cloud; no longer in configuration)
   <- terraform_data.imported               import (id "imported-id")
    ~ terraform_data.long                   update in place
        input: "…xxxxxxxxxxxxxxxxxxxxA" (121 chars) -> "…xxxxxxxxxxxxxxxxxxxxB" (121 chars)
        output: "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx…" (121 chars) -> (known after apply)
   -> terraform_data.new_name               move (moved from terraform_data.old_name)
  -/+ terraform_data.replaced               replace
        id: "<id>" -> (known after apply)
        output: "kept" -> (known after apply)
        triggers_replace: "v1" -> "v2"  (forces replacement)
    ~ terraform_data.tags                   update in place
        input[0]: "a" -> (none)
        output: ["a", "b", "c"] -> (known after apply)
    ~ terraform_data.updated                update in place
        input: "v1" -> "v2"
        output: "v1" -> (known after apply)
    ~ module.child.terraform_data.inner     update in place
        input: "c1" -> "c2"
        output: "c1" -> (known after apply)

Plan: 1 to import, 1 to create, 4 to update, 1 to replace, 1 to delete, 1 to read, 1 to move, 1 to forget.
"#,
    },
    Scenario {
        name: "sensitive",
        before: &[("main.tf", SENSITIVE_BEFORE)],
        after: &[("main.tf", SENSITIVE_AFTER)],
        depose: false,
        expected_text: r#"    ~ terraform_data.becomes_sensitive      update in place
        input: (sensitive) -> (sensitive)
        output: (sensitive) -> (known after apply)
    + terraform_data.created_sensitive      create
        id: (known after apply)
        input.name: "visible-created"
        input.token: (sensitive)
        output: (known after apply)
    - terraform_data.deleted_sensitive      delete (no longer in configuration)
        id: "<id>"
        input.name: "visible-deleted"
        input.token: (sensitive)
        output.name: "visible-deleted"
        output.token: (sensitive)
    ~ terraform_data.list_element           update in place
        input[1]: (sensitive) -> (sensitive)
        output: ["visible-a", (sensitive)] -> (known after apply)
    ~ terraform_data.nested                 update in place
        input.token: (sensitive) -> (sensitive)
        output: {"name": "visible-name", "token": (sensitive)} -> (known after apply)
    ~ terraform_data.parent                 update in place
        input: (sensitive) -> (sensitive)
    ~ terraform_data.rotated                update in place
        input: (sensitive) -> (sensitive)
        output: (sensitive) -> (known after apply)
    ~ terraform_data.stops_being_sensitive  update in place
        input: (sensitive) -> (sensitive)
        output: (sensitive) -> (known after apply)

  Outputs:
    ~ rotating

Plan: 1 to create, 6 to update, 0 to replace, 1 to delete, 1 output to change.
"#,
    },
    Scenario {
        name: "deposed",
        before: &[("main.tf", DEPOSED)],
        after: &[("main.tf", DEPOSED)],
        depose: true,
        expected_text: r#"    - terraform_data.db  delete (deposed object 0badc0de, left over from a replacement that did not finish)
        id: "<id>"
        input: "v1"
        output: "v1"

Plan: 0 to create, 0 to update, 0 to replace, 1 to delete.
"#,
    },
    Scenario {
        name: "replace_forget",
        before: &[("main.tf", REPLACE_FORGET_BEFORE)],
        after: &[("main.tf", REPLACE_FORGET_AFTER)],
        depose: false,
        expected_text: r#"  +/. terraform_data.kept               replace (the old object is removed from state, not destroyed)
        id: "<id>" -> (known after apply)
        triggers_replace: "v1" -> "v2"  (forces replacement)
  +/. terraform_data.kept_create_first  replace (the old object is removed from state, not destroyed)
        id: "<id>" -> (known after apply)
        triggers_replace: "v1" -> "v2"  (forces replacement)

Plan: 2 to create, 0 to update, 0 to replace, 0 to delete, 2 to forget.
"#,
    },
    Scenario {
        name: "import_only",
        before: &[],
        after: &[("main.tf", IMPORT_ONLY)],
        depose: false,
        expected_text: r#"   <- terraform_data.imported  import (id "imported-id")

Plan: 1 to import, 0 to create, 0 to update, 0 to replace, 0 to delete.
"#,
    },
    Scenario {
        name: "no_changes",
        before: &[("main.tf", NO_CHANGES)],
        after: &[("main.tf", NO_CHANGES)],
        depose: false,
        expected_text: r#"No changes. The infrastructure matches the configuration.
"#,
    },
];

const ENGINES: [(IacEngineKind, &str, &str); 2] = [
    (IacEngineKind::OpenTofu, "tofu", "MAKEFAST_TEST_TOFU"),
    (
        IacEngineKind::Terraform,
        "terraform",
        "MAKEFAST_TEST_TERRAFORM",
    ),
];

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/plans")
}

fn fixture_path(scenario: &str, engine_slug: &str) -> PathBuf {
    fixtures_dir().join(format!("{scenario}.{engine_slug}.json"))
}

/// The engine binary from `var`, or `None` (with a note) when it is unset. Fails instead
/// when `MAKEFAST_REQUIRE_ENGINES=1`, so CI cannot pass by skipping.
fn engine_binary(var: &str, engine: IacEngineKind) -> Option<PathBuf> {
    match std::env::var_os(var) {
        Some(p) if !p.is_empty() => Some(PathBuf::from(p)),
        _ => {
            assert!(
                std::env::var("MAKEFAST_REQUIRE_ENGINES").as_deref() != Ok("1"),
                "MAKEFAST_REQUIRE_ENGINES=1 but {var} is not set"
            );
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

fn write_files(dir: &Path, files: &[(&str, &str)]) {
    for (name, content) in files {
        let path = dir.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }
}

fn depose_every_instance(dir: &Path) {
    let path = dir.join("terraform.tfstate");
    let mut state: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    for resource in state["resources"].as_array_mut().unwrap() {
        let instances = resource["instances"].as_array_mut().unwrap();
        let mut deposed = instances[0].clone();
        deposed["deposed"] = Value::from("0badc0de");
        instances.push(deposed);
    }
    state["serial"] = Value::from(state["serial"].as_u64().unwrap() + 1);
    fs::write(&path, serde_json::to_string_pretty(&state).unwrap()).unwrap();
}

/// Applies the scenario's first configuration with the engine, switches to the second and
/// plans it through the driver. Returns the engine's JSON plan.
async fn plan_with_engine(scenario: &Scenario, engine: IacEngineKind, bin: &Path) -> String {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    if !scenario.before.is_empty() {
        write_files(dir, scenario.before);
        run(bin, dir, &["init", "-input=false", "-no-color"]);
        run(
            bin,
            dir,
            &["apply", "-auto-approve", "-input=false", "-no-color"],
        );
        if scenario.depose {
            depose_every_instance(dir);
        }
    }
    write_files(dir, scenario.after);
    let out = IacWorkspaceDriver::new(engine, bin, dir)
        .unwrap()
        .plan_json()
        .await
        .unwrap_or_else(|e| panic!("{}: plan with {engine}: {e}", scenario.name));
    assert_eq!(out.engine, engine);
    out.plan_json
}

/// Everything the reader shows for a plan, in each output form.
fn rendered_forms(summary: &PlanSummary) -> [(&'static str, String); 3] {
    [
        ("text", summary.render_text()),
        ("markdown", summary.render_markdown()),
        ("json", serde_json::to_string(summary).unwrap()),
    ]
}

/// The checks every plan of a scenario must pass, whichever engine made it and whenever.
fn check_scenario(scenario: &Scenario, engine_slug: &str, plan_json: &str) {
    let label = format!("{}.{engine_slug}", scenario.name);
    let summary = read_plan_json(plan_json).unwrap_or_else(|e| panic!("{label}: {e}"));
    let raw: Value = serde_json::from_str(plan_json).unwrap();
    assert_eq!(
        summary.engine_version.as_deref(),
        raw["terraform_version"].as_str(),
        "{label}"
    );

    // No value marked sensitive on either side of a change is shown, in any form.
    for (form, rendered) in rendered_forms(&summary) {
        assert!(
            !rendered.contains(SECRET_MARKER),
            "{label}: a sensitive value appears in the {form} output:\n{rendered}"
        );
    }

    assert_eq!(
        without_ids(&summary.render_text()),
        scenario.expected_text,
        "{label}: rendered text"
    );
}

/// Replaces each `terraform_data` id (a random UUID) with `<id>`, so a scenario renders the
/// same on every run and with either engine.
fn without_ids(text: &str) -> String {
    const SHAPE: [usize; 5] = [8, 4, 4, 4, 12];
    let bytes = text.as_bytes();
    let is_uuid_at = |start: usize| {
        let mut i = start;
        for (n, len) in SHAPE.iter().enumerate() {
            if n > 0 {
                if bytes.get(i) != Some(&b'-') {
                    return false;
                }
                i += 1;
            }
            if !(i..i + len).all(|k| bytes.get(k).is_some_and(u8::is_ascii_hexdigit)) {
                return false;
            }
            i += len;
        }
        true
    };
    let uuid_len = SHAPE.iter().sum::<usize>() + SHAPE.len() - 1;
    let mut out = String::new();
    let mut i = 0;
    while i < text.len() {
        if text.is_char_boundary(i) && is_uuid_at(i) {
            out.push_str("<id>");
            i += uuid_len;
        } else {
            let c = text[i..].chars().next().unwrap();
            out.push(c);
            i += c.len_utf8();
        }
    }
    out
}

fn scenario(name: &str) -> &'static Scenario {
    SCENARIOS.iter().find(|s| s.name == name).unwrap()
}

fn check_fixtures(name: &str) {
    let scenario = scenario(name);
    for (_, slug, _) in ENGINES {
        let path = fixture_path(name, slug);
        let plan = fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        check_scenario(scenario, slug, &plan);
    }
}

async fn check_live(name: &str) {
    let scenario = scenario(name);
    for (engine, slug, var) in ENGINES {
        if let Some(bin) = engine_binary(var, engine) {
            let plan = plan_with_engine(scenario, engine, &bin).await;
            check_scenario(scenario, slug, &plan);
        }
    }
}

#[test]
fn sensitive_fixtures_hold_the_secrets_the_leak_check_looks_for() {
    // Without this the leak check below could pass on fixtures that never had a secret.
    for (_, slug, _) in ENGINES {
        let plan = fs::read_to_string(fixture_path("sensitive", slug)).unwrap();
        for secret in [
            "SECRET-rotating-v1",
            "SECRET-becomes-v1",
            "SECRET-becomes-v2",
            "SECRET-stops-v1",
            "SECRET-stops-v2",
            "SECRET-nested-v1",
            "SECRET-nested-v2",
            "SECRET-parent-token",
            "SECRET-list-v1",
            "SECRET-list-v2",
            "SECRET-deleted",
            "SECRET-created",
        ] {
            assert!(plan.contains(secret), "sensitive.{slug}: {secret} missing");
        }
    }
}

#[test]
fn engine_plan_with_module_data_import_move_forget_delete_and_replace_renders_each_change() {
    check_fixtures("changes");
}

#[test]
fn sensitive_values_never_render_in_text_markdown_or_json_for_any_mask_shape() {
    check_fixtures("sensitive");
}

#[test]
fn deposed_object_is_labelled_and_its_attributes_listed() {
    check_fixtures("deposed");
}

#[test]
fn replacement_that_forgets_the_old_object_is_not_called_a_delete() {
    check_fixtures("replace_forget");
}

#[test]
fn import_only_plan_reports_the_import_not_no_changes() {
    check_fixtures("import_only");
}

#[test]
fn plan_without_changes_says_no_changes() {
    check_fixtures("no_changes");
}

#[tokio::test]
async fn live_engines_render_module_data_import_move_forget_delete_and_replace() {
    check_live("changes").await;
}

#[tokio::test]
async fn live_engines_never_render_sensitive_values() {
    check_live("sensitive").await;
}

#[tokio::test]
async fn live_engines_label_deposed_objects() {
    check_live("deposed").await;
}

#[tokio::test]
async fn live_engines_replace_and_forget() {
    check_live("replace_forget").await;
}

#[tokio::test]
async fn live_engines_report_import_only_plans() {
    check_live("import_only").await;
}

#[tokio::test]
async fn live_engines_report_no_changes() {
    check_live("no_changes").await;
}

/// Rewrites `tests/fixtures/plans/` from the engines named by `MAKEFAST_TEST_TOFU` and
/// `MAKEFAST_TEST_TERRAFORM`, and records their versions.
#[tokio::test]
#[ignore = "rewrites the committed fixtures; needs both engines"]
async fn regenerate_plan_fixtures() {
    let dir = fixtures_dir();
    fs::create_dir_all(&dir).unwrap();
    let mut versions = String::from(
        "Plans in this directory were made by these engines (`version` output, first line):\n",
    );
    for (engine, slug, var) in ENGINES {
        let bin = std::env::var_os(var)
            .map(PathBuf::from)
            .unwrap_or_else(|| panic!("set {var}"));
        let out = Command::new(&bin).arg("version").output().unwrap();
        let version = String::from_utf8_lossy(&out.stdout);
        versions.push_str(&format!("{slug}: {}\n", version.lines().next().unwrap()));
        for scenario in SCENARIOS {
            let plan = plan_with_engine(scenario, engine, &bin).await;
            let pretty: Value = serde_json::from_str(&plan).unwrap();
            fs::write(
                fixture_path(scenario.name, slug),
                serde_json::to_string_pretty(&pretty).unwrap() + "\n",
            )
            .unwrap();
        }
    }
    versions.push_str(
        "\nRegenerate with both engine variables set:\n\
         MAKEFAST_TEST_TOFU=<tofu> MAKEFAST_TEST_TERRAFORM=<terraform> \\\n  \
         cargo test -p mf-cloud --test engine_plan_reader_tests -- --ignored regenerate_plan_fixtures\n",
    );
    fs::write(dir.join("versions.txt"), versions).unwrap();
}

#[test]
fn every_scenario_has_a_fixture_per_engine_and_a_fixture_test() {
    // A scenario added without fixtures, or fixtures left from a removed scenario, fail here.
    let mut on_disk: Vec<String> = fs::read_dir(fixtures_dir())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".json"))
        .collect();
    on_disk.sort();
    let mut expected: Vec<String> = SCENARIOS
        .iter()
        .flat_map(|s| {
            ENGINES
                .iter()
                .map(move |(_, slug, _)| format!("{}.{slug}.json", s.name))
        })
        .collect();
    expected.sort();
    assert_eq!(on_disk, expected);
}
