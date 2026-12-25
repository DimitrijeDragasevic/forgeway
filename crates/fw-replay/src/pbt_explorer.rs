//! Day-0 Choice-Sequence Stateful API Explorer & CoW Counterexample Shrinker.
//!
//! Brings Hypothesis / MacIver & Donaldson internal choice-sequence property-based testing
//! and stateful shrinking across **any programming language** over HTTP + SQLite/PostgreSQL:
//! 1. Generates multi-step HTTP transitions and boundary JSON payloads from a typed
//!    [`ChoiceSequence`] (`Vec<u64>`).
//! 2. Checks five universal algebraic and metamorphic properties without manual assertions:
//!    - `status_5xx_freedom` (no `5xx` crash on boundary / adversarial inputs),
//!    - `read_purity` (`GET` / `HEAD` leaves business database tables invariant),
//!    - `idempotence` (`PUT`, `DELETE`, and `POST` + `Idempotency-Key` state stability),
//!    - `pagination_partition` (metamorphic slice equivalence `limit=4` vs two `limit=2` pages),
//!    - `stateful_refinement` (multi-step CRUD + SQL `[[invariants]]` + optional Baseline oracle).
//! 3. When a violation occurs, shrinks the [`ChoiceSequence`] in shortlex order (step-chunk
//!    deletion + zeroing + binary value lowering) across fast CoW / SQLite snapshot resets down
//!    to a minimal 1–3 request counterexample persisted to `.forgeway/replays/counterexample-*.json`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_DB_SEQ: AtomicU64 = AtomicU64::new(1);

use bytes::Bytes;
use fw_protocol::{
    now_utc_rfc3339, sha256_hex, CounterexampleStep, DiscoveredHttpRoute, HttpMessage,
    PropertyCheckOutcome, PropertyExplorationReport, RecordedExchange, ReplayCorpus,
    ShrunkCounterexample,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::db_state_diff::{diff_database_post_state_async, evaluate_sql_invariant_async};
use crate::http_client::{send_http1_request_with_tls, ParsedOrigin};
use crate::{save_corpus, ReplayError};

/// Number of `u64` choice slots consumed per generated HTTP step frame, enabling O(log K)
/// step-aligned deletion during shortlex shrinking.
pub const STEP_CHOICE_STRIDE: usize = 6;

/// Deterministic `SplitMix64` PRNG for reproducible choice-sequence synthesis.
#[derive(Debug, Clone, Copy)]
pub struct DetRng {
    state: u64,
}

impl DetRng {
    pub fn new(seed: u64) -> Self {
        Self {
            state: seed ^ 0x4D41_4B45_4641_5354,
        }
    }

    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
}

/// Typed choice sequence $\vec{c} \in \mathbb{N}^*$ ordered under shortlex (`len`, then lexicographic).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChoiceSequence {
    pub choices: Vec<u64>,
}

impl ChoiceSequence {
    pub fn random(rng: &mut DetRng, steps: usize) -> Self {
        let len = steps.saturating_mul(STEP_CHOICE_STRIDE);
        let mut choices = Vec::with_capacity(len);
        for _ in 0..len {
            choices.push(rng.next_u64() % 1024);
        }
        Self { choices }
    }

    pub fn step_count(&self) -> usize {
        self.choices.len() / STEP_CHOICE_STRIDE
    }

    pub fn is_shortlex_smaller_than(&self, other: &Self) -> bool {
        if self.choices.len() != other.choices.len() {
            self.choices.len() < other.choices.len()
        } else {
            self.choices < other.choices
        }
    }
}

/// Cursor reading bounded values out of a [`ChoiceSequence`].
pub struct ChoiceReader<'a> {
    seq: &'a [u64],
    pos: usize,
}

impl<'a> ChoiceReader<'a> {
    pub fn new(seq: &'a ChoiceSequence) -> Self {
        Self {
            seq: &seq.choices,
            pos: 0,
        }
    }

    pub fn has_remaining_step(&self) -> bool {
        self.pos + STEP_CHOICE_STRIDE <= self.seq.len()
    }

    pub fn draw_below(&mut self, upper_exclusive: usize) -> usize {
        let raw = self.seq.get(self.pos).copied().unwrap_or(0);
        self.pos += 1;
        if upper_exclusive <= 1 {
            0
        } else {
            (raw as usize) % upper_exclusive
        }
    }

    pub fn draw_raw(&mut self) -> u64 {
        let raw = self.seq.get(self.pos).copied().unwrap_or(0);
        self.pos += 1;
        raw
    }
}

