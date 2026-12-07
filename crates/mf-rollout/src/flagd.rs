#![forbid(unsafe_code)]
//! `flagd`-Compatible Feature Flag Evaluator (JSONLogic + `fractional`, `sem_ver`,
//! `starts_with`, `ends_with`) and OpenFeature Remote Evaluation Protocol (OFREP)
//! HTTP Server (`product-plan.md §8`).

use std::collections::{BTreeMap, HashSet};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use bytes::Bytes;
use http::{header, Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use semver::{BuildMetadata, Version, VersionReq};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;
use tokio::sync::{oneshot, watch, Semaphore};
use tokio::task::{JoinHandle, JoinSet};

use crate::error::RolloutError;

const MAX_OFREP_BODY_BYTES: usize = 1024 * 1024;
const MAX_OFREP_CONCURRENT_CONNS: usize = 256;
const OFREP_HEADER_READ_TIMEOUT: Duration = Duration::from_secs(15);
const OFREP_BODY_READ_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_JSONLOGIC_DEPTH: usize = 64;
const MAX_JSONLOGIC_STEPS: usize = 10_000;
const MAX_CAT_OUTPUT_BYTES: usize = 256 * 1024;

/// Operational state of a `flagd` feature flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum FlagState {
    Enabled,
    Disabled,
}

/// Standard OpenFeature / OFREP evaluation resolution reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum FlagEvalReason {
    TargetingMatch,
    Static,
    Default,
    Disabled,
}

/// Single `flagd` feature flag definition inside [`FlagdConfig`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlagDefinition {
    pub state: FlagState,
    pub variants: BTreeMap<String, Value>,
    #[serde(rename = "defaultVariant", default)]
    pub default_variant: Option<String>,
    #[serde(default)]
    pub targeting: Option<Value>,
    #[serde(default)]
    pub metadata: BTreeMap<String, Value>,
}

/// Top-level `flagd` JSON configuration file schema (`$schema`, `$evaluators`, `flags`).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct FlagdConfig {
    #[serde(rename = "$schema", default)]
    pub schema: Option<String>,
    #[serde(rename = "$evaluators", default)]
    pub evaluators: BTreeMap<String, Value>,
    #[serde(default)]
    pub flags: BTreeMap<String, FlagDefinition>,
    #[serde(default)]
    pub metadata: BTreeMap<String, Value>,
}

impl FlagdConfig {
    /// Parses and validates a `flagd` JSON document.
    pub fn from_json_str(raw_json: &str) -> Result<Self, RolloutError> {
        let cfg: Self = serde_json::from_str(raw_json)?;
        cfg.validate()?;
        Ok(cfg)
    }

    /// Validates that every configured flag's `defaultVariant` (when non-null) references
    /// a defined key in `variants`, and that `$evaluators` / `$ref` graphs contain no cycles.
    pub fn validate(&self) -> Result<(), RolloutError> {
        for (key, def) in &self.flags {
            if key.trim().is_empty() {
                return Err(RolloutError::InvalidInput(
                    "flag key must not be empty".to_string(),
                ));
            }
            if let Some(ref dv) = def.default_variant {
                if !dv.is_empty() && !def.variants.contains_key(dv) {
                    return Err(RolloutError::InvalidInput(format!(
                        "flag `{key}` defaultVariant `{dv}` does not exist in `variants`"
                    )));
                }
            }
        }
        validate_evaluator_cycles(&self.evaluators)?;
        Ok(())
    }
}

fn validate_evaluator_cycles(evaluators: &BTreeMap<String, Value>) -> Result<(), RolloutError> {
    let mut deps: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for (name, expr) in evaluators {
        deps.insert(name.as_str(), collect_evaluator_refs(expr)?);
    }

    let mut visiting: HashSet<&str> = HashSet::new();
    let mut visited: HashSet<&str> = HashSet::new();
    let mut path: Vec<&str> = Vec::new();

    for name in evaluators.keys() {
        if !visited.contains(name.as_str()) {
            dfs_check_cycle(
                name.as_str(),
                &deps,
                &mut visiting,
                &mut visited,
                &mut path,
            )?;
        }
    }
    Ok(())
}

fn collect_evaluator_refs(expr: &Value) -> Result<Vec<String>, RolloutError> {
    let mut refs = Vec::new();
    let mut stack = vec![expr];
    while let Some(node) = stack.pop() {
        match node {
            Value::Array(items) => {
                for item in items.iter().rev() {
                    stack.push(item);
                }
            }
            Value::Object(obj) => {
                if obj.len() == 1 {
                    if let Some(raw_ref) = obj.get("$ref") {
                        let ref_name = raw_ref.as_str().ok_or_else(|| {
                            RolloutError::InvalidInput("`$ref` target must be a string".to_string())
                        })?;
                        refs.push(ref_name.to_string());
                        continue;
                    }
                }
                for val in obj.values() {
                    stack.push(val);
                }
            }
            _ => {}
        }
    }
    Ok(refs)
}

fn dfs_check_cycle<'a>(
    node: &'a str,
    deps: &'a BTreeMap<&'a str, Vec<String>>,
    visiting: &mut HashSet<&'a str>,
    visited: &mut HashSet<&'a str>,
    path: &mut Vec<&'a str>,
) -> Result<(), RolloutError> {
    visiting.insert(node);
    path.push(node);

    if let Some(children) = deps.get(node) {
        for child in children {
            let child_str = child.as_str();
            if visiting.contains(child_str) {
                let mut cycle: Vec<&str> = path
                    .iter()
                    .copied()
                    .skip_while(|&p| p != child_str)
                    .collect();
                cycle.push(child_str);
                return Err(RolloutError::InvalidInput(format!(
                    "cyclic `$evaluators` reference detected: {}",
                    cycle.join(" -> ")
                )));
            }
            if !visited.contains(child_str) {
                if let Some((&next_key, _)) = deps.get_key_value(child_str) {
                    dfs_check_cycle(next_key, deps, visiting, visited, path)?;
                }
            }
        }
    }

    path.pop();
    visiting.remove(node);
    visited.insert(node);
    Ok(())
}

/// Single flag evaluation payload conforming to the OpenFeature Remote Evaluation Protocol (OFREP).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlagEvaluationResult {
    pub key: String,
    pub value: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
    pub reason: FlagEvalReason,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, Value>,
}

/// Bulk evaluation response returned by `POST /ofrep/v1/evaluate/flags`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OfrepBulkEvaluationResponse {
    pub flags: Vec<FlagEvaluationResult>,
}

/// Thread-safe, hot-reloadable `flagd` JSONLogic + custom-operator feature flag evaluator.
#[derive(Clone, Debug)]
pub struct FlagEvaluator {
    config: Arc<RwLock<FlagdConfig>>,
}

impl FlagEvaluator {
    /// Creates an evaluator from a validated [`FlagdConfig`].
    pub fn new(config: FlagdConfig) -> Result<Self, RolloutError> {
        config.validate()?;
        Ok(Self {
            config: Arc::new(RwLock::new(config)),
        })
    }

