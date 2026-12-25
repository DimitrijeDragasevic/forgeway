//! Plan reader: turns the JSON plan from `tofu show -json` / `terraform show -json` (the
//! engine interface of `product-plan.md §3.2`) into a per-resource summary, rendered as
//! terminal text or as GitHub Markdown.
//!
//! A value is never rendered when it is marked sensitive on either side of its change, at
//! its own path or at any parent path; the summary only says that it changed. Unmarked
//! copies of marked values are hidden as far as `Secrets` can find them. The JSON form of
//! the summary holds the same rendered strings, never the engine's raw values.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::sync::OnceLock;

use aho_corasick::AhoCorasick;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::CloudError;

/// Longest string value rendered in full; longer ones are shortened around their first
/// difference and carry their length.
const MAX_RENDERED_VALUE_CHARS: usize = 80;
/// Characters kept before the first difference when a long string is shortened.
const DIFF_CONTEXT_CHARS: usize = 20;
/// Attribute lines shown per resource before the rest are summarised.
const MAX_ATTRIBUTES_PER_RESOURCE: usize = 20;
/// Widest address column; longer addresses push their action word to the right.
const MAX_ADDRESS_COLUMN: usize = 60;
/// GitHub rejects comments over 65,536 characters; the plan body is cut well below that.
const MAX_MARKDOWN_BODY_CHARS: usize = 60_000;
/// Lists longer than this product of lengths are compared by position, not by content.
const MAX_LIST_DIFF_CELLS: usize = 1_000_000;

/// Copies of sensitive values are hidden only from this length up; shorter ones (`id`,
/// `on`, `80`) would hide unrelated values and names all over the plan.
const MIN_HIDDEN_COPY_CHARS: usize = 4;

const SENSITIVE: &str = "(sensitive)";
const KNOWN_AFTER_APPLY: &str = "(known after apply)";

/// What the engine will do to one resource or output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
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
    /// Brought under management by an `import` block, with no other change.
    Import,
    /// Replaced, but the old object is only removed from state (`lifecycle { destroy = false }`).
    ReplaceAndForget,
    /// An action list Forgeway does not know; the engine's own list is kept in
    /// [`ResourceChange::engine_actions`].
    Unrecognised,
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
            Self::Import => "<-",
            Self::ReplaceAndForget => "+/.",
            Self::Unrecognised => "?",
        }
    }

    /// What the action leaves in the cloud, when its word alone could mislead.
    fn note(self) -> Option<&'static str> {
        match self {
            Self::Forget => Some("removed from state, the object stays in the cloud"),
            Self::ReplaceAndForget => Some("the old object is removed from state, not destroyed"),
            _ => None,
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
            Self::Forget => "forget",
            Self::Import => "import",
            Self::ReplaceAndForget => "replace",
            Self::Unrecognised => "action not recognised by Forgeway",
        }
    }
}

/// One attribute that differs between the current state and the plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttributeChange {
    /// Attribute path, e.g. `tags.Name` or `ingress[0].port`. List indices are positions in
    /// the new list; a removed element is `ingress[old 1]`. A secret key prints as
    /// `[(sensitive)]`. `(all attributes sensitive)`, with no values, when the engine marks
    /// the whole resource sensitive.
    pub path: String,
    /// Rendered value before; `None` when there was none (a create, an added key or list
    /// element), `(sensitive)` when it is sensitive.
    pub before: Option<String>,
    /// Rendered value after; `None` when there will be none (a delete, a removed key or
    /// list element), `(sensitive)` or `(known after apply)` when it is not shown.
    pub after: Option<String>,
    pub forces_replacement: bool,
}

/// One resource the plan touches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceChange {
    pub address: String,
    pub action: ChangeAction,
    /// The engine's own action list, kept when [`ChangeAction::Unrecognised`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub engine_actions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_address: Option<String>,
    /// Key of a deposed object: one left over from a replacement that did not finish.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deposed: Option<String>,
    /// True when an `import` block brings this resource under management.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub importing: bool,
    /// The import ID, rendered: quoted, or `(sensitive)` when it is a secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub import_id: Option<String>,
    /// Why the engine chose this action, in plain words, when it says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Changed attributes. Creates list what they set, deletes what they remove; reads,
    /// moves, forgets and plain imports list none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attributes: Vec<AttributeChange>,
}

/// One root module output the plan changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputChange {
    pub name: String,
    pub action: ChangeAction,
}

