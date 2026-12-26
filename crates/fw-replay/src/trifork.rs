//! Tri-Fork (`Base-A`, `Base-B`, `Candidate`) differential proof engine implementing
//! Twitter Diffy-style automatic JSON noise subtraction and N+1 SQL regression detection.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use bytes::Bytes;
use fw_protocol::{
    sha256_hex, BehavioralDiffKind, DbLockProof, EndpointDelta, HttpMessage, ReplayCorpus,
    ReplayPolicyConfig, TriForkProofReport,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::http_client::{send_http1_request_with_tls, ParsedOrigin};
use crate::ReplayError;

const SQL_QUERIES_HEADER: &str = "x-fw-sql-queries";
const REPLAY_MARKER_HEADER: &str = "x-forgeway-replay";
const FIXED_CLOCK_HEADER: &str = "x-forgeway-fixed-clock";
const CRITICAL_RESPONSE_HEADERS: &[&str] = &["content-type", "location"];
const TRANSPORT_RESPONSE_HEADERS: &[&str] = &[
    "content-length",
    "transfer-encoding",
    "connection",
    "keep-alive",
    SQL_QUERIES_HEADER,
    REPLAY_MARKER_HEADER,
    FIXED_CLOCK_HEADER,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct NoisePathInfo {
    present_in_both: bool,
    agreed_type: Option<&'static str>,
    variable_length_array: bool,
    agreed_array_elem_type: Option<&'static str>,
}

/// Summary report produced by [`replay_corpus_repeatedly`], proving whether a recorded
/// corpus replays deterministically across multiple sequential runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepeatReplayReport {
    pub runs: usize,
    pub exchanges_per_run: usize,
    pub identical_runs: usize,
    pub all_identical: bool,
    pub p50_ms: u64,
    pub p95_ms: u64,
    pub mismatches: Vec<String>,
}

/// Live Tri-Fork proof enriched with measured latency percentiles and 5xx error rates
/// for Base (before) vs Candidate (after) comparisons.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TriForkMeasuredProof {
    pub report: TriForkProofReport,
    pub base_p50_ms: u64,
    pub candidate_p50_ms: u64,
    pub latency_delta_ms: i64,
    pub base_error_rate_pct: f64,
    pub candidate_error_rate_pct: f64,
}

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

    let ignored_headers: BTreeSet<String> = policy
        .ignore_headers
        .iter()
        .map(|h| h.trim().to_ascii_lowercase())
        .filter(|h| !h.is_empty())
        .collect();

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

        let base_a_status = msg_a.status.unwrap_or(200);
        let base_b_status = msg_b.status.unwrap_or(200);
        let cand_status = msg_cand.status.unwrap_or(200);

        if is_5xx(base_a_status) || is_5xx(base_b_status) {
            base_5xx_count += 1;
        }
        if is_5xx(cand_status) {
            candidate_5xx_count += 1;
        }

        // Calibrate base SQL counts across both Base-A and Base-B so inherent
        // baseline query jitter between Base-A and Base-B does not cause false positives.
        let bq_a_opt = resolve_sql_count(base_sql.get(idx).copied().flatten(), msg_a);
        let bq_b_opt = resolve_sql_count(None, msg_b);
        let bq_opt = match (bq_a_opt, bq_b_opt) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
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
            base_status: base_a_status,
            candidate_status: cand_status,
        };

        let deltas_before = deltas.len();

        // 1. HTTP Status Comparison (calibrated against Base-A and Base-B)
        let status_matches_base = if base_a_status == base_b_status {
            cand_status == base_a_status
        } else {
            cand_status == base_a_status || cand_status == base_b_status
        };
        if !status_matches_base {
            let base_summary = if base_a_status == base_b_status {
                base_a_status.to_string()
            } else {
                format!("{base_a_status}|{base_b_status}")
            };
            deltas.push(meta.make_delta(
                BehavioralDiffKind::StatusChanged,
                "$".to_string(),
                base_summary,
                cand_status.to_string(),
                true,
            ));
        }

        // 1b. Response Header Comparison (respecting `[replay].ignore_headers`).
        // Critical headers (`content-type`, `location`) are breaking unless ignored;
        // other non-transport semantic headers are recorded as non-breaking diffs unless ignored.
        let mut header_names: BTreeSet<String> = CRITICAL_RESPONSE_HEADERS
            .iter()
            .map(|h| (*h).to_string())
            .collect();
        for msg in [msg_a, msg_b, msg_cand] {
            for k in msg.headers.keys() {
                let lower = k.trim().to_ascii_lowercase();
                if lower.is_empty()
                    || TRANSPORT_RESPONSE_HEADERS.contains(&lower.as_str())
                    || lower.starts_with("x-fw-")
                    || lower.starts_with("x-forgeway-")
                {
                    continue;
                }
                header_names.insert(lower);
            }
        }
        for hdr_name in header_names {
            if ignored_headers.contains(&hdr_name) {
                continue;
            }
            let ha = normalized_response_header(msg_a, &hdr_name);
            let hb = normalized_response_header(msg_b, &hdr_name);
            let hc = normalized_response_header(msg_cand, &hdr_name);
            if ha == hb && hc != ha {
                let is_critical = CRITICAL_RESPONSE_HEADERS.contains(&hdr_name.as_str());
                deltas.push(meta.make_delta(
                    BehavioralDiffKind::BodyTextChanged,
                    format!("$header.{hdr_name}"),
                    ha.unwrap_or_else(|| "<absent>".to_string()),
                    hc.unwrap_or_else(|| "<absent>".to_string()),
                    is_critical,
                ));
            }
        }

        // 2. Body Comparison: Exact Raw Bytes for Binary, JSON AST Noise Calibration & Diffing, or Plain Text Fallback
        let any_binary =
            msg_a.is_binary_body() || msg_b.is_binary_body() || msg_cand.is_binary_body();
        if any_binary {
            let bytes_a = msg_a.raw_body_bytes();
            let bytes_b = msg_b.raw_body_bytes();
            let bytes_cand = msg_cand.raw_body_bytes();
            if bytes_a == bytes_b && bytes_cand != bytes_a {
                let first_diff = bytes_a
                    .iter()
                    .zip(bytes_cand.iter())
                    .position(|(a, b)| a != b)
                    .unwrap_or_else(|| bytes_a.len().min(bytes_cand.len()));
                let sha_a = sha256_hex(&bytes_a);
                let sha_c = sha256_hex(&bytes_cand);
                deltas.push(meta.make_delta(
                    BehavioralDiffKind::BodyTextChanged,
                    "$".to_string(),
                    format!("binary(len={}, sha256={})", bytes_a.len(), &sha_a[..16]),
                    format!(
                        "binary(len={}, sha256={}, first_diff_offset={first_diff})",
                        bytes_cand.len(),
                        &sha_c[..16]
                    ),
                    true,
                ));
            }
        } else {
            let parsed_a = parse_non_empty_json(&msg_a.body_utf8);
            let parsed_b = parse_non_empty_json(&msg_b.body_utf8);
            let parsed_cand = parse_non_empty_json(&msg_cand.body_utf8);

            match (parsed_a, parsed_b, parsed_cand) {
                (Some(raw_a), Some(raw_b), Some(raw_cand)) => {
                    let (val_a, val_b, val_cand) = if policy.canonical_json_matching {
                        (
                            crate::stub_server::canonicalize_json_value(raw_a),
                            crate::stub_server::canonicalize_json_value(raw_b),
                            crate::stub_server::canonicalize_json_value(raw_cand),
                        )
                    } else {
                        (raw_a, raw_b, raw_cand)
                    };
                    let mut exchange_noise: BTreeMap<String, NoisePathInfo> = BTreeMap::new();
                    collect_json_noise_paths(&val_a, &val_b, "$", &mut exchange_noise);
                    for (noise_path, info) in &exchange_noise {
                        if noise_path == "$" && info.variable_length_array {
                            all_noise_paths.insert("$[*]".to_string());
                        } else {
                            all_noise_paths.insert(noise_path.clone());
                        }
                    }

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
                    let mut exchange_noise: BTreeMap<String, NoisePathInfo> = BTreeMap::new();
                    collect_json_noise_paths(&val_a, &val_b, "$", &mut exchange_noise);
                    for (noise_path, info) in &exchange_noise {
                        if noise_path == "$" && info.variable_length_array {
                            all_noise_paths.insert("$[*]".to_string());
                        } else {
                            all_noise_paths.insert(noise_path.clone());
                        }
                    }

                    let root_untyped_noise = exchange_noise.get("$").is_some_and(|info| {
                        !info.variable_length_array && info.agreed_type.is_none()
                    });
                    if !root_untyped_noise {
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
/// returning collected HTTP responses and optional `x-fw-sql-queries` counts.
pub async fn replay_corpus_against_target(
    corpus: &ReplayCorpus,
    target_origin: &str,
) -> Result<(Vec<HttpMessage>, Vec<Option<u64>>), ReplayError> {
    replay_corpus_against_target_with_tls(corpus, target_origin, None).await
}

/// Replays every recorded inbound request in `corpus` sequentially against `target_origin`
/// (`http://` or `https://`), optionally trusting an extra CA PEM bundle for strict TLS
/// verification of self-signed/corporate certificates.
pub async fn replay_corpus_against_target_with_tls(
    corpus: &ReplayCorpus,
    target_origin: &str,
    extra_ca_pem: Option<&[u8]>,
) -> Result<(Vec<HttpMessage>, Vec<Option<u64>>), ReplayError> {
    let (responses, sql_counts, _latencies_ms) =
        replay_corpus_against_target_timed(corpus, target_origin, extra_ca_pem).await?;
    Ok((responses, sql_counts))
}

async fn replay_corpus_against_target_timed(
    corpus: &ReplayCorpus,
    target_origin: &str,
    extra_ca_pem: Option<&[u8]>,
) -> Result<(Vec<HttpMessage>, Vec<Option<u64>>, Vec<u64>), ReplayError> {
    let origin = ParsedOrigin::parse(target_origin)?;
    let mut responses = Vec::with_capacity(corpus.exchanges.len());
    let mut sql_counts = Vec::with_capacity(corpus.exchanges.len());
    let mut latencies_ms = Vec::with_capacity(corpus.exchanges.len());

    for exchange in &corpus.exchanges {
        let method = exchange.inbound_request.method.as_deref().unwrap_or("GET");
        let path = exchange.inbound_request.path.as_deref().unwrap_or("/");
        let body = Bytes::from(exchange.inbound_request.raw_body_bytes());

        let started = Instant::now();
        let raw_resp = send_http1_request_with_tls(
            &origin,
            method,
            path,
            &exchange.inbound_request.headers,
            body,
            extra_ca_pem,
        )
        .await?;
        let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

        let sql_q = raw_resp
            .headers
            .get(SQL_QUERIES_HEADER)
            .and_then(|v| v.trim().parse::<u64>().ok());

        let mut msg = HttpMessage {
            method: Some(method.to_string()),
            path: Some(path.to_string()),
            status: Some(raw_resp.status),
            headers: raw_resp.headers,
            body_utf8: String::new(),
        };
        msg.set_body_bytes(&raw_resp.body);
        responses.push(msg);
        sql_counts.push(sql_q);
        latencies_ms.push(elapsed_ms);
    }

    Ok((responses, sql_counts, latencies_ms))
}

#[derive(Debug, PartialEq, Eq)]
enum ComparableResponseBody {
    Text(String),
    Binary(Vec<u8>),
}

impl ComparableResponseBody {
    fn from_bytes(raw: &[u8]) -> Self {
        match std::str::from_utf8(raw) {
            Ok(text) => Self::Text(normalize_response_body(text)),
            Err(_) => Self::Binary(raw.to_vec()),
        }
    }

    fn summary(&self) -> String {
        match self {
            Self::Text(s) => truncate_summary(s),
            Self::Binary(b) => {
                let digest = sha256_hex(b);
                format!("binary(len={}, sha256={})", b.len(), &digest[..16])
            }
        }
    }
}

/// Replays every exchange in `corpus` against `target_origin` `runs` times sequentially,
/// injecting `x-forgeway-replay: 1` and optional `x-forgeway-fixed-clock`, comparing status
/// codes and normalized JSON/text/binary response bodies across all runs, and computing real
/// `p50_ms` / `p95_ms` latency percentiles.
pub async fn replay_corpus_repeatedly(
    corpus: &ReplayCorpus,
    target_origin: &str,
    runs: usize,
    fixed_clock_utc: Option<&str>,
) -> Result<RepeatReplayReport, ReplayError> {
    replay_corpus_repeatedly_with_tls(corpus, target_origin, runs, fixed_clock_utc, None).await
}

/// Variant of [`replay_corpus_repeatedly`] accepting an optional custom CA PEM bundle for
/// strict TLS verification of `https://` targets.
pub async fn replay_corpus_repeatedly_with_tls(
    corpus: &ReplayCorpus,
    target_origin: &str,
    runs: usize,
    fixed_clock_utc: Option<&str>,
    extra_ca_pem: Option<&[u8]>,
) -> Result<RepeatReplayReport, ReplayError> {
    if runs == 0 {
        return Err(ReplayError::InvalidInput(
            "repeat replay requires runs >= 1".to_string(),
        ));
    }

    let origin = ParsedOrigin::parse(target_origin)?;
    let exchanges_per_run = corpus.exchanges.len();
    let mut baseline: Vec<(u16, ComparableResponseBody)> = Vec::with_capacity(exchanges_per_run);
    let mut latencies_ms: Vec<u64> = Vec::with_capacity(runs.saturating_mul(exchanges_per_run));
    let mut mismatches: Vec<String> = Vec::new();
    let mut identical_runs = 0usize;

    for run_idx in 0..runs {
        let mut run_identical = true;

        for (ex_idx, exchange) in corpus.exchanges.iter().enumerate() {
            let method = exchange.inbound_request.method.as_deref().unwrap_or("GET");
            let path = exchange.inbound_request.path.as_deref().unwrap_or("/");
            let body = Bytes::from(exchange.inbound_request.raw_body_bytes());
            let headers =
                build_repeat_replay_headers(&exchange.inbound_request.headers, fixed_clock_utc);

            let started = Instant::now();
            let raw_resp =
                send_http1_request_with_tls(&origin, method, path, &headers, body, extra_ca_pem)
                    .await?;
            let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            latencies_ms.push(elapsed_ms);

            let comparable_body = ComparableResponseBody::from_bytes(&raw_resp.body);

            if run_idx == 0 {
                baseline.push((raw_resp.status, comparable_body));
            } else if let Some((base_status, base_body)) = baseline.get(ex_idx) {
                if raw_resp.status != *base_status {
                    run_identical = false;
                    mismatches.push(format!(
                        "run {} exchange {} ({} {}): status mismatch baseline={} got={}",
                        run_idx + 1,
                        exchange.exchange_id,
                        method,
                        path,
                        base_status,
                        raw_resp.status
                    ));
                }
                if comparable_body != *base_body {
                    run_identical = false;
                    mismatches.push(format!(
                        "run {} exchange {} ({} {}): body mismatch baseline={} got={}",
                        run_idx + 1,
                        exchange.exchange_id,
                        method,
                        path,
                        base_body.summary(),
                        comparable_body.summary()
                    ));
                }
            }
        }

        if run_idx == 0 || run_identical {
            identical_runs += 1;
        }
    }

    let p50_ms = percentile_ms(&latencies_ms, 50);
    let p95_ms = percentile_ms(&latencies_ms, 95);
    let all_identical = identical_runs == runs && mismatches.is_empty();

    Ok(RepeatReplayReport {
        runs,
        exchanges_per_run,
        identical_runs,
        all_identical,
        p50_ms,
        p95_ms,
        mismatches,
    })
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
    run_trifork_proof_live_with_tls(
        corpus,
        base_a_origin,
        base_b_origin,
        candidate_origin,
        policy,
        db_lock_proof,
        None,
    )
    .await
}

/// Variant of [`run_trifork_proof_live`] accepting an optional custom CA PEM bundle for
/// strict TLS verification of `https://` targets.
pub async fn run_trifork_proof_live_with_tls(
    corpus: &ReplayCorpus,
    base_a_origin: &str,
    base_b_origin: &str,
    candidate_origin: &str,
    policy: &ReplayPolicyConfig,
    db_lock_proof: Option<DbLockProof>,
    extra_ca_pem: Option<&[u8]>,
) -> Result<TriForkProofReport, ReplayError> {
    let ((base_a, base_a_sql), (base_b, base_b_sql), (candidate, candidate_sql)) = tokio::try_join!(
        replay_corpus_against_target_with_tls(corpus, base_a_origin, extra_ca_pem),
        replay_corpus_against_target_with_tls(corpus, base_b_origin, extra_ca_pem),
        replay_corpus_against_target_with_tls(corpus, candidate_origin, extra_ca_pem),
    )?;
    let calibrated_base_sql = merge_base_sql_counts(&base_a_sql, &base_b_sql);

    Ok(evaluate_trifork_responses(
        corpus,
        &base_a,
        &base_b,
        &candidate,
        &calibrated_base_sql,
        &candidate_sql,
        policy,
        db_lock_proof,
    ))
}

/// Concurrently replays `corpus` against `Base-A`, `Base-B`, and `Candidate` origins,
/// measuring per-exchange latency percentiles and 5xx error rates alongside the
/// [`TriForkProofReport`].
pub async fn run_trifork_proof_measured(
    corpus: &ReplayCorpus,
    base_a_origin: &str,
    base_b_origin: &str,
    candidate_origin: &str,
    policy: &ReplayPolicyConfig,
) -> Result<TriForkMeasuredProof, ReplayError> {
    let (
        (base_a, base_a_sql, base_a_latencies),
        (base_b, base_b_sql, _base_b_latencies),
        (candidate, candidate_sql, candidate_latencies),
    ) = tokio::try_join!(
        replay_corpus_against_target_timed(corpus, base_a_origin, None),
        replay_corpus_against_target_timed(corpus, base_b_origin, None),
        replay_corpus_against_target_timed(corpus, candidate_origin, None),
    )?;
    let calibrated_base_sql = merge_base_sql_counts(&base_a_sql, &base_b_sql);

    let report = evaluate_trifork_responses(
        corpus,
        &base_a,
        &base_b,
        &candidate,
        &calibrated_base_sql,
        &candidate_sql,
        policy,
        None,
    );

    let base_p50_ms = percentile_ms(&base_a_latencies, 50);
    let candidate_p50_ms = percentile_ms(&candidate_latencies, 50);
    let latency_delta_ms = i64::try_from(candidate_p50_ms)
        .unwrap_or(i64::MAX)
        .saturating_sub(i64::try_from(base_p50_ms).unwrap_or(i64::MAX));
    let base_error_rate_pct = error_rate_pct(report.base_5xx_count, report.total_exchanges);
    let candidate_error_rate_pct =
        error_rate_pct(report.candidate_5xx_count, report.total_exchanges);

    Ok(TriForkMeasuredProof {
        report,
        base_p50_ms,
        candidate_p50_ms,
        latency_delta_ms,
        base_error_rate_pct,
        candidate_error_rate_pct,
    })
}

/// Renders a crisp GitHub-flavored Markdown before-and-after PR summary table for a
/// [`TriForkMeasuredProof`].
pub fn render_measured_proof_markdown(
    measured: &TriForkMeasuredProof,
    repo: &str,
    pr_number: Option<u64>,
) -> String {
    use std::fmt::Write as _;

    let report = &measured.report;
    let verdict = if report.passed { "PASS" } else { "FAIL" };
    let responses_changed = report
        .total_exchanges
        .saturating_sub(report.identical_count);
    let five_xx_delta = i64::try_from(report.candidate_5xx_count)
        .unwrap_or(i64::MAX)
        .saturating_sub(i64::try_from(report.base_5xx_count).unwrap_or(i64::MAX));
    let sql_delta = i64::try_from(report.candidate_sql_queries)
        .unwrap_or(i64::MAX)
        .saturating_sub(i64::try_from(report.base_sql_queries).unwrap_or(i64::MAX));

    let mut out = String::new();
    match pr_number {
        Some(pr) => {
            let _ = writeln!(out, "### Forgeway Tri-Fork Proof: `{repo}` (#{pr})");
        }
        None => {
            let _ = writeln!(out, "### Forgeway Tri-Fork Proof: `{repo}`");
        }
    }
    let _ = writeln!(out);
    let _ = writeln!(out, "**Verdict:** {verdict}");
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "| Metric | Base (Before) | Candidate (After) | Delta |"
    );
    let _ = writeln!(out, "| --- | ---: | ---: | ---: |");
    let _ = writeln!(
        out,
        "| Responses changed | 0 / {} | {} / {} | {} |",
        report.total_exchanges,
        responses_changed,
        report.total_exchanges,
        format_signed_i64(i64::try_from(responses_changed).unwrap_or(i64::MAX))
    );
    let _ = writeln!(
        out,
        "| Breaking deltas | 0 | {} | {} |",
        report.breaking_deltas,
        format_signed_i64(i64::try_from(report.breaking_deltas).unwrap_or(i64::MAX))
    );
    let _ = writeln!(
        out,
        "| p50 latency | {} ms | {} ms | {} ms |",
        measured.base_p50_ms,
        measured.candidate_p50_ms,
        format_signed_i64(measured.latency_delta_ms)
    );
    let _ = writeln!(
        out,
        "| 5xx count | {} ({:.1}%) | {} ({:.1}%) | {} |",
        report.base_5xx_count,
        measured.base_error_rate_pct,
        report.candidate_5xx_count,
        measured.candidate_error_rate_pct,
        format_signed_i64(five_xx_delta)
    );
    let _ = writeln!(
        out,
        "| SQL query count | {} | {} | {} |",
        report.base_sql_queries,
        report.candidate_sql_queries,
        format_signed_i64(sql_delta)
    );
    let _ = writeln!(
        out,
        "| Auto-masked noise fields | {} | {} | masked |",
        report.auto_masked_noise_paths.len(),
        report.auto_masked_noise_paths.len()
    );

    if !report.auto_masked_noise_paths.is_empty() {
        let masked_list = report
            .auto_masked_noise_paths
            .iter()
            .map(|p| format!("`{p}`"))
            .collect::<Vec<_>>()
            .join(", ");
        let _ = writeln!(out);
        let _ = writeln!(out, "**Auto-masked noise fields:** {masked_list}");
    }

    if !report.deltas.is_empty() {
        let _ = writeln!(out);
        let _ = writeln!(out, "#### Behavioral Deltas");
        let _ = writeln!(out);
        let _ = writeln!(
            out,
            "| Exchange | Endpoint | Kind | Path | Base | Candidate | Breaking |"
        );
        let _ = writeln!(out, "| --- | --- | --- | --- | --- | --- | --- |");
        for delta in &report.deltas {
            let breaking_label = if delta.is_breaking { "yes" } else { "no" };
            let _ = writeln!(
                out,
                "| `{}` | `{} {}` | `{:?}` | `{}` | {} | {} | {} |",
                escape_md_cell(&delta.exchange_id),
                escape_md_cell(&delta.method),
                escape_md_cell(&delta.path),
                delta.kind,
                escape_md_cell(&delta.json_path),
                escape_md_cell(&delta.base_summary),
                escape_md_cell(&delta.candidate_summary),
                breaking_label
            );
        }
    }

    out
}

fn build_repeat_replay_headers(
    base_headers: &BTreeMap<String, String>,
    fixed_clock_utc: Option<&str>,
) -> BTreeMap<String, String> {
    let mut headers = BTreeMap::new();
    for (k, v) in base_headers {
        if k.eq_ignore_ascii_case(REPLAY_MARKER_HEADER)
            || (fixed_clock_utc.is_some() && k.eq_ignore_ascii_case(FIXED_CLOCK_HEADER))
        {
            continue;
        }
        headers.insert(k.clone(), v.clone());
    }
    headers.insert(REPLAY_MARKER_HEADER.to_string(), "1".to_string());
    if let Some(clock) = fixed_clock_utc {
        headers.insert(FIXED_CLOCK_HEADER.to_string(), clock.to_string());
    }
    headers
}

fn normalize_response_body(raw: &str) -> String {
    if let Some(val) = parse_non_empty_json(raw) {
        let canonical = canonicalize_json_value(&val);
        serde_json::to_string(&canonical).unwrap_or_else(|_| raw.replace("\r\n", "\n"))
    } else {
        raw.replace("\r\n", "\n")
    }
}

fn canonicalize_json_value(val: &Value) -> Value {
    match val {
        Value::Object(map) => {
            let mut sorted_keys: Vec<&String> = map.keys().collect();
            sorted_keys.sort();
            let mut canonical_map = serde_json::Map::with_capacity(map.len());
            for key in sorted_keys {
                if let Some(child) = map.get(key) {
                    canonical_map.insert(key.clone(), canonicalize_json_value(child));
                }
            }
            Value::Object(canonical_map)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonicalize_json_value).collect()),
        other => other.clone(),
    }
}

fn percentile_ms(samples: &[u64], percentile: u8) -> u64 {
    if samples.is_empty() {
        return 0;
    }
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    let rank = (sorted.len().saturating_mul(usize::from(percentile)))
        .div_ceil(100)
        .saturating_sub(1);
    sorted[rank.min(sorted.len() - 1)]
}

fn error_rate_pct(error_count: usize, total: usize) -> f64 {
    if total == 0 {
        0.0
    } else {
        (error_count as f64 / total as f64) * 100.0
    }
}

fn format_signed_i64(delta: i64) -> String {
    if delta > 0 {
        format!("+{delta}")
    } else {
        delta.to_string()
    }
}

fn escape_md_cell(s: &str) -> String {
    s.replace('|', "\\|").replace(['\r', '\n'], " ")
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

fn merge_base_sql_counts(a: &[Option<u64>], b: &[Option<u64>]) -> Vec<Option<u64>> {
    let len = a.len().max(b.len());
    (0..len)
        .map(
            |i| match (a.get(i).copied().flatten(), b.get(i).copied().flatten()) {
                (Some(x), Some(y)) => Some(x.max(y)),
                (Some(x), None) => Some(x),
                (None, Some(y)) => Some(y),
                (None, None) => None,
            },
        )
        .collect()
}

fn normalized_response_header(msg: &HttpMessage, header_lower: &str) -> Option<String> {
    let raw = msg
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(header_lower))
        .map(|(_, v)| v.trim())?;
    if header_lower == "content-type" {
        // Normalize media-type casing and parameter spacing (`Application/JSON; charset=UTF-8`).
        let normalized = raw
            .split(';')
            .map(|part| part.trim().to_ascii_lowercase())
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("; ");
        Some(normalized)
    } else {
        Some(raw.to_string())
    }
}

fn uniform_array_element_type(arr_a: &[Value], arr_b: &[Value]) -> Option<&'static str> {
    let mut iter = arr_a.iter().chain(arr_b.iter());
    let first = json_type_name(iter.next()?);
    if iter.all(|v| json_type_name(v) == first) {
        Some(first)
    } else {
        None
    }
}

fn collect_json_noise_paths(
    base_a: &Value,
    base_b: &Value,
    path: &str,
    noise_paths: &mut BTreeMap<String, NoisePathInfo>,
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
                        noise_paths.insert(
                            child_path,
                            NoisePathInfo {
                                present_in_both: false,
                                agreed_type: None,
                                variable_length_array: false,
                                agreed_array_elem_type: None,
                            },
                        );
                    }
                }
            }
        }
        (Value::Array(arr_a), Value::Array(arr_b)) => {
            if arr_a.len() != arr_b.len() {
                noise_paths.insert(
                    path.to_string(),
                    NoisePathInfo {
                        present_in_both: true,
                        agreed_type: Some("array"),
                        variable_length_array: true,
                        agreed_array_elem_type: uniform_array_element_type(arr_a, arr_b),
                    },
                );
            } else {
                for (idx, (va, vb)) in arr_a.iter().zip(arr_b.iter()).enumerate() {
                    let elem_path = format!("{path}[{idx}]");
                    collect_json_noise_paths(va, vb, &elem_path, noise_paths);
                }
            }
        }
        _ => {
            let type_a = json_type_name(base_a);
            let type_b = json_type_name(base_b);
            let agreed_type = if type_a == type_b { Some(type_a) } else { None };
            noise_paths.insert(
                path.to_string(),
                NoisePathInfo {
                    present_in_both: true,
                    agreed_type,
                    variable_length_array: false,
                    agreed_array_elem_type: None,
                },
            );
        }
    }
}