    /// Parses a `flagd` JSON string into a [`FlagEvaluator`].
    pub fn from_json_str(raw_json: &str) -> Result<Self, RolloutError> {
        let cfg = FlagdConfig::from_json_str(raw_json)?;
        Self::new(cfg)
    }

    /// Atomically replaces the active [`FlagdConfig`] after validation.
    pub fn reload_json(&self, raw_json: &str) -> Result<(), RolloutError> {
        let next = FlagdConfig::from_json_str(raw_json)?;
        let mut guard = self
            .config
            .write()
            .map_err(|e| RolloutError::LockPoisoned(e.to_string()))?;
        *guard = next;
        Ok(())
    }

    /// Evaluates a single flag `flag_key` against an OpenFeature evaluation `context` JSON object.
    pub fn evaluate_flag(
        &self,
        flag_key: &str,
        context: &Value,
    ) -> Result<FlagEvaluationResult, RolloutError> {
        let guard = self
            .config
            .read()
            .map_err(|e| RolloutError::LockPoisoned(e.to_string()))?;
        let def = guard
            .flags
            .get(flag_key)
            .ok_or_else(|| RolloutError::NotFound(format!("flag `{flag_key}` not found")))?;
        evaluate_definition(flag_key, def, &guard.evaluators, context)
    }

    /// Evaluates all configured flags in deterministic key order against `context`.
    pub fn evaluate_all(&self, context: &Value) -> Result<Vec<FlagEvaluationResult>, RolloutError> {
        let guard = self
            .config
            .read()
            .map_err(|e| RolloutError::LockPoisoned(e.to_string()))?;
        let mut results = Vec::with_capacity(guard.flags.len());
        for (key, def) in &guard.flags {
            results.push(evaluate_definition(key, def, &guard.evaluators, context)?);
        }
        Ok(results)
    }
}

fn evaluate_definition(
    flag_key: &str,
    def: &FlagDefinition,
    shared_evaluators: &BTreeMap<String, Value>,
    raw_context: &Value,
) -> Result<FlagEvaluationResult, RolloutError> {
    let resolve_default = |reason: FlagEvalReason| -> FlagEvaluationResult {
        match &def.default_variant {
            Some(dv) if !dv.is_empty() => {
                let val = def.variants.get(dv).cloned().unwrap_or(Value::Null);
                FlagEvaluationResult {
                    key: flag_key.to_string(),
                    value: val,
                    variant: Some(dv.clone()),
                    reason,
                    metadata: def.metadata.clone(),
                }
            }
            _ => FlagEvaluationResult {
                key: flag_key.to_string(),
                value: Value::Null,
                variant: None,
                reason,
                metadata: def.metadata.clone(),
            },
        }
    };

    if def.state == FlagState::Disabled {
        return Ok(resolve_default(FlagEvalReason::Disabled));
    }

    let has_active_targeting = match &def.targeting {
        None | Some(Value::Null) => false,
        Some(Value::Object(map)) => !map.is_empty(),
        Some(_) => true,
    };

    if !has_active_targeting {
        return Ok(resolve_default(FlagEvalReason::Static));
    }

    let enriched_ctx = enrich_flagd_context(flag_key, raw_context);
    let rule = def.targeting.as_ref().expect("checked non-empty targeting");
    let mut budget = EvalBudget::new();
    let eval_out = eval_json_logic(rule, &enriched_ctx, flag_key, shared_evaluators, 0, &mut budget)?;

    match eval_out {
        Value::Null => Ok(resolve_default(FlagEvalReason::Default)),
        Value::String(variant_name) => {
            if let Some(val) = def.variants.get(&variant_name) {
                Ok(FlagEvaluationResult {
                    key: flag_key.to_string(),
                    value: val.clone(),
                    variant: Some(variant_name),
                    reason: FlagEvalReason::TargetingMatch,
                    metadata: def.metadata.clone(),
                })
            } else {
                Ok(resolve_default(FlagEvalReason::Default))
            }
        }
        other => {
            // If a targeting rule returned a boolean/primitive matching `"true"` / `"false"` variant keys:
            let candidate_key = match &other {
                Value::Bool(b) => Some(b.to_string()),
                _ => None,
            };
            if let Some(k) = candidate_key {
                if let Some(val) = def.variants.get(&k) {
                    return Ok(FlagEvaluationResult {
                        key: flag_key.to_string(),
                        value: val.clone(),
                        variant: Some(k),
                        reason: FlagEvalReason::TargetingMatch,
                        metadata: def.metadata.clone(),
                    });
                }
            }
            Ok(resolve_default(FlagEvalReason::Default))
        }
    }
}

fn enrich_flagd_context(flag_key: &str, raw_context: &Value) -> Value {
    let mut map = match raw_context {
        Value::Object(m) => m.clone(),
        _ => Map::new(),
    };
    map.insert(
        "$flagd".to_string(),
        json!({
            "flagKey": flag_key,
        }),
    );
    Value::Object(map)
}

// ===========================================================================
// JSONLogic + `flagd` Custom Operators (`fractional`, `sem_ver`, `starts_with`, `ends_with`)
// ===========================================================================

struct EvalBudget {
    steps_remaining: usize,
}

impl EvalBudget {
    fn new() -> Self {
        Self {
            steps_remaining: MAX_JSONLOGIC_STEPS,
        }
    }

    fn tick(&mut self) -> Result<(), RolloutError> {
        if self.steps_remaining == 0 {
            return Err(RolloutError::InvalidInput(format!(
                "flagd targeting expression exceeded maximum evaluation step budget ({MAX_JSONLOGIC_STEPS})"
            )));
        }
        self.steps_remaining -= 1;
        Ok(())
    }
}

fn eval_json_logic(
    expr: &Value,
    ctx: &Value,
    flag_key: &str,
    shared_evaluators: &BTreeMap<String, Value>,
    depth: usize,
    budget: &mut EvalBudget,
) -> Result<Value, RolloutError> {
    budget.tick()?;
    if depth > MAX_JSONLOGIC_DEPTH {
        return Err(RolloutError::InvalidInput(
            "flagd targeting expression exceeded maximum nesting depth".to_string(),
        ));
    }

    match expr {
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(eval_json_logic(
                    item,
                    ctx,
                    flag_key,
                    shared_evaluators,
                    depth + 1,
                    budget,
                )?);
            }
            Ok(Value::Array(out))
        }
        Value::Object(obj) if obj.len() == 1 => {
            let (op, raw_arg) = obj.iter().next().expect("len == 1");
            if op == "$ref" {
                let ref_name = raw_arg.as_str().ok_or_else(|| {
                    RolloutError::InvalidInput("`$ref` target must be a string".to_string())
                })?;
                let target = shared_evaluators.get(ref_name).ok_or_else(|| {
                    RolloutError::InvalidInput(format!(
                        "unknown `$evaluators` reference `{ref_name}`"
                    ))
                })?;
                return eval_json_logic(
                    target,
                    ctx,
                    flag_key,
                    shared_evaluators,
                    depth + 1,
                    budget,
                );
            }
            eval_operator(
                op,
                raw_arg,
                ctx,
                flag_key,
                shared_evaluators,
                depth + 1,
                budget,
            )
        }
        // Multi-key or empty JSON objects and scalar literals evaluate to themselves.
        other => Ok(other.clone()),
    }
}

