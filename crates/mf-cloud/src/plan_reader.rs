//! Plan reader: turns the JSON plan from `tofu show -json` / `terraform show -json`
//! (`product-plan.md §5`) into a per-resource summary, rendered as terminal text or as
//! GitHub Markdown.
//!
//! Sensitive values are never rendered; the summary only says an attribute changed.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::CloudError;

/// Longest string value rendered before it is shortened with `…`.
const MAX_RENDERED_VALUE_CHARS: usize = 60;
/// Attribute lines shown per resource before the rest are summarised.
const MAX_ATTRIBUTES_PER_RESOURCE: usize = 20;
/// Widest address column; longer addresses push their action word to the right.
const MAX_ADDRESS_COLUMN: usize = 60;
/// GitHub rejects comments over 65,536 characters; the plan body is cut well below that.
const MAX_MARKDOWN_BODY_CHARS: usize = 60_000;

/// What the engine will do to one resource or output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChangeAction {
    Create,
    Update,
    Replace,
    Delete,
    Read,
    /// Address changed through a `moved` block, with no other change.
    Move,
    /// Removed from state without being destroyed (`removed` block, `destroy = false`).
    Forget,
}

impl ChangeAction {
    fn symbol(self) -> &'static str {
        match self {
            Self::Create => "+",
            Self::Update => "~",
            Self::Replace => "-/+",
            Self::Delete => "-",
            Self::Read => "<=",
            Self::Move => "->",
            Self::Forget => ".",
        }
    }

    fn word(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Update => "update in place",
            Self::Replace => "replace",
            Self::Delete => "delete",
            Self::Read => "read",
            Self::Move => "move",
            Self::Forget => "forget (stays in the cloud)",
        }
    }
}

/// One attribute that differs between the current state and the plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttributeChange {
    /// Attribute path, e.g. `tags.Name` or `ingress[0].port`.
    pub path: String,
    /// Rendered value before; `(sensitive)` when the value is sensitive.
    pub before: String,
    /// Rendered value after; `(sensitive)` or `(known after apply)` when not shown.
    pub after: String,
    pub forces_replacement: bool,
}

/// One resource the plan touches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceChange {
    pub address: String,
    pub action: ChangeAction,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_address: Option<String>,
    /// Why the engine chose this action, in plain words, when it says.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Changed attributes; filled for updates and replacements only.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attributes: Vec<AttributeChange>,
}

/// One root module output the plan changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputChange {
    pub name: String,
    pub action: ChangeAction,
}

/// Number of resources per action.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanCounts {
    pub create: usize,
    pub update: usize,
    pub replace: usize,
    pub delete: usize,
    pub read: usize,
    pub moved: usize,
    pub forget: usize,
}

/// Per-resource summary of a plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanSummary {
    /// Engine version that produced the plan (`terraform_version` in the JSON; OpenTofu
    /// writes its own version there too).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub engine_version: Option<String>,
    pub counts: PlanCounts,
    pub resources: Vec<ResourceChange>,
    pub outputs: Vec<OutputChange>,
}