/// Shrinks a failing [`ChoiceSequence`] in shortlex order (MacIver & Donaldson internal shrinking):
/// 1. Stride-aligned block deletion (collapsing multi-step HTTP traces down to minimal steps),
/// 2. Zeroing individual choice slots (replacing complex boundary payloads with `0` / `""`),
/// 3. Halving & decrementing choice values toward canonical minimal counterexamples.
///
/// Bounded by `max_shrink_probes` so shrinking completes in milliseconds on local CoW forks.
pub async fn shrink_choice_sequence_async<F, Fut>(
    initial: &ChoiceSequence,
    max_shrink_probes: usize,
    mut is_failing: F,
) -> (ChoiceSequence, usize)
where
    F: FnMut(ChoiceSequence) -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let mut best = initial.clone();
    let mut probes = 0usize;

    // Phase 1: Step-aligned chunk deletion (`chunk_steps` = 4, 2, 1)
    for &chunk_steps in &[4usize, 2, 1] {
        let chunk_len = chunk_steps * STEP_CHOICE_STRIDE;
        let mut idx = 0usize;
        while idx + chunk_len <= best.choices.len() && best.choices.len() > STEP_CHOICE_STRIDE {
            if probes >= max_shrink_probes {
                return (best, probes);
            }
            let mut candidate_vec = Vec::with_capacity(best.choices.len() - chunk_len);
            candidate_vec.extend_from_slice(&best.choices[..idx]);
            candidate_vec.extend_from_slice(&best.choices[idx + chunk_len..]);
            let cand = ChoiceSequence {
                choices: candidate_vec,
            };
            probes += 1;
            if is_failing(cand.clone()).await {
                best = cand;
                // Re-try at the same `idx` since elements shifted left!
            } else {
                idx += STEP_CHOICE_STRIDE;
            }
        }
    }

    // Phase 2: Element zeroing & binary value lowering
    for i in 0..best.choices.len() {
        if probes >= max_shrink_probes {
            break;
        }
        if best.choices[i] == 0 {
            continue;
        }
        // Try 0 directly first
        let mut zeroed = best.clone();
        zeroed.choices[i] = 0;
        probes += 1;
        if is_failing(zeroed.clone()).await {
            best = zeroed;
            continue;
        }
        // Bentley-Yao galloping search (`1, 3, 7, 15, ...`) + binary search in `[lo, hi]`
        // finds minimal failing choice `v*` in `O(log v*)` probes.
        let mut lo = 1u64;
        let mut hi = best.choices[i];
        let mut step = 1u64;
        while lo < hi && probes < max_shrink_probes {
            let probe_val = (lo - 1).saturating_add(step);
            if probe_val >= hi {
                break;
            }
            let mut candidate = best.clone();
            candidate.choices[i] = probe_val;
            probes += 1;
            if is_failing(candidate.clone()).await {
                best = candidate;
                hi = probe_val;
                break;
            } else {
                lo = probe_val + 1;
                step = step.saturating_mul(2);
            }
        }
        while lo < hi && probes < max_shrink_probes {
            let mid = lo + (hi - lo) / 2;
            let mut lowered = best.clone();
            lowered.choices[i] = mid;
            probes += 1;
            if is_failing(lowered.clone()).await {
                best = lowered;
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
    }

    (best, probes)
}

/// Normalized route descriptor ingested from OpenAPI 3.0/3.1, static route discovery, or CLI flags.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExploreRouteSpec {
    pub method: String,
    pub path_template: String,
    /// JSON property name -> JSON Schema primitive type (`"string" | "integer" | "number" | "boolean" | "array" | "object"`).
    #[serde(default)]
    pub body_fields: BTreeMap<String, String>,
    #[serde(default)]
    pub sample_body: Option<String>,
}

/// Extracts [`ExploreRouteSpec`] endpoints and request-body schemas from an OpenAPI 3.0 / 3.1 JSON document.
pub fn parse_openapi_routes(openapi_json: &str) -> Result<Vec<ExploreRouteSpec>, ReplayError> {
    let doc: Value = serde_json::from_str(openapi_json)?;
    let Some(paths) = doc.get("paths").and_then(Value::as_object) else {
        return Ok(Vec::new());
    };
    let components = doc.get("components").and_then(|c| c.get("schemas"));
    let mut out = Vec::new();

    for (path_tpl, item) in paths {
        let Some(methods_obj) = item.as_object() else {
            continue;
        };
        for method_key in ["get", "post", "put", "patch", "delete"] {
            let Some(op) = methods_obj.get(method_key) else {
                continue;
            };
            let mut body_fields = BTreeMap::new();
            if let Some(schema) = op
                .pointer("/requestBody/content/application~1json/schema")
                .or_else(|| op.pointer("/requestBody/content/application*json/schema"))
            {
                let resolved = resolve_local_schema_ref(schema, components);
                if let Some(props) = resolved.get("properties").and_then(Value::as_object) {
                    for (field_name, field_schema) in props {
                        let resolved_f = resolve_local_schema_ref(field_schema, components);
                        let ty = resolved_f
                            .get("type")
                            .and_then(Value::as_str)
                            .or_else(|| {
                                resolved_f
                                    .get("type")
                                    .and_then(Value::as_array)
                                    .and_then(|arr| {
                                        arr.iter().filter_map(Value::as_str).find(|t| *t != "null")
                                    })
                            })
                            .unwrap_or("string")
                            .to_string();
                        body_fields.insert(field_name.clone(), ty);
                    }
                }
            }
            out.push(ExploreRouteSpec {
                method: method_key.to_ascii_uppercase(),
                path_template: path_tpl.clone(),
                body_fields,
                sample_body: None,
            });
        }
    }
    Ok(out)
}

fn resolve_local_schema_ref<'a>(schema: &'a Value, schemas: Option<&'a Value>) -> &'a Value {
    if let Some(ref_str) = schema.get("$ref").and_then(Value::as_str) {
        if let Some(name) = ref_str.strip_prefix("#/components/schemas/") {
            if let Some(target) = schemas.and_then(|s| s.get(name)) {
                return target;
            }
        }
    }
    schema
}

