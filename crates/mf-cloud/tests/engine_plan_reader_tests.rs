//! The plan reader against plans made by real OpenTofu and Terraform.
//!
//! Each scenario is a pair of configurations: the first is applied, the second is planned
//! against the resulting state. They use only built-ins (`terraform_data`,
//! `terraform_remote_state`, `import`/`moved`/`removed` blocks), so no provider is
//! downloaded and no cloud account is needed.
//!
//! Two kinds of test share the scenarios:
//! - the fixture test reads the plans the engines made when the fixtures in
//!   `tests/fixtures/plans/` were last regenerated (engine versions in `versions.txt`
//!   there), and always runs;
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
use serde_json::{json, Value};

/// Every string the `sensitive` scenario marks sensitive, on either side of its change,
/// contains `SECRET`, and its sensitive numbers are these; no rendered output may hold any.
/// Its sensitive booleans are not here: they cannot be hidden by value (`docs/plan.md`).
const SECRET_MARKERS: [&str; 3] = ["SECRET", "4815162342", "4815162343"];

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
variable "pin" {
  type      = number
  default   = 4815162342
  sensitive = true
}
variable "flag" {
  type      = bool
  default   = true
  sensitive = true
}
variable "key" {
  type      = string
  default   = "SECRET-key-0001"
  sensitive = true
}
resource "terraform_data" "number" { input = var.pin }
resource "terraform_data" "boolean" { input = var.flag }
resource "terraform_data" "map_key" { input = { (var.key) = "value-1" } }
resource "terraform_data" "import_source" { input = sensitive("SECRET-import-id-0001") }
resource "terraform_data" "was_each" {
  for_each = toset([nonsensitive(var.key)])
  input    = "visible-each"
}
resource "terraform_data" "key_copy" {
  input = { (nonsensitive(var.key)) = "visible-value", name = "visible-key-copy-v1" }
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
variable "pin" {
  type      = number
  default   = 4815162343
  sensitive = true
}
variable "flag" {
  type      = bool
  default   = false
  sensitive = true
}
variable "key" {
  type      = string
  default   = "SECRET-key-0001"
  sensitive = true
}
resource "terraform_data" "number" { input = var.pin }
resource "terraform_data" "boolean" { input = var.flag }
resource "terraform_data" "map_key" { input = { (var.key) = "value-2" } }
resource "terraform_data" "import_source" { input = sensitive("SECRET-import-id-0001") }
# OpenTofu refuses a sensitive import ID, so the ID is a plain copy of a sensitive value.
import {
  to = terraform_data.imported
  id = "SECRET-import-id-0001"
}
resource "terraform_data" "imported" {}
# A collected secret as an instance key, before and after a move, and as an object key in
# unmarked values that are not a copy of a sensitive object.
resource "terraform_data" "each" {
  for_each = toset([nonsensitive(var.key)])
  input    = "visible-each"
}
moved {
  from = terraform_data.was_each
  to   = terraform_data.each
}
resource "terraform_data" "key_copy" {
  input = { (nonsensitive(var.key)) = "visible-value", name = "visible-key-copy-v2" }
}
resource "terraform_data" "key_copy_in_list" {
  input = [{ (nonsensitive(var.key)) = "visible-value", name = "visible-key-copy" }]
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
        input.ports[old 0]: 80
        input.ports[old 1]: 443
        output.name: "gone"
        output.ports[old 0]: 80
        output.ports[old 1]: 443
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
        input[old 0]: "a" -> (none)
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
    // `parent` marks an object with the keys `name` and `token`, so every wholly unmarked
    // object with those keys is hidden whole as a possible copy: `deleted_sensitive.output`
    // and the unmarked side of `nested.input` and `nested.output` (failing closed, as
    // docs/plan.md says). Objects the engine marked in part, such as `created_sensitive.input`,
    // keep their field names. `map_key.output` copies a map keyed by a secret and is hidden
    // by its key set; `boolean.output` is the documented limit, a boolean copy shown.
    Scenario {
        name: "sensitive",
        before: &[("main.tf", SENSITIVE_BEFORE)],
        after: &[("main.tf", SENSITIVE_AFTER)],
        depose: false,
        expected_text: r#"    ~ terraform_data.becomes_sensitive      update in place
        input: (sensitive) -> (sensitive)
        output: (sensitive) -> (known after apply)
    ~ terraform_data.boolean                update in place
        input: (sensitive) -> (sensitive)
        output: true -> (known after apply)
    + terraform_data.created_sensitive      create
        id: (known after apply)
        input.name: "visible-created"
        input.token: (sensitive)
        output: (known after apply)
    - terraform_data.deleted_sensitive      delete (no longer in configuration)
        id: "<id>"
        input.name: "visible-deleted"
        input.token: (sensitive)
        output: (sensitive)
   -> terraform_data.each[(sensitive)]      move (moved from terraform_data.was_each[(sensitive)])
   <- terraform_data.imported               import (id (sensitive))
    ~ terraform_data.key_copy               update in place
        input.name: "visible-key-copy-v1" -> "visible-key-copy-v2"
        output: {(sensitive): "visible-value", "name": "visible-key-copy-v1"} -> (known after apply)
    + terraform_data.key_copy_in_list       create
        id: (known after apply)
        input[0][(sensitive)]: "visible-value"
        input[0].name: "visible-key-copy"
        output: (known after apply)
    ~ terraform_data.list_element           update in place
        input[1]: (sensitive) -> (sensitive)
        output: ["visible-a", (sensitive)] -> (known after apply)
    ~ terraform_data.map_key                update in place
        input: (sensitive) -> (sensitive)
        output: (sensitive) -> (known after apply)
    ~ terraform_data.nested                 update in place
        input: (sensitive) -> (sensitive)
        output: (sensitive) -> (known after apply)
    ~ terraform_data.number                 update in place
        input: (sensitive) -> (sensitive)
        output: (sensitive) -> (known after apply)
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

Plan: 1 to import, 2 to create, 10 to update, 0 to replace, 1 to delete, 1 to move, 1 output to change.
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
        for marker in SECRET_MARKERS {
            assert!(
                !rendered.contains(marker),
                "{label}: a sensitive value appears in the {form} output:\n{rendered}"
            );
        }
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
            "SECRET-key-0001",
            "SECRET-import-id-0001",
            "4815162342",
            "4815162343",
        ] {
            assert!(plan.contains(secret), "sensitive.{slug}: {secret} missing");
        }
    }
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
fn every_fixture_plan_renders_as_its_scenario_pins_and_leaks_nothing() {
    // Reads every plan in the fixtures directory, so a fixture no scenario checks, or a
    // scenario without a fixture for each engine, fails here.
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
    for scenario in SCENARIOS {
        for (_, slug, _) in ENGINES {
            let path = fixture_path(scenario.name, slug);
            let plan =
                fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            check_scenario(scenario, slug, &plan);
        }
    }
}

/// Asserts that none of `secrets` appear in text, Markdown, or JSON renderings of `summary`.
fn assert_no_secret_in_any_form(label: &str, summary: &PlanSummary, secrets: &[&str]) {
    for (form, rendered) in rendered_forms(summary) {
        for secret in secrets {
            assert!(
                !rendered.contains(secret),
                "{label}: secret `{secret}` leaked in {form} output:\n{rendered}"
            );
        }
    }
}

/// Builds a plan whose `resource_changes` hold unmarked copies of `scalar_secret` and of a map
/// keyed by `map_key_secret` across an attribute value, a copied object, a `for_each` address,
/// a `moved` `previous_address`, and an `import` ID, with no sensitive marks in
/// `resource_changes`, `output_changes`, or `variables`.
fn unmarked_sink_plan(scalar_secret: &str, map_key_secret: &str, extra_top_level: Value) -> String {
    let mut plan = json!({
        "format_version": "1.2",
        "terraform_version": "1.13.11",
        "planned_values": { "root_module": {} },
        "resource_changes": [
            {
                "address": "terraform_data.unmarked_attr",
                "change": {
                    "actions": ["create"],
                    "before": null,
                    "after": {
                        "input": format!("postgres://svc:{scalar_secret}@db.internal"),
                        "copied_map": { map_key_secret: "changed-unmarked-value" }
                    },
                    "before_sensitive": false,
                    "after_sensitive": { "copied_map": {} },
                    "after_unknown": { "id": true, "output": true }
                }
            },
            {
                "address": format!("terraform_data.each[\"{scalar_secret}\"]"),
                "previous_address": format!("terraform_data.was_each[\"{scalar_secret}\"]"),
                "change": {
                    "actions": ["no-op"],
                    "before": { "input": "v" },
                    "after": { "input": "v" },
                    "before_sensitive": {},
                    "after_sensitive": {}
                }
            },
            {
                "address": "terraform_data.imported",
                "change": {
                    "actions": ["no-op"],
                    "before": { "input": "v" },
                    "after": { "input": "v" },
                    "before_sensitive": {},
                    "after_sensitive": {},
                    "importing": { "id": scalar_secret }
                }
            }
        ]
    });
    for (k, v) in extra_top_level.as_object().unwrap() {
        plan[k] = v.clone();
    }
    plan.to_string()
}

#[test]
fn secrets_from_prior_state_planned_values_and_resource_drift_are_hidden_everywhere() {
    // (a) prior_state.values.outputs: whole-output sensitive scalar/map plus nested object/list masks.
    let prior_outputs = unmarked_sink_plan(
        "SECRET-prior-out-scalar",
        "SECRET-prior-out-mapkey",
        json!({
            "prior_state": {
                "format_version": "1.0",
                "values": {
                    "outputs": {
                        "whole_scalar": {
                            "sensitive": true,
                            "value": "SECRET-prior-out-scalar"
                        },
                        "whole_map": {
                            "sensitive": true,
                            "value": { "SECRET-prior-out-mapkey": "v1" }
                        },
                        "nested_mask": {
                            "sensitive": { "token": true, "items": [false, true] },
                            "value": {
                                "token": "SECRET-prior-out-nested",
                                "public": "visible-prior-out",
                                "items": ["keep-me", "SECRET-prior-out-item"]
                            }
                        }
                    },
                    "root_module": {}
                }
            },
            "resource_changes": [
                {
                    "address": "terraform_data.unmarked_attr",
                    "change": {
                        "actions": ["create"],
                        "before": null,
                        "after": {
                            "dsn": "postgres://svc:SECRET-prior-out-scalar@db",
                            "nested": "bearer SECRET-prior-out-nested / SECRET-prior-out-item",
                            "public": "visible-prior-out",
                            "copied_map": { "SECRET-prior-out-mapkey": "other" }
                        },
                        "before_sensitive": false,
                        "after_sensitive": { "copied_map": {} },
                        "after_unknown": {}
                    }
                },
                {
                    "address": "terraform_data.each[\"SECRET-prior-out-scalar\"]",
                    "previous_address": "terraform_data.was_each[\"SECRET-prior-out-scalar\"]",
                    "change": {
                        "actions": ["no-op"],
                        "before": {},
                        "after": {},
                        "before_sensitive": {},
                        "after_sensitive": {}
                    }
                },
                {
                    "address": "terraform_data.imported",
                    "change": {
                        "actions": ["no-op"],
                        "before": {},
                        "after": {},
                        "before_sensitive": {},
                        "after_sensitive": {},
                        "importing": { "id": "SECRET-prior-out-scalar" }
                    }
                }
            ]
        }),
    );
    let summary = read_plan_json(&prior_outputs).unwrap();
    assert_no_secret_in_any_form(
        "prior_state.values.outputs",
        &summary,
        &[
            "SECRET-prior-out-scalar",
            "SECRET-prior-out-mapkey",
            "SECRET-prior-out-nested",
            "SECRET-prior-out-item",
        ],
    );
    assert!(summary.render_text().contains("\"visible-prior-out\""));

    // (b) prior_state.values.root_module and nested child_modules[*].resources[*]
    // (covers refreshed data sources such as data.aws_secretsmanager_secret_version that never
    // appear in resource_changes).
    let prior_modules = unmarked_sink_plan(
        "SECRET-refreshed-data-val",
        "SECRET-refreshed-data-key",
        json!({
            "prior_state": {
                "format_version": "1.0",
                "values": {
                    "root_module": {
                        "resources": [
                            {
                                "address": "data.aws_secretsmanager_secret_version.db",
                                "mode": "data",
                                "type": "aws_secretsmanager_secret_version",
                                "name": "db",
                                "values": {
                                    "arn": "arn:aws:secretsmanager:eu-west-1:123:secret:db",
                                    "secret_string": "SECRET-refreshed-data-val"
                                },
                                "sensitive_values": {
                                    "secret_string": true
                                }
                            }
                        ],
                        "child_modules": [
                            {
                                "address": "module.outer",
                                "child_modules": [
                                    {
                                        "address": "module.outer.module.inner",
                                        "resources": [
                                            {
                                                "address": "module.outer.module.inner.data.vault_generic_secret.kv",
                                                "mode": "data",
                                                "type": "vault_generic_secret",
                                                "name": "kv",
                                                "values": {
                                                    "data": { "SECRET-refreshed-data-key": "v1" }
                                                },
                                                "sensitive_values": {
                                                    "data": true
                                                }
                                            }
                                        ]
                                    }
                                ]
                            }
                        ]
                    }
                }
            }
        }),
    );
    let summary = read_plan_json(&prior_modules).unwrap();
    assert_no_secret_in_any_form(
        "prior_state.values.root_module + child_modules",
        &summary,
        &["SECRET-refreshed-data-val", "SECRET-refreshed-data-key"],
    );

    // (c) planned_values.outputs: whole-output sensitive + nested sensitivity structure.
    let planned_outputs = unmarked_sink_plan(
        "SECRET-planned-out-scalar",
        "SECRET-planned-out-mapkey",
        json!({
            "planned_values": {
                "outputs": {
                    "api_key": {
                        "sensitive": true,
                        "value": "SECRET-planned-out-scalar"
                    },
                    "headers": {
                        "sensitive": true,
                        "value": { "SECRET-planned-out-mapkey": "v1" }
                    },
                    "bundle": {
                        "sensitive": { "secret": true },
                        "value": { "secret": "SECRET-planned-out-scalar", "env": "prod" }
                    }
                },
                "root_module": {}
            }
        }),
    );
    let summary = read_plan_json(&planned_outputs).unwrap();
    assert_no_secret_in_any_form(
        "planned_values.outputs",
        &summary,
        &["SECRET-planned-out-scalar", "SECRET-planned-out-mapkey"],
    );

    // (d) planned_values.root_module and nested child_modules[*].resources[*] (including a
    // whole-resource `sensitive_values: true` whose own schema field names must not hide
    // unrelated resources).
    let planned_modules = unmarked_sink_plan(
        "SECRET-planned-mod-val",
        "SECRET-planned-mod-key",
        json!({
            "planned_values": {
                "root_module": {
                    "resources": [
                        {
                            "address": "ephemeral.token.whole",
                            "values": {
                                "input": "SECRET-planned-mod-val",
                                "copied_map": { "SECRET-planned-mod-key": "v1" }
                            },
                            "sensitive_values": true
                        }
                    ],
                    "child_modules": [
                        {
                            "address": "module.net",
                            "child_modules": [
                                {
                                    "address": "module.net.module.leaf",
                                    "resources": [
                                        {
                                            "address": "module.net.module.leaf.terraform_data.s",
                                            "values": {
                                                "token": "SECRET-planned-mod-val"
                                            },
                                            "sensitive_values": { "token": true }
                                        }
                                    ]
                                }
                            ]
                        }
                    ]
                }
            }
        }),
    );
    let summary = read_plan_json(&planned_modules).unwrap();
    assert_no_secret_in_any_form(
        "planned_values.root_module + child_modules",
        &summary,
        &["SECRET-planned-mod-val", "SECRET-planned-mod-key"],
    );
    // `ephemeral.token.whole` had top-level attributes `input` and `copied_map` under
    // `sensitive_values: true`; `terraform_data.unmarked_attr` has those exact top-level
    // attribute names, and its own attribute names must stay visible rather than matching
    // as a copied object key-set.
    assert!(
        summary
            .render_text()
            .contains("input: \"postgres://svc:(sensitive)@db.internal\""),
        "{}",
        summary.render_text()
    );

    // (e) resource_drift[*].change: before/before_sensitive and after/after_sensitive.
    let drifted = unmarked_sink_plan(
        "SECRET-drift-before-val",
        "SECRET-drift-after-key",
        json!({
            "resource_drift": [
                {
                    "address": "terraform_data.drifted_secret",
                    "mode": "managed",
                    "type": "terraform_data",
                    "name": "drifted_secret",
                    "change": {
                        "actions": ["update"],
                        "before": {
                            "token": "SECRET-drift-before-val",
                            "headers": { "SECRET-drift-after-key": "old" }
                        },
                        "after": {
                            "token": "SECRET-drift-after-val",
                            "headers": { "SECRET-drift-after-key": "new" }
                        },
                        "before_sensitive": { "token": true, "headers": {} },
                        "after_sensitive": { "token": false, "headers": true }
                    }
                }
            ]
        }),
    );
    let summary = read_plan_json(&drifted).unwrap();
    assert_no_secret_in_any_form(
        "resource_drift",
        &summary,
        &[
            "SECRET-drift-before-val",
            "SECRET-drift-after-val",
            "SECRET-drift-after-key",
        ],
    );
}

#[tokio::test]
async fn live_engines_hide_refreshed_data_and_state_output_secrets_in_unmarked_sinks() {
    const LIVE_SECRETS: &[&str] = &[
        "SECRET-live-data-attr",
        "SECRET-live-data-mapkey",
        "SECRET-live-data-each",
        "SECRET-live-data-import",
        "SECRET-live-prior-out",
        "SECRET-live-planned-out",
        "9182736450",
    ];

    for (engine, slug, var) in ENGINES {
        let Some(bin) = engine_binary(var, engine) else {
            continue;
        };
        let tmp = tempfile::tempdir().unwrap();
        let upstream = tmp.path().join("upstream");
        let work = tmp.path().join("work");
        fs::create_dir_all(&upstream).unwrap();
        fs::create_dir_all(&work).unwrap();

        // An empty upstream state file so `data.terraform_remote_state` reads during refresh
        // and falls back to its `defaults` (where sensitivity is recorded ONLY in
        // `prior_state.values.(root_module|child_modules[*]).resources[*].sensitive_values`,
        // never in `resource_changes`, while `.outputs.*` returns unmarked copies!).
        write_files(
            &upstream,
            &[("main.tf", "resource \"terraform_data\" \"anchor\" {}\n")],
        );
        run(&bin, &upstream, &["init", "-input=false", "-no-color"]);
        run(
            &bin,
            &upstream,
            &["apply", "-auto-approve", "-input=false", "-no-color"],
        );

        let child_tf = r#"
data "terraform_remote_state" "nested" {
  backend = "local"
  config  = { path = "${path.root}/../upstream/terraform.tfstate" }
  defaults = {
    attr_secret   = sensitive("SECRET-live-data-attr")
    map_secret    = sensitive({ "SECRET-live-data-mapkey" = "v1" })
    number_secret = sensitive(9182736450)
  }
}
output "plain_attr" {
  value = data.terraform_remote_state.nested.outputs.attr_secret
}
output "plain_map" {
  value = data.terraform_remote_state.nested.outputs.map_secret
}
output "plain_number" {
  value = data.terraform_remote_state.nested.outputs.number_secret
}
"#;

        let before_tf = r#"
data "terraform_remote_state" "root_src" {
  backend = "local"
  config  = { path = "../upstream/terraform.tfstate" }
  defaults = {
    each_secret   = sensitive("SECRET-live-data-each")
    import_secret = sensitive("SECRET-live-data-import")
  }
}
module "child" {
  source = "./child"
}
resource "terraform_data" "was_each" {
  for_each = toset([data.terraform_remote_state.root_src.outputs.each_secret])
  input    = "kept"
}
output "prior_secret_out" {
  value     = sensitive("SECRET-live-prior-out")
  sensitive = true
}
"#;

        let after_tf = r#"
data "terraform_remote_state" "root_src" {
  backend = "local"
  config  = { path = "../upstream/terraform.tfstate" }
  defaults = {
    each_secret   = sensitive("SECRET-live-data-each")
    import_secret = sensitive("SECRET-live-data-import")
  }
}
module "child" {
  source = "./child"
}
resource "terraform_data" "sink_attr" {
  input = {
    dsn    = "postgres://app:${module.child.plain_attr}@db"
    num    = module.child.plain_number
    prior  = "hdr:SECRET-live-prior-out"
    plan   = "hdr:SECRET-live-planned-out"
  }
}
resource "terraform_data" "sink_map" {
  input = module.child.plain_map
}
resource "terraform_data" "each" {
  for_each = toset([data.terraform_remote_state.root_src.outputs.each_secret])
  input    = "kept"
}
moved {
  from = terraform_data.was_each
  to   = terraform_data.each
}
import {
  to = terraform_data.imported
  id = "SECRET-live-data-import"
}
resource "terraform_data" "imported" {}
output "prior_secret_out" {
  value     = sensitive("SECRET-live-prior-out")
  sensitive = true
}
output "planned_secret_out" {
  value     = sensitive("SECRET-live-planned-out")
  sensitive = true
}
"#;

        write_files(
            &work,
            &[("main.tf", before_tf), ("child/main.tf", child_tf)],
        );
        run(&bin, &work, &["init", "-input=false", "-no-color"]);
        run(
            &bin,
            &work,
            &["apply", "-auto-approve", "-input=false", "-no-color"],
        );

        write_files(&work, &[("main.tf", after_tf), ("child/main.tf", child_tf)]);
        let plan_json = IacWorkspaceDriver::new(engine, &bin, &work)
            .unwrap()
            .plan_json()
            .await
            .unwrap()
            .plan_json;

        // Confirm the engine genuinely omitted the refreshed data sources from `resource_changes`.
        let parsed: Value = serde_json::from_str(&plan_json).unwrap();
        let rc_addrs: Vec<&str> = parsed["resource_changes"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|rc| rc["address"].as_str())
            .collect();
        assert!(
            rc_addrs
                .iter()
                .all(|a| !a.contains("terraform_remote_state")),
            "{slug}: expected refreshed data sources outside resource_changes, got {rc_addrs:?}"
        );

        let summary = read_plan_json(&plan_json).unwrap();
        assert_no_secret_in_any_form(&format!("live.{slug}"), &summary, LIVE_SECRETS);

        // Also verify when `output_changes` is stripped from the real engine plan so that
        // `prior_secret_out` and `planned_secret_out` are marked ONLY in
        // `prior_state.values.outputs` and `planned_values.outputs`.
        let mut without_output_changes = parsed;
        without_output_changes
            .as_object_mut()
            .unwrap()
            .remove("output_changes");
        let summary_no_oc = read_plan_json(&without_output_changes.to_string()).unwrap();
        assert_no_secret_in_any_form(
            &format!("live.{slug}.without_output_changes"),
            &summary_no_oc,
            LIVE_SECRETS,
        );
    }
}

#[test]
fn resource_over_twenty_changed_attributes_truncates_at_twenty_with_utf8_and_redaction() {
    let mut before = serde_json::Map::new();
    let mut after = serde_json::Map::new();
    for i in 0..25 {
        let key = format!("attr_{i:02}");
        before.insert(key.clone(), json!(format!("café-🚀-old-{i:02}")));
        let val = if i == 3 || i == 23 {
            format!("日本語-SECRET-attr-{i:02}-val")
        } else {
            format!("naïve-🦀-new-{i:02}")
        };
        after.insert(key, json!(val));
    }
    let raw = json!({
        "format_version": "1.2",
        "terraform_version": "1.13.11",
        "planned_values": { "root_module": {} },
        "resource_changes": [
            {
                "address": "terraform_data.secret_src",
                "change": {
                    "actions": ["update"],
                    "before": { "s1": "SECRET-attr-03-val", "s2": "SECRET-attr-23-val" },
                    "after": { "s1": "SECRET-attr-03-val", "s2": "SECRET-attr-23-val" },
                    "before_sensitive": { "s1": true, "s2": true },
                    "after_sensitive": { "s1": true, "s2": true }
                }
            },
            {
                "address": "terraform_data.many_attrs",
                "change": {
                    "actions": ["update"],
                    "before": before,
                    "after": after,
                    "before_sensitive": {},
                    "after_sensitive": {}
                }
            }
        ]
    })
    .to_string();

    let summary = read_plan_json(&raw).unwrap();
    assert_eq!(summary.resources[1].attributes.len(), 25);
    assert_no_secret_in_any_form(
        "many_attrs",
        &summary,
        &["SECRET-attr-03-val", "SECRET-attr-23-val"],
    );

    for (form, out) in [
        ("text", summary.render_text()),
        ("markdown", summary.render_markdown()),
    ] {
        for shown_idx in 0..20 {
            let needle = format!("        attr_{shown_idx:02}: ");
            assert!(out.contains(&needle), "{form}: missing {needle} in:\n{out}");
        }
        for omitted_idx in 20..25 {
            let needle = format!("attr_{omitted_idx:02}:");
            assert!(
                !out.contains(&needle),
                "{form}: should omit {needle} in:\n{out}"
            );
        }
        assert!(
            out.contains("        attr_03: \"café-🚀-old-03\" -> \"日本語-(sensitive)\"\n"),
            "{form}: UTF-8 + redaction line mismatch:\n{out}"
        );
        assert!(
            out.contains("        … and 5 more attributes\n"),
            "{form}: missing omitted-count notice:\n{out}"
        );
    }
}

#[test]
fn huge_markdown_plan_truncates_cleanly_under_github_limit_without_splitting_sensitive_marker() {
    // First probe the exact header/resource prefix width so we can position a `(sensitive)`
    // marker right across the 60,000-char body cutoff, surrounded by multi-byte UTF-8.
    let make_plan = |pad_chars: usize| {
        let mut resources = Vec::new();
        resources.push(json!({
            "address": "terraform_data.secret_def",
            "change": {
                "actions": ["create"],
                "before": null,
                "after": { "secret": "SECRET-boundary-token-9999" },
                "before_sensitive": false,
                "after_sensitive": { "secret": true },
                "after_unknown": {}
            }
        }));
        // Each filler resource adds ~100+ chars with multi-byte UTF-8 (`🦀`, `é`, `日`).
        for i in 0..750 {
            let val = if i == 680 {
                let prefix = "é".repeat(pad_chars);
                format!("{prefix}SECRET-boundary-token-9999🦀")
            } else {
                format!("日本語-🦀-filler-resource-{i:04}-value-padding-xxxx")
            };
            resources.push(json!({
                "address": format!("terraform_data.item_{i:04}"),
                "change": {
                    "actions": ["create"],
                    "before": null,
                    "after": { "input": val },
                    "before_sensitive": false,
                    "after_sensitive": {},
                    "after_unknown": {}
                }
            }));
        }
        json!({
            "format_version": "1.2",
            "terraform_version": "1.13.11",
            "planned_values": { "root_module": {} },
            "resource_changes": resources,
        })
        .to_string()
    };

    // Calibrate `pad_chars` on `item_0680` (or whichever resource lands around char 60,000)
    // by finding the exact `(sensitive)` offset in `render_text` and aligning a `(sensitive)`
    // marker so char 60,000 of the body falls strictly inside `(sensitive)`.
    let probe_summary = read_plan_json(&make_plan(1)).unwrap();
    let full_text = probe_summary.render_text();
    assert!(
        full_text.chars().count() > 65_536,
        "probe plan must exceed GitHub's 65,536-char limit"
    );

    // Also build a targeted boundary plan where resource 0..k bring the body right up to
    // ~59,960 chars, and the next resource's redacted `(sensitive)` straddles char 60,000.
    let mut boundary_resources = vec![json!({
        "address": "terraform_data.s0",
        "change": {
            "actions": ["create"],
            "before": null,
            "after": { "secret": "SECRET-straddle-marker" },
            "before_sensitive": false,
            "after_sensitive": { "secret": true },
            "after_unknown": {}
        }
    })];
    for i in 0..750 {
        boundary_resources.push(json!({
            "address": format!("terraform_data.r_{i:04}"),
            "change": {
                "actions": ["create"],
                "before": null,
                "after": { "v": format!("🦀é日-{i:04}-{}", "a".repeat(35)) },
                "before_sensitive": false,
                "after_sensitive": {},
                "after_unknown": {}
            }
        }));
    }
    let base_plan = json!({
        "format_version": "1.2",
        "terraform_version": "1.13.11",
        "planned_values": { "root_module": {} },
        "resource_changes": boundary_resources,
    });
    let base_summary = read_plan_json(&base_plan.to_string()).unwrap();
    // `render_text` is `body + "\n" + totals_line + "\n"`. Find the resource line that crosses
    // char 60,000 of `body`.
    let base_text = base_summary.render_text();
    let totals_suffix_len = base_summary.totals_line().chars().count() + 2;
    let base_body: String = base_text
        .chars()
        .take(base_text.chars().count() - totals_suffix_len)
        .collect();
    assert!(base_body.chars().count() > 60_500);

    // Walk lines to find the exact resource index whose attribute crosses char 60,000, and
    // replace that resource's value so `"<pad>(sensitive)🦀"` straddles char 60,000 at "(sens|itive)".
    let mut seen_chars = 0usize;
    let mut crossing_res_idx = None;
    let mut res_start_chars = 0usize;
    for line in base_body.lines() {
        let line_chars = line.chars().count() + 1; // + '\n'
        if let Some(rest) = line.trim_start().strip_prefix("+ terraform_data.r_") {
            let idx: usize = rest[..4].parse().unwrap();
            res_start_chars = seen_chars;
            crossing_res_idx = Some(idx);
        }
        if seen_chars < 60_000 && seen_chars + line_chars >= 60_000 {
            break;
        }
        seen_chars += line_chars;
    }
    let mut target_idx = crossing_res_idx.expect("a resource crosses 60,000 chars");
    // Measure exact char offset up to `(sensitive)` on `r_{target_idx}`; if its header line
    // already crossed 59,995, step back one resource so `v:` starts well before 59,995.
    let marker_char_pos = loop {
        let mut probe = base_plan.clone();
        probe["resource_changes"][target_idx + 1]["change"]["after"]["v"] =
            json!("MARKERSECRET-straddle-markerEND");
        let check_body = {
            let s = read_plan_json(&probe.to_string()).unwrap();
            let t = s.render_text();
            let n = t.chars().count() - (s.totals_line().chars().count() + 2);
            t.chars().take(n).collect::<String>()
        };
        let marker_byte_pos = check_body.find("MARKER(sensitive)END").unwrap();
        let pos = check_body[..marker_byte_pos].chars().count() + "MARKER".chars().count();
        if pos <= 59_995 {
            break pos;
        }
        assert!(target_idx > 0, "res_start_chars={res_start_chars}");
        target_idx -= 1;
    };
    let mut straddle_plan = base_plan.clone();
    // Pad with multi-byte `'é'` chars so `(sensitive)` starts at char 59_995 (`(sens` | `itive)`),
    // spreading across preceding resources (<= 25 chars each) so every value stays <= 80 chars.
    let mut rem = 59_995 - marker_char_pos;
    let local_pad = rem.min(50);
    rem -= local_pad;
    let mut k = target_idx;
    while rem > 0 {
        let chunk = rem.min(25);
        rem -= chunk;
        let prev = straddle_plan["resource_changes"][k]["change"]["after"]["v"]
            .as_str()
            .unwrap()
            .to_string();
        straddle_plan["resource_changes"][k]["change"]["after"]["v"] =
            json!(format!("{prev}{}", "é".repeat(chunk)));
        k -= 1;
    }
    let prefix = "é".repeat(local_pad);
    straddle_plan["resource_changes"][target_idx + 1]["change"]["after"]["v"] =
        json!(format!("{prefix}MARKERSECRET-straddle-markerEND"));

    let summary = read_plan_json(&straddle_plan.to_string()).unwrap();
    // Confirm `(sensitive)` genuinely straddles char 60,000 in the un-truncated body!
    let un_truncated_text = summary.render_text();
    let window_at_60k: String = un_truncated_text.chars().skip(59_995).take(11).collect();
    assert_eq!(window_at_60k, "(sensitive)");

    assert_no_secret_in_any_form("straddle_60k", &summary, &["SECRET-straddle-marker"]);

    let md = summary.render_markdown();
    assert!(
        md.chars().count() < 65_536,
        "markdown length {} exceeds GitHub's 65,536-char limit",
        md.chars().count()
    );
    assert!(
        md.starts_with(&format!("**{}**\n\n```text\n", summary.totals_line())),
        "missing markdown header/opening fence"
    );
    assert!(
        md.ends_with("\n… plan cut short; run `makefast plan` to see all of it\n```\n"),
        "missing closing truncation notice or closing fence:\n{}",
        &md[md.len().saturating_sub(200)..]
    );
    // The `(sensitive)` marker at 59,995..60,006 must NEVER be torn in half at the cut boundary.
    assert!(
        !md.contains("MARKER(sens\n"),
        "truncation split a `(sensitive)` marker in half:\n{}",
        &md[md.len().saturating_sub(200)..]
    );
}