/// Reads the output of `show -json <planfile>`.
pub fn read_plan_json(raw: &str) -> Result<PlanSummary, CloudError> {
    let plan: Value = serde_json::from_str(raw).map_err(|e| CloudError::PlanJson {
        reason: e.to_string(),
    })?;
    let obj = plan
        .as_object()
        .ok_or_else(|| not_a_plan("top level is not an object"))?;
    if !obj.contains_key("format_version")
        || !(obj.contains_key("planned_values") || obj.contains_key("resource_changes"))
    {
        return Err(not_a_plan(
            "expected the output of `show -json <planfile>` (format_version and planned_values)",
        ));
    }

    let mut resources = Vec::new();
    let mut counts = PlanCounts::default();
    for rc in obj
        .get("resource_changes")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
    {
        let address = rc
            .get("address")
            .and_then(Value::as_str)
            .ok_or_else(|| not_a_plan("resource change without an address"))?
            .to_string();
        let change = rc
            .get("change")
            .ok_or_else(|| not_a_plan(&format!("`{address}` has no change")))?;
        let previous_address = rc
            .get("previous_address")
            .and_then(Value::as_str)
            .map(str::to_string);
        let Some(action) = classify_actions(change, previous_address.is_some(), &address)? else {
            continue;
        };
        match action {
            ChangeAction::Create => counts.create += 1,
            ChangeAction::Update => counts.update += 1,
            ChangeAction::Replace => counts.replace += 1,
            ChangeAction::Delete => counts.delete += 1,
            ChangeAction::Read => counts.read += 1,
            ChangeAction::Move => counts.moved += 1,
            ChangeAction::Forget => counts.forget += 1,
        }
        let attributes = if matches!(action, ChangeAction::Update | ChangeAction::Replace) {
            changed_attributes(change)
        } else {
            Vec::new()
        };
        let reason = rc
            .get("action_reason")
            .and_then(Value::as_str)
            .and_then(describe_reason);
        resources.push(ResourceChange {
            address,
            action,
            previous_address,
            reason,
            attributes,
        });
    }

    let mut outputs = Vec::new();
    if let Some(map) = obj.get("output_changes").and_then(Value::as_object) {
        for (name, change) in map {
            if let Some(action) = classify_actions(change, false, name)? {
                outputs.push(OutputChange {
                    name: name.clone(),
                    action,
                });
            }
        }
    }

    Ok(PlanSummary {
        engine_version: obj
            .get("terraform_version")
            .and_then(Value::as_str)
            .map(str::to_string),
        counts,
        resources,
        outputs,
    })
}

fn not_a_plan(reason: &str) -> CloudError {
    CloudError::PlanJson {
        reason: reason.to_string(),
    }
}

/// Maps the engine's `actions` list to one action; `None` for a no-op that is not a move.
fn classify_actions(
    change: &Value,
    moved: bool,
    address: &str,
) -> Result<Option<ChangeAction>, CloudError> {
    let actions: Vec<&str> = change
        .get("actions")
        .and_then(Value::as_array)
        .ok_or_else(|| not_a_plan(&format!("`{address}` has no actions")))?
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let action = match actions.as_slice() {
        ["create"] => ChangeAction::Create,
        ["update"] => ChangeAction::Update,
        ["delete"] => ChangeAction::Delete,
        ["delete", "create"] | ["create", "delete"] => ChangeAction::Replace,
        ["read"] => ChangeAction::Read,
        ["forget"] => ChangeAction::Forget,
        ["no-op"] if moved => ChangeAction::Move,
        ["no-op"] => return Ok(None),
        other => {
            return Err(not_a_plan(&format!(
                "`{address}` has unknown actions {other:?}"
            )))
        }
    };
    Ok(Some(action))
}

fn describe_reason(reason: &str) -> Option<String> {
    let text = match reason {
        // The attributes marked "forces replacement" already say why.
        "replace_because_cannot_update" => return None,
        "replace_because_tainted" => "tainted",
        "replace_by_request" => "replacement requested",
        "replace_by_triggers" => "replace_triggered_by",
        "delete_because_no_resource_config" => "no longer in configuration",
        "delete_because_no_module" => "its module is no longer in configuration",
        "delete_because_wrong_repetition"
        | "delete_because_count_index"
        | "delete_because_each_key" => "no longer in count or for_each",
        "delete_because_no_move_target" => "moved to an address that does not exist",
        "read_because_config_unknown" => "configuration depends on values known after apply",
        "read_because_dependency_pending" => "depends on a pending change",
        other => other,
    };
    Some(text.to_string())
}

/// A flattened attribute value.
#[derive(Debug, Clone)]
struct Leaf {
    raw: Value,
    unknown: bool,
    sensitive: bool,
}

impl Leaf {
    fn render(&self) -> String {
        if self.sensitive {
            "(sensitive)".to_string()
        } else if self.unknown {
            "(known after apply)".to_string()
        } else {
            render_value(&self.raw)
        }
    }
}

