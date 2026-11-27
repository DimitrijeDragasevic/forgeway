//! Tri-Fork (`Base-A`, `Base-B`, `Candidate`) differential proof engine implementing
//! Twitter Diffy-style automatic JSON noise subtraction and N+1 SQL regression detection.

use std::collections::BTreeSet;

use bytes::Bytes;
use mf_protocol::{
    BehavioralDiffKind, DbLockProof, EndpointDelta, HttpMessage, ReplayCorpus, ReplayPolicyConfig,
    TriForkProofReport,
};
use serde_json::Value;

use crate::http_client::{send_http1_request, ParsedOrigin};
use crate::ReplayError;

const SQL_QUERIES_HEADER: &str = "x-mf-sql-queries";

struct ExchangeMeta<'a> {
    exchange_id: &'a str,
    method: &'a str,
    path: &'a str,
    base_status: u16,
    candidate_status: u16,
}

impl ExchangeMeta<'_> {
    fn make_delta(
        &self,
        kind: BehavioralDiffKind,
        json_path: String,
        base_summary: String,
        candidate_summary: String,
        is_breaking: bool,
    ) -> EndpointDelta {
        EndpointDelta {
            exchange_id: self.exchange_id.to_string(),
            method: self.method.to_string(),
            path: self.path.to_string(),
            base_status: self.base_status,
            candidate_status: self.candidate_status,
            kind,
            json_path,
            base_summary,
            candidate_summary,
            is_breaking,
        }
    }
}