fn eval_operator(
    op: &str,
    raw_arg: &Value,
    ctx: &Value,
    flag_key: &str,
    shared_evaluators: &BTreeMap<String, Value>,
    depth: usize,
    budget: &mut EvalBudget,
) -> Result<Value, RolloutError> {
    match op {
        "var" => eval_var(raw_arg, ctx, flag_key, shared_evaluators, depth, budget),
        "if" | "?:" => {
            let args = as_arg_slice(raw_arg);
            let mut i = 0usize;
            while i + 1 < args.len() {
                let cond =
                    eval_json_logic(&args[i], ctx, flag_key, shared_evaluators, depth, budget)?;
                if json_truthy(&cond) {
                    return eval_json_logic(
                        &args[i + 1],
                        ctx,
                        flag_key,
                        shared_evaluators,
                        depth,
                        budget,
                    );
                }
                i += 2;
            }
            if i < args.len() {
                eval_json_logic(&args[i], ctx, flag_key, shared_evaluators, depth, budget)
            } else {
                Ok(Value::Null)
            }
        }
        "and" => {
            let args = as_arg_slice(raw_arg);
            if args.is_empty() {
                return Ok(Value::Bool(true));
            }
            let mut last = Value::Bool(true);
            for item in args {
                last = eval_json_logic(item, ctx, flag_key, shared_evaluators, depth, budget)?;
                if !json_truthy(&last) {
                    return Ok(last);
                }
            }
            Ok(last)
        }
        "or" => {
            let args = as_arg_slice(raw_arg);
            if args.is_empty() {
                return Ok(Value::Bool(false));
            }
            let mut last = Value::Bool(false);
            for item in args {
                last = eval_json_logic(item, ctx, flag_key, shared_evaluators, depth, budget)?;
                if json_truthy(&last) {
                    return Ok(last);
                }
            }
            Ok(last)
        }
        "!" => {
            let args = as_arg_slice(raw_arg);
            let target = match args.first() {
                Some(first) => {
                    eval_json_logic(first, ctx, flag_key, shared_evaluators, depth, budget)?
                }
                None => Value::Null,
            };
            Ok(Value::Bool(!json_truthy(&target)))
        }
        "!!" => {
            let args = as_arg_slice(raw_arg);
            let target = match args.first() {
                Some(first) => {
                    eval_json_logic(first, ctx, flag_key, shared_evaluators, depth, budget)?
                }
                None => Value::Null,
            };
            Ok(Value::Bool(json_truthy(&target)))
        }
        "==" => {
            let (lhs, rhs) =
                eval_binary_args(raw_arg, ctx, flag_key, shared_evaluators, depth, budget)?;
            Ok(Value::Bool(json_loose_eq(&lhs, &rhs)))
        }
        "===" => {
            let (lhs, rhs) =
                eval_binary_args(raw_arg, ctx, flag_key, shared_evaluators, depth, budget)?;
            Ok(Value::Bool(json_strict_eq(&lhs, &rhs)))
        }
        "!=" => {
            let (lhs, rhs) =
                eval_binary_args(raw_arg, ctx, flag_key, shared_evaluators, depth, budget)?;
            Ok(Value::Bool(!json_loose_eq(&lhs, &rhs)))
        }
        "!==" => {
            let (lhs, rhs) =
                eval_binary_args(raw_arg, ctx, flag_key, shared_evaluators, depth, budget)?;
            Ok(Value::Bool(!json_strict_eq(&lhs, &rhs)))
        }
        "<" | "<=" | ">" | ">=" => {
            let args = as_arg_slice(raw_arg);
            if args.len() == 3 && matches!(op, "<" | "<=") {
                let a =
                    eval_json_logic(&args[0], ctx, flag_key, shared_evaluators, depth, budget)?;
                let b =
                    eval_json_logic(&args[1], ctx, flag_key, shared_evaluators, depth, budget)?;
                let c =
                    eval_json_logic(&args[2], ctx, flag_key, shared_evaluators, depth, budget)?;
                let ok = compare_json_ord(&a, &b, op) && compare_json_ord(&b, &c, op);
                return Ok(Value::Bool(ok));
            }
            let (lhs, rhs) =
                eval_binary_args(raw_arg, ctx, flag_key, shared_evaluators, depth, budget)?;
            Ok(Value::Bool(compare_json_ord(&lhs, &rhs, op)))
        }
        "in" => {
            let (needle, haystack) =
                eval_binary_args(raw_arg, ctx, flag_key, shared_evaluators, depth, budget)?;
            let found = match haystack {
                Value::Array(items) => items.iter().any(|el| json_loose_eq(&needle, el)),
                Value::String(s) => match needle {
                    Value::String(sub) => s.contains(sub.as_str()),
                    _ => false,
                },
                Value::Object(map) => match needle {
                    Value::String(k) => map.contains_key(&k),
                    _ => false,
                },
                _ => false,
            };
            Ok(Value::Bool(found))
        }
        "cat" => {
            let args = as_arg_slice(raw_arg);
            let mut buf = String::new();
            for item in args {
                let v = eval_json_logic(item, ctx, flag_key, shared_evaluators, depth, budget)?;
                if let Some(s) = value_to_scalar_string(&v) {
                    if buf.len().saturating_add(s.len()) > MAX_CAT_OUTPUT_BYTES {
                        return Err(RolloutError::InvalidInput(format!(
                            "`cat` output exceeded maximum allowed size ({MAX_CAT_OUTPUT_BYTES} bytes)"
                        )));
                    }
                    buf.push_str(&s);
                }
            }
            Ok(Value::String(buf))
        }
        "starts_with" => {
            let (lhs, rhs) =
                eval_binary_args(raw_arg, ctx, flag_key, shared_evaluators, depth, budget)?;
            match (lhs, rhs) {
                (Value::String(a), Value::String(b)) => Ok(Value::Bool(a.starts_with(b.as_str()))),
                _ => Ok(Value::Bool(false)),
            }
        }
        "ends_with" => {
            let (lhs, rhs) =
                eval_binary_args(raw_arg, ctx, flag_key, shared_evaluators, depth, budget)?;
            match (lhs, rhs) {
                (Value::String(a), Value::String(b)) => Ok(Value::Bool(a.ends_with(b.as_str()))),
                _ => Ok(Value::Bool(false)),
            }
        }
        "sem_ver" => eval_sem_ver(raw_arg, ctx, flag_key, shared_evaluators, depth, budget),
        "fractional" => eval_fractional(raw_arg, ctx, flag_key, shared_evaluators, depth, budget),
        other => Err(RolloutError::InvalidInput(format!(
            "unsupported flagd JSONLogic operator `{other}`"
        ))),
    }
}