fn changed_attributes(change: &Value) -> Vec<AttributeChange> {
    let mut before = BTreeMap::new();
    flatten(
        change.get("before"),
        None,
        change.get("before_sensitive"),
        String::new(),
        &mut before,
    );
    let mut after = BTreeMap::new();
    flatten(
        change.get("after"),
        change.get("after_unknown"),
        change.get("after_sensitive"),
        String::new(),
        &mut after,
    );
    let replace_paths: Vec<String> = change
        .get("replace_paths")
        .and_then(Value::as_array)
        .map(|paths| paths.iter().filter_map(render_path).collect())
        .unwrap_or_default();

    let null = Leaf {
        raw: Value::Null,
        unknown: false,
        sensitive: false,
    };
    let paths: BTreeSet<&String> = before.keys().chain(after.keys()).collect();
    let mut out = Vec::new();
    for path in paths {
        let b = before.get(path).unwrap_or(&null);
        let a = after.get(path).unwrap_or(&null);
        let changed = a.unknown || b.raw != a.raw || b.sensitive != a.sensitive;
        if !changed {
            continue;
        }
        let forces_replacement = replace_paths.iter().any(|rp| {
            path == rp || path.starts_with(&format!("{rp}.")) || path.starts_with(&format!("{rp}["))
        });
        out.push(AttributeChange {
            path: path.clone(),
            before: b.render(),
            after: a.render(),
            forces_replacement,
        });
    }
    out
}

/// Flattens nested objects and lists into `path -> leaf`, stopping at values that are
/// wholly sensitive or wholly unknown.
fn flatten(
    value: Option<&Value>,
    unknown: Option<&Value>,
    sensitive: Option<&Value>,
    path: String,
    out: &mut BTreeMap<String, Leaf>,
) {
    let is_sensitive = sensitive == Some(&Value::Bool(true));
    let is_unknown = unknown == Some(&Value::Bool(true));
    let leaf = |out: &mut BTreeMap<String, Leaf>, path: String| {
        out.insert(
            path,
            Leaf {
                raw: value.cloned().unwrap_or(Value::Null),
                unknown: is_unknown,
                sensitive: is_sensitive,
            },
        );
    };
    if is_sensitive || is_unknown {
        leaf(out, path);
        return;
    }

    let object_keys = |v: Option<&Value>| -> Vec<String> {
        v.and_then(Value::as_object)
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default()
    };
    let array_len = |v: Option<&Value>| v.and_then(Value::as_array).map_or(0, Vec::len);

    let is_object = matches!(value, Some(Value::Object(_)))
        || (value.is_none_or(Value::is_null) && matches!(unknown, Some(Value::Object(_))));
    let is_array = matches!(value, Some(Value::Array(_)))
        || (value.is_none_or(Value::is_null) && matches!(unknown, Some(Value::Array(_))));

    if is_object {
        let keys: BTreeSet<String> = object_keys(value)
            .into_iter()
            .chain(object_keys(unknown))
            .collect();
        if keys.is_empty() {
            leaf(out, path);
            return;
        }
        for key in keys {
            flatten(
                value.and_then(|v| v.get(&key)),
                unknown.and_then(|v| v.get(&key)),
                sensitive.and_then(|v| v.get(&key)),
                join_key(&path, &key),
                out,
            );
        }
    } else if is_array {
        let len = array_len(value).max(array_len(unknown));
        if len == 0 {
            leaf(out, path);
            return;
        }
        for i in 0..len {
            flatten(
                value.and_then(|v| v.get(i)),
                unknown.and_then(|v| v.get(i)),
                sensitive.and_then(|v| v.get(i)),
                format!("{path}[{i}]"),
                out,
            );
        }
    } else {
        leaf(out, path);
    }
}