/// Pure deterministic evaluation of Tri-Fork (`Base-A`, `Base-B`, `Candidate`) HTTP responses
/// and per-exchange SQL query counts against [`ReplayPolicyConfig`].
#[allow(clippy::too_many_arguments)]
pub fn evaluate_trifork_responses(
    corpus: &ReplayCorpus,
    base_a: &[HttpMessage],
    base_b: &[HttpMessage],
    candidate: &[HttpMessage],
    base_sql: &[Option<u64>],
    candidate_sql: &[Option<u64>],
    policy: &ReplayPolicyConfig,
    db_lock_proof: Option<DbLockProof>,
) -> TriForkProofReport {
    let total_exchanges = corpus.exchanges.len();
    let mut identical_count = 0usize;
    let mut all_noise_paths: BTreeSet<String> = BTreeSet::new();
    let mut deltas: Vec<EndpointDelta> = Vec::new();
    let mut base_5xx_count = 0usize;
    let mut candidate_5xx_count = 0usize;
    let mut base_sql_queries = 0u64;
    let mut candidate_sql_queries = 0u64;

    for (idx, exchange) in corpus.exchanges.iter().enumerate() {
        let method = exchange.inbound_request.method.as_deref().unwrap_or("GET");
        let path = exchange.inbound_request.path.as_deref().unwrap_or("/");

        let (Some(msg_a), Some(msg_b), Some(msg_cand)) =
            (base_a.get(idx), base_b.get(idx), candidate.get(idx))
        else {
            let base_status = base_a.get(idx).and_then(|m| m.status).unwrap_or(0);
            let cand_status = candidate.get(idx).and_then(|m| m.status).unwrap_or(0);
            if is_5xx(base_status) {
                base_5xx_count += 1;
            }
            if is_5xx(cand_status) {
                candidate_5xx_count += 1;
            }
            deltas.push(EndpointDelta {
                exchange_id: exchange.exchange_id.clone(),
                method: method.to_string(),
                path: path.to_string(),
                base_status,
                candidate_status: cand_status,
                kind: BehavioralDiffKind::StatusChanged,
                json_path: "$".to_string(),
                base_summary: format!("status={base_status}"),
                candidate_summary: format!("missing_or_truncated(status={cand_status})"),
                is_breaking: true,
            });
            continue;
        };

        let base_status = msg_a.status.unwrap_or(200);
        let cand_status = msg_cand.status.unwrap_or(200);

        if is_5xx(base_status) {
            base_5xx_count += 1;
        }
        if is_5xx(cand_status) {
            candidate_5xx_count += 1;
        }

        let bq_opt = resolve_sql_count(base_sql.get(idx).copied().flatten(), msg_a);
        let cq_opt = resolve_sql_count(candidate_sql.get(idx).copied().flatten(), msg_cand);

        if let Some(bq) = bq_opt {
            base_sql_queries = base_sql_queries.saturating_add(bq);
        }
        if let Some(cq) = cq_opt {
            candidate_sql_queries = candidate_sql_queries.saturating_add(cq);
        }

        let meta = ExchangeMeta {
            exchange_id: &exchange.exchange_id,
            method,
            path,
            base_status,
            candidate_status: cand_status,
        };

        let deltas_before = deltas.len();

        // 1. HTTP Status Comparison
        if base_status != cand_status {
            deltas.push(meta.make_delta(
                BehavioralDiffKind::StatusChanged,
                "$".to_string(),
                base_status.to_string(),
                cand_status.to_string(),
                true,
            ));
        }

        // 2. Body Comparison: JSON AST Noise Calibration & Diffing, or Plain Text Fallback
        let parsed_a = parse_non_empty_json(&msg_a.body_utf8);
        let parsed_b = parse_non_empty_json(&msg_b.body_utf8);
        let parsed_cand = parse_non_empty_json(&msg_cand.body_utf8);

        match (parsed_a, parsed_b, parsed_cand) {
            (Some(val_a), Some(val_b), Some(val_cand)) => {
                let mut exchange_noise: BTreeSet<String> = BTreeSet::new();
                collect_json_noise_paths(&val_a, &val_b, "$", &mut exchange_noise);
                all_noise_paths.extend(exchange_noise.iter().cloned());

                diff_json_values(
                    &val_a,
                    &val_cand,
                    "$",
                    &exchange_noise,
                    policy,
                    &meta,
                    &mut deltas,
                );
            }
            (Some(val_a), Some(val_b), None) => {
                let mut exchange_noise: BTreeSet<String> = BTreeSet::new();
                collect_json_noise_paths(&val_a, &val_b, "$", &mut exchange_noise);
                all_noise_paths.extend(exchange_noise.iter().cloned());

                if !exchange_noise.contains("$") {
                    deltas.push(meta.make_delta(
                        BehavioralDiffKind::BodyTextChanged,
                        "$".to_string(),
                        truncate_summary(&msg_a.body_utf8),
                        truncate_summary(&msg_cand.body_utf8),
                        true,
                    ));
                }
            }
            _ => {
                if msg_a.body_utf8 == msg_b.body_utf8 && msg_cand.body_utf8 != msg_a.body_utf8 {
                    deltas.push(meta.make_delta(
                        BehavioralDiffKind::BodyTextChanged,
                        "$".to_string(),
                        truncate_summary(&msg_a.body_utf8),
                        truncate_summary(&msg_cand.body_utf8),
                        true,
                    ));
                }
            }
        }

        // 3. Per-exchange SQL N+1 Query Regression Check
        if let (Some(bq), Some(cq)) = (bq_opt, cq_opt) {
            let added = (cq as i64).saturating_sub(bq as i64);
            if added > policy.max_added_queries_per_req {
                deltas.push(meta.make_delta(
                    BehavioralDiffKind::SqlQueryRegression,
                    "$".to_string(),
                    format!("{bq} sql queries"),
                    format!("{cq} sql queries (+{added})"),
                    true,
                ));
            }
        }

        if deltas.len() == deltas_before {
            identical_count += 1;
        }
    }

    let breaking_deltas = deltas.iter().filter(|d| d.is_breaking).count();
    let status_5xx_ok = !policy.fail_on_5xx_increase || candidate_5xx_count <= base_5xx_count;
    let db_lock_ok = match &db_lock_proof {
        Some(proof) => proof.passed,
        None => true,
    };
    let passed = breaking_deltas == 0 && status_5xx_ok && db_lock_ok;

    TriForkProofReport {
        total_exchanges,
        identical_count,
        auto_masked_noise_paths: all_noise_paths.into_iter().collect(),
        deltas,
        breaking_deltas,
        base_5xx_count,
        candidate_5xx_count,
        base_sql_queries,
        candidate_sql_queries,
        db_lock_proof,
        passed,
    }
}