fn diff_json_values(
    base_a: &Value,
    candidate: &Value,
    path: &str,
    noise_paths: &BTreeMap<String, NoisePathInfo>,
    policy: &ReplayPolicyConfig,
    meta: &ExchangeMeta<'_>,
    deltas: &mut Vec<EndpointDelta>,
) {
    if let Some(noise_info) = noise_paths.get(path) {
        // Even on noise-masked paths, enforce JSON type compatibility whenever
        // Base-A and Base-B agreed on the field's JSON type.
        if let Some(expected_type) = noise_info.agreed_type {
            let cand_type = json_type_name(candidate);
            if cand_type != expected_type {
                deltas.push(meta.make_delta(
                    BehavioralDiffKind::JsonTypeChanged,
                    path.to_string(),
                    format!("{expected_type}: {}", summarize_json_value(base_a)),
                    format!("{cand_type}: {}", summarize_json_value(candidate)),
                    true,
                ));
                return;
            }
        }

        // For variable-length arrays (especially root `$`), verify element type
        // compatibility rather than blindly ignoring the entire array payload.
        if noise_info.variable_length_array {
            if let (Value::Array(arr_cand), Some(expected_elem_type)) =
                (candidate, noise_info.agreed_array_elem_type)
            {
                for (idx, elem) in arr_cand.iter().enumerate() {
                    let elem_type = json_type_name(elem);
                    if elem_type != expected_elem_type {
                        deltas.push(meta.make_delta(
                            BehavioralDiffKind::JsonTypeChanged,
                            format!("{path}[{idx}]"),
                            expected_elem_type.to_string(),
                            format!("{elem_type}: {}", summarize_json_value(elem)),
                            true,
                        ));
                    }
                }
            }
        }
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
                let child_noise = noise_paths.get(&child_path);
                match (map_base.get(key), map_cand.get(key)) {
                    (None, Some(vc)) => {
                        if child_noise.is_some_and(|n| !n.present_in_both) {
                            continue;
                        }
                        deltas.push(meta.make_delta(
                            BehavioralDiffKind::JsonFieldAdded,
                            child_path,
                            "<absent>".to_string(),
                            summarize_json_value(vc),
                            false,
                        ));
                    }
                    (Some(vb), None) => {
                        // If a noise-masked field was present in BOTH Base-A and Base-B,
                        // removing it in Candidate is still a schema regression!
                        if child_noise.is_some_and(|n| !n.present_in_both) {
                            continue;
                        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use fw_protocol::RecordedExchange;

    fn sample_corpus() -> ReplayCorpus {
        ReplayCorpus {
            corpus_id: "hdr-test".to_string(),
            created_at_utc: "2026-12-26T00:00:00Z".to_string(),
            pii_scrubbed: true,
            exchanges: vec![RecordedExchange {
                exchange_id: "ex-1".to_string(),
                recorded_at_utc: "2026-12-26T00:00:00Z".to_string(),
                inbound_request: HttpMessage {
                    method: Some("GET".to_string()),
                    path: Some("/api/test".to_string()),
                    status: None,
                    headers: BTreeMap::new(),
                    body_utf8: String::new(),
                },
                recorded_response: HttpMessage {
                    method: None,
                    path: None,
                    status: Some(200),
                    headers: BTreeMap::new(),
                    body_utf8: r#"{"ok":true}"#.to_string(),
                },
                outbound_calls: Vec::new(),
                sql_query_count: None,
            }],
        }
    }

    fn resp_with_headers(headers: &[(&str, &str)]) -> HttpMessage {
        HttpMessage {
            method: None,
            path: None,
            status: Some(200),
            headers: headers
                .iter()
                .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                .collect(),
            body_utf8: r#"{"ok":true}"#.to_string(),
        }
    }

    #[test]
    fn evaluate_trifork_responses_honors_ignore_headers_for_semantic_and_critical_headers() {
        let corpus = sample_corpus();
        let base_a = vec![resp_with_headers(&[
            ("Content-Type", "application/json"),
            ("Date", "Sat, 26 Dec 2026 00:00:01 GMT"),
            ("X-Api-Version", "v1"),
        ])];
        let base_b = base_a.clone();
        let cand = vec![resp_with_headers(&[
            ("Content-Type", "application/json"),
            ("Date", "Sat, 26 Dec 2026 00:00:02 GMT"),
            ("X-Api-Version", "v2"),
        ])];

        // Default policy ignores `date` & `x-request-id`, so `x-api-version` diff is surfaced
        // (non-breaking) while `date` is ignored.
        let default_policy = ReplayPolicyConfig::default();
        let report = evaluate_trifork_responses(
            &corpus,
            &base_a,
            &base_b,
            &cand,
            &[None],
            &[None],
            &default_policy,
            None,
        );
        assert!(report.passed);
        assert_eq!(report.deltas.len(), 1);
        assert_eq!(report.deltas[0].json_path, "$header.x-api-version");
        assert!(!report.deltas[0].is_breaking);

        // Adding `X-Api-Version` (mixed case) to `ignore_headers` suppresses the header delta completely.
        let mut custom_policy = ReplayPolicyConfig::default();
        custom_policy
            .ignore_headers
            .push("X-Api-Version".to_string());
        let ignored_report = evaluate_trifork_responses(
            &corpus,
            &base_a,
            &base_b,
            &cand,
            &[None],
            &[None],
            &custom_policy,
            None,
        );
        assert!(ignored_report.passed);
        assert!(ignored_report.deltas.is_empty());
        assert_eq!(ignored_report.identical_count, 1);

        // Ignoring `content-type` suppresses even critical header diffs.
        let cand_ct = vec![resp_with_headers(&[
            ("Content-Type", "text/plain"),
            ("X-Api-Version", "v1"),
        ])];
        let strict = evaluate_trifork_responses(
            &corpus,
            &base_a,
            &base_b,
            &cand_ct,
            &[None],
            &[None],
            &default_policy,
            None,
        );
        assert!(!strict.passed);
        assert_eq!(strict.breaking_deltas, 1);

        let mut ignore_ct = ReplayPolicyConfig::default();
        ignore_ct.ignore_headers.push("content-type".to_string());
        let suppressed_ct = evaluate_trifork_responses(
            &corpus,
            &base_a,
            &base_b,
            &cand_ct,
            &[None],
            &[None],
            &ignore_ct,
            None,
        );
        assert!(suppressed_ct.passed);
        assert!(suppressed_ct.deltas.is_empty());
    }

    #[test]
    fn canonical_json_matching_ignores_volatile_keys_when_enabled() {
        let corpus = sample_corpus();
        let resp = |body: &str| HttpMessage {
            method: None,
            path: None,
            status: Some(200),
            headers: BTreeMap::new(),
            body_utf8: body.to_string(),
        };
        let base_a = vec![resp(
            r#"{"ok":true,"timestamp":"2026-01-01T00:00:00Z","request_id":"fixed-base"}"#,
        )];
        let base_b = base_a.clone();
        let cand = vec![resp(
            r#"{"ok":true,"timestamp":"2026-12-26T04:00:00Z","request_id":"different-cand"}"#,
        )];

        let strict = evaluate_trifork_responses(
            &corpus,
            &base_a,
            &base_b,
            &cand,
            &[None],
            &[None],
            &ReplayPolicyConfig::default(),
            None,
        );
        assert!(!strict.deltas.is_empty());

        let canonical_policy = ReplayPolicyConfig {
            canonical_json_matching: true,
            ..ReplayPolicyConfig::default()
        };
        let canon = evaluate_trifork_responses(
            &corpus,
            &base_a,
            &base_b,
            &cand,
            &[None],
            &[None],
            &canonical_policy,
            None,
        );
        assert!(canon.passed);
        assert!(canon.deltas.is_empty());
    }
}