/// Number of resources per action. A replacement that forgets the old object counts once
/// under `create` and once under `forget`, as the engines count it; an import that also
/// changes the resource counts under `import` and under its change.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanCounts {
    pub import: usize,
    pub create: usize,
    pub update: usize,
    pub replace: usize,
    pub delete: usize,
    pub read: usize,
    pub moved: usize,
    pub forget: usize,
    /// Resources whose action list Forgeway does not recognise.
    pub unrecognised: usize,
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

    let secrets = Secrets::collect(obj);
    let mut resources = Vec::new();
    let mut counts = PlanCounts::default();
    for rc in obj
        .get("resource_changes")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
    {
        if let Some(resource) = read_resource_change(rc, &secrets)? {
            counts.add(&resource);
            resources.push(resource);
        }
    }

    let mut outputs = Vec::new();
    if let Some(map) = obj.get("output_changes").and_then(Value::as_object) {
        for (name, change) in map {
            let actions = action_list(change, name)?;
            if let Some(action) = classify_actions(&actions, false, false) {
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

fn read_resource_change(
    rc: &Value,
    secrets: &Secrets,
) -> Result<Option<ResourceChange>, CloudError> {
    let address = rc
        .get("address")
        .and_then(Value::as_str)
        .map(|a| secrets.hide_address(a))
        .ok_or_else(|| not_a_plan("resource change without an address"))?;
    let change = rc
        .get("change")
        .ok_or_else(|| not_a_plan(&format!("`{address}` has no change")))?;
    let previous_address = rc
        .get("previous_address")
        .and_then(Value::as_str)
        .map(|a| secrets.hide_address(a));
    let importing = change.get("importing").is_some_and(|v| !v.is_null());
    let actions = action_list(change, &address)?;
    let Some(action) = classify_actions(&actions, previous_address.is_some(), importing) else {
        return Ok(None);
    };
    let attributes = match action {
        ChangeAction::Create
        | ChangeAction::Update
        | ChangeAction::Replace
        | ChangeAction::ReplaceAndForget
        | ChangeAction::Delete
        | ChangeAction::Unrecognised => changed_attributes(change, secrets),
        ChangeAction::Read | ChangeAction::Move | ChangeAction::Forget | ChangeAction::Import => {
            Vec::new()
        }
    };
    Ok(Some(ResourceChange {
        address,
        action,
        engine_actions: if action == ChangeAction::Unrecognised {
            actions
        } else {
            Vec::new()
        },
        previous_address,
        deposed: rc
            .get("deposed")
            .and_then(Value::as_str)
            .map(str::to_string),
        importing,
        import_id: change
            .get("importing")
            .and_then(|i| i.get("id"))
            .and_then(Value::as_str)
            .map(|id| match secrets.hide(id) {
                Some(id) => Value::String(id).to_string(),
                None => SENSITIVE.to_string(),
            }),
        reason: rc
            .get("action_reason")
            .and_then(Value::as_str)
            .and_then(describe_reason),
        attributes,
    }))
}

impl PlanCounts {
    fn add(&mut self, r: &ResourceChange) {
        if r.importing {
            self.import += 1;
        }
        match r.action {
            ChangeAction::Create => self.create += 1,
            ChangeAction::Update => self.update += 1,
            ChangeAction::Replace => self.replace += 1,
            ChangeAction::Delete => self.delete += 1,
            ChangeAction::Read => self.read += 1,
            ChangeAction::Move => self.moved += 1,
            ChangeAction::Forget => self.forget += 1,
            ChangeAction::Import => {}
            ChangeAction::ReplaceAndForget => {
                self.create += 1;
                self.forget += 1;
            }
            ChangeAction::Unrecognised => self.unrecognised += 1,
        }
    }
}

fn not_a_plan(reason: &str) -> CloudError {
    CloudError::PlanJson {
        reason: reason.to_string(),
    }
}

/// The engine's `actions` list as text. Entries that are not strings are kept in their
/// JSON form, so an odd list is shown rather than silently shortened.
fn action_list(change: &Value, address: &str) -> Result<Vec<String>, CloudError> {
    Ok(change
        .get("actions")
        .and_then(Value::as_array)
        .ok_or_else(|| not_a_plan(&format!("`{address}` has no actions")))?
        .iter()
        .map(|a| a.as_str().map_or_else(|| a.to_string(), str::to_string))
        .collect())
}

/// Maps the engine's `actions` list to one action; `None` for a no-op that is neither a
/// move nor an import. A list Forgeway does not know is [`ChangeAction::Unrecognised`],
/// so one odd resource never hides the rest of the plan.
fn classify_actions(actions: &[String], moved: bool, importing: bool) -> Option<ChangeAction> {
    let actions: Vec<&str> = actions.iter().map(String::as_str).collect();
    Some(match actions.as_slice() {
        ["create"] => ChangeAction::Create,
        ["update"] => ChangeAction::Update,
        ["delete"] => ChangeAction::Delete,
        ["delete", "create"] | ["create", "delete"] => ChangeAction::Replace,
        ["forget", "create"] | ["create", "forget"] => ChangeAction::ReplaceAndForget,
        ["read"] => ChangeAction::Read,
        ["forget"] => ChangeAction::Forget,
        ["no-op"] if importing => ChangeAction::Import,
        ["no-op"] if moved => ChangeAction::Move,
        ["no-op"] => return None,
        _ => ChangeAction::Unrecognised,
    })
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

// ---------------------------------------------------------------------------
// Attribute diff
// ---------------------------------------------------------------------------

/// One side of a change at one attribute path: the value, its sensitivity mask and (after
/// only) its unknown mask, plus whether a parent path is already sensitive.
#[derive(Clone, Copy)]
struct Side<'a> {
    value: Option<&'a Value>,
    sensitive: Option<&'a Value>,
    unknown: Option<&'a Value>,
    parent_sensitive: bool,
}

impl<'a> Side<'a> {
    fn root(
        value: Option<&'a Value>,
        sensitive: Option<&'a Value>,
        unknown: Option<&'a Value>,
    ) -> Self {
        Self {
            value,
            sensitive,
            unknown,
            parent_sensitive: false,
        }
    }

    fn is_sensitive(&self) -> bool {
        self.parent_sensitive || self.sensitive == Some(&Value::Bool(true))
    }

    fn is_unknown(&self) -> bool {
        self.unknown == Some(&Value::Bool(true))
    }

    /// A value is there: not absent, not null, or not yet known.
    fn has_value(&self) -> bool {
        self.value.is_some_and(|v| !v.is_null()) || self.is_unknown()
    }

    fn key(&self, key: &str) -> Self {
        let get = |v: Option<&'a Value>| v.and_then(Value::as_object).and_then(|m| m.get(key));
        Self {
            value: get(self.value),
            sensitive: get(self.sensitive),
            unknown: get(self.unknown),
            parent_sensitive: self.is_sensitive(),
        }
    }

    fn index(&self, i: usize) -> Self {
        let get = |v: Option<&'a Value>| v.and_then(Value::as_array).and_then(|a| a.get(i));
        Self {
            value: get(self.value),
            sensitive: get(self.sensitive),
            unknown: get(self.unknown),
            parent_sensitive: self.is_sensitive(),
        }
    }

    fn object_keys(&self) -> Option<BTreeSet<&'a String>> {
        let value = self.value.filter(|v| !v.is_null());
        let unknown = self.unknown.and_then(Value::as_object);
        match value {
            Some(Value::Object(m)) => Some(
                m.keys()
                    .chain(unknown.into_iter().flat_map(|u| u.keys()))
                    .collect(),
            ),
            None => unknown.map(|u| u.keys().collect()),
            Some(_) => None,
        }
    }

    fn list_len(&self) -> Option<usize> {
        let value = self.value.filter(|v| !v.is_null());
        let unknown = self.unknown.and_then(Value::as_array).map(Vec::len);
        match value {
            Some(Value::Array(a)) => Some(a.len().max(unknown.unwrap_or(0))),
            None => unknown,
            Some(_) => None,
        }
    }

    /// No value at all, which matches either container shape.
    fn is_empty_side(&self) -> bool {
        self.value.is_none_or(Value::is_null)
            && self.unknown.is_none_or(|u| !u.is_object() && !u.is_array())
    }
}

/// True when any part of a sensitivity or unknown mask is `true`.
fn mask_has_true(mask: Option<&Value>) -> bool {
    match mask {
        Some(Value::Bool(b)) => *b,
        Some(Value::Object(m)) => m.values().any(|v| mask_has_true(Some(v))),
        Some(Value::Array(a)) => a.iter().any(|v| mask_has_true(Some(v))),
        _ => false,
    }
}

/// Absent and `null` both mean "no value".
fn values_equal(a: Option<&Value>, b: Option<&Value>) -> bool {
    match (a.filter(|v| !v.is_null()), b.filter(|v| !v.is_null())) {
        (None, None) => true,
        (Some(x), Some(y)) => x == y,
        _ => false,
    }
}

/// The two sides hold the same value and nothing is unknown. A list element whose value
/// stays the same is not a change, even when its sensitivity does.
fn sides_equal(b: &Side, a: &Side) -> bool {
    values_equal(b.value, a.value) && !mask_has_true(a.unknown)
}

/// What one side of an attribute line shows.
enum Shown<'a> {
    Absent,
    Sensitive,
    Unknown,
    Value(&'a Value, Option<&'a Value>),
}

impl<'a> Shown<'a> {
    fn of(side: &Side<'a>) -> Self {
        if side.is_unknown() {
            Shown::Unknown
        } else {
            match side.value {
                None => Shown::Absent,
                Some(v) => Shown::Value(v, side.sensitive),
            }
        }
    }
}

/// What the plan marks sensitive — across `resource_changes`, `resource_drift`,
/// `output_changes`, `prior_state`, and `planned_values`, plus the values of root module
/// variables declared `sensitive`. Engines mark sensitivity per attribute, so a copy
/// of a secret in an unmarked attribute (as `terraform_data` copies `input` into `output`)
/// is not marked. Copies are hidden two ways:
/// - strings and numbers (compared in their JSON form) wherever they appear: as a value,
///   inside a longer string, as an object key or attribute path step, as an import ID, and
///   as an instance key in a resource address;
/// - an unmarked object whose key set is that of an object under a sensitive mark is hidden
///   whole, which catches a copied map even when it is keyed by a secret and its values
///   have since changed. Keys are not collected one by one, so field names stay readable.
///
/// Limits: booleans and values shorter than [`MIN_HIDDEN_COPY_CHARS`] are never collected
/// (hiding every `true` or `80` would hide half the plan); a secret key copied into an
/// object of another shape or into a string, and a transformed copy (upper-cased, encoded,
/// cut), are not recognised. Hiding fails closed: an unrelated value that equals or
/// contains a secret, or an unrelated object with the same keys, is hidden too.
#[derive(Default)]
struct Secrets {
    /// Each secret once. Every match is found, overlapping ones included, and overlapping
    /// matches are hidden together, so a secret that contains another is hidden whole.
    strings: Vec<String>,
    /// Key sets of objects under a sensitive mark.
    key_sets: BTreeSet<BTreeSet<String>>,
    /// Finds every secret in a string in one pass, built from `strings` on first use;
    /// `None` when it cannot be built, and then every string is hidden.
    matcher: OnceLock<Option<AhoCorasick>>,
}

impl Secrets {
    fn collect(plan: &serde_json::Map<String, Value>) -> Self {
        let changes_in = |key| {
            plan.get(key)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|rc| rc.get("change"))
        };
        let resource_changes = changes_in("resource_changes");
        let resource_drift = changes_in("resource_drift");
        let output_changes = plan
            .get("output_changes")
            .and_then(Value::as_object)
            .into_iter()
            .flat_map(|m| m.values());
        let mut secrets = Self::default();
        // A resource's own attribute names are not a copied object's key set; an output's
        // value may be.
        let roots = resource_changes
            .chain(resource_drift)
            .map(|c| (c, false))
            .chain(output_changes.map(|c| (c, true)));
        for (change, root_is_value) in roots {
            secrets.walk(
                Side::root(change.get("before"), change.get("before_sensitive"), None),
                Side::root(change.get("after"), change.get("after_sensitive"), None),
                root_is_value,
            );
        }
        // Data sources read during refresh and unchanged resources or outputs may appear
        // only in `prior_state.values` or `planned_values`, never in `resource_changes`.
        for state_values in [
            plan.get("prior_state").and_then(|s| s.get("values")),
            plan.get("planned_values"),
        ]
        .into_iter()
        .flatten()
        {
            if let Some(outputs) = state_values.get("outputs").and_then(Value::as_object) {
                for out in outputs.values() {
                    secrets.walk_side(
                        Side::root(out.get("value"), out.get("sensitive"), None),
                        true,
                    );
                }
            }
            if let Some(root_module) = state_values.get("root_module") {
                secrets.collect_module(root_module);
            }
        }
        // A sensitive variable may reach the plan only through something unmarked, such as
        // an import ID.
        let declared = plan
            .get("configuration")
            .and_then(|c| c.get("root_module"))
            .and_then(|m| m.get("variables"))
            .and_then(Value::as_object);
        if let (Some(declared), Some(values)) =
            (declared, plan.get("variables").and_then(Value::as_object))
        {
            for (name, decl) in declared {
                if decl.get("sensitive") == Some(&Value::Bool(true)) {
                    secrets.add_values(values.get(name).and_then(|v| v.get("value")), true);
                }
            }
        }
        secrets.strings.sort_unstable();
        secrets.strings.dedup();
        secrets
    }

    fn collect_module(&mut self, root_module: &Value) {
        let mut stack = vec![root_module];
        while let Some(module) = stack.pop() {
            if let Some(resources) = module.get("resources").and_then(Value::as_array) {
                for res in resources {
                    self.walk_side(
                        Side::root(res.get("values"), res.get("sensitive_values"), None),
                        false,
                    );
                }
            }
            if let Some(children) = module.get("child_modules").and_then(Value::as_array) {
                stack.extend(children);
            }
        }
    }

    fn walk_side(&mut self, side: Side, is_value: bool) {
        self.walk(side, Side::root(None, None, None), is_value);
    }

    /// The secrets in the plan that `raw` holds, when it holds one: the whole text, or one
    /// of its lines (a wrapper may print around the engine's output).
    fn from_plan_text(raw: &str) -> Option<Self> {
        std::iter::once(raw)
            .chain(raw.lines())
            .find_map(
                |candidate| match serde_json::from_str::<Value>(candidate.trim()) {
                    Ok(Value::Object(obj)) if obj.contains_key("format_version") => {
                        Some(Self::collect(&obj))
                    }
                    _ => None,
                },
            )
    }

    fn walk(&mut self, b: Side, a: Side, is_value: bool) {
        if b.is_sensitive() || a.is_sensitive() {
            self.add_values(b.value, is_value);
            self.add_values(a.value, is_value);
            return;
        }
        let keys: BTreeSet<&String> = b
            .object_keys()
            .into_iter()
            .chain(a.object_keys())
            .flatten()
            .collect();
        for key in keys {
            self.walk(b.key(key), a.key(key), true);
        }
        for i in 0..b.list_len().unwrap_or(0).max(a.list_len().unwrap_or(0)) {
            self.walk(b.index(i), a.index(i), true);
        }
    }

    /// Collects the strings and numbers in `value`, and the key set of each object in it
    /// (of `value` itself only when `is_value`, not when it is a whole resource).
    fn add_values(&mut self, value: Option<&Value>, is_value: bool) {
        match value {
            Some(Value::String(s)) => self.add(s),
            Some(Value::Number(n)) => self.add(&n.to_string()),
            Some(Value::Object(m)) => {
                if is_value && !m.is_empty() {
                    self.key_sets.insert(m.keys().cloned().collect());
                }
                m.values().for_each(|v| self.add_values(Some(v), true));
            }
            Some(Value::Array(a)) => a.iter().for_each(|v| self.add_values(Some(v), true)),
            _ => {}
        }
    }

    /// True for an unmarked object (`mask` marks nothing in it) with the key set of an
    /// object under a sensitive mark. An object the engine marked in part is the engine's
    /// own account of what in it is sensitive, not an unnoticed copy.
    fn is_copied_object(&self, value: Option<&Value>, mask: Option<&Value>) -> bool {
        match value {
            Some(Value::Object(m))
                if !m.is_empty() && !self.key_sets.is_empty() && !mask_has_true(mask) =>
            {
                let keys: BTreeSet<String> = m.keys().cloned().collect();
                self.key_sets.contains(&keys)
            }
            _ => false,
        }
    }

    fn add(&mut self, secret: &str) {
        if secret.chars().count() >= MIN_HIDDEN_COPY_CHARS {
            self.strings.push(secret.to_string());
        }
    }

    /// The string with every secret in it hidden; `None` when the whole string is one.
    /// Every match of every secret is found in the original string, overlapping ones
    /// included, and overlapping or touching matches are merged, so two secrets that
    /// overlap are both hidden. One pass over the string, however many secrets there are.
    fn hide(&self, s: &str) -> Option<String> {
        let matcher = self
            .matcher
            .get_or_init(|| AhoCorasick::new(&self.strings).ok())
            .as_ref()?;
        let mut ranges: Vec<(usize, usize)> = matcher
            .find_overlapping_iter(s)
            .map(|m| (m.start(), m.end()))
            .collect();
        if ranges
            .iter()
            .any(|&(start, end)| start == 0 && end == s.len())
        {
            return None;
        }
        if ranges.is_empty() {
            return Some(s.to_string());
        }
        ranges.sort_unstable();
        let mut out = String::with_capacity(s.len());
        let mut shown_to = 0;
        let mut iter = ranges.into_iter().peekable();
        while let Some((start, mut end)) = iter.next() {
            while let Some(&(next_start, next_end)) = iter.peek() {
                if next_start > end {
                    break;
                }
                end = end.max(next_end);
                iter.next();
            }
            out.push_str(&s[shown_to..start]);
            out.push_str(SENSITIVE);
            shown_to = end;
        }
        out.push_str(&s[shown_to..]);
        Some(out)
    }

    /// `text` with every secret hidden; `(sensitive)` when the whole text is one.
    fn hide_text(&self, text: &str) -> String {
        self.hide(text).unwrap_or_else(|| SENSITIVE.to_string())
    }

    /// A number in its JSON form, or `(sensitive)` when it is, or contains, a secret.
    fn hide_number(&self, n: &serde_json::Number) -> String {
        let shown = n.to_string();
        match self.hide(&shown) {
            Some(hidden) if hidden == shown => shown,
            _ => SENSITIVE.to_string(),
        }
    }

    /// An object key as it appears in rendered JSON: quoted, or `(sensitive)` unquoted when
    /// the whole key is a secret.
    fn render_key(&self, key: &str) -> String {
        match self.hide(key) {
            Some(k) => Value::String(k).to_string(),
            None => SENSITIVE.to_string(),
        }
    }

    /// A resource address with secrets hidden in its quoted instance keys (`for_each` keys,
    /// of the resource or of a module call): `each[(sensitive)]` when the whole key is one.
    /// Names outside quotes are configuration identifiers and stay as they are.
    fn hide_address(&self, address: &str) -> String {
        let mut out = String::with_capacity(address.len());
        let mut rest = address;
        while let Some(open) = rest.find("[\"") {
            out.push_str(&rest[..=open]);
            let quoted = &rest[open + 1..];
            let mut escaped = false;
            let close = quoted
                .char_indices()
                .skip(1)
                .find(|&(_, c)| {
                    let end = c == '"' && !escaped;
                    escaped = c == '\\' && !escaped;
                    end
                })
                .map(|(i, _)| i);
            let Some(close) = close else {
                // Unterminated: hide what there is.
                out.push_str(&self.hide_text(quoted));
                return out;
            };
            let literal = &quoted[..=close];
            match serde_json::from_str::<String>(literal) {
                Ok(key) if self.hide(&key).as_deref() == Some(key.as_str()) => {
                    out.push_str(literal)
                }
                Ok(key) => out.push_str(&self.render_key(&key)),
                Err(_) => out.push_str(&self.hide_text(literal)),
            }
            rest = &quoted[close + 1..];
        }
        out.push_str(rest);
        out
    }
}