/// Replays every recorded inbound request in `corpus` sequentially against `target_origin`,
/// returning collected HTTP responses and optional `x-mf-sql-queries` counts.
pub async fn replay_corpus_against_target(
    corpus: &ReplayCorpus,
    target_origin: &str,
) -> Result<(Vec<HttpMessage>, Vec<Option<u64>>), ReplayError> {
    let origin = ParsedOrigin::parse(target_origin)?;
    let mut responses = Vec::with_capacity(corpus.exchanges.len());
    let mut sql_counts = Vec::with_capacity(corpus.exchanges.len());

    for exchange in &corpus.exchanges {
        let method = exchange.inbound_request.method.as_deref().unwrap_or("GET");
        let path = exchange.inbound_request.path.as_deref().unwrap_or("/");
        let body = Bytes::from(exchange.inbound_request.body_utf8.clone());

        let raw_resp = send_http1_request(
            &origin,
            method,
            path,
            &exchange.inbound_request.headers,
            body,
        )
        .await?;

        let sql_q = raw_resp
            .headers
            .get(SQL_QUERIES_HEADER)
            .and_then(|v| v.trim().parse::<u64>().ok());

        let body_utf8 = String::from_utf8_lossy(&raw_resp.body).into_owned();
        responses.push(HttpMessage {
            method: Some(method.to_string()),
            path: Some(path.to_string()),
            status: Some(raw_resp.status),
            headers: raw_resp.headers,
            body_utf8,
        });
        sql_counts.push(sql_q);
    }

    Ok((responses, sql_counts))
}

/// Concurrently replays `corpus` against `Base-A`, `Base-B`, and `Candidate` origins using
/// `tokio::try_join!` and computes the [`TriForkProofReport`].
pub async fn run_trifork_proof_live(
    corpus: &ReplayCorpus,
    base_a_origin: &str,
    base_b_origin: &str,
    candidate_origin: &str,
    policy: &ReplayPolicyConfig,
    db_lock_proof: Option<DbLockProof>,
) -> Result<TriForkProofReport, ReplayError> {
    let ((base_a, base_a_sql), (base_b, _base_b_sql), (candidate, candidate_sql)) = tokio::try_join!(
        replay_corpus_against_target(corpus, base_a_origin),
        replay_corpus_against_target(corpus, base_b_origin),
        replay_corpus_against_target(corpus, candidate_origin),
    )?;

    Ok(evaluate_trifork_responses(
        corpus,
        &base_a,
        &base_b,
        &candidate,
        &base_a_sql,
        &candidate_sql,
        policy,
        db_lock_proof,
    ))
}

fn resolve_sql_count(explicit: Option<u64>, msg: &HttpMessage) -> Option<u64> {
    explicit.or_else(|| {
        msg.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(SQL_QUERIES_HEADER))
            .and_then(|(_, v)| v.trim().parse::<u64>().ok())
    })
}

fn is_5xx(status: u16) -> bool {
    (500..=599).contains(&status)
}

fn parse_non_empty_json(raw: &str) -> Option<Value> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    serde_json::from_str::<Value>(trimmed).ok()
}

fn collect_json_noise_paths(
    base_a: &Value,
    base_b: &Value,
    path: &str,
    noise_paths: &mut BTreeSet<String>,
) {
    if base_a == base_b {
        return;
    }

    match (base_a, base_b) {
        (Value::Object(map_a), Value::Object(map_b)) => {
            let keys: BTreeSet<&str> = map_a
                .keys()
                .map(String::as_str)
                .chain(map_b.keys().map(String::as_str))
                .collect();
            for key in keys {
                let child_path = format!("{path}.{key}");
                match (map_a.get(key), map_b.get(key)) {
                    (Some(va), Some(vb)) => {
                        collect_json_noise_paths(va, vb, &child_path, noise_paths);
                    }
                    _ => {
                        noise_paths.insert(child_path);
                    }
                }
            }
        }
        (Value::Array(arr_a), Value::Array(arr_b)) => {
            if arr_a.len() != arr_b.len() {
                noise_paths.insert(path.to_string());
            } else {
                for (idx, (va, vb)) in arr_a.iter().zip(arr_b.iter()).enumerate() {
                    let elem_path = format!("{path}[{idx}]");
                    collect_json_noise_paths(va, vb, &elem_path, noise_paths);
                }
            }
        }
        _ => {
            noise_paths.insert(path.to_string());
        }
    }
}