fn eval_var(
    raw_arg: &Value,
    ctx: &Value,
    flag_key: &str,
    shared_evaluators: &BTreeMap<String, Value>,
    depth: usize,
    budget: &mut EvalBudget,
) -> Result<Value, RolloutError> {
    let (path_val, default_val) = match raw_arg {
        Value::Array(arr) => {
            let p = match arr.first() {
                Some(v) => eval_json_logic(v, ctx, flag_key, shared_evaluators, depth, budget)?,
                None => return Ok(ctx.clone()),
            };
            let d = match arr.get(1) {
                Some(v) => eval_json_logic(v, ctx, flag_key, shared_evaluators, depth, budget)?,
                None => Value::Null,
            };
            (p, d)
        }
        single => (
            eval_json_logic(single, ctx, flag_key, shared_evaluators, depth, budget)?,
            Value::Null,
        ),
    };

    match path_val {
        Value::Null => Ok(ctx.clone()),
        Value::String(s) if s.is_empty() => Ok(ctx.clone()),
        Value::String(path) => Ok(lookup_dotted_path(ctx, &path).unwrap_or(default_val)),
        Value::Number(n) => {
            if let Some(idx) = n.as_u64() {
                if let Value::Array(arr) = ctx {
                    return Ok(arr.get(idx as usize).cloned().unwrap_or(default_val));
                }
            }
            Ok(default_val)
        }
        _ => Ok(default_val),
    }
}

fn lookup_dotted_path(root: &Value, path: &str) -> Option<Value> {
    if let Value::Object(top) = root {
        if let Some(direct) = top.get(path) {
            if !direct.is_null() {
                return Some(direct.clone());
            }
        }
    }

    let mut cur = root;
    for seg in path.split('.') {
        match cur {
            Value::Object(map) => {
                cur = map.get(seg)?;
            }
            Value::Array(arr) => {
                let idx: usize = seg.parse().ok()?;
                cur = arr.get(idx)?;
            }
            _ => return None,
        }
    }
    if cur.is_null() {
        None
    } else {
        Some(cur.clone())
    }
}

fn parse_semver_without_build(raw: &str) -> Option<Version> {
    let mut ver = Version::parse(raw).ok()?;
    // SemVer 2.0.0 §10: build metadata MUST be ignored when determining version precedence/equality.
    ver.build = BuildMetadata::EMPTY;
    Some(ver)
}

fn eval_sem_ver(
    raw_arg: &Value,
    ctx: &Value,
    flag_key: &str,
    shared_evaluators: &BTreeMap<String, Value>,
    depth: usize,
    budget: &mut EvalBudget,
) -> Result<Value, RolloutError> {
    let args = raw_arg.as_array().ok_or_else(|| {
        RolloutError::InvalidInput("`sem_ver` expects a 3-element array".to_string())
    })?;
    if args.len() != 3 {
        return Err(RolloutError::InvalidInput(format!(
            "`sem_ver` expects `[version, operator, target]`, got {} elements",
            args.len()
        )));
    }

    let lhs_val = eval_json_logic(&args[0], ctx, flag_key, shared_evaluators, depth, budget)?;
    let op_val = eval_json_logic(&args[1], ctx, flag_key, shared_evaluators, depth, budget)?;
    let rhs_val = eval_json_logic(&args[2], ctx, flag_key, shared_evaluators, depth, budget)?;

    let (Some(lhs_raw), Some(op_str), Some(rhs_raw)) =
        (lhs_val.as_str(), op_val.as_str(), rhs_val.as_str())
    else {
        return Ok(Value::Bool(false));
    };

    let lhs_clean = lhs_raw
        .trim()
        .strip_prefix('v')
        .unwrap_or_else(|| lhs_raw.trim());
    let rhs_clean = rhs_raw
        .trim()
        .strip_prefix('v')
        .unwrap_or_else(|| rhs_raw.trim());

    let Some(lhs_ver) = parse_semver_without_build(lhs_clean) else {
        return Ok(Value::Bool(false));
    };

    match op_str.trim() {
        "=" | "==" => {
            let Some(rhs_ver) = parse_semver_without_build(rhs_clean) else {
                return Ok(Value::Bool(false));
            };
            Ok(Value::Bool(lhs_ver == rhs_ver))
        }
        "!=" => {
            let Some(rhs_ver) = parse_semver_without_build(rhs_clean) else {
                return Ok(Value::Bool(false));
            };
            Ok(Value::Bool(lhs_ver != rhs_ver))
        }
        "<" => {
            let Some(rhs_ver) = parse_semver_without_build(rhs_clean) else {
                return Ok(Value::Bool(false));
            };
            Ok(Value::Bool(lhs_ver < rhs_ver))
        }
        "<=" => {
            let Some(rhs_ver) = parse_semver_without_build(rhs_clean) else {
                return Ok(Value::Bool(false));
            };
            Ok(Value::Bool(lhs_ver <= rhs_ver))
        }
        ">" => {
            let Some(rhs_ver) = parse_semver_without_build(rhs_clean) else {
                return Ok(Value::Bool(false));
            };
            Ok(Value::Bool(lhs_ver > rhs_ver))
        }
        ">=" => {
            let Some(rhs_ver) = parse_semver_without_build(rhs_clean) else {
                return Ok(Value::Bool(false));
            };
            Ok(Value::Bool(lhs_ver >= rhs_ver))
        }
        op @ ("^" | "~") => {
            if rhs_clean.is_empty()
                || rhs_clean.contains(',')
                || rhs_clean.chars().any(char::is_whitespace)
                || rhs_clean.contains(['<', '>', '=', '^', '~', '*', '|', '&'])
            {
                return Err(RolloutError::InvalidInput(format!(
                    "invalid `sem_ver` target `{rhs_raw}`: commas, whitespace, and compound operators are not allowed"
                )));
            }
            // Strip SemVer build metadata from target before building VersionReq.
            let rhs_target = match parse_semver_without_build(rhs_clean) {
                Some(v) => v.to_string(),
                None => rhs_clean.to_string(),
            };
            let req_str = format!("{op}{rhs_target}");
            let Ok(req) = VersionReq::parse(&req_str) else {
                return Ok(Value::Bool(false));
            };
            if req.comparators.len() != 1 {
                return Err(RolloutError::InvalidInput(format!(
                    "invalid compound `sem_ver` requirement `{rhs_raw}`"
                )));
            }
            Ok(Value::Bool(req.matches(&lhs_ver)))
        }
        other => Err(RolloutError::InvalidInput(format!(
            "unsupported `sem_ver` operator `{other}`"
        ))),
    }
}