/// `text` with the secrets of the plan in `plan_text` hidden, when `plan_text` holds a
/// plan; `None` when it does not. Used for engine error text, which may quote values.
pub(crate) fn hide_plan_secrets(text: &str, plan_text: &str) -> Option<String> {
    Secrets::from_plan_text(plan_text).map(|secrets| secrets.hide_text(text))
}

struct Differ<'s> {
    secrets: &'s Secrets,
    replace_paths: Vec<String>,
    out: Vec<AttributeChange>,
}

/// Shown in place of attribute lines when the engine marks a resource's whole value sensitive.
const ALL_ATTRIBUTES_SENSITIVE: &str = "(all attributes sensitive)";

/// An attribute path twice: `raw` as the engine names it, to match `replace_paths`, and
/// `shown` as printed, with secret keys hidden and removed list elements marked `old`.
#[derive(Clone, Default)]
struct AttrPath {
    raw: String,
    shown: String,
}

impl AttrPath {
    fn key(&self, key: &str, secrets: &Secrets) -> Self {
        let shown = match secrets.hide(key) {
            Some(k) if k == key => join_key(&self.shown, key),
            Some(k) => format!("{}[{}]", self.shown, Value::String(k)),
            None => format!("{}[{SENSITIVE}]", self.shown),
        };
        Self {
            raw: join_key(&self.raw, key),
            shown,
        }
    }