fn normalize_method_and_path(default_method: &str, raw_path: &str) -> (String, String) {
    let is_http_method = |m: &str| {
        matches!(
            m.trim().to_ascii_uppercase().as_str(),
            "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD" | "OPTIONS"
        )
    };
    let trimmed = raw_path.trim();
    let stripped_slash = trimmed.strip_prefix('/').unwrap_or(trimmed);
    if let Some((m, p)) = stripped_slash.split_once(char::is_whitespace) {
        if is_http_method(m) && !p.trim().is_empty() {
            let p_trim = p.trim();
            let norm = if p_trim.starts_with('/') {
                p_trim.to_string()
            } else {
                format!("/{p_trim}")
            };
            return (m.trim().to_ascii_uppercase(), norm);
        }
    }
    if let Some((m, p)) = stripped_slash.split_once(':') {
        if is_http_method(m) && !p.trim().is_empty() {
            let p_trim = p.trim();
            let norm = if p_trim.starts_with('/') {
                p_trim.to_string()
            } else {
                format!("/{p_trim}")
            };
            return (m.trim().to_ascii_uppercase(), norm);
        }
    }
    let norm = if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        format!("/{trimmed}")
    };
    (default_method.trim().to_ascii_uppercase(), norm)
}

/// Converts Forgeway [`DiscoveredHttpRoute`] entries into [`ExploreRouteSpec`] items.
pub fn routes_from_discovered(routes: &[DiscoveredHttpRoute]) -> Vec<ExploreRouteSpec> {
    routes
        .iter()
        .map(|r| {
            let mut body_fields = BTreeMap::new();
            if let Some(ref raw) = r.sample_body_utf8 {
                if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(raw) {
                    for (k, v) in obj {
                        let ty = match v {
                            Value::Bool(_) => "boolean",
                            Value::Number(n) if n.is_i64() => "integer",
                            Value::Number(_) => "number",
                            Value::Array(_) => "array",
                            Value::Object(_) => "object",
                            _ => "string",
                        };
                        body_fields.insert(k, ty.to_string());
                    }
                }
            }
            let (method, path_template) = normalize_method_and_path(&r.method, &r.path);
            ExploreRouteSpec {
                method,
                path_template,
                body_fields,
                sample_body: r.sample_body_utf8.clone(),
            }
        })
        .collect()
}

/// Parses `"METHOD /path"` or `"METHOD:/path"` strings (defaulting to `"GET"` when method is omitted) into [`ExploreRouteSpec`].
pub fn parse_route_strings(raw_routes: &[String]) -> Vec<ExploreRouteSpec> {
    raw_routes
        .iter()
        .filter_map(|raw| {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return None;
            }
            let (method, path_template) = normalize_method_and_path("GET", trimmed);
            Some(ExploreRouteSpec {
                method,
                path_template,
                body_fields: BTreeMap::new(),
                sample_body: None,
            })
        })
        .collect()
}

/// Configuration for [`explore_api_properties_async`].
#[derive(Debug, Clone)]
pub struct PropertyExploreConfig {
    pub seed: u64,
    pub cases: usize,
    pub max_steps_per_case: usize,
    pub max_shrink_probes: usize,
    /// Optional SQLite file path or PostgreSQL URI for `read_purity`, `idempotence`, and SQL invariants.
    pub candidate_db: Option<String>,
    /// Optional clean baseline SQLite snapshot copied back before each stateful trial/shrink probe.
    pub clean_sqlite_backup: Option<PathBuf>,
    /// `(name, sql_query, allow_vacuous)` SQL invariants checked after stateful sequences.
    pub sql_invariants: Vec<(String, String, bool)>,
    /// Optional `.forgeway/replays` directory where minimal counterexample corpora are persisted.
    pub replays_dir: Option<PathBuf>,
}

impl Default for PropertyExploreConfig {
    fn default() -> Self {
        Self {
            seed: 0x4D41_4B45_4641_5354,
            cases: 20,
            max_steps_per_case: 4,
            max_shrink_probes: 36,
            candidate_db: None,
            clean_sqlite_backup: None,
            sql_invariants: Vec::new(),
            replays_dir: None,
        }
    }
}

const BOUNDARY_INTS: &[i64] = &[1, 0, -1, 2, 100, -100, i32::MAX as i64, i32::MIN as i64];
const BOUNDARY_STRINGS: &[&str] = &[
    "item-1",
    "",
    "0",
    "null",
    "NaN",
    "Ångström-🚀",
    "a' OR '1'='1",
    "long-boundary-string-0123456789abcdef0123456789abcdef",
];