/// Computes standard MurmurHash3 x86 32-bit (`murmurhash3_x86_32`) with `seed`.
///
/// Matches the OpenFeature `flagd` fractional operator hash algorithm (seed `0`).
pub fn murmurhash3_x86_32(data: &[u8], seed: u32) -> u32 {
    const C1: u32 = 0xcc9e_2d51;
    const C2: u32 = 0x1b87_3593;

    let mut h1 = seed;
    let nblocks = data.len() / 4;

    for i in 0..nblocks {
        let offset = i * 4;
        let mut k1 = u32::from_le_bytes([
            data[offset],
            data[offset + 1],
            data[offset + 2],
            data[offset + 3],
        ]);
        k1 = k1.wrapping_mul(C1);
        k1 = k1.rotate_left(15);
        k1 = k1.wrapping_mul(C2);

        h1 ^= k1;
        h1 = h1.rotate_left(13);
        h1 = h1.wrapping_mul(5).wrapping_add(0xe654_6b64);
    }

    let tail = &data[nblocks * 4..];
    let mut k1: u32 = 0;
    match tail.len() {
        3 => {
            k1 ^= (tail[2] as u32) << 16;
            k1 ^= (tail[1] as u32) << 8;
            k1 ^= tail[0] as u32;
            k1 = k1.wrapping_mul(C1);
            k1 = k1.rotate_left(15);
            k1 = k1.wrapping_mul(C2);
            h1 ^= k1;
        }
        2 => {
            k1 ^= (tail[1] as u32) << 8;
            k1 ^= tail[0] as u32;
            k1 = k1.wrapping_mul(C1);
            k1 = k1.rotate_left(15);
            k1 = k1.wrapping_mul(C2);
            h1 ^= k1;
        }
        1 => {
            k1 ^= tail[0] as u32;
            k1 = k1.wrapping_mul(C1);
            k1 = k1.rotate_left(15);
            k1 = k1.wrapping_mul(C2);
            h1 ^= k1;
        }
        _ => {}
    }

    h1 ^= data.len() as u32;
    h1 ^= h1 >> 16;
    h1 = h1.wrapping_mul(0x85eb_ca6b);
    h1 ^= h1 >> 13;
    h1 = h1.wrapping_mul(0xc2b2_ae35);
    h1 ^= h1 >> 16;
    h1
}

/// Evaluates `flagd` `fractional` bucketing:
/// `[bucket_prop_expr_optional, ["variantA", weightA], ["variantB", weightB], ...]`
/// hashing the bucketing key deterministically via MurmurHash3 x86 32-bit (seed 0)
/// per the OpenFeature `flagd` specification.
fn eval_fractional(
    raw_arg: &Value,
    ctx: &Value,
    flag_key: &str,
    shared_evaluators: &BTreeMap<String, Value>,
    depth: usize,
    budget: &mut EvalBudget,
) -> Result<Value, RolloutError> {
    let args = raw_arg.as_array().ok_or_else(|| {
        RolloutError::InvalidInput("`fractional` expects an array of arguments".to_string())
    })?;
    if args.is_empty() {
        return Ok(Value::Null);
    }

    let first_is_bucket = is_fractional_bucket_tuple(&args[0]);
    let (seed_string, bucket_slice) = if first_is_bucket {
        let Some(tk) =
            lookup_dotted_path(ctx, "targetingKey").and_then(|v| value_to_scalar_string(&v))
        else {
            return Ok(Value::Null);
        };
        if tk.is_empty() {
            return Ok(Value::Null);
        }
        // Per flagd spec: default bucketing key is concat(flagKey, targetingKey).
        (format!("{flag_key}{tk}"), &args[..])
    } else {
        let evaluated =
            eval_json_logic(&args[0], ctx, flag_key, shared_evaluators, depth, budget)?;
        let Some(prop_str) = value_to_scalar_string(&evaluated).filter(|s| !s.is_empty()) else {
            return Ok(Value::Null);
        };
        (prop_str, &args[1..])
    };

    if bucket_slice.is_empty() {
        return Ok(Value::Null);
    }

    let mut parsed_buckets: Vec<(String, f64)> = Vec::with_capacity(bucket_slice.len());
    let mut total_weight = 0.0f64;

    for entry in bucket_slice {
        let tuple = entry.as_array().ok_or_else(|| {
            RolloutError::InvalidInput(
                "`fractional` bucket entry must be `[variant, weight]`".to_string(),
            )
        })?;
        if tuple.is_empty() || tuple.len() > 2 {
            return Err(RolloutError::InvalidInput(
                "`fractional` bucket entry must have 1 or 2 elements (`[variant]` or `[variant, weight]`)"
                    .to_string(),
            ));
        }
        let variant_val =
            eval_json_logic(&tuple[0], ctx, flag_key, shared_evaluators, depth, budget)?;
        let variant_name = variant_val.as_str().ok_or_else(|| {
            RolloutError::InvalidInput(
                "`fractional` bucket variant name must evaluate to a string".to_string(),
            )
        })?;
        let weight = match tuple.get(1) {
            Some(w_expr) => {
                let w_val =
                    eval_json_logic(w_expr, ctx, flag_key, shared_evaluators, depth, budget)?;
                w_val.as_f64().ok_or_else(|| {
                    RolloutError::InvalidInput(format!(
                        "`fractional` bucket `{variant_name}` weight must be a finite number"
                    ))
                })?
            }
            None => 1.0,
        };
        if !weight.is_finite() || weight < 0.0 {
            return Err(RolloutError::InvalidInput(format!(
                "invalid negative or non-finite weight in `fractional` bucket `{variant_name}`"
            )));
        }
        if weight > 0.0 {
            total_weight += weight;
            if !total_weight.is_finite() {
                return Err(RolloutError::InvalidInput(
                    "`fractional` total weight overflowed to non-finite value".to_string(),
                ));
            }
            parsed_buckets.push((variant_name.to_string(), weight));
        }
    }

    if !total_weight.is_finite() {
        return Err(RolloutError::InvalidInput(
            "`fractional` total weight must be finite".to_string(),
        ));
    }
    if total_weight <= 0.0 || parsed_buckets.is_empty() {
        return Ok(Value::Null);
    }

    // Per OpenFeature `flagd` spec:
    //   hashValue = int32(murmurhash3_x86_32(bucketingKey, seed=0))
    //   hashRatio = abs(float64(hashValue)) / float64(i32::MAX) * 100.0
    //   ticket    = (hashRatio / 100.0) * totalWeight
    // Cast `hash_i32` to `f64` BEFORE `.abs()` so `i32::MIN` never overflows.
    let hash_i32 = murmurhash3_x86_32(seed_string.as_bytes(), 0) as i32;
    let hash_ratio = ((hash_i32 as f64).abs() / (i32::MAX as f64)).min(1.0);
    let ticket = hash_ratio * total_weight;

    let mut cumulative = 0.0f64;
    for (idx, (variant_name, weight)) in parsed_buckets.iter().enumerate() {
        cumulative += *weight;
        if ticket < cumulative || idx + 1 == parsed_buckets.len() {
            return Ok(Value::String(variant_name.clone()));
        }
    }

    Ok(Value::Null)
}