    /// An element of the new list, at its index there.
    fn new_index(&self, j: usize) -> Self {
        Self {
            raw: format!("{}[{j}]", self.raw),
            shown: format!("{}[{j}]", self.shown),
        }
    }

    /// An element removed from the list, at its index in the old list.
    fn old_index(&self, i: usize) -> Self {
        Self {
            raw: format!("{}[{i}]", self.raw),
            shown: format!("{}[old {i}]", self.shown),
        }
    }
}

fn changed_attributes(change: &Value, secrets: &Secrets) -> Vec<AttributeChange> {
    let mut differ = Differ {
        secrets,
        replace_paths: change
            .get("replace_paths")
            .and_then(Value::as_array)
            .map(|paths| paths.iter().filter_map(render_path).collect())
            .unwrap_or_default(),
        out: Vec::new(),
    };
    let before = Side::root(change.get("before"), change.get("before_sensitive"), None);
    let after = Side::root(
        change.get("after"),
        change.get("after_sensitive"),
        change.get("after_unknown"),
    );
    differ.diff(AttrPath::default(), before, after);
    differ.out
}

impl Differ<'_> {
    fn push(&mut self, path: AttrPath, before: Shown, after: Shown) {
        let (before, after) = render_pair(&before, &after, self.secrets);
        let forces_replacement = self
            .replace_paths
            .iter()
            .any(|rp| path_within(&path.raw, rp) || path_within(rp, &path.raw));
        self.out.push(AttributeChange {
            path: path.shown,
            before,
            after,
            forces_replacement,
        });
    }

    fn diff(&mut self, path: AttrPath, b: Side, a: Side) {
        // The whole resource is sensitive: one line saying so, with no values either side.
        if path.raw.is_empty() && (b.is_sensitive() || a.is_sensitive()) {
            self.out.push(AttributeChange {
                path: ALL_ATTRIBUTES_SENSITIVE.to_string(),
                before: None,
                after: None,
                forces_replacement: !self.replace_paths.is_empty(),
            });
            return;
        }
        // Sensitive on either side, here or above: show that it changed, never the value.
        if b.is_sensitive() || a.is_sensitive() {
            let changed = !values_equal(b.value, a.value)
                || mask_has_true(a.unknown)
                || b.is_sensitive() != a.is_sensitive();
            if changed {
                let shown = |s: &Side| {
                    if s.has_value() {
                        Shown::Sensitive
                    } else {
                        Shown::Absent
                    }
                };
                self.push(path, shown(&b), shown(&a));
            }
            return;
        }
        if a.is_unknown() {
            self.push(path, Shown::of(&b), Shown::Unknown);
            return;
        }
        // A copy of a sensitive object, found by its key set: hidden whole. A resource's
        // own attributes are not such a copy.
        if !path.raw.is_empty()
            && (self.secrets.is_copied_object(b.value, b.sensitive)
                || self.secrets.is_copied_object(a.value, a.sensitive))
        {
            if !values_equal(b.value, a.value) || mask_has_true(a.unknown) {
                let shown = |s: &Side| {
                    if s.has_value() {
                        Shown::Sensitive
                    } else {
                        Shown::Absent
                    }
                };
                self.push(path, shown(&b), shown(&a));
            }
            return;
        }

        let (bk, ak) = (b.object_keys(), a.object_keys());
        let objects = (bk.is_some() || b.is_empty_side())
            && (ak.is_some() || a.is_empty_side())
            && (bk.is_some() || ak.is_some());
        if objects {
            let keys: BTreeSet<&String> = bk.into_iter().chain(ak).flatten().collect();
            if keys.is_empty() {
                return self.leaf(path, b, a);
            }
            for key in keys {
                self.diff(path.key(key, self.secrets), b.key(key), a.key(key));
            }
            return;
        }

        let (bl, al) = (b.list_len(), a.list_len());
        let lists = (bl.is_some() || b.is_empty_side())
            && (al.is_some() || a.is_empty_side())
            && (bl.is_some() || al.is_some());
        if lists {
            let (bl, al) = (bl.unwrap_or(0), al.unwrap_or(0));
            if bl == 0 && al == 0 {
                return self.leaf(path, b, a);
            }
            return self.diff_list(&path, b, a, bl, al);
        }

        self.leaf(path, b, a);
    }

    fn leaf(&mut self, path: AttrPath, b: Side, a: Side) {
        if !values_equal(b.value, a.value) {
            self.push(path, Shown::of(&b), Shown::of(&a));
        }
    }

    /// Compares two lists by content: elements kept in order are skipped, so removing the
    /// first of three tags is one change, not three. Within a run of differences, a removed
    /// object is paired with the added object sharing most fields with it, the rest are
    /// paired in order, and each pair is compared attribute by attribute.
    ///
    /// Elements are labelled by their index in the new list; a removed element, which has
    /// none, by its index in the old list, marked `old` (`rules[old 2]`).
    fn diff_list(&mut self, path: &AttrPath, b: Side, a: Side, bl: usize, al: usize) {
        let steps = if bl.saturating_mul(al) > MAX_LIST_DIFF_CELLS {
            positional_steps(bl, al)
        } else {
            lcs_steps(bl, al, |i, j| sides_equal(&b.index(i), &a.index(j)))
        };
        let mut removed = Vec::new();
        let mut added = Vec::new();
        for step in steps.into_iter().chain([ListStep::End]) {
            match step {
                ListStep::Removed(i) => removed.push(i),
                ListStep::Added(j) => added.push(j),
                ListStep::Same | ListStep::End => {
                    self.diff_run(path, b, a, &removed, &added);
                    removed.clear();
                    added.clear();
                }
            }
        }
    }

    fn diff_run(&mut self, path: &AttrPath, b: Side, a: Side, removed: &[usize], added: &[usize]) {
        let mut partner: Vec<Option<usize>> = vec![None; removed.len()];
        let mut taken = vec![false; added.len()];
        for (r, &i) in removed.iter().enumerate() {
            let best = added
                .iter()
                .enumerate()
                .filter(|(k, _)| !taken[*k])
                .map(|(k, &j)| (shared_fields(&b.index(i), &a.index(j)), k))
                .filter(|(score, _)| *score > 0)
                .max_by_key(|(score, k)| (*score, std::cmp::Reverse(*k)));
            if let Some((_, k)) = best {
                partner[r] = Some(k);
                taken[k] = true;
            }
        }
        let mut free = (0..added.len())
            .filter(|k| !taken[*k])
            .collect::<Vec<_>>()
            .into_iter();
        for p in partner.iter_mut().filter(|p| p.is_none()) {
            *p = free.next();
        }
        let none = Side::root(None, None, None);
        for (r, &i) in removed.iter().enumerate() {
            match partner[r] {
                Some(k) => {
                    let j = added[k];
                    self.diff(path.new_index(j), b.index(i), a.index(j));
                }
                None => self.diff(path.old_index(i), b.index(i), none),
            }
        }
        for k in free {
            let j = added[k];
            self.diff(path.new_index(j), none, a.index(j));
        }
    }
}