fn join_key(path: &str, key: &str) -> String {
    let plain = !key.is_empty()
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    match (path.is_empty(), plain) {
        (true, true) => key.to_string(),
        (false, true) => format!("{path}.{key}"),
        (_, false) => format!("{path}[{}]", Value::String(key.to_string())),
    }
}

/// Renders a `replace_paths` entry (`["tags", "Name"]`, `["ingress", 0]`) as an attribute path.
fn render_path(steps: &Value) -> Option<String> {
    let mut path = String::new();
    for step in steps.as_array()? {
        match step {
            Value::String(key) => path = join_key(&path, key),
            Value::Number(n) => path = format!("{path}[{n}]"),
            _ => return None,
        }
    }
    Some(path)
}

fn render_value(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::String(s) => {
            let shortened: String = if s.chars().count() > MAX_RENDERED_VALUE_CHARS {
                let head: String = s.chars().take(MAX_RENDERED_VALUE_CHARS).collect();
                format!("{head}…")
            } else {
                s.clone()
            };
            Value::String(shortened).to_string()
        }
        Value::Object(m) if m.is_empty() => "{}".to_string(),
        Value::Array(a) if a.is_empty() => "[]".to_string(),
        other => other.to_string(),
    }
}

impl PlanSummary {
    /// True when any resource or output changes.
    pub fn has_changes(&self) -> bool {
        !self.resources.is_empty() || !self.outputs.is_empty()
    }

    /// One line per resource (with changed attributes under updates and replacements),
    /// then output changes, then the totals line.
    pub fn render_text(&self) -> String {
        let mut out = self.render_body();
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&self.totals_line());
        out.push('\n');
        out
    }

    /// The totals line followed by the per-resource body in a fenced block.
    pub fn render_markdown(&self) -> String {
        let mut body = self.render_body();
        if body.chars().count() > MAX_MARKDOWN_BODY_CHARS {
            body = body.chars().take(MAX_MARKDOWN_BODY_CHARS).collect();
            body.push_str("\n… plan cut short; run `makefast plan` to see all of it\n");
        }
        let mut out = format!("**{}**\n", self.totals_line());
        if !body.is_empty() {
            let fence = "`".repeat(longest_backtick_run(&body).max(2) + 1);
            let _ = write!(out, "\n{fence}text\n{body}{fence}\n");
        }
        out
    }

    /// `Plan: 1 to create, 2 to update, …` or `No changes.`
    pub fn totals_line(&self) -> String {
        let c = &self.counts;
        let mut parts = vec![
            format!("{} to create", c.create),
            format!("{} to update", c.update),
            format!("{} to replace", c.replace),
            format!("{} to delete", c.delete),
        ];
        for (n, label) in [
            (c.read, "to read"),
            (c.moved, "to move"),
            (c.forget, "to forget"),
        ] {
            if n > 0 {
                parts.push(format!("{n} {label}"));
            }
        }
        if !self.outputs.is_empty() {
            parts.push(format!(
                "{} output{} to change",
                self.outputs.len(),
                if self.outputs.len() == 1 { "" } else { "s" }
            ));
        }
        if self.has_changes() {
            format!("Plan: {}.", parts.join(", "))
        } else {
            "No changes. The infrastructure matches the configuration.".to_string()
        }
    }

    fn render_body(&self) -> String {
        let mut out = String::new();
        let width = self
            .resources
            .iter()
            .map(|r| r.address.chars().count())
            .max()
            .unwrap_or(0)
            .min(MAX_ADDRESS_COLUMN);
        for r in &self.resources {
            let mut word = r.action.word().to_string();
            let mut notes = Vec::new();
            if let Some(prev) = &r.previous_address {
                notes.push(format!("moved from {prev}"));
            }
            if let Some(reason) = &r.reason {
                notes.push(reason.clone());
            }
            if !notes.is_empty() {
                let _ = write!(word, " ({})", notes.join("; "));
            }
            let _ = writeln!(
                out,
                "  {:>3} {:<width$}  {word}",
                r.action.symbol(),
                r.address
            );
            for a in r.attributes.iter().take(MAX_ATTRIBUTES_PER_RESOURCE) {
                let forces = if a.forces_replacement {
                    "  (forces replacement)"
                } else {
                    ""
                };
                let _ = writeln!(
                    out,
                    "        {}: {} -> {}{forces}",
                    a.path, a.before, a.after
                );
            }
            if r.attributes.len() > MAX_ATTRIBUTES_PER_RESOURCE {
                let _ = writeln!(
                    out,
                    "        … and {} more attributes",
                    r.attributes.len() - MAX_ATTRIBUTES_PER_RESOURCE
                );
            }
        }
        if !self.outputs.is_empty() {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str("  Outputs:\n");
            for o in &self.outputs {
                let _ = writeln!(out, "  {:>3} {}", o.action.symbol(), o.name);
            }
        }
        out
    }
}