/// Distinguishes a `[variant, weight?]` bucket tuple (which is always a JSON array,
/// even when its variant or weight is a dynamic JSONLogic expression) from an optional
/// bucketing-key expression (which is a string/scalar or JSONLogic operator object such
/// as `{"var": "..."}` or `{"cat": [...]}`).
fn is_fractional_bucket_tuple(val: &Value) -> bool {
    val.is_array()
}

fn as_arg_slice(raw_arg: &Value) -> &[Value] {
    match raw_arg {
        Value::Array(items) => items.as_slice(),
        single => std::slice::from_ref(single),
    }
}

fn eval_binary_args(
    raw_arg: &Value,
    ctx: &Value,
    flag_key: &str,
    shared_evaluators: &BTreeMap<String, Value>,
    depth: usize,
    budget: &mut EvalBudget,
) -> Result<(Value, Value), RolloutError> {
    let args = as_arg_slice(raw_arg);
    let lhs = match args.first() {
        Some(a) => eval_json_logic(a, ctx, flag_key, shared_evaluators, depth, budget)?,
        None => Value::Null,
    };
    let rhs = match args.get(1) {
        Some(b) => eval_json_logic(b, ctx, flag_key, shared_evaluators, depth, budget)?,
        None => Value::Null,
    };
    Ok((lhs, rhs))
}

fn json_truthy(val: &Value) -> bool {
    match val {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(arr) => !arr.is_empty(),
        Value::Object(_) => true,
    }
}

fn json_strict_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(na), Value::Number(nb)) => match (na.as_f64(), nb.as_f64()) {
            (Some(fa), Some(fb)) => fa == fb,
            _ => na == nb,
        },
        _ => a == b,
    }
}

fn json_loose_eq(a: &Value, b: &Value) -> bool {
    if json_strict_eq(a, b) {
        return true;
    }
    match (a, b) {
        (Value::Number(na), Value::String(sb)) | (Value::String(sb), Value::Number(na)) => {
            match (na.as_f64(), sb.trim().parse::<f64>()) {
                (Some(fa), Ok(fb)) => fa == fb,
                _ => false,
            }
        }
        _ => false,
    }
}

fn compare_json_ord(lhs: &Value, rhs: &Value, op: &str) -> bool {
    if let (Some(fa), Some(fb)) = (value_as_f64(lhs), value_as_f64(rhs)) {
        return match op {
            "<" => fa < fb,
            "<=" => fa <= fb,
            ">" => fa > fb,
            ">=" => fa >= fb,
            _ => false,
        };
    }
    if let (Value::String(sa), Value::String(sb)) = (lhs, rhs) {
        return match op {
            "<" => sa < sb,
            "<=" => sa <= sb,
            ">" => sa > sb,
            ">=" => sa >= sb,
            _ => false,
        };
    }
    false
}