/// How many fields two objects hold with equal values; 0 for anything else.
fn shared_fields(b: &Side, a: &Side) -> usize {
    match (b.value, a.value) {
        (Some(Value::Object(x)), Some(Value::Object(y))) => {
            x.iter().filter(|(k, v)| y.get(*k) == Some(v)).count()
        }
        _ => 0,
    }
}

enum ListStep {
    Same,
    Removed(usize),
    Added(usize),
    End,
}

fn positional_steps(bl: usize, al: usize) -> Vec<ListStep> {
    let mut steps = Vec::new();
    for i in 0..bl.max(al) {
        if i < bl {
            steps.push(ListStep::Removed(i));
        }
        if i < al {
            steps.push(ListStep::Added(i));
        }
    }
    steps
}

/// Longest-common-subsequence edit steps between lists of `bl` and `al` elements.
fn lcs_steps(bl: usize, al: usize, same: impl Fn(usize, usize) -> bool) -> Vec<ListStep> {
    let mut table = vec![0u32; (bl + 1) * (al + 1)];
    let at = |i: usize, j: usize| i * (al + 1) + j;
    for i in (0..bl).rev() {
        for j in (0..al).rev() {
            table[at(i, j)] = if same(i, j) {
                table[at(i + 1, j + 1)] + 1
            } else {
                table[at(i + 1, j)].max(table[at(i, j + 1)])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    let mut steps = Vec::new();
    while i < bl && j < al {
        if same(i, j) && table[at(i, j)] == table[at(i + 1, j + 1)] + 1 {
            steps.push(ListStep::Same);
            i += 1;
            j += 1;
        } else if table[at(i + 1, j)] >= table[at(i, j + 1)] {
            steps.push(ListStep::Removed(i));
            i += 1;
        } else {
            steps.push(ListStep::Added(j));
            j += 1;
        }
    }
    steps.extend((i..bl).map(ListStep::Removed));
    steps.extend((j..al).map(ListStep::Added));
    steps
}

/// `inner` is `outer` or lies under it (`outer.x`, `outer[0]`).
fn path_within(inner: &str, outer: &str) -> bool {
    inner == outer
        || inner
            .strip_prefix(outer)
            .is_some_and(|rest| rest.starts_with('.') || rest.starts_with('['))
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

// ---------------------------------------------------------------------------
// Value rendering
// ---------------------------------------------------------------------------

fn render_pair(
    before: &Shown,
    after: &Shown,
    secrets: &Secrets,
) -> (Option<String>, Option<String>) {
    if let (Shown::Value(Value::String(b), _), Shown::Value(Value::String(a), _)) = (before, after)
    {
        if let (Some(b), Some(a)) = (secrets.hide(b), secrets.hide(a)) {
            if b != a {
                return render_string_pair(&b, &a);
            }
        }
    }
    (render_shown(before, secrets), render_shown(after, secrets))
}

fn render_shown(shown: &Shown, secrets: &Secrets) -> Option<String> {
    match shown {
        Shown::Absent => None,
        Shown::Sensitive => Some(SENSITIVE.to_string()),
        Shown::Unknown => Some(KNOWN_AFTER_APPLY.to_string()),
        Shown::Value(v, mask) => Some(render_masked(v, *mask, secrets)),
    }
}

/// Renders a value as compact JSON, with any part its mask marks sensitive, and any
/// string, number or object the plan marks sensitive elsewhere, replaced by `(sensitive)`.
fn render_masked(value: &Value, mask: Option<&Value>, secrets: &Secrets) -> String {
    if mask == Some(&Value::Bool(true)) || secrets.is_copied_object(Some(value), mask) {
        return SENSITIVE.to_string();
    }
    match value {
        Value::String(s) => secrets
            .hide(s)
            .map_or_else(|| SENSITIVE.to_string(), |s| render_string(&s)),
        Value::Object(m) if !m.is_empty() => {
            let inner: Vec<String> = m
                .iter()
                .map(|(k, v)| {
                    let child = mask.and_then(Value::as_object).and_then(|mm| mm.get(k));
                    format!(
                        "{}: {}",
                        secrets.render_key(k),
                        render_masked(v, child, secrets)
                    )
                })
                .collect();
            format!("{{{}}}", inner.join(", "))
        }
        Value::Array(a) if !a.is_empty() => {
            let inner: Vec<String> = a
                .iter()
                .enumerate()
                .map(|(i, v)| {
                    let child = mask.and_then(Value::as_array).and_then(|mm| mm.get(i));
                    render_masked(v, child, secrets)
                })
                .collect();
            format!("[{}]", inner.join(", "))
        }
        Value::Object(_) => "{}".to_string(),
        Value::Array(_) => "[]".to_string(),
        Value::Number(n) => secrets.hide_number(n),
        other => other.to_string(),
    }
}

/// A quoted string; a long one is cut with `…` and followed by its length.
fn render_string(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= MAX_RENDERED_VALUE_CHARS {
        return Value::String(s.to_string()).to_string();
    }
    let head: String = chars[..MAX_RENDERED_VALUE_CHARS].iter().collect();
    format!(
        "{} ({} chars)",
        Value::String(format!("{head}…")),
        chars.len()
    )
}

/// Two different strings. When either is long, both are shown from shortly before their
/// first difference, so two long values never render the same.
fn render_string_pair(before: &str, after: &str) -> (Option<String>, Option<String>) {
    let b: Vec<char> = before.chars().collect();
    let a: Vec<char> = after.chars().collect();
    if b.len() <= MAX_RENDERED_VALUE_CHARS && a.len() <= MAX_RENDERED_VALUE_CHARS {
        return (Some(render_string(before)), Some(render_string(after)));
    }
    let first_difference = b.iter().zip(&a).take_while(|(x, y)| x == y).count();
    let start = first_difference.saturating_sub(DIFF_CONTEXT_CHARS);
    let window = |chars: &[char]| -> String {
        if chars.len() <= MAX_RENDERED_VALUE_CHARS {
            return Value::String(chars.iter().collect()).to_string();
        }
        let end = (start + MAX_RENDERED_VALUE_CHARS).min(chars.len());
        let mut shown = String::new();
        if start > 0 {
            shown.push('…');
        }
        shown.extend(&chars[start..end]);
        if end < chars.len() {
            shown.push('…');
        }
        format!("{} ({} chars)", Value::String(shown), chars.len())
    };
    (Some(window(&b)), Some(window(&a)))
}

// ---------------------------------------------------------------------------
// Summary rendering
// ---------------------------------------------------------------------------

impl PlanSummary {
    /// True when any resource or output changes, or is imported, moved or forgotten.
    pub fn has_changes(&self) -> bool {
        !self.resources.is_empty() || !self.outputs.is_empty()
    }

    /// One line per resource (with its changed attributes under it), then output changes,
    /// then the totals line.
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
        if let Some((mut cut, _)) = body.char_indices().nth(MAX_MARKDOWN_BODY_CHARS) {
            for k in 1..SENSITIVE.len() {
                if body[..cut].ends_with(&SENSITIVE[..k])
                    && body[cut..].starts_with(&SENSITIVE[k..])
                {
                    cut -= k;
                    break;
                }
            }
            body.truncate(cut);
            body.push_str("\n… plan cut short; run `forgeway plan` to see all of it\n");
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
        if !self.has_changes() {
            return "No changes. The infrastructure matches the configuration.".to_string();
        }
        let c = &self.counts;
        let mut parts = Vec::new();
        if c.import > 0 {
            parts.push(format!("{} to import", c.import));
        }
        parts.extend([
            format!("{} to create", c.create),
            format!("{} to update", c.update),
            format!("{} to replace", c.replace),
            format!("{} to delete", c.delete),
        ]);
        for (n, label) in [
            (c.read, "to read"),
            (c.moved, "to move"),
            (c.forget, "to forget"),
            (c.unrecognised, "not recognised"),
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
        format!("Plan: {}.", parts.join(", "))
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
            let mut word = match (r.importing, r.action) {
                (true, ChangeAction::Import) | (false, _) => r.action.word().to_string(),
                (true, action) => format!("import, then {}", action.word()),
            };
            let mut notes: Vec<String> = r.action.note().map(str::to_string).into_iter().collect();
            if let Some(id) = &r.import_id {
                notes.push(format!("id {id}"));
            }
            if let Some(key) = &r.deposed {
                notes.push(format!(
                    "deposed object {key}, left over from a replacement that did not finish"
                ));
            }
            if let Some(prev) = &r.previous_address {
                notes.push(format!("moved from {prev}"));
            }
            if !r.engine_actions.is_empty() {
                notes.push(format!("engine actions: {}", r.engine_actions.join(", ")));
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
                let none = "(none)";
                let value = match (r.action, &a.before, &a.after) {
                    (ChangeAction::Create, None, Some(after)) => after.clone(),
                    (ChangeAction::Delete, Some(before), None) => before.clone(),
                    (_, before, after) => format!(
                        "{} -> {}",
                        before.as_deref().unwrap_or(none),
                        after.as_deref().unwrap_or(none)
                    ),
                };
                let forces = if a.forces_replacement {
                    "  (forces replacement)"
                } else {
                    ""
                };
                if a.before.is_none() && a.after.is_none() {
                    let _ = writeln!(out, "        {}{forces}", a.path);
                } else {
                    let _ = writeln!(out, "        {}: {value}{forces}", a.path);
                }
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

    /// Made by OpenTofu from the `sensitive` scenario in `tests/engine_plan_reader_tests.rs`.
    const SENSITIVE_PLAN: &str = include_str!("../tests/fixtures/plans/sensitive.tofu.json");

    fn plan(resource_changes: Value) -> String {
        json!({
            "format_version": "1.2",
            "terraform_version": "1.13.11",
            "planned_values": {"root_module": {}},
            "resource_changes": resource_changes,
        })
        .to_string()
    }

    fn update(address: &str, before: Value, after: Value, extra: Value) -> Value {
        let mut change = json!({"actions": ["update"], "before": before, "after": after});
        for (k, v) in extra.as_object().unwrap() {
            change[k] = v.clone();
        }
        json!({"address": address, "change": change})
    }

    fn attributes(raw: &str) -> Vec<(String, Option<String>, Option<String>)> {
        read_plan_json(raw).unwrap().resources[0]
            .attributes
            .iter()
            .map(|a| (a.path.clone(), a.before.clone(), a.after.clone()))
            .collect()
    }

    fn s(v: &str) -> Option<String> {
        Some(v.to_string())
    }

    #[test]
    fn both_sides_are_hidden_when_only_one_side_or_a_parent_is_sensitive() {
        // The attribute walk alone, without hiding copies, on a real engine plan: becoming
        // sensitive, stopping being sensitive, a nested key, a list element and a whole
        // object marked sensitive.
        let plan: Value = serde_json::from_str(SENSITIVE_PLAN).unwrap();
        let no_copies = Secrets::default();
        for (address, path) in [
            ("terraform_data.becomes_sensitive", "input"),
            ("terraform_data.stops_being_sensitive", "input"),
            ("terraform_data.rotated", "input"),
            ("terraform_data.nested", "input.token"),
            ("terraform_data.list_element", "input[1]"),
            ("terraform_data.parent", "input"),
        ] {
            let change = plan["resource_changes"]
                .as_array()
                .unwrap()
                .iter()
                .find(|rc| rc["address"] == address)
                .unwrap_or_else(|| panic!("{address} not in the fixture"))["change"]
                .clone();
            let attrs = changed_attributes(&change, &no_copies);
            let inputs: Vec<_> = attrs
                .iter()
                .filter(|a| a.path.starts_with("input"))
                .collect();
            assert_eq!(inputs.len(), 1, "{address}: {attrs:?}");
            assert_eq!(
                (inputs[0].path.as_str(), &inputs[0].before, &inputs[0].after),
                (path, &s(SENSITIVE), &s(SENSITIVE)),
                "{address}"
            );
        }
    }

    #[test]
    fn copy_of_a_sensitive_string_in_an_unmarked_attribute_is_hidden() {
        let raw = plan(json!([
            update(
                "terraform_data.secret",
                json!({"input": "old-password"}),
                json!({"input": "new-password"}),
                json!({"before_sensitive": {"input": true}, "after_sensitive": {"input": true}})
            ),
            update(
                "terraform_data.conn",
                json!({"url": "postgres://app:old-password@db", "pin": "ab", "note": "abc"}),
                json!({"url": "postgres://app:new-password@db", "pin": "x", "note": "abcd"}),
                json!({})
            ),
            update(
                "terraform_data.short",
                json!({"input": "ab"}),
                json!({"input": "ab2"}),
                json!({"before_sensitive": {"input": true}, "after_sensitive": {}})
            ),
        ]));
        let summary = read_plan_json(&raw).unwrap();
        let conn: Vec<_> = summary.resources[1]
            .attributes
            .iter()
            .map(|a| (a.path.as_str(), a.before.clone(), a.after.clone()))
            .collect();
        assert_eq!(
            conn,
            [
                // Too short to hide.
                ("note", s("\"abc\""), s("\"abcd\"")),
                ("pin", s("\"ab\""), s("\"x\"")),
                (
                    "url",
                    s("\"postgres://app:(sensitive)@db\""),
                    s("\"postgres://app:(sensitive)@db\"")
                ),
            ]
        );
        for form in [
            summary.render_text(),
            summary.render_markdown(),
            serde_json::to_string(&summary).unwrap(),
        ] {
            assert!(!form.contains("password"), "{form}");
        }
    }

    #[test]
    fn list_changes_are_compared_by_content() {
        let attrs = |before: Value, after: Value| {
            attributes(&plan(json!([update(
                "terraform_data.l",
                json!({"l": before}),
                json!({"l": after}),
                json!({})
            )])))
        };
        assert_eq!(
            attrs(json!(["a", "b", "c"]), json!(["a", "x", "c"])),
            [("l[1]".to_string(), s("\"b\""), s("\"x\""))]
        );
        assert_eq!(
            attrs(json!(["b", "c"]), json!(["a", "b", "c"])),
            [("l[0]".to_string(), None, s("\"a\""))]
        );
        assert_eq!(
            attrs(
                json!([{"port": 80, "cidr": "0.0.0.0/0"}, {"port": 443, "cidr": "10.0.0.0/8"}]),
                json!([{"port": 443, "cidr": "10.0.0.0/16"}])
            ),
            [
                // The first rule is removed; the second keeps its port, changes its range.
                // Two different elements never share a label.
                ("l[old 0].cidr".to_string(), s("\"0.0.0.0/0\""), None),
                ("l[old 0].port".to_string(), s("80"), None),
                (
                    "l[0].cidr".to_string(),
                    s("\"10.0.0.0/8\""),
                    s("\"10.0.0.0/16\"")
                ),
            ]
        );
    }

    #[test]
    fn list_element_whose_value_stays_and_only_its_sensitivity_changes_is_not_a_change() {
        let raw = plan(json!([update(
            "terraform_data.rules",
            json!({"rules": [{"pw": "same"}, {"pw": "x"}]}),
            json!({"rules": [{"pw": "same"}, {"pw": "y"}]}),
            json!({
                "before_sensitive": {"rules": [{}, {}]},
                "after_sensitive": {"rules": [{"pw": true}, {}]}
            })
        )]));
        assert_eq!(
            attributes(&raw),
            [("rules[1].pw".to_string(), s("\"x\""), s("\"y\""))]
        );
    }

    fn attribute_lines(
        summary: &PlanSummary,
        address: &str,
    ) -> Vec<(String, Option<String>, Option<String>)> {
        summary
            .resources
            .iter()
            .find(|r| r.address == address)
            .unwrap_or_else(|| panic!("{address} not in the summary"))
            .attributes
            .iter()
            .map(|a| (a.path.clone(), a.before.clone(), a.after.clone()))
            .collect()
    }

    #[test]
    fn copies_of_sensitive_numbers_are_hidden_but_booleans_cannot_be() {
        let raw = plan(json!([
            update(
                "terraform_data.secret",
                json!({"pin": 4815162342_u64, "flag": true}),
                json!({"pin": 4815162343_u64, "flag": false}),
                json!({
                    "before_sensitive": {"pin": true, "flag": true},
                    "after_sensitive": {"pin": true, "flag": true}
                })
            ),
            update(
                "terraform_data.copy",
                json!({"count": 4815162342_u64, "note": "pin is 4815162342", "enabled": true}),
                json!({"count": 4815162343_u64, "note": "pin is 4815162343", "enabled": false}),
                json!({})
            ),
        ]));
        let summary = read_plan_json(&raw).unwrap();
        assert_eq!(
            attribute_lines(&summary, "terraform_data.copy"),
            [
                ("count".to_string(), s(SENSITIVE), s(SENSITIVE)),
                // The documented limit: a boolean cannot be hidden by value.
                ("enabled".to_string(), s("true"), s("false")),
                (
                    "note".to_string(),
                    s("\"pin is (sensitive)\""),
                    s("\"pin is (sensitive)\"")
                ),
            ]
        );
        for form in [
            summary.render_text(),
            summary.render_markdown(),
            serde_json::to_string(&summary).unwrap(),
        ] {
            assert!(!form.contains("481516234"), "{form}");
        }
    }

    #[test]
    fn copy_of_a_sensitive_object_is_hidden_whole_by_its_key_set_and_field_names_stay() {
        let raw = plan(json!([
            update(
                "terraform_data.secret",
                json!({"input": {"KEYSECRET-0001": "v1"}, "db": {"name": "n1", "token": "t1"}}),
                json!({"input": {"KEYSECRET-0001": "v2"}, "db": {"name": "n2", "token": "t2"}}),
                json!({
                    "before_sensitive": {"input": true, "db": true},
                    "after_sensitive": {"input": true, "db": true}
                })
            ),
            update(
                "terraform_data.copy",
                // A copy of the map keyed by a secret, its value since changed.
                json!({"output": {"KEYSECRET-0001": "v0"},
                       // Same keys as `db` but unrelated: hidden too, failing closed.
                       "labels": {"name": "a", "token": "b"},
                       // Same keys, but the engine marked part of it: its own account.
                       "marked": {"name": "a", "token": "b"},
                       // A different key set: shown, field names and all.
                       "tags": {"name": "a", "team": "x"}}),
                json!({"output": {"KEYSECRET-0001": "v9"},
                       "labels": {"name": "a", "token": "c"},
                       "marked": {"name": "z", "token": "c"},
                       "tags": {"name": "b", "team": "x"}}),
                json!({
                    "before_sensitive": {"marked": {"token": true}},
                    "after_sensitive": {"marked": {"token": true}}
                })
            ),
        ]));
        let summary = read_plan_json(&raw).unwrap();
        assert_eq!(
            attribute_lines(&summary, "terraform_data.copy"),
            [
                ("labels".to_string(), s(SENSITIVE), s(SENSITIVE)),
                ("marked.name".to_string(), s("\"a\""), s("\"z\"")),
                ("marked.token".to_string(), s(SENSITIVE), s(SENSITIVE)),
                ("output".to_string(), s(SENSITIVE), s(SENSITIVE)),
                ("tags.name".to_string(), s("\"a\""), s("\"b\"")),
            ]
        );
        for form in [
            summary.render_text(),
            summary.render_markdown(),
            serde_json::to_string(&summary).unwrap(),
        ] {
            assert!(!form.contains("KEYSECRET"), "{form}");
        }
        // Inside a rendered value too, as when the other side is unknown.
        let secrets = Secrets::collect(
            serde_json::from_str::<Value>(&raw)
                .unwrap()
                .as_object()
                .unwrap(),
        );
        assert_eq!(
            render_masked(
                &json!({"copy": {"KEYSECRET-0001": "x"}, "port": 8080}),
                None,
                &secrets
            ),
            r#"{"copy": (sensitive), "port": 8080}"#
        );
    }

    #[test]
    fn overlapping_secrets_in_one_value_are_both_hidden() {
        let secrets = Secrets {
            strings: vec!["SECRETOVER".into(), "abcdefSECRET".into(), "prod".into()],
            ..Secrets::default()
        };
        assert_eq!(
            secrets.hide("abcdefSECRETOVERghijkl").as_deref(),
            Some("(sensitive)ghijkl")
        );
        assert_eq!(
            secrets.hide("x-SECRETOVER-SECRETOVER").as_deref(),
            Some("x-(sensitive)-(sensitive)")
        );
        // A common word marked sensitive hides more than it should; that fails closed.
        assert_eq!(
            secrets.hide("production-db").as_deref(),
            Some("(sensitive)uction-db")
        );
    }

    /// Hiding looks for every secret in one pass over each value, so a plan with thousands of
    /// secrets reads in moments. Checking each secret against each value in turn took minutes.
    #[test]
    fn a_large_plan_with_thousands_of_secrets_reads_quickly_and_hides_them_all() {
        const N: usize = 8_000;
        let secret = |n: usize| format!("SECRET-{n:05}-value");
        let filler = "visible text that holds no secret at all; ".repeat(20);
        let changes: Vec<Value> = (0..N)
            .map(|n| {
                update(
                    &format!("terraform_data.r[{n}]"),
                    json!({"input": secret(n), "note": format!("{filler}old")}),
                    json!({
                        "input": secret(n),
                        "note": format!("{filler}postgres://app:{}@db {filler}", secret(n)),
                    }),
                    json!({"before_sensitive": {"input": true}, "after_sensitive": {"input": true}}),
                )
            })
            .collect();
        let raw = plan(Value::Array(changes));

        let started = std::time::Instant::now();
        let summary = read_plan_json(&raw).unwrap();
        let forms = [
            summary.render_text(),
            summary.render_markdown(),
            serde_json::to_string(&summary).unwrap(),
        ];
        let took = started.elapsed();

        assert_eq!(summary.resources.len(), N);
        for form in &forms {
            assert!(!form.contains("SECRET-"), "a secret is shown");
        }
        assert!(forms[0].contains("postgres://app:(sensitive)@db"));
        // Generous for a debug build on a busy machine; the work takes well under a second.
        assert!(took < std::time::Duration::from_secs(20), "took {took:?}");
    }

    #[test]
    fn secrets_in_the_instance_keys_of_an_address_are_hidden_and_names_stay() {
        let secrets = Secrets {
            strings: vec!["tenant-SECRET".into(), "q\"]x".into()],
            ..Secrets::default()
        };
        for (address, shown) in [
            // No key, or a key without a secret: unchanged, quoting included.
            ("aws_s3_bucket.logs", "aws_s3_bucket.logs"),
            ("aws_s3_bucket.logs[0]", "aws_s3_bucket.logs[0]"),
            (
                r#"aws_s3_bucket.logs["a\"b"]"#,
                r#"aws_s3_bucket.logs["a\"b"]"#,
            ),
            // The whole key is a secret.
            (
                r#"aws_s3_bucket.logs["tenant-SECRET"]"#,
                "aws_s3_bucket.logs[(sensitive)]",
            ),
            // Part of the key is a secret, in a module call's key and the resource's.
            (
                r#"module.app["eu-tenant-SECRET"].aws_s3_bucket.logs["tenant-SECRET-logs"]"#,
                r#"module.app["eu-(sensitive)"].aws_s3_bucket.logs["(sensitive)-logs"]"#,
            ),
            // A secret holding a quote and a bracket is found inside its escaped form.
            (
                r#"aws_s3_bucket.logs["q\"]x"]"#,
                "aws_s3_bucket.logs[(sensitive)]",
            ),
            // Unterminated: what follows the opening quote is hidden as text.
            (
                r#"aws_s3_bucket.logs["tenant-SECRET"#,
                r#"aws_s3_bucket.logs["(sensitive)"#,
            ),
        ] {
            assert_eq!(secrets.hide_address(address), shown, "{address}");
        }
    }

    #[test]
    fn import_id_that_is_a_secret_is_hidden() {
        let mut imported = update(
            "terraform_data.imported",
            json!(null),
            json!({"input": "x"}),
            json!({}),
        );
        imported["change"]["actions"] = json!(["no-op"]);
        imported["change"]["before"] = json!({"input": "x"});
        imported["change"]["importing"] = json!({"id": "IMPORT-SECRET-ID-123"});
        let mut raw: Value = serde_json::from_str(&plan(json!([imported]))).unwrap();
        // Only the variable declaration says it is sensitive.
        raw["variables"] = json!({"secret_id": {"value": "IMPORT-SECRET-ID-123"}});
        raw["configuration"] =
            json!({"root_module": {"variables": {"secret_id": {"sensitive": true}}}});
        let summary = read_plan_json(&raw.to_string()).unwrap();
        assert_eq!(summary.resources[0].import_id.as_deref(), Some(SENSITIVE));
        for form in [
            summary.render_text(),
            serde_json::to_string(&summary).unwrap(),
        ] {
            assert!(!form.contains("IMPORT-SECRET"), "{form}");
        }
        assert!(summary.render_text().contains("import (id (sensitive))"));
    }

    #[test]
    fn wholly_sensitive_resource_prints_one_line_without_values() {
        let raw = plan(json!([update(
            "terraform_data.all",
            json!({"input": "a"}),
            json!({"input": "b"}),
            json!({"before_sensitive": true, "after_sensitive": true})
        )]));
        let summary = read_plan_json(&raw).unwrap();
        assert_eq!(
            attributes(&raw),
            [(ALL_ATTRIBUTES_SENSITIVE.to_string(), None, None)]
        );
        assert!(
            summary
                .render_text()
                .contains("\n        (all attributes sensitive)\n"),
            "{}",
            summary.render_text()
        );
    }

    #[test]
    fn engine_text_is_hidden_with_the_secrets_of_a_plan_printed_around_it() {
        let plan_line = plan(json!([update(
            "terraform_data.secret",
            json!({"input": "LEFTOVER-SECRET-VALUE"}),
            json!({"input": "new-value"}),
            json!({"before_sensitive": {"input": true}, "after_sensitive": {"input": true}})
        )]));
        let stdout = format!("wrapper says hello\n{plan_line}\n");
        assert_eq!(
            hide_plan_secrets("Error: LEFTOVER-SECRET-VALUE is wrong", &stdout).as_deref(),
            Some("Error: (sensitive) is wrong")
        );
        assert_eq!(hide_plan_secrets("Error", "not a plan"), None);
    }

    #[test]
    fn unrecognised_action_list_is_shown_raw_and_the_rest_of_the_plan_still_reads() {
        let mut odd = update(
            "terraform_data.odd",
            json!({"input": "a"}),
            json!({"input": "b"}),
            json!({}),
        );
        odd["change"]["actions"] = json!(["explode", "create"]);
        let raw = plan(json!([
            odd,
            update(
                "terraform_data.normal",
                json!({"input": "a"}),
                json!({"input": "b"}),
                json!({})
            )
        ]));
        let summary = read_plan_json(&raw).unwrap();
        assert_eq!(summary.resources[0].action, ChangeAction::Unrecognised);
        assert_eq!(summary.resources[0].engine_actions, ["explode", "create"]);
        assert_eq!(summary.resources[1].action, ChangeAction::Update);
        let text = summary.render_text();
        assert!(
            text.contains("action not recognised by Forgeway (engine actions: explode, create)"),
            "{text}"
        );
        assert!(text.contains("input: \"a\" -> \"b\""), "{text}");
        assert!(text.ends_with("1 to update, 0 to replace, 0 to delete, 1 not recognised.\n"));
    }

    #[test]
    fn long_strings_that_differ_only_near_the_end_render_differently() {
        let long = "x".repeat(200);
        let attrs = attributes(&plan(json!([update(
            "terraform_data.l",
            json!({"input": format!("{long}A")}),
            json!({"input": format!("{long}B")}),
            json!({})
        )])));
        let (_, before, after) = &attrs[0];
        assert_ne!(before, after);
        assert!(
            before.as_deref().unwrap().ends_with("A\" (201 chars)"),
            "{before:?}"
        );
    }

    #[test]
    fn json_that_is_not_a_plan_is_rejected() {
        assert!(read_plan_json("{not json").is_err());
        assert!(read_plan_json("[]").is_err());
        // `show -json` of a state, not a plan.
        assert!(read_plan_json(r#"{"format_version":"1.0","values":{}}"#).is_err());
    }

    #[test]
    fn markdown_fence_outlasts_backticks_inside_values() {
        let raw = plan(json!([update(
            "terraform_data.doc",
            json!({"input": "a"}),
            json!({"input": "```` x"}),
            json!({})
        )]));
        let md = read_plan_json(&raw).unwrap().render_markdown();
        assert!(md.contains("`````text\n"), "{md}");
    }
}