fn longest_backtick_run(s: &str) -> usize {
    let mut best = 0;
    let mut run = 0;
    for c in s.chars() {
        if c == '`' {
            run += 1;
            best = best.max(run);
        } else {
            run = 0;
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn plan(resource_changes: Value) -> String {
        json!({
            "format_version": "1.2",
            "terraform_version": "1.13.11",
            "planned_values": {"root_module": {}},
            "resource_changes": resource_changes,
        })
        .to_string()
    }

    fn rc(address: &str, actions: &[&str], extra: Value) -> Value {
        let mut change = json!({"actions": actions, "before": null, "after": null});
        if let (Some(c), Some(e)) = (change.as_object_mut(), extra.as_object()) {
            for (k, v) in e {
                c.insert(k.clone(), v.clone());
            }
        }
        json!({"address": address, "change": change})
    }

    #[test]
    fn every_engine_action_list_maps_to_one_action_and_is_counted() {
        let mut moved = rc("terraform_data.new_name", &["no-op"], json!({}));
        moved["previous_address"] = json!("terraform_data.old_name");
        let raw = plan(json!([
            rc("a.create", &["create"], json!({})),
            rc("a.update", &["update"], json!({})),
            rc("a.replace_dc", &["delete", "create"], json!({})),
            rc("a.replace_cd", &["create", "delete"], json!({})),
            rc("a.delete", &["delete"], json!({})),
            rc("data.a.read", &["read"], json!({})),
            rc("a.forget", &["forget"], json!({})),
            rc("a.unchanged", &["no-op"], json!({})),
            moved,
        ]));
        let summary = read_plan_json(&raw).unwrap();
        let got: Vec<(&str, ChangeAction)> = summary
            .resources
            .iter()
            .map(|r| (r.address.as_str(), r.action))
            .collect();
        assert_eq!(
            got,
            vec![
                ("a.create", ChangeAction::Create),
                ("a.update", ChangeAction::Update),
                ("a.replace_dc", ChangeAction::Replace),
                ("a.replace_cd", ChangeAction::Replace),
                ("a.delete", ChangeAction::Delete),
                ("data.a.read", ChangeAction::Read),
                ("a.forget", ChangeAction::Forget),
                ("terraform_data.new_name", ChangeAction::Move),
            ]
        );
        assert_eq!(
            summary.counts,
            PlanCounts {
                create: 1,
                update: 1,
                replace: 2,
                delete: 1,
                read: 1,
                moved: 1,
                forget: 1,
            }
        );
        let text = summary.render_text();
        assert!(
            text.contains("moved from terraform_data.old_name"),
            "{text}"
        );
        assert!(!text.contains("a.unchanged"), "{text}");
    }

    #[test]
    fn update_lists_only_the_attributes_that_change() {
        let raw = plan(json!([rc(
            "aws_instance.web",
            &["update"],
            json!({
                "before": {"ami": "ami-1", "tags": {"Name": "web", "team": "a"}, "ports": [80]},
                "after": {"ami": "ami-1", "tags": {"Name": "web", "team": "b"}, "ports": [80, 443]},
                "after_unknown": {},
            })
        )]));
        let summary = read_plan_json(&raw).unwrap();
        let attrs: Vec<(&str, &str, &str)> = summary.resources[0]
            .attributes
            .iter()
            .map(|a| (a.path.as_str(), a.before.as_str(), a.after.as_str()))
            .collect();
        assert_eq!(
            attrs,
            vec![("ports[1]", "null", "443"), ("tags.team", "\"a\"", "\"b\"")]
        );
    }

    #[test]
    fn sensitive_values_are_never_rendered_but_their_change_is_shown() {
        let raw = plan(json!([rc(
            "aws_db_instance.main",
            &["update"],
            json!({
                "before": {"password": "old-secret-value", "conn": {"token": "tok-before"}},
                "after": {"password": "new-secret-value", "conn": {"token": "tok-after"}},
                "before_sensitive": {"password": true, "conn": true},
                "after_sensitive": {"password": true, "conn": true},
                "after_unknown": {},
            })
        )]));
        let summary = read_plan_json(&raw).unwrap();
        let text = summary.render_text();
        let md = summary.render_markdown();
        let json_out = serde_json::to_string(&summary).unwrap();
        for secret in [
            "old-secret-value",
            "new-secret-value",
            "tok-before",
            "tok-after",
        ] {
            assert!(!text.contains(secret), "{text}");
            assert!(!md.contains(secret), "{md}");
            assert!(!json_out.contains(secret), "{json_out}");
        }
        assert!(
            text.contains("password: (sensitive) -> (sensitive)"),
            "{text}"
        );
        assert!(text.contains("conn: (sensitive) -> (sensitive)"), "{text}");
    }

    #[test]
    fn values_unknown_until_apply_render_as_known_after_apply() {
        let raw = plan(json!([rc(
            "terraform_data.cfg",
            &["update"],
            json!({
                "before": {"input": "a", "output": "a"},
                "after": {"input": "b"},
                "after_unknown": {"output": true},
            })
        )]));
        let text = read_plan_json(&raw).unwrap().render_text();
        assert!(text.contains("input: \"a\" -> \"b\""), "{text}");
        assert!(
            text.contains("output: \"a\" -> (known after apply)"),
            "{text}"
        );
    }

    #[test]
    fn replace_marks_the_attributes_that_force_it() {
        let raw = plan(json!([{
            "address": "terraform_data.svc",
            "action_reason": "replace_because_cannot_update",
            "change": {
                "actions": ["delete", "create"],
                "before": {"triggers_replace": {"v": "1"}, "input": "x"},
                "after": {"triggers_replace": {"v": "2"}, "input": "y"},
                "after_unknown": {},
                "replace_paths": [["triggers_replace"]],
            }
        }]));
        let summary = read_plan_json(&raw).unwrap();
        let attrs = &summary.resources[0].attributes;
        assert_eq!(attrs.len(), 2);
        assert!(attrs
            .iter()
            .any(|a| a.path == "triggers_replace.v" && a.forces_replacement));
        assert!(attrs
            .iter()
            .any(|a| a.path == "input" && !a.forces_replacement));
    }

    #[test]
    fn json_that_is_not_a_plan_is_rejected() {
        assert!(read_plan_json("{not json").is_err());
        assert!(read_plan_json("[]").is_err());
        // `show -json` of a state, not a plan.
        assert!(read_plan_json(r#"{"format_version":"1.0","values":{}}"#).is_err());
        let unknown_action = plan(json!([rc("a.b", &["explode"], json!({}))]));
        assert!(read_plan_json(&unknown_action).is_err());
    }

    #[test]
    fn markdown_fence_outlasts_backticks_inside_values() {
        let raw = plan(json!([rc(
            "terraform_data.doc",
            &["update"],
            json!({"before": {"input": "a"}, "after": {"input": "```` x"}, "after_unknown": {}})
        )]));
        let md = read_plan_json(&raw).unwrap().render_markdown();
        assert!(md.contains("`````text\n"), "{md}");
    }
}