fn value_as_f64(val: &Value) -> Option<f64> {
    match val {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

fn value_to_scalar_string(val: &Value) -> Option<String> {
    match val {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

// ===========================================================================
// OpenFeature Remote Evaluation Protocol (OFREP) HTTP Server
// ===========================================================================

/// Trait allowing [`start_flagd_ofrep_server`] to accept `FlagEvaluator`, `Arc<FlagEvaluator>`,
/// `Arc<RwLock<FlagEvaluator>>`, or `Arc<Mutex<FlagEvaluator>>` ergonomically.
pub trait SharedFlagdBackend: Send + Sync + 'static {
    fn eval_single(&self, key: &str, context: &Value)
        -> Result<FlagEvaluationResult, RolloutError>;
    fn eval_bulk(&self, context: &Value) -> Result<Vec<FlagEvaluationResult>, RolloutError>;
}

impl SharedFlagdBackend for FlagEvaluator {
    fn eval_single(
        &self,
        key: &str,
        context: &Value,
    ) -> Result<FlagEvaluationResult, RolloutError> {
        self.evaluate_flag(key, context)
    }

    fn eval_bulk(&self, context: &Value) -> Result<Vec<FlagEvaluationResult>, RolloutError> {
        self.evaluate_all(context)
    }
}

impl SharedFlagdBackend for Arc<FlagEvaluator> {
    fn eval_single(
        &self,
        key: &str,
        context: &Value,
    ) -> Result<FlagEvaluationResult, RolloutError> {
        self.as_ref().evaluate_flag(key, context)
    }

    fn eval_bulk(&self, context: &Value) -> Result<Vec<FlagEvaluationResult>, RolloutError> {
        self.as_ref().evaluate_all(context)
    }
}

impl SharedFlagdBackend for Arc<RwLock<FlagEvaluator>> {
    fn eval_single(
        &self,
        key: &str,
        context: &Value,
    ) -> Result<FlagEvaluationResult, RolloutError> {
        let guard = self
            .read()
            .map_err(|e| RolloutError::LockPoisoned(e.to_string()))?;
        guard.evaluate_flag(key, context)
    }

    fn eval_bulk(&self, context: &Value) -> Result<Vec<FlagEvaluationResult>, RolloutError> {
        let guard = self
            .read()
            .map_err(|e| RolloutError::LockPoisoned(e.to_string()))?;
        guard.evaluate_all(context)
    }
}

impl SharedFlagdBackend for Arc<Mutex<FlagEvaluator>> {
    fn eval_single(
        &self,
        key: &str,
        context: &Value,
    ) -> Result<FlagEvaluationResult, RolloutError> {
        let guard = self
            .lock()
            .map_err(|e| RolloutError::LockPoisoned(e.to_string()))?;
        guard.evaluate_flag(key, context)
    }

    fn eval_bulk(&self, context: &Value) -> Result<Vec<FlagEvaluationResult>, RolloutError> {
        let guard = self
            .lock()
            .map_err(|e| RolloutError::LockPoisoned(e.to_string()))?;
        guard.evaluate_all(context)
    }
}

/// Handle to a running OFREP HTTP server started via [`start_flagd_ofrep_server`].
pub struct FlagdOfrepServerHandle {
    pub local_addr: SocketAddr,
    shutdown_tx: Option<oneshot::Sender<()>>,
    join_handle: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for FlagdOfrepServerHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FlagdOfrepServerHandle")
            .field("local_addr", &self.local_addr)
            .finish_non_exhaustive()
    }
}

impl FlagdOfrepServerHandle {
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(jh) = self.join_handle.take() {
            let _ = jh.await;
        }
    }
}

impl Drop for FlagdOfrepServerHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

/// Configuration options for the hardened OFREP HTTP server.
#[derive(Debug, Clone)]
pub struct FlagdOfrepServerConfig {
    /// Optional Bearer token required on `/ofrep/...` endpoints (constant-time verified).
    pub bearer_token: Option<String>,
    /// Maximum number of concurrent active TCP connections (default: 256).
    pub max_concurrent_connections: usize,
    /// HTTP/1 header read timeout to mitigate Slowloris attacks (default: 15s).
    pub header_read_timeout: Duration,
    /// HTTP request body read timeout (default: 30s).
    pub body_read_timeout: Duration,
}

impl Default for FlagdOfrepServerConfig {
    fn default() -> Self {
        Self {
            bearer_token: None,
            max_concurrent_connections: MAX_OFREP_CONCURRENT_CONNS,
            header_read_timeout: OFREP_HEADER_READ_TIMEOUT,
            body_read_timeout: OFREP_BODY_READ_TIMEOUT,
        }
    }
}

/// Binds `bind_addr` and serves OpenFeature Remote Evaluation Protocol (OFREP) endpoints:
/// - `POST /ofrep/v1/evaluate/flags/{key}`
/// - `POST /ofrep/v1/evaluate/flags`
/// - `GET /healthz`
pub async fn start_flagd_ofrep_server<E: SharedFlagdBackend>(
    bind_addr: SocketAddr,
    evaluator: E,
) -> Result<FlagdOfrepServerHandle, RolloutError> {
    start_flagd_ofrep_server_with_auth(bind_addr, evaluator, None).await
}

/// Binds `bind_addr` and serves OFREP endpoints with optional constant-time Bearer token
/// authentication (`Authorization: Bearer <token>`).
pub async fn start_flagd_ofrep_server_with_auth<E: SharedFlagdBackend>(
    bind_addr: SocketAddr,
    evaluator: E,
    bearer_token: Option<String>,
) -> Result<FlagdOfrepServerHandle, RolloutError> {
    let config = FlagdOfrepServerConfig {
        bearer_token,
        ..FlagdOfrepServerConfig::default()
    };
    start_flagd_ofrep_server_with_config(bind_addr, evaluator, config).await
}

/// Binds `bind_addr` and serves OFREP endpoints with explicit [`FlagdOfrepServerConfig`].
pub async fn start_flagd_ofrep_server_with_config<E: SharedFlagdBackend>(
    bind_addr: SocketAddr,
    evaluator: E,
    config: FlagdOfrepServerConfig,
) -> Result<FlagdOfrepServerHandle, RolloutError> {
    if config.max_concurrent_connections == 0 {
        return Err(RolloutError::InvalidInput(
            "OFREP max_concurrent_connections must be at least 1".to_string(),
        ));
    }
    let expected_token_hash: Option<[u8; 32]> = match config.bearer_token {
        Some(ref token) => {
            if token.trim().is_empty() {
                return Err(RolloutError::InvalidInput(
                    "OFREP bearer token must not be empty".to_string(),
                ));
            }
            let digest = Sha256::digest(token.as_bytes());
            let mut out = [0u8; 32];
            out.copy_from_slice(&digest);
            Some(out)
        }
        None => None,
    };

    let listener = TcpListener::bind(bind_addr).await?;
    let local_addr = listener.local_addr()?;
    let shared_eval: Arc<dyn SharedFlagdBackend> = Arc::new(evaluator);
    let conn_semaphore = Arc::new(Semaphore::new(config.max_concurrent_connections));
    let header_read_timeout = config.header_read_timeout;
    let body_read_timeout = config.body_read_timeout;

    let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
    let (conn_shutdown_tx, conn_shutdown_rx) = watch::channel(false);

    let join_handle = tokio::spawn(async move {
        let mut conn_tasks = JoinSet::new();

        loop {
            // Reap any completed connection tasks so `conn_tasks` never grows unboundedly.
            while conn_tasks.try_join_next().is_some() {}

            let permit = tokio::select! {
                _ = &mut shutdown_rx => {
                    let _ = conn_shutdown_tx.send(true);
                    break;
                }
                _ = conn_tasks.join_next(), if !conn_tasks.is_empty() => {
                    continue;
                }
                permit_res = Arc::clone(&conn_semaphore).acquire_owned() => {
                    match permit_res {
                        Ok(p) => p,
                        Err(_) => break,
                    }
                }
            };

            let accept_res = tokio::select! {
                _ = &mut shutdown_rx => {
                    drop(permit);
                    let _ = conn_shutdown_tx.send(true);
                    break;
                }
                _ = conn_tasks.join_next(), if !conn_tasks.is_empty() => {
                    drop(permit);
                    continue;
                }
                res = listener.accept() => res,
            };

            let Ok((stream, _peer)) = accept_res else {
                drop(permit);
                continue;
            };
            let _ = stream.set_nodelay(true);
            let io = TokioIo::new(stream);
            let eval_ref = Arc::clone(&shared_eval);
            let mut watch_rx = conn_shutdown_rx.clone();

            conn_tasks.spawn(async move {
                let _conn_permit = permit;
                let svc = service_fn(move |req: Request<Incoming>| {
                    let eval_ref = Arc::clone(&eval_ref);
                    async move {
                        Ok::<_, Infallible>(
                            handle_ofrep_request(
                                eval_ref,
                                expected_token_hash,
                                body_read_timeout,
                                req,
                            )
                            .await,
                        )
                    }
                });

                let conn = http1::Builder::new()
                    .timer(TokioTimer::new())
                    .header_read_timeout(header_read_timeout)
                    .serve_connection(io, svc);
                tokio::pin!(conn);

                loop {
                    tokio::select! {
                        res = conn.as_mut() => {
                            let _ = res;
                            break;
                        }
                        changed = watch_rx.changed() => {
                            if changed.is_err() || *watch_rx.borrow() {
                                conn.as_mut().graceful_shutdown();
                                let _ = conn.as_mut().await;
                                break;
                            }
                        }
                    }
                }
            });
        }

        while conn_tasks.join_next().await.is_some() {}
    });

    Ok(FlagdOfrepServerHandle {
        local_addr,
        shutdown_tx: Some(shutdown_tx),
        join_handle: Some(join_handle),
    })
}

fn constant_time_token_eq(provided: &str, expected_sha256: &[u8; 32]) -> bool {
    let provided_digest = Sha256::digest(provided.as_bytes());
    let mut diff = 0u8;
    for (a, b) in provided_digest.iter().zip(expected_sha256.iter()) {
        diff |= std::hint::black_box(*a ^ *b);
    }
    std::hint::black_box(diff) == 0
}

fn verify_ofrep_bearer_auth(
    headers: &http::HeaderMap,
    expected_token_hash: Option<[u8; 32]>,
) -> bool {
    let Some(expected) = expected_token_hash else {
        return true;
    };
    let Some(raw_auth) = headers.get(header::AUTHORIZATION) else {
        return false;
    };
    let Ok(auth_str) = raw_auth.to_str() else {
        return false;
    };
    let Some(token) = auth_str.strip_prefix("Bearer ") else {
        return false;
    };
    constant_time_token_eq(token, &expected)
}

#[derive(Debug, Default, Deserialize)]
struct OfrepEvaluateRequest {
    #[serde(default = "empty_json_object")]
    context: Value,
}

fn empty_json_object() -> Value {
    Value::Object(Map::new())
}

async fn handle_ofrep_request(
    evaluator: Arc<dyn SharedFlagdBackend>,
    expected_token_hash: Option<[u8; 32]>,
    body_read_timeout: Duration,
    req: Request<Incoming>,
) -> Response<Full<Bytes>> {
    let method = req.method().clone();
    let path = req.uri().path().to_string();

    if path == "/healthz" {
        if method != Method::GET {
            return ofrep_json_response(
                StatusCode::METHOD_NOT_ALLOWED,
                &json!({ "error": "method not allowed" }),
            );
        }
        return ofrep_json_response(StatusCode::OK, &json!({ "status": "ok" }));
    }

    if path.starts_with("/ofrep/") && !verify_ofrep_bearer_auth(req.headers(), expected_token_hash) {
        let bytes = serde_json::to_vec(&json!({
            "errorCode": "GENERAL",
            "errorDetails": "unauthorized"
        }))
        .unwrap_or_else(|_| b"{\"errorCode\":\"GENERAL\"}".to_vec());
        return Response::builder()
            .status(StatusCode::UNAUTHORIZED)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::WWW_AUTHENTICATE, "Bearer")
            .header(header::CONTENT_LENGTH, bytes.len())
            .body(Full::new(Bytes::from(bytes)))
            .unwrap_or_else(|_| Response::new(Full::new(Bytes::from_static(b"{}"))));
    }

    if path == "/ofrep/v1/evaluate/flags" || path == "/ofrep/v1/evaluate/flags/" {
        if method != Method::POST {
            return ofrep_json_response(
                StatusCode::METHOD_NOT_ALLOWED,
                &json!({ "errorCode": "GENERAL", "errorDetails": "method not allowed" }),
            );
        }
        let context = match parse_ofrep_context_with_timeout(req.into_body(), body_read_timeout).await
        {
            Ok(ctx) => ctx,
            Err(resp) => return resp,
        };
        return match evaluator.eval_bulk(&context) {
            Ok(flags) => {
                ofrep_json_response(StatusCode::OK, &OfrepBulkEvaluationResponse { flags })
            }
            Err(err) => ofrep_json_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &json!({ "errorCode": "GENERAL", "errorDetails": err.to_string() }),
            ),
        };
    }

    if let Some(raw_key) = path.strip_prefix("/ofrep/v1/evaluate/flags/") {
        if raw_key.is_empty() || raw_key.contains('/') {
            return ofrep_json_response(
                StatusCode::NOT_FOUND,
                &json!({ "errorCode": "FLAG_NOT_FOUND", "errorDetails": "invalid flag path" }),
            );
        }
        if method != Method::POST {
            return ofrep_json_response(
                StatusCode::METHOD_NOT_ALLOWED,
                &json!({ "errorCode": "GENERAL", "errorDetails": "method not allowed" }),
            );
        }
        let flag_key = percent_decode_path_segment(raw_key);
        let context = match parse_ofrep_context_with_timeout(req.into_body(), body_read_timeout).await
        {
            Ok(ctx) => ctx,
            Err(resp) => return resp,
        };
        return match evaluator.eval_single(&flag_key, &context) {
            Ok(res) => ofrep_json_response(StatusCode::OK, &res),
            Err(RolloutError::NotFound(msg)) => ofrep_json_response(
                StatusCode::NOT_FOUND,
                &json!({
                    "key": flag_key,
                    "errorCode": "FLAG_NOT_FOUND",
                    "errorDetails": msg,
                }),
            ),
            Err(err) => ofrep_json_response(
                StatusCode::BAD_REQUEST,
                &json!({
                    "key": flag_key,
                    "errorCode": "GENERAL",
                    "errorDetails": err.to_string(),
                }),
            ),
        };
    }

    ofrep_json_response(StatusCode::NOT_FOUND, &json!({ "error": "not found" }))
}