fn diff_json_values(
    base_a: &Value,
    candidate: &Value,
    path: &str,
    noise_paths: &BTreeSet<String>,
    policy: &ReplayPolicyConfig,
    meta: &ExchangeMeta<'_>,
    deltas: &mut Vec<EndpointDelta>,
) {
    if noise_paths.contains(path) {
        return;
    }

    match (base_a, candidate) {
        (Value::Object(map_base), Value::Object(map_cand)) => {
            let keys: BTreeSet<&str> = map_base
                .keys()
                .map(String::as_str)
                .chain(map_cand.keys().map(String::as_str))
                .collect();

            for key in keys {
                let child_path = format!("{path}.{key}");
                if noise_paths.contains(&child_path) {
                    continue;
                }
                match (map_base.get(key), map_cand.get(key)) {
                    (None, Some(vc)) => {
                        deltas.push(meta.make_delta(
                            BehavioralDiffKind::JsonFieldAdded,
                            child_path,
                            "<absent>".to_string(),
                            summarize_json_value(vc),
                            false,
                        ));
                    }
                    (Some(vb), None) => {
                        deltas.push(meta.make_delta(
                            BehavioralDiffKind::JsonFieldRemoved,
                            child_path,
                            summarize_json_value(vb),
                            "<absent>".to_string(),
                            policy.fail_on_schema_break,
                        ));
                    }
                    (Some(vb), Some(vc)) => {
                        diff_json_values(vb, vc, &child_path, noise_paths, policy, meta, deltas);
                    }
                    (None, None) => {}
                }
            }
        }
        (Value::Array(arr_base), Value::Array(arr_cand)) => {
            if arr_base.len() != arr_cand.len() {
                deltas.push(meta.make_delta(
                    BehavioralDiffKind::JsonValueChanged,
                    path.to_string(),
                    format!("array(len={})", arr_base.len()),
                    format!("array(len={})", arr_cand.len()),
                    true,
                ));
            } else {
                for (idx, (vb, vc)) in arr_base.iter().zip(arr_cand.iter()).enumerate() {
                    let elem_path = format!("{path}[{idx}]");
                    diff_json_values(vb, vc, &elem_path, noise_paths, policy, meta, deltas);
                }
            }
        }
        (Value::Null, Value::Null) => {}
        (Value::Bool(b1), Value::Bool(b2)) => {
            if b1 != b2 {
                deltas.push(meta.make_delta(
                    BehavioralDiffKind::JsonValueChanged,
                    path.to_string(),
                    b1.to_string(),
                    b2.to_string(),
                    true,
                ));
            }
        }
        (Value::Number(n1), Value::Number(n2)) => {
            if n1 != n2 {
                deltas.push(meta.make_delta(
                    BehavioralDiffKind::JsonValueChanged,
                    path.to_string(),
                    n1.to_string(),
                    n2.to_string(),
                    true,
                ));
            }
        }
        (Value::String(s1), Value::String(s2)) => {
            if s1 != s2 {
                deltas.push(meta.make_delta(
                    BehavioralDiffKind::JsonValueChanged,
                    path.to_string(),
                    truncate_summary(s1),
                    truncate_summary(s2),
                    true,
                ));
            }
        }
        _ => {
            deltas.push(meta.make_delta(
                BehavioralDiffKind::JsonTypeChanged,
                path.to_string(),
                format!(
                    "{}: {}",
                    json_type_name(base_a),
                    summarize_json_value(base_a)
                ),
                format!(
                    "{}: {}",
                    json_type_name(candidate),
                    summarize_json_value(candidate)
                ),
                true,
            ));
        }
    }
}

fn json_type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn summarize_json_value(v: &Value) -> String {
    let raw = v.to_string();
    truncate_summary(&raw)
}

fn truncate_summary(s: &str) -> String {
    const MAX_CHARS: usize = 120;
    if s.chars().count() <= MAX_CHARS {
        s.to_string()
    } else {
        let prefix: String = s.chars().take(MAX_CHARS).collect();
        format!("{prefix}...")
    }
}
