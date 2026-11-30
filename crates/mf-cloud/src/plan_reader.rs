//! Plan reader: turns the JSON plan from `tofu show -json` / `terraform show -json` (the
//! engine interface of `product-plan.md §3.2`) into a per-resource summary, rendered as
//! terminal text or as GitHub Markdown.
//!
//! A value is never rendered when it is marked sensitive on either side of its change, at
//! its own path or at any parent path; the summary only says that it changed. The JSON
//! form of the summary holds the same rendered strings, never the engine's raw values.

use std::collections::BTreeSet;
use std::fmt::Write as _;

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

/// A copy of a sensitive string inside a longer unmarked one is hidden only from this
/// length up; shorter ones would hide unrelated text.
const MIN_HIDDEN_SUBSTRING_CHARS: usize = 4;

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
    /// An action list Makefast does not know; the engine's own list is kept in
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
            Self::Unrecognised => "action not recognised by Makefast",
        }
    }
}

/// One attribute that differs between the current state and the plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttributeChange {
    /// Attribute path, e.g. `tags.Name` or `ingress[0].port`.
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
    /// Resources whose action list Makefast does not recognise.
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
        .ok_or_else(|| not_a_plan("resource change without an address"))?
        .to_string();
    let change = rc
        .get("change")
        .ok_or_else(|| not_a_plan(&format!("`{address}` has no change")))?;
    let previous_address = rc
        .get("previous_address")
        .and_then(Value::as_str)
        .map(str::to_string);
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
            .map(str::to_string),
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
/// move nor an import. A list Makefast does not know is [`ChangeAction::Unrecognised`],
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

/// The two sides hold the same value with the same sensitivity and nothing unknown.
fn sides_equal(b: &Side, a: &Side) -> bool {
    values_equal(b.value, a.value)
        && !mask_has_true(a.unknown)
        && (b.is_sensitive() || mask_has_true(b.sensitive))
            == (a.is_sensitive() || mask_has_true(a.sensitive))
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

/// Every string the plan marks sensitive, on either side of any change. Engines mark
/// sensitivity per attribute, so a copy of a secret in an unmarked attribute (as
/// `terraform_data` copies `input` into `output`) is not marked; these strings are hidden
/// wherever they appear.
#[derive(Default)]
struct Secrets {
    /// Longest first, so a secret that contains another is hidden whole.
    strings: Vec<String>,
}

impl Secrets {
    fn collect(plan: &serde_json::Map<String, Value>) -> Self {
        let resource_changes = plan
            .get("resource_changes")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|rc| rc.get("change"));
        let output_changes = plan
            .get("output_changes")
            .and_then(Value::as_object)
            .into_iter()
            .flat_map(|m| m.values());
        let mut secrets = Self::default();
        for change in resource_changes.chain(output_changes) {
            secrets.walk(
                Side::root(change.get("before"), change.get("before_sensitive"), None),
                Side::root(change.get("after"), change.get("after_sensitive"), None),
            );
        }
        secrets
            .strings
            .sort_by(|x, y| y.len().cmp(&x.len()).then_with(|| x.cmp(y)));
        secrets.strings.dedup();
        secrets
    }

    fn walk(&mut self, b: Side, a: Side) {
        if b.is_sensitive() || a.is_sensitive() {
            self.add_strings(b.value);
            self.add_strings(a.value);
            return;
        }
        let keys: BTreeSet<&String> = b
            .object_keys()
            .into_iter()
            .chain(a.object_keys())
            .flatten()
            .collect();
        for key in keys {
            self.walk(b.key(key), a.key(key));
        }
        for i in 0..b.list_len().unwrap_or(0).max(a.list_len().unwrap_or(0)) {
            self.walk(b.index(i), a.index(i));
        }
    }

    fn add_strings(&mut self, value: Option<&Value>) {
        match value {
            Some(Value::String(s)) if !s.is_empty() => self.strings.push(s.clone()),
            Some(Value::Object(m)) => m.values().for_each(|v| self.add_strings(Some(v))),
            Some(Value::Array(a)) => a.iter().for_each(|v| self.add_strings(Some(v))),
            _ => {}
        }
    }

    /// The string with every secret in it hidden; `None` when the whole string is one.
    fn hide(&self, s: &str) -> Option<String> {
        if self.strings.iter().any(|secret| secret == s) {
            return None;
        }
        let mut out = s.to_string();
        for secret in &self.strings {
            if secret.chars().count() >= MIN_HIDDEN_SUBSTRING_CHARS && out.contains(secret.as_str())
            {
                out = out.replace(secret.as_str(), SENSITIVE);
            }
        }
        Some(out)
    }
}

struct Differ<'s> {
    secrets: &'s Secrets,
    replace_paths: Vec<String>,
    out: Vec<AttributeChange>,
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
    differ.diff(String::new(), before, after);
    differ.out
}

impl Differ<'_> {
    fn push(&mut self, path: String, before: Shown, after: Shown) {
        let (before, after) = render_pair(&before, &after, self.secrets);
        let forces_replacement = self
            .replace_paths
            .iter()
            .any(|rp| path_within(&path, rp) || path_within(rp, &path));
        self.out.push(AttributeChange {
            path,
            before,
            after,
            forces_replacement,
        });
    }

    fn diff(&mut self, path: String, b: Side, a: Side) {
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
                self.diff(join_key(&path, key), b.key(key), a.key(key));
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

    fn leaf(&mut self, path: String, b: Side, a: Side) {
        if !values_equal(b.value, a.value) {
            self.push(path, Shown::of(&b), Shown::of(&a));
        }
    }

    /// Compares two lists by content: elements kept in order are skipped, so removing the
    /// first of three tags is one change, not three. Within a run of differences, a removed
    /// object is paired with the added object sharing most fields with it, the rest are
    /// paired in order, and each pair is compared attribute by attribute.
    fn diff_list(&mut self, path: &str, b: Side, a: Side, bl: usize, al: usize) {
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

    fn diff_run(&mut self, path: &str, b: Side, a: Side, removed: &[usize], added: &[usize]) {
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
                    self.diff(format!("{path}[{j}]"), b.index(i), a.index(j));
                }
                None => self.diff(format!("{path}[{i}]"), b.index(i), none),
            }
        }
        for k in free {
            let j = added[k];
            self.diff(format!("{path}[{j}]"), none, a.index(j));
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
/// string the plan marks sensitive elsewhere, replaced by `(sensitive)`.
fn render_masked(value: &Value, mask: Option<&Value>, secrets: &Secrets) -> String {
    if mask == Some(&Value::Bool(true)) {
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
                        Value::String(k.clone()),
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
                notes.push(format!("id {}", Value::String(id.clone())));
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
                let _ = writeln!(out, "        {}: {value}{forces}", a.path);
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
                // Too short to hide inside other text.
                ("note", s("\"abc\""), s("\"abcd\"")),
                // The whole value is a secret, whatever its length.
                ("pin", s(SENSITIVE), s("\"x\"")),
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
                ("l[0].cidr".to_string(), s("\"0.0.0.0/0\""), None),
                ("l[0].port".to_string(), s("80"), None),
                (
                    "l[0].cidr".to_string(),
                    s("\"10.0.0.0/8\""),
                    s("\"10.0.0.0/16\"")
                ),
            ]
        );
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
            text.contains("action not recognised by Makefast (engine actions: explode, create)"),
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