async fn parse_ofrep_context_with_timeout(
    body: Incoming,
    timeout_dur: Duration,
) -> Result<Value, Response<Full<Bytes>>> {
    match tokio::time::timeout(timeout_dur, parse_ofrep_context(body)).await {
        Ok(res) => res,
        Err(_) => Err(ofrep_json_response(
            StatusCode::REQUEST_TIMEOUT,
            &json!({ "errorCode": "GENERAL", "errorDetails": "request body read timed out" }),
        )),
    }
}

async fn parse_ofrep_context(mut body: Incoming) -> Result<Value, Response<Full<Bytes>>> {
    let mut bytes = Vec::new();
    while let Some(frame_res) = body.frame().await {
        let frame = frame_res.map_err(|e| {
            ofrep_json_response(
                StatusCode::BAD_REQUEST,
                &json!({ "errorCode": "PARSE_ERROR", "errorDetails": e.to_string() }),
            )
        })?;
        if let Ok(data) = frame.into_data() {
            if bytes.len().saturating_add(data.len()) > MAX_OFREP_BODY_BYTES {
                return Err(ofrep_json_response(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    &json!({ "errorCode": "GENERAL", "errorDetails": "request body exceeds 1 MiB" }),
                ));
            }
            bytes.extend_from_slice(&data);
        }
    }

    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(Value::Object(Map::new()));
    }

    let parsed: OfrepEvaluateRequest = serde_json::from_slice(&bytes).map_err(|e| {
        ofrep_json_response(
            StatusCode::BAD_REQUEST,
            &json!({ "errorCode": "PARSE_ERROR", "errorDetails": e.to_string() }),
        )
    })?;
    if !parsed.context.is_object() && !parsed.context.is_null() {
        return Err(ofrep_json_response(
            StatusCode::BAD_REQUEST,
            &json!({ "errorCode": "INVALID_CONTEXT", "errorDetails": "`context` must be a JSON object" }),
        ));
    }
    Ok(if parsed.context.is_null() {
        Value::Object(Map::new())
    } else {
        parsed.context
    })
}

fn ofrep_json_response<T: Serialize>(status: StatusCode, payload: &T) -> Response<Full<Bytes>> {
    let bytes =
        serde_json::to_vec(payload).unwrap_or_else(|_| b"{\"errorCode\":\"GENERAL\"}".to_vec());
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CONTENT_LENGTH, bytes.len())
        .body(Full::new(Bytes::from(bytes)))
        .unwrap_or_else(|_| Response::new(Full::new(Bytes::from_static(b"{}"))))
}

fn percent_decode_path_segment(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut idx = 0usize;
    while idx < bytes.len() {
        if bytes[idx] == b'%' && idx + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[idx + 1]), hex_val(bytes[idx + 2])) {
                out.push((hi << 4) | lo);
                idx += 3;
                continue;
            }
        }
        out.push(bytes[idx]);
        idx += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