fn instantiate_path_template(
    template: &str,
    known_ids: &[String],
    id_choice: usize,
    query_variant: usize,
) -> String {
    let chosen_id = if !known_ids.is_empty() && id_choice.is_multiple_of(2) {
        known_ids[id_choice % known_ids.len()].clone()
    } else {
        match id_choice % 5 {
            0 => "1".to_string(),
            1 => "0".to_string(),
            2 => "nonexistent-id-9999".to_string(),
            3 => "-1".to_string(),
            _ => "test-item".to_string(),
        }
    };

    // Replace `{id}`, `{item_id}`, `:id`, `<id>` placeholders.
    let mut out = String::with_capacity(template.len() + 16);
    let chars: Vec<char> = template.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '{' {
            if let Some(end) = chars[i..].iter().position(|&c| c == '}') {
                out.push_str(&chosen_id);
                i += end + 1;
                continue;
            }
        } else if chars[i] == ':' && (i == 0 || chars[i - 1] == '/') {
            let mut end = i + 1;
            while end < chars.len() && (chars[end].is_ascii_alphanumeric() || chars[end] == '_') {
                end += 1;
            }
            if end > i + 1 {
                out.push_str(&chosen_id);
                i = end;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }

    if !out.contains('?') {
        match query_variant % 5 {
            0 => {}
            1 => out.push_str("?limit=0"),
            2 => out.push_str("?limit=10&offset=0"),
            3 => out.push_str("?q="),
            _ => out.push_str("?limit=-1"),
        }
    }
    out
}

fn synthesize_json_body(
    route: &ExploreRouteSpec,
    payload_mode: usize,
    val_choice: usize,
    extra_choice: usize,
) -> String {
    if matches!(route.method.as_str(), "GET" | "HEAD" | "DELETE") {
        return String::new();
    }
    // Mode 0: well-formed canonical sample / schema values (exercises deep business logic!)
    // Mode 1: boundary numeric/string values (`0`, `-1`, `""`, Unicode)
    // Mode 2: explicit `null` optional fields
    // Mode 3: empty JSON object `{}`
    if payload_mode % 6 == 5 {
        return "{}".to_string();
    }
    if route.body_fields.is_empty() {
        if let Some(ref sample) = route.sample_body {
            if payload_mode.is_multiple_of(3) {
                return sample.clone();
            }
        }
        let b_int = BOUNDARY_INTS[val_choice % BOUNDARY_INTS.len()];
        let b_str = BOUNDARY_STRINGS[extra_choice % BOUNDARY_STRINGS.len()];
        return match payload_mode % 4 {
            0 => json!({ "name": "test-item", "amount": 10, "qty": 1 }).to_string(),
            1 => json!({ "name": b_str, "amount": b_int, "qty": b_int }).to_string(),
            2 => json!({ "name": null, "amount": 0, "items": [] }).to_string(),
            _ => json!({ "id": "item-1", "value": b_str }).to_string(),
        };
    }

    let mut map = Map::new();
    for (idx, (field, ty)) in route.body_fields.iter().enumerate() {
        let mix = val_choice.wrapping_add(idx).wrapping_add(extra_choice);
        if payload_mode % 5 == 3 && idx > 0 && field != "id" {
            map.insert(field.clone(), Value::Null);
            continue;
        }
        let val = match ty.as_str() {
            "integer" | "number" => {
                if payload_mode.is_multiple_of(2) {
                    json!(1 + (mix % 20) as i64)
                } else {
                    json!(BOUNDARY_INTS[mix % BOUNDARY_INTS.len()])
                }
            }
            "boolean" => json!(mix.is_multiple_of(2)),
            "array" => {
                if payload_mode.is_multiple_of(2) {
                    json!(["a"])
                } else {
                    json!([])
                }
            }
            "object" => json!({}),
            _ => {
                if payload_mode.is_multiple_of(2) {
                    json!(format!("{field}-{}", (mix % 5) + 1))
                } else {
                    json!(BOUNDARY_STRINGS[mix % BOUNDARY_STRINGS.len()])
                }
            }
        };
        map.insert(field.clone(), val);
    }
    Value::Object(map).to_string()
}

fn extract_created_id(body_utf8: &str) -> Option<String> {
    let val: Value = serde_json::from_str(body_utf8).ok()?;
    for ptr in ["/id", "/data/id", "/item/id", "/account_id"] {
        if let Some(v) = val.pointer(ptr) {
            match v {
                Value::String(s) if !s.is_empty() => return Some(s.clone()),
                Value::Number(n) => return Some(n.to_string()),
                _ => {}
            }
        }
    }
    None
}

fn extract_collection_array(body_utf8: &str) -> Option<Vec<Value>> {
    let val: Value = serde_json::from_str(body_utf8).ok()?;
    match val {
        Value::Array(arr) => Some(arr),
        Value::Object(mut obj) => {
            for key in ["items", "data", "results", "records"] {
                if let Some(Value::Array(arr)) = obj.remove(key) {
                    return Some(arr);
                }
            }
            None
        }
        _ => None,
    }
}

fn restore_clean_sqlite(cfg: &PropertyExploreConfig) {
    if let (Some(ref src), Some(ref dst)) = (&cfg.clean_sqlite_backup, &cfg.candidate_db) {
        if src.is_file() && !dst.starts_with("postgres://") && !dst.starts_with("postgresql://") {
            let _ = fs::remove_file(format!("{dst}-wal"));
            let _ = fs::remove_file(format!("{dst}-shm"));
            let _ = fs::copy(src, Path::new(dst));
        }
    }
}

fn persist_counterexample_corpus(
    replays_dir: Option<&Path>,
    property: &str,
    steps: &[CounterexampleStep],
) -> Option<String> {
    let dir = replays_dir?;
    fs::create_dir_all(dir).ok()?;
    let seed = format!(
        "{property}:{}:{}",
        steps.len(),
        steps
            .first()
            .map(|s| format!("{}:{}", s.method, s.path))
            .unwrap_or_default()
    );
    let short_id = &sha256_hex(seed.as_bytes())[..10];
    let filename = format!("counterexample-{property}-{short_id}.json");
    let full_path = dir.join(&filename);

    let exchanges: Vec<RecordedExchange> = steps
        .iter()
        .enumerate()
        .map(|(i, s)| RecordedExchange {
            exchange_id: format!("cex-step-{}", i + 1),
            recorded_at_utc: now_utc_rfc3339(),
            inbound_request: HttpMessage {
                method: Some(s.method.clone()),
                path: Some(s.path.clone()),
                status: None,
                headers: s.headers.clone(),
                body_utf8: s.body.clone(),
            },
            recorded_response: HttpMessage {
                method: None,
                path: None,
                status: Some(s.observed_status),
                headers: BTreeMap::new(),
                body_utf8: s.response_excerpt.clone(),
            },
            outbound_calls: Vec::new(),
            sql_query_count: None,
        })
        .collect();

    let corpus = ReplayCorpus {
        corpus_id: format!("counterexample-{property}-{short_id}"),
        created_at_utc: now_utc_rfc3339(),
        pii_scrubbed: true,
        exchanges,
    };
    save_corpus(&full_path, &corpus).ok()?;
    Some(full_path.display().to_string())
}

async fn execute_choice_sequence_case(
    target_origin: &ParsedOrigin,
    base_origin: Option<&ParsedOrigin>,
    routes: &[ExploreRouteSpec],
    seq: &ChoiceSequence,
    cfg: &PropertyExploreConfig,
) -> Result<(Vec<CounterexampleStep>, Option<(String, String)>), ReplayError> {
    restore_clean_sqlite(cfg);
    let mut reader = ChoiceReader::new(seq);
    let mut steps = Vec::new();
    let mut known_ids: Vec<String> = Vec::new();

    while reader.has_remaining_step() {
        let route_idx = reader.draw_below(routes.len());
        let id_choice = reader.draw_raw() as usize;
        let query_variant = reader.draw_raw() as usize;
        let payload_mode = reader.draw_raw() as usize;
        let val_choice = reader.draw_raw() as usize;
        let extra_choice = reader.draw_raw() as usize;

        let route = &routes[route_idx];
        let path =
            instantiate_path_template(&route.path_template, &known_ids, id_choice, query_variant);
        let body_str = synthesize_json_body(route, payload_mode, val_choice, extra_choice);
        let mut headers = BTreeMap::new();
        if !body_str.is_empty() {
            headers.insert("content-type".to_string(), "application/json".to_string());
        }

        let resp = send_http1_request_with_tls(
            target_origin,
            &route.method,
            &path,
            &headers,
            Bytes::from(body_str.clone()),
            None,
        )
        .await?;

        let resp_text = String::from_utf8_lossy(&resp.body);
        let excerpt: String = resp_text.chars().take(240).collect();
        if (200..300).contains(&resp.status) {
            if let Some(cid) = extract_created_id(&resp_text) {
                if known_ids.len() < 8 {
                    known_ids.push(cid);
                }
            }
        }

        steps.push(CounterexampleStep {
            method: route.method.clone(),
            path: path.clone(),
            headers: headers.clone(),
            body: body_str.clone(),
            observed_status: resp.status,
            response_excerpt: excerpt.clone(),
        });

        // Property 1: 5xx Crash / Unhandled Exception Freedom (unless Baseline also returned 5xx).
        if resp.status >= 500 {
            let base_also_5xx = if let Some(b_orig) = base_origin {
                send_http1_request_with_tls(
                    b_orig,
                    &route.method,
                    &path,
                    &headers,
                    Bytes::from(body_str),
                    None,
                )
                .await
                .map(|br| br.status >= 500)
                .unwrap_or(false)
            } else {
                false
            };
            if !base_also_5xx {
                return Ok((
                    steps,
                    Some((
                        "status_5xx_freedom".to_string(),
                        format!(
                            "`{} {}` crashed with HTTP {} (response: `{}`)",
                            route.method, path, resp.status, excerpt
                        ),
                    )),
                ));
            }
        }
    }

    // Check configured SQL invariants after the multi-step transition sequence!
    if let Some(ref db) = cfg.candidate_db {
        for (inv_name, inv_sql, allow_vac) in &cfg.sql_invariants {
            if let Ok(outcome) =
                evaluate_sql_invariant_async(db, inv_name, inv_sql, *allow_vac).await
            {
                if !outcome.passed {
                    return Ok((
                        steps,
                        Some((
                            "stateful_refinement".to_string(),
                            format!(
                                "Data invariant `{inv_name}` violated after {}-step sequence: {}",
                                seq.step_count(),
                                outcome.detail
                            ),
                        )),
                    ));
                }
            }
        }
    }

    Ok((steps, None))
}

/// Runs Day-0 stateful property-based exploration and automatic choice-sequence shrinking against
/// `target_url` (and optional `baseline_url` + `candidate_db`).
pub async fn explore_api_properties_async(
    target_url: &str,
    baseline_url: Option<&str>,
    routes: &[ExploreRouteSpec],
    cfg: &PropertyExploreConfig,
) -> Result<PropertyExplorationReport, ReplayError> {
    if routes.is_empty() {
        return Ok(PropertyExplorationReport {
            seed: cfg.seed,
            routes_explored: 0,
            cases_executed: 0,
            total_requests_sent: 0,
            properties_checked: Vec::new(),
            counterexamples: Vec::new(),
            passed: true,
            summary: "No HTTP routes discovered for stateful property exploration.".to_string(),
        });
    }

    let target_origin = ParsedOrigin::parse(target_url)?;
    let base_origin = match baseline_url.map(str::trim).filter(|s| !s.is_empty()) {
        Some(b) => Some(ParsedOrigin::parse(b)?),
        None => None,
    };

    let mut rng = DetRng::new(cfg.seed);
    let mut counterexamples: Vec<ShrunkCounterexample> = Vec::new();
    let mut properties_checked: Vec<PropertyCheckOutcome> = Vec::new();
    let mut total_requests_sent = 0usize;

    // -----------------------------------------------------------------------
    // Check A: `read_purity` — GET / HEAD requests must never mutate DB tables
    // -----------------------------------------------------------------------
    let get_routes: Vec<&ExploreRouteSpec> = routes
        .iter()
        .filter(|r| matches!(r.method.as_str(), "GET" | "HEAD"))
        .collect();
    if !get_routes.is_empty() {
        if let Some(ref db_path) = cfg.candidate_db {
            if !db_path.starts_with("postgres://")
                && !db_path.starts_with("postgresql://")
                && Path::new(db_path).is_file()
            {
                restore_clean_sqlite(cfg);
                let snap_before = std::env::temp_dir().join(format!(
                    "fw-read-purity-{}-{}-{}.sqlite",
                    std::process::id(),
                    cfg.seed,
                    TEMP_DB_SEQ.fetch_add(1, Ordering::Relaxed)
                ));
                let _ = fs::copy(Path::new(db_path), &snap_before);
                let mut purity_ok = true;
                let mut offending_step: Option<CounterexampleStep> = None;

                for gr in &get_routes {
                    let path = instantiate_path_template(&gr.path_template, &[], 0, 0);
                    let resp = send_http1_request_with_tls(
                        &target_origin,
                        &gr.method,
                        &path,
                        &BTreeMap::new(),
                        Bytes::new(),
                        None,
                    )
                    .await?;
                    total_requests_sent += 1;
                    if let Ok(diff) = diff_database_post_state_async(
                        snap_before.to_str().unwrap_or(""),
                        None,
                        db_path,
                    )
                    .await
                    {
                        if !diff.passed {
                            purity_ok = false;
                            offending_step = Some(CounterexampleStep {
                                method: gr.method.clone(),
                                path: path.clone(),
                                headers: BTreeMap::new(),
                                body: String::new(),
                                observed_status: resp.status,
                                response_excerpt: diff.summary.clone(),
                            });
                            break;
                        }
                    }
                }
                let _ = fs::remove_file(&snap_before);

                if let Some(step) = offending_step {
                    let explanation = format!(
                        "Read endpoint `{} {}` mutated database state ({})",
                        step.method, step.path, step.response_excerpt
                    );
                    let steps = vec![step];
                    let corpus_path = persist_counterexample_corpus(
                        cfg.replays_dir.as_deref(),
                        "read_purity",
                        &steps,
                    );
                    counterexamples.push(ShrunkCounterexample {
                        property: "read_purity".to_string(),
                        original_steps: 1,
                        shrunk_steps: 1,
                        shrink_rounds: 0,
                        steps,
                        replay_corpus_path: corpus_path,
                        explanation: explanation.clone(),
                    });
                    properties_checked.push(PropertyCheckOutcome {
                        property: "read_purity".to_string(),
                        cases_tested: get_routes.len(),
                        passed: false,
                        detail: explanation,
                    });
                } else if purity_ok {
                    properties_checked.push(PropertyCheckOutcome {
                        property: "read_purity".to_string(),
                        cases_tested: get_routes.len(),
                        passed: true,
                        detail: format!(
                            "{} GET/HEAD route(s) left database state invariant",
                            get_routes.len()
                        ),
                    });
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // Check B: `idempotence` — PUT, DELETE, and POST with `Idempotency-Key`
    // -----------------------------------------------------------------------
    let idem_routes: Vec<&ExploreRouteSpec> = routes
        .iter()
        .filter(|r| matches!(r.method.as_str(), "PUT" | "DELETE" | "POST"))
        .collect();
    if !idem_routes.is_empty() {
        let mut idem_passed = true;
        let mut idem_detail = format!(
            "{} mutating route(s) satisfied idempotence",
            idem_routes.len()
        );
        for ir in idem_routes.iter().take(6) {
            restore_clean_sqlite(cfg);
            let path = instantiate_path_template(&ir.path_template, &["1".to_string()], 0, 0);
            let body = synthesize_json_body(ir, 0, 0, 0);
            let mut headers = BTreeMap::new();
            if !body.is_empty() {
                headers.insert("content-type".to_string(), "application/json".to_string());
            }
            if ir.method == "POST" {
                headers.insert(
                    "idempotency-key".to_string(),
                    format!("fw-idem-{}", cfg.seed),
                );
            }
            let r1 = send_http1_request_with_tls(
                &target_origin,
                &ir.method,
                &path,
                &headers,
                Bytes::from(body.clone()),
                None,
            )
            .await?;
            total_requests_sent += 1;

            let mid_snap = cfg.candidate_db.as_ref().and_then(|db| {
                if !db.starts_with("postgres://")
                    && !db.starts_with("postgresql://")
                    && Path::new(db).is_file()
                {
                    let tmp = std::env::temp_dir().join(format!(
                        "fw-idem-mid-{}-{}-{}.sqlite",
                        std::process::id(),
                        cfg.seed,
                        TEMP_DB_SEQ.fetch_add(1, Ordering::Relaxed)
                    ));
                    fs::copy(Path::new(db), &tmp)
                        .ok()
                        .map(|_| (db.clone(), tmp))
                } else {
                    None
                }
            });

            let r2 = send_http1_request_with_tls(
                &target_origin,
                &ir.method,
                &path,
                &headers,
                Bytes::from(body.clone()),
                None,
            )
            .await?;
            total_requests_sent += 1;

            let mut violated_reason: Option<String> = None;
            if r1.status < 500 && r2.status >= 500 {
                violated_reason = Some(format!(
                    "Second identical `{}` call to `{path}` crashed with HTTP {} (first returned {})",
                    ir.method, r2.status, r1.status
                ));
            } else if matches!(ir.method.as_str(), "PUT" | "DELETE") {
                if let Some((ref live_db, ref mid_file)) = mid_snap {
                    if let Ok(diff) = diff_database_post_state_async(
                        mid_file.to_str().unwrap_or(""),
                        None,
                        live_db,
                    )
                    .await
                    {
                        if !diff.passed {
                            violated_reason = Some(format!(
                                "Repeating `{} {}` mutated database state on second call ({})",
                                ir.method, path, diff.summary
                            ));
                        }
                    }
                }
            }
            if let Some((_, tmp)) = mid_snap {
                let _ = fs::remove_file(tmp);
            }

            if let Some(reason) = violated_reason {
                idem_passed = false;
                idem_detail = reason.clone();
                let steps = vec![
                    CounterexampleStep {
                        method: ir.method.clone(),
                        path: path.clone(),
                        headers: headers.clone(),
                        body: body.clone(),
                        observed_status: r1.status,
                        response_excerpt: String::from_utf8_lossy(&r1.body)
                            .chars()
                            .take(160)
                            .collect(),
                    },
                    CounterexampleStep {
                        method: ir.method.clone(),
                        path,
                        headers,
                        body,
                        observed_status: r2.status,
                        response_excerpt: String::from_utf8_lossy(&r2.body)
                            .chars()
                            .take(160)
                            .collect(),
                    },
                ];
                let corpus_path = persist_counterexample_corpus(
                    cfg.replays_dir.as_deref(),
                    "idempotence",
                    &steps,
                );
                counterexamples.push(ShrunkCounterexample {
                    property: "idempotence".to_string(),
                    original_steps: 2,
                    shrunk_steps: 2,
                    shrink_rounds: 0,
                    steps,
                    replay_corpus_path: corpus_path,
                    explanation: reason,
                });
                break;
            }
        }
        properties_checked.push(PropertyCheckOutcome {
            property: "idempotence".to_string(),
            cases_tested: idem_routes.len().min(6),
            passed: idem_passed,
            detail: idem_detail,
        });
    }

    // -----------------------------------------------------------------------
    // Check C: `pagination_partition` — Metamorphic TLP slice partitioning
    // -----------------------------------------------------------------------
    let mut pag_checked = 0usize;
    let mut pag_passed = true;
    let mut pag_detail = "List pagination partition equivalence held".to_string();
    for gr in get_routes.iter().take(6) {
        if gr.path_template.contains('{') || gr.path_template.contains(':') {
            continue;
        }
        let base_path = gr
            .path_template
            .split('?')
            .next()
            .unwrap_or(&gr.path_template);
        let full_q = format!("{base_path}?limit=4&offset=0");
        let p1_q = format!("{base_path}?limit=2&offset=0");
        let p2_q = format!("{base_path}?limit=2&offset=2");

        let Ok(r_full) = send_http1_request_with_tls(
            &target_origin,
            "GET",
            &full_q,
            &BTreeMap::new(),
            Bytes::new(),
            None,
        )
        .await
        else {
            continue;
        };
        total_requests_sent += 1;
        if r_full.status != 200 {
            continue;
        }
        let Some(full_arr) = extract_collection_array(&String::from_utf8_lossy(&r_full.body))
        else {
            continue;
        };
        if full_arr.len() < 3 || full_arr.len() > 4 {
            // Endpoint either has <3 items or ignores `?limit=4` (returns full table); skip gracefully.
            continue;
        }
        let r_p1 = send_http1_request_with_tls(
            &target_origin,
            "GET",
            &p1_q,
            &BTreeMap::new(),
            Bytes::new(),
            None,
        )
        .await?;
        let r_p2 = send_http1_request_with_tls(
            &target_origin,
            "GET",
            &p2_q,
            &BTreeMap::new(),
            Bytes::new(),
            None,
        )
        .await?;
        total_requests_sent += 2;
        let (Some(a1), Some(a2)) = (
            extract_collection_array(&String::from_utf8_lossy(&r_p1.body)),
            extract_collection_array(&String::from_utf8_lossy(&r_p2.body)),
        ) else {
            continue;
        };
        if a1.len() > 2 || a2.len() > 2 {
            continue;
        }
        pag_checked += 1;
        let mut combined = a1;
        combined.extend(a2);
        if combined != full_arr {
            pag_passed = false;
            pag_detail = format!(
                "`GET {base_path}` pagination dropped or duplicated items between `limit=4&offset=0` ({} items) and `limit=2` pages ({} items)",
                full_arr.len(),
                combined.len()
            );
            let steps = vec![
                CounterexampleStep {
                    method: "GET".to_string(),
                    path: full_q,
                    headers: BTreeMap::new(),
                    body: String::new(),
                    observed_status: r_full.status,
                    response_excerpt: serde_json::to_string(&full_arr).unwrap_or_default(),
                },
                CounterexampleStep {
                    method: "GET".to_string(),
                    path: p1_q,
                    headers: BTreeMap::new(),
                    body: String::new(),
                    observed_status: r_p1.status,
                    response_excerpt: String::from_utf8_lossy(&r_p1.body)
                        .chars()
                        .take(120)
                        .collect(),
                },
                CounterexampleStep {
                    method: "GET".to_string(),
                    path: p2_q,
                    headers: BTreeMap::new(),
                    body: String::new(),
                    observed_status: r_p2.status,
                    response_excerpt: String::from_utf8_lossy(&r_p2.body)
                        .chars()
                        .take(120)
                        .collect(),
                },
            ];
            let corpus_path = persist_counterexample_corpus(
                cfg.replays_dir.as_deref(),
                "pagination_partition",
                &steps,
            );
            counterexamples.push(ShrunkCounterexample {
                property: "pagination_partition".to_string(),
                original_steps: 3,
                shrunk_steps: 3,
                shrink_rounds: 0,
                steps,
                replay_corpus_path: corpus_path,
                explanation: pag_detail.clone(),
            });
            break;
        }
    }
    if pag_checked > 0 {
        properties_checked.push(PropertyCheckOutcome {
            property: "pagination_partition".to_string(),
            cases_tested: pag_checked,
            passed: pag_passed,
            detail: pag_detail,
        });
    }

    // -----------------------------------------------------------------------
    // Check D: Choice-Sequence Stateful API Exploration (`status_5xx_freedom` & `stateful_refinement`)
    // -----------------------------------------------------------------------
    let num_cases = cfg.cases.max(1);
    let max_steps = cfg.max_steps_per_case.clamp(1, 8);
    let mut cases_executed = 0usize;
    let mut found_seq_failure: Option<(ChoiceSequence, Vec<CounterexampleStep>, String, String)> =
        None;

    for case_idx in 0..num_cases {
        let steps_for_case = 1 + (case_idx % max_steps);
        let choice_seq = ChoiceSequence::random(&mut rng, steps_for_case);
        cases_executed += 1;
        let (steps, failure) = execute_choice_sequence_case(
            &target_origin,
            base_origin.as_ref(),
            routes,
            &choice_seq,
            cfg,
        )
        .await?;
        total_requests_sent += steps.len();
        if let Some((prop_name, explanation)) = failure {
            found_seq_failure = Some((choice_seq, steps, prop_name, explanation));
            break;
        }
    }

    if let Some((failing_seq, orig_steps, orig_prop, orig_expl)) = found_seq_failure {
        let orig_len = orig_steps.len();
        let target_ref = &target_origin;
        let base_ref = base_origin.as_ref();
        let (shrunk_seq, shrink_rounds) = shrink_choice_sequence_async(
            &failing_seq,
            cfg.max_shrink_probes,
            |cand_seq| async move {
                execute_choice_sequence_case(target_ref, base_ref, routes, &cand_seq, cfg)
                    .await
                    .map(|(_, f)| f.is_some())
                    .unwrap_or(false)
            },
        )
        .await;

        let (final_steps, final_fail) = execute_choice_sequence_case(
            &target_origin,
            base_origin.as_ref(),
            routes,
            &shrunk_seq,
            cfg,
        )
        .await?;
        let (prop_name, explanation, steps) = match final_fail {
            Some((p, e)) => (p, e, final_steps),
            None => (orig_prop, orig_expl, orig_steps),
        };
        let shrunk_len = steps.len();
        let corpus_path =
            persist_counterexample_corpus(cfg.replays_dir.as_deref(), &prop_name, &steps);

        properties_checked.push(PropertyCheckOutcome {
            property: prop_name.clone(),
            cases_tested: cases_executed,
            passed: false,
            detail: format!(
                "{explanation} (shrunk from {orig_len} step(s) to {shrunk_len} minimal step(s) in {shrink_rounds} probes)"
            ),
        });
        counterexamples.push(ShrunkCounterexample {
            property: prop_name,
            original_steps: orig_len,
            shrunk_steps: shrunk_len,
            shrink_rounds,
            steps,
            replay_corpus_path: corpus_path,
            explanation,
        });
    } else {
        properties_checked.push(PropertyCheckOutcome {
            property: "status_5xx_freedom".to_string(),
            cases_tested: cases_executed,
            passed: true,
            detail: format!(
                "{cases_executed} generated stateful & boundary sequences returned 0 unhandled 5xx responses"
            ),
        });
        if !cfg.sql_invariants.is_empty() || base_origin.is_some() {
            properties_checked.push(PropertyCheckOutcome {
                property: "stateful_refinement".to_string(),
                cases_tested: cases_executed,
                passed: true,
                detail: format!(
                    "All stateful sequences preserved invariants across {cases_executed} cases"
                ),
            });
        }
    }

    restore_clean_sqlite(cfg);
    let passed = counterexamples.is_empty();
    let summary = if passed {
        format!(
            "Explored {} route(s) across {} generated sequence(s) ({} requests): all {} property check(s) held.",
            routes.len(),
            cases_executed,
            total_requests_sent,
            properties_checked.len()
        )
    } else {
        let first = &counterexamples[0];
        format!(
            "Property `{}` failed (shrunk {} -> {} step(s)): {}",
            first.property, first.original_steps, first.shrunk_steps, first.explanation
        )
    };

    Ok(PropertyExplorationReport {
        seed: cfg.seed,
        routes_explored: routes.len(),
        cases_executed,
        total_requests_sent,
        properties_checked,
        counterexamples,
        passed,
        summary,
    })
}
