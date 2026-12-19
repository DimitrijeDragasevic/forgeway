//! Replay Data-Flow Timeline Session Builders (`product-plan.md §3.3, §3.8`).
//!
//! Converts recorded L7 traffic corpora ([`mf_protocol::ReplayCorpus`]) and persisted
//! OpenTelemetry trace/workload spans ([`crate::TelemetryStore`]) into deterministic,
//! scrubbable [`mf_protocol::ReplayTimelineSession`] timelines for the Web Console.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use chrono::DateTime;
use mf_protocol::{
    now_utc_rfc3339, AwsEmulatorStatus, AwsLiveDeploymentOverview, ForkHandle, ForkObjectEdge,
    ForkObjectKind, ForkObjectNode, ForkTopologyGraph, MakefastConfig, ProofRunSummary,
    ReplayCorpus, ReplayDiagramNode, ReplayFlowHop, ReplayTimelineSession, TelemetryConsoleSummary,
};

use crate::{SpanRecord, TelemetryError, TelemetryStore};

const MAX_PREVIEW_CHARS: usize = 240;
const MAX_SPANS_PER_OTEL_SESSION: usize = 40;

fn round2(val: f64) -> f64 {
    if !val.is_finite() {
        return 0.0;
    }
    let r = (val * 100.0).round() / 100.0;
    if r == 0.0 {
        0.0
    } else {
        r
    }
}

fn round3(val: f64) -> f64 {
    if !val.is_finite() {
        return 0.0;
    }
    let r = (val * 1000.0).round() / 1000.0;
    if r == 0.0 {
        0.0
    } else {
        r
    }
}

/// Truncates a UTF-8 body preview cleanly on character boundaries to at most `240` characters,
/// returning `None` when the trimmed body is empty.
fn truncate_preview(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut chars = trimmed.chars();
    let head: String = chars.by_ref().take(MAX_PREVIEW_CHARS).collect();
    if chars.next().is_none() {
        Some(head)
    } else {
        let clipped: String = head.chars().take(MAX_PREVIEW_CHARS - 3).collect();
        Some(format!("{clipped}..."))
    }
}

/// Extracts the normalized `<host>` (or `<host:port>`) authority from an origin URL.
fn extract_origin_host(target_origin: &str) -> String {
    let trimmed = target_origin.trim();
    if trimmed.is_empty() {
        return "external".to_string();
    }
    let without_scheme = match trimmed.split_once("://") {
        Some((_, rest)) => rest,
        None => trimmed,
    };
    let authority = without_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .trim();
    let host = match authority.rsplit_once('@') {
        Some((_, h)) => h.trim(),
        None => authority,
    };
    if host.is_empty() {
        "external".to_string()
    } else {
        host.to_ascii_lowercase()
    }
}

fn parse_rfc3339_epoch_ms_f64(raw: &str) -> Option<f64> {
    let dt = DateTime::parse_from_rfc3339(raw.trim()).ok()?;
    let secs_ms = (dt.timestamp() as f64) * 1000.0;
    let subsec_ms = (dt.timestamp_subsec_micros() as f64) / 1000.0;
    let total = secs_ms + subsec_ms;
    if total.is_finite() {
        Some(total)
    } else {
        None
    }
}

fn sanitize_hop_headers(headers: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    headers
        .iter()
        .filter(|(k, _)| {
            let trimmed = k.trim();
            let lower = trimmed.to_ascii_lowercase();
            !lower.starts_with("__mf_")
                && !trimmed.eq_ignore_ascii_case(mf_protocol::INTERNAL_BODY_BASE64_HEADER)
        })
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

fn short_body_sha256(body_utf8: &str) -> Option<String> {
    if body_utf8.trim().is_empty() {
        None
    } else {
        Some(mf_protocol::sha256_hex(body_utf8.as_bytes())[..16].to_string())
    }
}

fn extract_sql_statement_from_headers(
    req_headers: &BTreeMap<String, String>,
    resp_headers: &BTreeMap<String, String>,
) -> Option<String> {
    const SQL_HEADER_KEYS: &[&str] = &[
        "db.statement",
        "sql.query",
        "x-sql-statement",
        "x-makefast-sql",
        "__mf_sql_statement",
        "__mf_sql",
    ];
    for map in [req_headers, resp_headers] {
        for (k, v) in map {
            let lower = k.trim().to_ascii_lowercase();
            if SQL_HEADER_KEYS.contains(&lower.as_str()) {
                let clean = v.trim();
                if !clean.is_empty() {
                    return Some(clean.to_string());
                }
            }
        }
    }
    None
}

fn extract_otel_request_headers(span: &SpanRecord) -> BTreeMap<String, String> {
    const PREFIXES: &[&str] = &[
        "http.",
        "url.",
        "rpc.",
        "net.",
        "server.",
        "user_agent.",
        "messaging.",
        "workload.",
    ];
    const EXACT_KEYS: &[&str] = &["db.system", "db.name", "db.operation", "db.namespace"];
    const SKIP_KEYS: &[&str] = &[
        "http.request.body",
        "http.response.body",
        "http.status_code",
        "http.response.status_code",
    ];

    let mut out = BTreeMap::new();
    if let Some(route) = span
        .http_route
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        out.insert("http.route".to_string(), route.to_string());
    }
    for (k, v) in &span.attributes {
        let key = k.trim();
        let val = v.trim();
        if key.is_empty() || val.is_empty() || SKIP_KEYS.contains(&key) {
            continue;
        }
        if PREFIXES.iter().any(|p| key.starts_with(p)) || EXACT_KEYS.contains(&key) {
            out.insert(key.to_string(), val.to_string());
        }
    }
    out
}

fn extract_otel_response_headers(span: &SpanRecord) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for key in [
        "http.status_code",
        "http.response.status_code",
        "otel.status_code",
        "rpc.grpc.status_code",
    ] {
        if let Some(val) = span
            .attributes
            .get(key)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            out.insert(key.to_string(), val.to_string());
        }
    }
    out
}

/// Converts a [`ReplayCorpus`] into a deterministic, scrubbable [`ReplayTimelineSession`]
/// (`source = "replay_corpus"`).
///
/// - Parses `recorded_at_utc` RFC3339 timestamps across exchanges into relative `offset_ms`
///   values, falling back to strictly increasing sequential offsets whenever timestamps are
///   identical, out-of-order, or unparseable so scrubbing from `0.0 ..= total_duration_ms`
///   steps cleanly through every hop in order.
/// - Builds service diagram nodes: `"client"`, `"service"`, optional `"database"` (whenever
///   `db_label.is_some()` or any exchange records `sql_query_count > 0`), and `"egress:<host>"`
///   for each distinct outbound target host.
/// - Emits ordered hops per exchange: Inbound `HTTP`, optional `SQL`, `0..N` `EGRESS`, and
///   Response `HTTP` (`method: "RESP"`).
pub fn corpus_to_replay_session(
    corpus: &ReplayCorpus,
    service_name: &str,
    db_label: Option<&str>,
    linked_run_id: Option<String>,
    linked_fork_id: Option<String>,
) -> ReplayTimelineSession {
    let svc_label = {
        let trimmed = service_name.trim();
        if trimmed.is_empty() {
            "Service"
        } else {
            trimmed
        }
    };
    let include_db = db_label.is_some()
        || corpus
            .exchanges
            .iter()
            .any(|ex| ex.sql_query_count.unwrap_or(0) > 0);
    let resolved_db_label = db_label
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("PostgreSQL CoW");

    let mut nodes = vec![
        ReplayDiagramNode {
            node_id: "client".to_string(),
            label: "Ingress / Replay".to_string(),
            role: "client".to_string(),
            detail: Some("Recorded L7 traffic replay".to_string()),
        },
        ReplayDiagramNode {
            node_id: "service".to_string(),
            label: svc_label.to_string(),
            role: "service".to_string(),
            detail: None,
        },
    ];

    if include_db {
        nodes.push(ReplayDiagramNode {
            node_id: "database".to_string(),
            label: resolved_db_label.to_string(),
            role: "database".to_string(),
            detail: None,
        });
    }

    let mut seen_egress_hosts = BTreeSet::new();
    for ex in &corpus.exchanges {
        for call in &ex.outbound_calls {
            let host = extract_origin_host(&call.target_origin);
            if seen_egress_hosts.insert(host.clone()) {
                let detail = {
                    let t = call.target_origin.trim();
                    if t.is_empty() {
                        None
                    } else {
                        Some(t.to_string())
                    }
                };
                nodes.push(ReplayDiagramNode {
                    node_id: format!("egress:{host}"),
                    label: host,
                    role: "egress".to_string(),
                    detail,
                });
            }
        }
    }

    let parsed_epochs: Vec<Option<f64>> = corpus
        .exchanges
        .iter()
        .map(|ex| parse_rfc3339_epoch_ms_f64(&ex.recorded_at_utc))
        .collect();
    let base_epoch_ms: Option<f64> = parsed_epochs.iter().copied().flatten().next();

    let mut hops: Vec<ReplayFlowHop> = Vec::new();
    let mut seq = 0usize;
    let mut min_next_offset_ms = 0.0_f64;

    for (ex_idx, ex) in corpus.exchanges.iter().enumerate() {
        let sql_n = ex.sql_query_count.unwrap_or(0);
        let hop_count = 2usize + usize::from(sql_n > 0) + ex.outbound_calls.len();

        let raw_ex_offset = match (parsed_epochs[ex_idx], base_epoch_ms) {
            (Some(ts), Some(base)) if ts >= base => ts - base,
            _ => min_next_offset_ms,
        };
        let ex_start_ms = if ex_idx == 0 {
            0.0
        } else {
            raw_ex_offset.max(min_next_offset_ms)
        };

        let next_raw_offset = parsed_epochs
            .get(ex_idx + 1)
            .copied()
            .flatten()
            .zip(base_epoch_ms)
            .map(|(next_ts, base)| (next_ts - base).max(0.0));

        let step_ms = match next_raw_offset {
            Some(next_off) if next_off > ex_start_ms => {
                let gap = next_off - ex_start_ms;
                (gap / ((hop_count as f64) + 0.5)).clamp(0.5, 6.0)
            }
            _ => 4.0,
        };
        let hop_duration_ms = round3((step_ms * 0.85).max(0.4));

        let req_method = ex
            .inbound_request
            .method
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("GET")
            .to_ascii_uppercase();
        let req_path = ex
            .inbound_request
            .path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("/")
            .to_string();
        let resp_status = ex.recorded_response.status.unwrap_or(200);
        let recorded_at = if ex.recorded_at_utc.trim().is_empty() {
            if corpus.created_at_utc.trim().is_empty() {
                now_utc_rfc3339()
            } else {
                corpus.created_at_utc.clone()
            }
        } else {
            ex.recorded_at_utc.clone()
        };
        let ex_id_prefix = if ex.exchange_id.trim().is_empty() {
            format!("ex-{}", ex_idx + 1)
        } else {
            ex.exchange_id.trim().to_string()
        };

        let mut sub_idx = 0usize;
        let mut next_hop_timing = |sub: &mut usize| -> (usize, String, f64) {
            seq += 1;
            let cur_sub = *sub;
            *sub += 1;
            let off = round3(ex_start_ms + (cur_sub as f64) * step_ms);
            let hid = format!("{ex_id_prefix}-hop-{seq}");
            (seq, hid, off)
        };

        let sanitized_req_headers = sanitize_hop_headers(&ex.inbound_request.headers);
        let sanitized_resp_headers = sanitize_hop_headers(&ex.recorded_response.headers);
        let inbound_payload_sha = short_body_sha256(&ex.inbound_request.body_utf8);
        let response_payload_sha = short_body_sha256(&ex.recorded_response.body_utf8);

        // 1) Inbound HTTP hop (client -> service)
        let root_hop_id = {
            let (hop_seq, hop_id, offset_ms) = next_hop_timing(&mut sub_idx);
            let child_count = usize::from(sql_n > 0) + ex.outbound_calls.len();
            let root_id = hop_id.clone();
            hops.push(ReplayFlowHop {
                hop_id,
                seq: hop_seq,
                offset_ms,
                duration_ms: hop_duration_ms,
                recorded_at_utc: recorded_at.clone(),
                from_node: "client".to_string(),
                to_node: "service".to_string(),
                protocol: "HTTP".to_string(),
                method: req_method.clone(),
                route: req_path.clone(),
                status: resp_status,
                sql_queries: 0,
                request_preview: truncate_preview(&ex.inbound_request.body_utf8),
                response_preview: None,
                diff_note: None,
                request_headers: sanitized_req_headers.clone(),
                response_headers: sanitized_resp_headers.clone(),
                payload_sha256: inbound_payload_sha,
                trace_id: None,
                span_id: Some(root_id.clone()),
                parent_span_id: None,
                depth: 0,
                span_kind: Some("SERVER".to_string()),
                service_name: Some(svc_label.to_string()),
                child_count,
                self_duration_ms: Some(hop_duration_ms),
                sql_statement: None,
                ..Default::default()
            });
            root_id
        };

        // 2) Optional SQL hop (service -> database)
        if sql_n > 0 {
            let (hop_seq, hop_id, offset_ms) = next_hop_timing(&mut sub_idx);
            let sql_stmt = extract_sql_statement_from_headers(
                &ex.inbound_request.headers,
                &ex.recorded_response.headers,
            )
            .unwrap_or_else(|| {
                format!(
                    "-- {sql_n} recorded SQL {} for {req_method} {req_path} ({resolved_db_label})",
                    if sql_n == 1 { "query" } else { "queries" }
                )
            });
            let sql_span_id = hop_id.clone();
            hops.push(ReplayFlowHop {
                hop_id,
                seq: hop_seq,
                offset_ms,
                duration_ms: hop_duration_ms,
                recorded_at_utc: recorded_at.clone(),
                from_node: "service".to_string(),
                to_node: "database".to_string(),
                protocol: "SQL".to_string(),
                method: "SQL".to_string(),
                route: format!("{sql_n} queries"),
                status: 200,
                sql_queries: sql_n,
                request_preview: None,
                response_preview: None,
                diff_note: None,
                request_headers: BTreeMap::new(),
                response_headers: BTreeMap::new(),
                payload_sha256: None,
                trace_id: None,
                span_id: Some(sql_span_id),
                parent_span_id: Some(root_hop_id.clone()),
                depth: 1,
                span_kind: Some("CLIENT".to_string()),
                service_name: Some(svc_label.to_string()),
                child_count: 0,
                self_duration_ms: Some(hop_duration_ms),
                sql_statement: Some(sql_stmt),
                ..Default::default()
            });
        }

        // 3) Outbound EGRESS hops (service -> egress:<host>)
        for call in &ex.outbound_calls {
            let host = extract_origin_host(&call.target_origin);
            let call_method = {
                let m = call.method.trim();
                if m.is_empty() {
                    "GET".to_string()
                } else {
                    m.to_ascii_uppercase()
                }
            };
            let call_route = {
                let r = call.path_and_query.trim();
                if r.is_empty() {
                    "/".to_string()
                } else {
                    r.to_string()
                }
            };
            let call_sha = {
                let s = call.request_body_sha256.trim();
                if !s.is_empty() {
                    Some(s.to_string())
                } else {
                    short_body_sha256(&call.response_body_utf8)
                }
            };
            let (hop_seq, hop_id, offset_ms) = next_hop_timing(&mut sub_idx);
            let call_span_id = hop_id.clone();
            hops.push(ReplayFlowHop {
                hop_id,
                seq: hop_seq,
                offset_ms,
                duration_ms: hop_duration_ms,
                recorded_at_utc: recorded_at.clone(),
                from_node: "service".to_string(),
                to_node: format!("egress:{host}"),
                protocol: "EGRESS".to_string(),
                method: call_method,
                route: call_route,
                status: call.status,
                sql_queries: 0,
                request_preview: None,
                response_preview: truncate_preview(&call.response_body_utf8),
                diff_note: None,
                request_headers: BTreeMap::new(),
                response_headers: sanitize_hop_headers(&call.response_headers),
                payload_sha256: call_sha,
                trace_id: None,
                span_id: Some(call_span_id),
                parent_span_id: Some(root_hop_id.clone()),
                depth: 1,
                span_kind: Some("CLIENT".to_string()),
                service_name: Some(svc_label.to_string()),
                child_count: 0,
                self_duration_ms: Some(hop_duration_ms),
                sql_statement: None,
                ..Default::default()
            });
        }

        // 4) Response HTTP hop (service -> client)
        {
            let (hop_seq, hop_id, offset_ms) = next_hop_timing(&mut sub_idx);
            let resp_span_id = hop_id.clone();
            hops.push(ReplayFlowHop {
                hop_id,
                seq: hop_seq,
                offset_ms,
                duration_ms: hop_duration_ms,
                recorded_at_utc: recorded_at,
                from_node: "service".to_string(),
                to_node: "client".to_string(),
                protocol: "HTTP".to_string(),
                method: "RESP".to_string(),
                route: req_path,
                status: resp_status,
                sql_queries: sql_n,
                request_preview: None,
                response_preview: truncate_preview(&ex.recorded_response.body_utf8),
                diff_note: None,
                request_headers: BTreeMap::new(),
                response_headers: sanitized_resp_headers,
                payload_sha256: response_payload_sha,
                trace_id: None,
                span_id: Some(resp_span_id),
                parent_span_id: None,
                depth: 0,
                span_kind: Some("SERVER".to_string()),
                service_name: Some(svc_label.to_string()),
                child_count: 0,
                self_duration_ms: Some(hop_duration_ms),
                sql_statement: None,
                ..Default::default()
            });
        }

        min_next_offset_ms = round3(ex_start_ms + (hop_count as f64) * step_ms);
    }

    let total_duration_ms = hops
        .last()
        .map(|last| round3(last.offset_ms + last.duration_ms))
        .unwrap_or(0.0);

    let corpus_id = {
        let trimmed = corpus.corpus_id.trim();
        if trimmed.is_empty() {
            "corpus"
        } else {
            trimmed
        }
    };
    let created_at_utc = if corpus.created_at_utc.trim().is_empty() {
        now_utc_rfc3339()
    } else {
        corpus.created_at_utc.clone()
    };

    ReplayTimelineSession {
        session_id: format!("replay-{corpus_id}"),
        title: format!(
            "{svc_label} · {corpus_id} ({} exchange{})",
            corpus.exchanges.len(),
            if corpus.exchanges.len() == 1 { "" } else { "s" }
        ),
        source: "replay_corpus".to_string(),
        created_at_utc,
        pii_scrubbed: corpus.pii_scrubbed,
        total_duration_ms,
        linked_run_id,
        linked_fork_id,
        nodes,
        hops,
        cpu_profile: None,
    }
}

/// Groups persisted OpenTelemetry spans in `store` into up to `max_sessions` scrubbable
/// [`ReplayTimelineSession`] timelines.
///
/// - Multi-span distributed traces are grouped by `trace_id` (split into chronological windows
///   of up to 40 spans when a single trace contains a large benchmark burst).
/// - Consecutive single-span workload probes for the same `service_name` are coalesced into
///   service burst sessions of up to 40 spans so HTTP benchmarks automatically appear as
///   scrubbable timeline sessions.
pub fn build_otel_replay_sessions(
    store: &TelemetryStore,
    max_sessions: usize,
) -> Result<Vec<ReplayTimelineSession>, TelemetryError> {
    if max_sessions == 0 {
        return Ok(Vec::new());
    }

    let all_spans = store.all_spans_with_epoch()?;
    if all_spans.is_empty() {
        return Ok(Vec::new());
    }

    let mut trace_counts: BTreeMap<String, usize> = BTreeMap::new();
    for (span, _) in &all_spans {
        *trace_counts.entry(span.trace_id.clone()).or_insert(0) += 1;
    }

    struct RawSessionGroup {
        key: String,
        source: &'static str,
        spans: Vec<(SpanRecord, i64)>,
    }

    let mut multi_trace_groups: BTreeMap<String, Vec<(SpanRecord, i64)>> = BTreeMap::new();
    let mut trace_first_order: Vec<String> = Vec::new();
    let mut single_span_stream: Vec<(SpanRecord, i64)> = Vec::new();

    for (span, epoch_ms) in all_spans {
        let count = trace_counts.get(&span.trace_id).copied().unwrap_or(1);
        if count > 1 {
            if !multi_trace_groups.contains_key(&span.trace_id) {
                trace_first_order.push(span.trace_id.clone());
            }
            multi_trace_groups
                .entry(span.trace_id.clone())
                .or_default()
                .push((span, epoch_ms));
        } else {
            single_span_stream.push((span, epoch_ms));
        }
    }

    let mut groups: Vec<RawSessionGroup> = Vec::new();

    // 1. Multi-span trace groups (keep full distributed traces intact up to 120 spans;
    //    chunk workload benchmark bursts to <= 40 spans).
    const MAX_SPANS_PER_DISTRIBUTED_TRACE: usize = 120;
    for trace_id in trace_first_order {
        let Some(spans) = multi_trace_groups.remove(&trace_id) else {
            continue;
        };
        let has_parent_edges = spans.iter().any(|(s, _)| {
            s.attributes
                .get("parent_span_id")
                .or_else(|| s.attributes.get("otel.parent_span_id"))
                .is_some_and(|p| !p.trim().is_empty())
        });
        let is_workload = spans
            .iter()
            .any(|(s, _)| s.attributes.contains_key("workload.label"));
        let source = if is_workload && !has_parent_edges {
            "workload_probe"
        } else {
            "otel_trace"
        };
        let chunk_limit = if has_parent_edges {
            MAX_SPANS_PER_DISTRIBUTED_TRACE
        } else {
            MAX_SPANS_PER_OTEL_SESSION
        };
        let total_chunks = spans.len().div_ceil(chunk_limit);
        for (chunk_idx, chunk) in spans.chunks(chunk_limit).enumerate() {
            let key = if total_chunks == 1 {
                format!("trace-{trace_id}")
            } else {
                format!("trace-{trace_id}-part-{}", chunk_idx + 1)
            };
            groups.push(RawSessionGroup {
                key,
                source,
                spans: chunk.to_vec(),
            });
        }
    }

    // 2. Coalesce consecutive single-span probes for the same `service_name` into bursts of <= 40.
    let mut current_service: Option<String> = None;
    let mut current_burst: Vec<(SpanRecord, i64)> = Vec::new();
    let mut burst_counter = 0usize;

    let flush_burst = |svc: &str,
                       burst: Vec<(SpanRecord, i64)>,
                       counter: &mut usize,
                       out: &mut Vec<RawSessionGroup>| {
        if burst.is_empty() {
            return;
        }
        *counter += 1;
        let is_workload = burst.len() > 1
            || burst
                .iter()
                .any(|(s, _)| s.attributes.contains_key("workload.label"));
        let key = if burst.len() == 1 && !is_workload {
            format!("trace-{}", burst[0].0.trace_id)
        } else {
            let first_trace = &burst[0].0.trace_id;
            let short_trace = &first_trace[..first_trace.len().min(12)];
            format!("burst-{svc}-{counter}-{short_trace}")
        };
        out.push(RawSessionGroup {
            key,
            source: if is_workload {
                "workload_probe"
            } else {
                "otel_trace"
            },
            spans: burst,
        });
    };

    for (span, epoch_ms) in single_span_stream {
        let svc = span.service_name.trim().to_string();
        let should_flush = match &current_service {
            Some(prev_svc) => prev_svc != &svc || current_burst.len() >= MAX_SPANS_PER_OTEL_SESSION,
            None => false,
        };
        if should_flush {
            if let Some(prev_svc) = current_service.take() {
                let drained = std::mem::take(&mut current_burst);
                flush_burst(&prev_svc, drained, &mut burst_counter, &mut groups);
            }
        }
        if current_service.is_none() {
            current_service = Some(svc);
        }
        current_burst.push((span, epoch_ms));
    }
    if let Some(last_svc) = current_service.take() {
        flush_burst(&last_svc, current_burst, &mut burst_counter, &mut groups);
    }

    // Select up to `max_sessions` most recent sessions (by latest span epoch_ms descending).
    groups.sort_by(|a, b| {
        let a_last = a.spans.last().map(|(_, ms)| *ms).unwrap_or(0);
        let b_last = b.spans.last().map(|(_, ms)| *ms).unwrap_or(0);
        b_last.cmp(&a_last).then_with(|| a.key.cmp(&b.key))
    });
    groups.truncate(max_sessions);

    let mut sessions = Vec::with_capacity(groups.len());
    for group in groups {
        sessions.push(build_session_from_span_group(
            group.key,
            group.source,
            &group.spans,
        ));
    }
    Ok(sessions)
}

fn classify_span_protocol_method_route(span: &SpanRecord) -> (String, String, String) {
    let op_trimmed = span.operation_name.trim();
    let span_kind = span
        .attributes
        .get("otel.span_kind")
        .map(|s| s.trim().to_ascii_uppercase());

    // 0. OpenTelemetry GenAI (`gen_ai.*`) spans
    if let Some(info) = crate::extract_span_genai_info(span) {
        let method = match info.operation.as_deref() {
            Some("invoke_agent") => "AGENT",
            Some("invoke_workflow") => "FLOW",
            Some("execute_tool") => "TOOL",
            Some("handoff") => "HANDOFF",
            Some("embeddings") => "EMBED",
            _ => "LLM",
        };
        let route = info
            .agent
            .or(info.tool)
            .or(info.model)
            .unwrap_or_else(|| {
                if op_trimmed.is_empty() {
                    "genai".to_string()
                } else {
                    op_trimmed.to_string()
                }
            });
        return ("GENAI".to_string(), method.to_string(), route);
    }

    // 1. Cache / Redis / SQL database spans
    if let Some(db_sys) = span
        .attributes
        .get("db.system")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        let lower = db_sys.to_ascii_lowercase();
        let route = if op_trimmed.is_empty() {
            span.attributes
                .get("db.operation")
                .cloned()
                .unwrap_or_else(|| "query".to_string())
        } else {
            op_trimmed.to_string()
        };
        if matches!(lower.as_str(), "redis" | "valkey" | "memcached") {
            return ("REDIS".to_string(), db_sys.to_ascii_uppercase(), route);
        }
        return ("SQL".to_string(), db_sys.to_ascii_uppercase(), route);
    }

    if span.attributes.contains_key("db.statement") || span.attributes.contains_key("sql.query") {
        let route = if op_trimmed.is_empty() {
            "query".to_string()
        } else {
            op_trimmed.to_string()
        };
        return ("SQL".to_string(), "SQL".to_string(), route);
    }

    // 2. Messaging / Queue spans (SQS, Kafka, RabbitMQ, etc.)
    if let Some(msg_sys) = span
        .attributes
        .get("messaging.system")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        let dest = span
            .attributes
            .get("messaging.destination.name")
            .or_else(|| span.attributes.get("messaging.destination"))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                if op_trimmed.is_empty() {
                    "queue".to_string()
                } else {
                    op_trimmed.to_string()
                }
            });
        return ("QUEUE".to_string(), msg_sys.to_ascii_uppercase(), dest);
    }

    // 3. gRPC / RPC spans
    if let Some(rpc_sys) = span
        .attributes
        .get("rpc.system")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        let method = span
            .attributes
            .get("rpc.method")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                if op_trimmed.is_empty() {
                    "call".to_string()
                } else {
                    op_trimmed.to_string()
                }
            });
        let svc = span
            .attributes
            .get("rpc.service")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty());
        let route = match svc {
            Some(s) => format!("{s}/{method}"),
            None => method,
        };
        return ("GRPC".to_string(), rpc_sys.to_ascii_uppercase(), route);
    }

    // 4. HTTP or sealed/external EGRESS spans
    let attr_method = span
        .attributes
        .get("http.method")
        .or_else(|| span.attributes.get("http.request.method"))
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_uppercase);

    let parsed_op_verb = op_trimmed.split_once(' ').and_then(|(verb, rest)| {
        let upper = verb.trim().to_ascii_uppercase();
        if matches!(
            upper.as_str(),
            "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD" | "OPTIONS"
        ) && !rest.trim().is_empty()
        {
            Some((upper, rest.trim().to_string()))
        } else {
            None
        }
    });

    let route_opt = span
        .http_route
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| {
            span.attributes
                .get("http.route")
                .or_else(|| span.attributes.get("url.path"))
                .or_else(|| span.attributes.get("url.full"))
                .or_else(|| span.attributes.get("http.url"))
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        });

    if attr_method.is_some() || parsed_op_verb.is_some() || route_opt.is_some() {
        let method = attr_method
            .or_else(|| parsed_op_verb.as_ref().map(|(m, _)| m.clone()))
            .unwrap_or_else(|| "GET".to_string());
        let route = route_opt
            .or_else(|| parsed_op_verb.map(|(_, r)| r))
            .unwrap_or_else(|| {
                if op_trimmed.is_empty() {
                    "/".to_string()
                } else {
                    op_trimmed.to_string()
                }
            });
        let is_external_egress = span.status_code == 599
            || span
                .attributes
                .get("makefast.egress")
                .is_some_and(|v| v == "true" || v == "1")
            || (span_kind.as_deref() == Some("CLIENT")
                && span
                    .attributes
                    .get("server.address")
                    .or_else(|| span.attributes.get("net.peer.name"))
                    .is_some_and(|host| {
                        let h = host.trim().to_ascii_lowercase();
                        !h.is_empty() && h != "127.0.0.1" && h != "localhost" && h != "::1"
                    }));
        let proto = if is_external_egress { "EGRESS" } else { "HTTP" };
        return (proto.to_string(), method, route);
    }

    // 5. Internal feature stages / function stages
    if span_kind.as_deref() == Some("INTERNAL")
        || span.attributes.contains_key("feature.stage")
        || span.attributes.contains_key("code.function")
    {
        let route = if op_trimmed.is_empty() {
            span.attributes
                .get("code.function")
                .or_else(|| span.attributes.get("feature.stage"))
                .cloned()
                .unwrap_or_else(|| "stage".to_string())
        } else {
            op_trimmed.to_string()
        };
        return ("INTERNAL".to_string(), "STAGE".to_string(), route);
    }

    let route = if op_trimmed.is_empty() {
        "span".to_string()
    } else {
        op_trimmed.to_string()
    };
    ("TRACE".to_string(), "SPAN".to_string(), route)
}

fn span_start_epoch_ms(span: &SpanRecord, recorded_epoch_ms: i64) -> f64 {
    if let Some(explicit) = span
        .attributes
        .get("otel.start_epoch_ms")
        .and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v > 0.0)
    {
        return explicit;
    }
    recorded_epoch_ms as f64
}

fn compute_self_duration_ms(
    parent_start: f64,
    parent_dur: f64,
    child_intervals: &[(f64, f64)],
) -> f64 {
    if parent_dur <= 0.0 || child_intervals.is_empty() {
        return round3(parent_dur.max(0.0));
    }
    let parent_end = parent_start + parent_dur;
    let mut clipped: Vec<(f64, f64)> = child_intervals
        .iter()
        .filter_map(|&(s, e)| {
            let cs = s.max(parent_start);
            let ce = e.min(parent_end);
            if ce > cs {
                Some((cs, ce))
            } else {
                None
            }
        })
        .collect();
    if clipped.is_empty() {
        return round3(parent_dur.max(0.0));
    }
    clipped.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
    let mut covered = 0.0_f64;
    let mut cur_s = clipped[0].0;
    let mut cur_e = clipped[0].1;
    for &(s, e) in &clipped[1..] {
        if s <= cur_e {
            cur_e = cur_e.max(e);
        } else {
            covered += cur_e - cur_s;
            cur_s = s;
            cur_e = e;
        }
    }
    covered += cur_e - cur_s;
    round3((parent_dur - covered).max(0.0))
}

fn build_session_from_span_group(
    session_id: String,
    source: &str,
    spans: &[(SpanRecord, i64)],
) -> ReplayTimelineSession {
    let mut nodes = vec![ReplayDiagramNode {
        node_id: "client".to_string(),
        label: "Ingress / OTLP".to_string(),
        role: "client".to_string(),
        detail: Some(format!("OpenTelemetry {source}")),
    }];

    let mut seen_nodes: BTreeSet<String> = BTreeSet::from(["client".to_string()]);
    let mut seen_services = BTreeSet::new();
    let mut span_service_by_id: BTreeMap<&str, String> = BTreeMap::new();
    let mut span_idx_by_id: BTreeMap<&str, usize> = BTreeMap::new();
    let mut primary_service = String::new();

    let mut start_times: Vec<f64> = Vec::with_capacity(spans.len());
    for (idx, (span, epoch_ms)) in spans.iter().enumerate() {
        let svc = {
            let t = span.service_name.trim();
            if t.is_empty() {
                "service"
            } else {
                t
            }
        };
        if primary_service.is_empty() {
            primary_service = svc.to_string();
        }
        span_service_by_id.insert(span.span_id.as_str(), svc.to_string());
        span_idx_by_id.entry(span.span_id.as_str()).or_insert(idx);
        if seen_services.insert(svc.to_string()) {
            let nid = format!("service:{svc}");
            seen_nodes.insert(nid.clone());
            nodes.push(ReplayDiagramNode {
                node_id: nid,
                label: svc.to_string(),
                role: "service".to_string(),
                detail: None,
            });
        }
        start_times.push(span_start_epoch_ms(span, *epoch_ms));
    }

    // Build parent -> children adjacency list for nested distributed trace DFS ordering.
    let mut children_by_idx: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    let mut roots: Vec<usize> = Vec::new();
    let mut parent_id_for_idx: Vec<Option<String>> = vec![None; spans.len()];

    for (idx, (span, _)) in spans.iter().enumerate() {
        let raw_parent = span
            .attributes
            .get("parent_span_id")
            .or_else(|| span.attributes.get("otel.parent_span_id"))
            .map(|s| s.trim())
            .filter(|s| !s.is_empty() && !s.chars().all(|c| c == '0'));
        if let Some(pid) = raw_parent {
            parent_id_for_idx[idx] = Some(pid.to_string());
            if let Some(&p_idx) = span_idx_by_id.get(pid) {
                if p_idx != idx {
                    children_by_idx.entry(p_idx).or_default().push(idx);
                    continue;
                }
            }
        }
        roots.push(idx);
    }

    let cmp_by_start = |a: &usize, b: &usize| {
        start_times[*a]
            .total_cmp(&start_times[*b])
            .then_with(|| a.cmp(b))
    };
    roots.sort_by(cmp_by_start);
    for ch in children_by_idx.values_mut() {
        ch.sort_by(cmp_by_start);
    }

    // DFS pre-order traversal to produce (span_idx, depth) with cycle protection.
    let mut ordered: Vec<(usize, usize)> = Vec::with_capacity(spans.len());
    let mut visited = vec![false; spans.len()];
    fn dfs_order(
        idx: usize,
        depth: usize,
        children: &BTreeMap<usize, Vec<usize>>,
        visited: &mut [bool],
        out: &mut Vec<(usize, usize)>,
    ) {
        if visited[idx] {
            return;
        }
        visited[idx] = true;
        out.push((idx, depth));
        if let Some(kids) = children.get(&idx) {
            for &kid in kids {
                dfs_order(kid, depth + 1, children, visited, out);
            }
        }
    }
    for root_idx in &roots {
        dfs_order(*root_idx, 0, &children_by_idx, &mut visited, &mut ordered);
    }
    for idx in 0..spans.len() {
        if !visited[idx] {
            dfs_order(idx, 0, &children_by_idx, &mut visited, &mut ordered);
        }
    }

    let has_nested_tree = ordered.iter().any(|&(_, d)| d > 0);
    let base_start_ms = ordered
        .iter()
        .map(|&(idx, _)| start_times[idx])
        .fold(f64::INFINITY, f64::min);
    let base_start_ms = if base_start_ms.is_finite() {
        base_start_ms
    } else {
        0.0
    };

    let created_at_utc = ordered
        .first()
        .map(|&(idx, _)| spans[idx].0.recorded_at_utc.clone())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(now_utc_rfc3339);

    let mut hops = Vec::with_capacity(spans.len());
    let mut prev_offset_ms = -1.0_f64;

    for (seq_idx, (idx, depth)) in ordered.into_iter().enumerate() {
        let (span, _) = &spans[idx];
        let svc = {
            let t = span.service_name.trim();
            if t.is_empty() {
                "service"
            } else {
                t
            }
        };
        let (protocol, method, route) = classify_span_protocol_method_route(span);
        let parent_span_id = parent_id_for_idx[idx].clone();
        let parent_svc = parent_span_id
            .as_deref()
            .and_then(|pid| span_service_by_id.get(pid));

        let (from_node, to_node) = if let Some(psvc) = parent_svc {
            if psvc.as_str() != svc {
                (format!("service:{psvc}"), format!("service:{svc}"))
            } else {
                let target = match protocol.as_str() {
                    "SQL" => {
                        let db = span
                            .attributes
                            .get("db.system")
                            .map(|s| s.trim().to_ascii_lowercase())
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| "postgres".to_string());
                        let nid = format!("database:{db}");
                        if seen_nodes.insert(nid.clone()) {
                            nodes.push(ReplayDiagramNode {
                                node_id: nid.clone(),
                                label: db.to_ascii_uppercase(),
                                role: "database".to_string(),
                                detail: span.attributes.get("db.name").cloned(),
                            });
                        }
                        nid
                    }
                    "REDIS" => {
                        let cache = span
                            .attributes
                            .get("db.system")
                            .map(|s| s.trim().to_ascii_lowercase())
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| "redis".to_string());
                        let nid = format!("cache:{cache}");
                        if seen_nodes.insert(nid.clone()) {
                            nodes.push(ReplayDiagramNode {
                                node_id: nid.clone(),
                                label: cache.to_ascii_uppercase(),
                                role: "cache".to_string(),
                                detail: None,
                            });
                        }
                        nid
                    }
                    "QUEUE" => {
                        let q = span
                            .attributes
                            .get("messaging.destination.name")
                            .or_else(|| span.attributes.get("messaging.system"))
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| "queue".to_string());
                        let nid = format!("queue:{q}");
                        if seen_nodes.insert(nid.clone()) {
                            nodes.push(ReplayDiagramNode {
                                node_id: nid.clone(),
                                label: q,
                                role: "queue".to_string(),
                                detail: None,
                            });
                        }
                        nid
                    }
                    "GENAI" => {
                        let target_name = span
                            .attributes
                            .get("gen_ai.agent.name")
                            .or_else(|| span.attributes.get("gen_ai.provider.name"))
                            .or_else(|| span.attributes.get("gen_ai.system"))
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| "llm".to_string());
                        let nid = format!("genai:{target_name}");
                        if seen_nodes.insert(nid.clone()) {
                            nodes.push(ReplayDiagramNode {
                                node_id: nid.clone(),
                                label: target_name,
                                role: "egress".to_string(),
                                detail: span
                                    .attributes
                                    .get("gen_ai.request.model")
                                    .cloned(),
                            });
                        }
                        nid
                    }
                    "EGRESS" => {
                        let host = span
                            .attributes
                            .get("server.address")
                            .or_else(|| span.attributes.get("net.peer.name"))
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| "external".to_string());
                        let nid = format!("egress:{host}");
                        if seen_nodes.insert(nid.clone()) {
                            nodes.push(ReplayDiagramNode {
                                node_id: nid.clone(),
                                label: host,
                                role: "egress".to_string(),
                                detail: Some("Outbound".to_string()),
                            });
                        }
                        nid
                    }
                    _ => format!("service:{svc}"),
                };
                (format!("service:{svc}"), target)
            }
        } else {
            ("client".to_string(), format!("service:{svc}"))
        };

        let raw_offset = (start_times[idx] - base_start_ms).max(0.0);
        let offset_ms = if has_nested_tree {
            round3(raw_offset)
        } else if seq_idx == 0 {
            0.0
        } else {
            round3(raw_offset.max(prev_offset_ms + 0.25))
        };
        prev_offset_ms = offset_ms;

        let duration_ms = round3(if span.duration_ms.is_finite() && span.duration_ms >= 0.0 {
            span.duration_ms
        } else {
            0.0
        });
        let child_indices = children_by_idx.get(&idx).map(Vec::as_slice).unwrap_or(&[]);
        let child_intervals: Vec<(f64, f64)> = child_indices
            .iter()
            .map(|&cid| {
                let cs = start_times[cid];
                let cd = spans[cid].0.duration_ms.max(0.0);
                (cs, cs + cd)
            })
            .collect();
        let self_duration_ms = Some(compute_self_duration_ms(
            start_times[idx],
            duration_ms,
            &child_intervals,
        ));

        let status = if span.status_code > 0 {
            span.status_code
        } else if span.is_error {
            500
        } else {
            200
        };

        let sql_statement = span
            .attributes
            .get("db.statement")
            .or_else(|| span.attributes.get("sql.query"))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let request_preview = sql_statement
            .as_deref()
            .or_else(|| span.attributes.get("http.request.body").map(String::as_str))
            .and_then(truncate_preview);
        let response_preview = span
            .attributes
            .get("error.message")
            .or_else(|| span.attributes.get("otel.status_description"))
            .or_else(|| span.attributes.get("http.response.body"))
            .and_then(|s| truncate_preview(s));

        let payload_sha256 = span
            .attributes
            .get("http.request.body")
            .and_then(|s| short_body_sha256(s))
            .or_else(|| {
                span.attributes
                    .get("http.response.body")
                    .and_then(|s| short_body_sha256(s))
            })
            .or_else(|| sql_statement.as_deref().and_then(short_body_sha256));

        let genai_info = crate::extract_span_genai_info(span);
        let genai_model = genai_info.as_ref().and_then(|g| g.model.clone());
        let genai_input_tokens = genai_info.as_ref().and_then(|g| g.input_tokens);
        let genai_output_tokens = genai_info.as_ref().and_then(|g| g.output_tokens);
        let genai_cost_usd = genai_info.as_ref().and_then(|g| g.cost_usd);
        let genai_agent = genai_info.as_ref().and_then(|g| g.agent.clone());

        let sql_queries = if protocol == "SQL" || sql_statement.is_some() {
            1
        } else {
            0
        };
        let span_kind = span
            .attributes
            .get("otel.span_kind")
            .cloned()
            .or_else(|| {
                if depth == 0 && protocol == "HTTP" {
                    Some("SERVER".to_string())
                } else if matches!(protocol.as_str(), "SQL" | "REDIS" | "EGRESS" | "GRPC" | "GENAI")
                {
                    Some("CLIENT".to_string())
                } else if protocol == "INTERNAL" {
                    Some("INTERNAL".to_string())
                } else {
                    None
                }
            });

        hops.push(ReplayFlowHop {
            hop_id: format!("{}-hop-{}", span.span_id, seq_idx + 1),
            seq: seq_idx + 1,
            offset_ms,
            duration_ms,
            recorded_at_utc: span.recorded_at_utc.clone(),
            from_node,
            to_node,
            protocol,
            method,
            route,
            status,
            sql_queries,
            request_preview,
            response_preview,
            diff_note: None,
            request_headers: extract_otel_request_headers(span),
            response_headers: extract_otel_response_headers(span),
            payload_sha256,
            trace_id: Some(span.trace_id.clone()),
            span_id: Some(span.span_id.clone()),
            parent_span_id,
            depth,
            span_kind,
            service_name: Some(svc.to_string()),
            child_count: child_indices.len(),
            self_duration_ms,
            sql_statement,
            genai_model,
            genai_input_tokens,
            genai_output_tokens,
            genai_cost_usd,
            genai_agent,
        });
    }

    let total_duration_ms = round2(
        hops.iter()
            .map(|h| h.offset_ms + h.duration_ms)
            .fold(0.0_f64, f64::max),
    )
    .max(hops.last().map(|h| h.offset_ms).unwrap_or(0.0));

    let workload_label = spans
        .first()
        .and_then(|(s, _)| s.attributes.get("workload.label"))
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());

    let title = if let Some(wl) = workload_label {
        format!("{primary_service} · {wl} ({} spans)", hops.len())
    } else if seen_services.len() > 1 {
        format!(
            "{primary_service} +{} services · trace ({} spans)",
            seen_services.len() - 1,
            hops.len()
        )
    } else {
        let first_trace = spans
            .first()
            .map(|(s, _)| s.trace_id.as_str())
            .unwrap_or("trace");
        let short_trace = &first_trace[..first_trace.len().min(12)];
        format!("{primary_service} · {short_trace} ({} spans)", hops.len())
    };

    ReplayTimelineSession {
        session_id,
        title,
        source: source.to_string(),
        created_at_utc,
        pii_scrubbed: false,
        total_duration_ms,
        linked_run_id: None,
        linked_fork_id: None,
        nodes,
        hops,
        cpu_profile: None,
    }
}

fn short_path_label(raw: &str) -> String {
    let parts: Vec<&str> = raw
        .trim_end_matches('/')
        .split('/')
        .filter(|p| !p.is_empty())
        .collect();
    match parts.len() {
        0 => {
            if raw.is_empty() {
                "golden".to_string()
            } else {
                raw.to_string()
            }
        }
        1 => parts[0].to_string(),
        n => format!("{}/{}", parts[n - 2], parts[n - 1]),
    }
}

/// Builds the concrete [`ForkTopologyGraph`] for the Fork object visualizer when active forks exist.
pub fn build_fork_topology_graph(
    config: &MakefastConfig,
    forks: &[ForkHandle],
    telemetry_summary: &TelemetryConsoleSummary,
    aws_emulator: Option<&AwsEmulatorStatus>,
    aws_live: Option<&AwsLiveDeploymentOverview>,
) -> Option<ForkTopologyGraph> {
    if forks.is_empty() {
        return None;
    }

    let mut nodes: Vec<ForkObjectNode> = Vec::new();
    let mut edges: Vec<ForkObjectEdge> = Vec::new();
    let mut source_ids: BTreeMap<String, String> = BTreeMap::new();

    let mut service_names: Vec<String> = Vec::new();
    for svc in &config.app.services {
        if !svc.name.trim().is_empty() && !service_names.contains(&svc.name) {
            service_names.push(svc.name.clone());
        }
    }
    for svc in &config.services {
        if !svc.name.trim().is_empty() && !service_names.contains(&svc.name) {
            service_names.push(svc.name.clone());
        }
    }
    for svc in &telemetry_summary.services {
        if !svc.service.trim().is_empty() && !service_names.contains(&svc.service) {
            service_names.push(svc.service.clone());
        }
    }
    if service_names.is_empty() {
        service_names.push(config.project.name.clone());
    }

    for fork in forks {
        let src_key = if fork.source_dir.trim().is_empty() {
            "/golden".to_string()
        } else {
            fork.source_dir.clone()
        };
        let src_node_id = source_ids
            .entry(src_key.clone())
            .or_insert_with(|| {
                let id = format!("src:{src_key}");
                let child_count = forks.iter().filter(|f| f.source_dir == src_key).count();
                let mut meta = BTreeMap::new();
                meta.insert("path".to_string(), src_key.clone());
                meta.insert("cloned_forks".to_string(), child_count.to_string());
                meta.insert("logical_bytes".to_string(), fork.logical_bytes.to_string());
                nodes.push(ForkObjectNode {
                    object_id: id.clone(),
                    fork_id: None,
                    name: short_path_label(&src_key),
                    kind: ForkObjectKind::SourceSnapshot,
                    parent_id: None,
                    source_label: src_key.clone(),
                    status: "golden".to_string(),
                    endpoint_or_path: Some(src_key.clone()),
                    metadata: meta,
                });
                id
            })
            .clone();

        let vol_id = format!("vol:{}", fork.fork_id);
        let savings_pct = if fork.logical_bytes > 0 {
            ((1.0 - (fork.physical_delta_bytes as f64) / (fork.logical_bytes as f64)) * 100.0)
                .clamp(0.0, 100.0)
        } else {
            0.0
        };
        let mut vol_meta = BTreeMap::new();
        vol_meta.insert("fork_dir".to_string(), fork.fork_dir.clone());
        vol_meta.insert("source_dir".to_string(), fork.source_dir.clone());
        vol_meta.insert("backend".to_string(), format!("{:?}", fork.backend_used));
        vol_meta.insert("clone_ms".to_string(), format!("{} ms", fork.duration_ms));
        vol_meta.insert(
            "physical_delta_bytes".to_string(),
            fork.physical_delta_bytes.to_string(),
        );
        vol_meta.insert("logical_bytes".to_string(), fork.logical_bytes.to_string());
        vol_meta.insert("cow_saved".to_string(), format!("{savings_pct:.1}%"));
        if let Some(ref m) = fork.masking {
            vol_meta.insert("fields_masked".to_string(), m.fields_masked.to_string());
            vol_meta.insert(
                "secrets_scrubbed".to_string(),
                m.secrets_scrubbed.to_string(),
            );
        }
        nodes.push(ForkObjectNode {
            object_id: vol_id.clone(),
            fork_id: Some(fork.fork_id.clone()),
            name: fork.fork_id.clone(),
            kind: ForkObjectKind::CowVolume,
            parent_id: Some(src_node_id.clone()),
            source_label: short_path_label(&src_key),
            status: format!("{:?} · {}ms", fork.backend_used, fork.duration_ms),
            endpoint_or_path: Some(fork.fork_dir.clone()),
            metadata: vol_meta,
        });
        edges.push(ForkObjectEdge {
            from_id: src_node_id,
            to_id: vol_id.clone(),
            relation: format!("CoW {}ms", fork.duration_ms),
        });

        let mut fork_svc_ids = Vec::new();
        for svc_name in service_names.iter().take(4) {
            let svc_id = if service_names.len() == 1 {
                format!("svc:{}", fork.fork_id)
            } else {
                format!("svc:{}:{svc_name}", fork.fork_id)
            };
            let mut svc_meta = BTreeMap::new();
            svc_meta.insert("runtime_mount".to_string(), fork.fork_dir.clone());
            svc_meta.insert(
                "isolation".to_string(),
                if fork.network_sealed {
                    "Network Sealed (HTTP 599)".to_string()
                } else {
                    "Unsealed".to_string()
                },
            );
            svc_meta.insert(
                "clock_offset_sec".to_string(),
                fork.virtual_time_offset_sec.to_string(),
            );
            if let Some(m) = telemetry_summary
                .services
                .iter()
                .find(|s| s.service == *svc_name)
            {
                svc_meta.insert("spans".to_string(), m.total_spans.to_string());
                svc_meta.insert("p99_ms".to_string(), format!("{:.1}", m.p99_ms));
            }
            nodes.push(ForkObjectNode {
                object_id: svc_id.clone(),
                fork_id: Some(fork.fork_id.clone()),
                name: svc_name.clone(),
                kind: ForkObjectKind::Service,
                parent_id: Some(vol_id.clone()),
                source_label: fork.fork_id.clone(),
                status: if fork.network_sealed {
                    "sealed".to_string()
                } else {
                    "live".to_string()
                },
                endpoint_or_path: Some(fork.fork_dir.clone()),
                metadata: svc_meta,
            });
            edges.push(ForkObjectEdge {
                from_id: vol_id.clone(),
                to_id: svc_id.clone(),
                relation: "mounts".to_string(),
            });
            fork_svc_ids.push(svc_id);
        }

        let primary_svc_id = fork_svc_ids
            .first()
            .cloned()
            .unwrap_or_else(|| vol_id.clone());

        if let Some(db_port) = fork.db_port {
            let db_id = format!("db:{}", fork.fork_id);
            let db_name = config
                .app
                .databases
                .first()
                .map(|d| format!("{}:{db_port}", d.name))
                .unwrap_or_else(|| format!("postgres:{db_port}"));
            let mut db_meta = BTreeMap::new();
            db_meta.insert("engine".to_string(), "PostgreSQL (CoW Twin)".to_string());
            db_meta.insert("port".to_string(), db_port.to_string());
            db_meta.insert(
                "connect_cmd".to_string(),
                format!("psql -h 127.0.0.1 -p {db_port}"),
            );
            if let Some(ref m) = fork.masking {
                db_meta.insert("fields_masked".to_string(), m.fields_masked.to_string());
            }
            nodes.push(ForkObjectNode {
                object_id: db_id.clone(),
                fork_id: Some(fork.fork_id.clone()),
                name: db_name,
                kind: ForkObjectKind::Database,
                parent_id: Some(vol_id.clone()),
                source_label: fork.fork_id.clone(),
                status: format!("127.0.0.1:{db_port}"),
                endpoint_or_path: Some(format!("psql -h 127.0.0.1 -p {db_port}")),
                metadata: db_meta,
            });
            edges.push(ForkObjectEdge {
                from_id: primary_svc_id.clone(),
                to_id: db_id,
                relation: format!(":{db_port}"),
            });
        }

        let seal_id = format!("seal:{}", fork.fork_id);
        let mut seal_meta = BTreeMap::new();
        seal_meta.insert(
            "mode".to_string(),
            if fork.network_sealed {
                "Sealed (HTTP 599)".to_string()
            } else {
                "Open egress".to_string()
            },
        );
        if let Some(ref ep) = fork.egress_stub_endpoint {
            seal_meta.insert("stub_endpoint".to_string(), ep.clone());
        }
        nodes.push(ForkObjectNode {
            object_id: seal_id.clone(),
            fork_id: Some(fork.fork_id.clone()),
            name: fork
                .egress_stub_endpoint
                .as_ref()
                .map(|ep| format!("standin ({ep})"))
                .unwrap_or_else(|| "egress-seal".to_string()),
            kind: ForkObjectKind::EgressSeal,
            parent_id: Some(primary_svc_id.clone()),
            source_label: fork.fork_id.clone(),
            status: if fork.network_sealed {
                "HTTP 599".to_string()
            } else {
                "open".to_string()
            },
            endpoint_or_path: fork.egress_stub_endpoint.clone(),
            metadata: seal_meta,
        });
        edges.push(ForkObjectEdge {
            from_id: primary_svc_id,
            to_id: seal_id,
            relation: "egress".to_string(),
        });
    }

    let first_svc = nodes
        .iter()
        .find(|n| n.kind == ForkObjectKind::Service)
        .map(|n| (n.object_id.clone(), n.fork_id.clone()));

    if let Some((svc_id, fork_id)) = first_svc {
        let mut added_emu = false;
        if let Some(emu) = aws_emulator {
            for svc in emu
                .services
                .iter()
                .filter(|s| s.resources > 0 || s.requests > 0)
                .take(4)
            {
                added_emu = true;
                let dep_id = format!("cloud:emu:{}", svc.service.to_ascii_lowercase());
                let mut dep_meta = BTreeMap::new();
                dep_meta.insert("provider".to_string(), "Local AWS Emulator".to_string());
                dep_meta.insert("endpoint".to_string(), emu.endpoint.clone());
                dep_meta.insert("region".to_string(), emu.region.clone());
                dep_meta.insert("resources".to_string(), svc.resources.to_string());
                dep_meta.insert("requests".to_string(), svc.requests.to_string());
                nodes.push(ForkObjectNode {
                    object_id: dep_id.clone(),
                    fork_id: fork_id.clone(),
                    name: format!("{} Emulator", svc.service.to_ascii_uppercase()),
                    kind: ForkObjectKind::CloudDependency,
                    parent_id: Some(svc_id.clone()),
                    source_label: emu.endpoint.clone(),
                    status: format!("{} res · {} reqs", svc.resources, svc.requests),
                    endpoint_or_path: Some(emu.endpoint.clone()),
                    metadata: dep_meta,
                });
                edges.push(ForkObjectEdge {
                    from_id: svc_id.clone(),
                    to_id: dep_id,
                    relation: "emulated".to_string(),
                });
            }
        }
        if !added_emu {
            if let Some(live) = aws_live {
                let dep_id = format!("cloud:live:{}", live.region);
                let mut dep_meta = BTreeMap::new();
                dep_meta.insert("region".to_string(), live.region.clone());
                dep_meta.insert("architecture".to_string(), live.architecture.clone());
                if let Some(ref fn_name) = live.lambda_function_name {
                    dep_meta.insert("lambda".to_string(), fn_name.clone());
                }
                nodes.push(ForkObjectNode {
                    object_id: dep_id.clone(),
                    fork_id,
                    name: format!("AWS {}", live.region),
                    kind: ForkObjectKind::CloudDependency,
                    parent_id: Some(svc_id.clone()),
                    source_label: live.architecture.clone(),
                    status: live
                        .lambda_function_name
                        .clone()
                        .unwrap_or_else(|| live.architecture.clone()),
                    endpoint_or_path: live.live_url.clone(),
                    metadata: dep_meta,
                });
                edges.push(ForkObjectEdge {
                    from_id: svc_id,
                    to_id: dep_id,
                    relation: "cloud".to_string(),
                });
            }
        }
    }

    Some(ForkTopologyGraph { nodes, edges })
}

/// Loads saved [`ReplayCorpus`] JSON files from `<state_dir>/replays/*.json` (when `state_dir` is provided)
/// and combines them with recorded OpenTelemetry span sessions from `telemetry_store`.
pub fn load_replay_sessions_for_console(
    state_dir: Option<&Path>,
    config: &MakefastConfig,
    forks: &[ForkHandle],
    recent_runs: &[ProofRunSummary],
    telemetry_store: Option<&TelemetryStore>,
) -> Vec<ReplayTimelineSession> {
    let mut sessions: Vec<ReplayTimelineSession> = Vec::new();
    let default_svc = config
        .app
        .services
        .first()
        .map(|s| s.name.as_str())
        .or_else(|| config.services.first().map(|s| s.name.as_str()))
        .unwrap_or(config.project.name.as_str());
    let db_label = forks
        .iter()
        .find_map(|f| f.db_port.map(|p| format!("PostgreSQL :{p}")));
    let linked_fork_id = forks.first().map(|f| f.fork_id.clone());
    let linked_run_id = recent_runs.first().map(|r| r.run_id.clone());

    if let Some(dir) = state_dir {
        let replays_dir = dir.join("replays");
        if let Ok(entries) = fs::read_dir(&replays_dir) {
            let mut json_paths: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("json"))
                .collect();
            json_paths.sort();
            for path in json_paths.into_iter().take(16) {
                if let Ok(raw) = fs::read_to_string(&path) {
                    if let Ok(corpus) = serde_json::from_str::<ReplayCorpus>(&raw) {
                        if !corpus.exchanges.is_empty() {
                            sessions.push(corpus_to_replay_session(
                                &corpus,
                                default_svc,
                                db_label.as_deref(),
                                linked_run_id.clone(),
                                linked_fork_id.clone(),
                            ));
                        }
                    }
                }
            }
        }
    }

    if let Some(store) = telemetry_store {
        let profiles = store.list_feature_profiles(8).unwrap_or_default();
        if let Ok(mut otel_sessions) = build_otel_replay_sessions(store, 12) {
            for sess in &mut otel_sessions {
                if sess.cpu_profile.is_some() {
                    continue;
                }
                let lower_title = sess.title.to_ascii_lowercase();
                for prof in &profiles {
                    let app_lower = prof.app_name.to_ascii_lowercase();
                    if !app_lower.is_empty() && !lower_title.contains(&app_lower) {
                        continue;
                    }
                    if lower_title.contains("baseline") {
                        if let Some(cpu) = prof.baseline_workload.cpu_profile.clone() {
                            sess.cpu_profile = Some(cpu);
                            break;
                        }
                    } else if let Some(cpu) = prof.candidate_workload.cpu_profile.clone() {
                        sess.cpu_profile = Some(cpu);
                        break;
                    }
                }
            }
            sessions.append(&mut otel_sessions);
        }
    }

    sessions
}

#[cfg(test)]
mod tests {
    use super::*;
    use mf_protocol::{HttpMessage, OutboundCall, RecordedExchange};

    #[test]
    fn truncate_preview_handles_multibyte_utf8_cleanly() {
        assert_eq!(truncate_preview("   "), None);
        assert_eq!(
            truncate_preview("{\"ok\":true}"),
            Some("{\"ok\":true}".to_string())
        );

        let emoji_body = "🦀".repeat(300);
        let preview = truncate_preview(&emoji_body).expect("non-empty preview");
        assert!(preview.chars().count() <= 240);
        assert!(preview.ends_with("..."));
    }

    #[test]
    fn extract_origin_host_normalizes_urls() {
        assert_eq!(
            extract_origin_host("https://api.stripe.com/v1/charges"),
            "api.stripe.com"
        );
        assert_eq!(
            extract_origin_host("http://127.0.0.1:4566"),
            "127.0.0.1:4566"
        );
        assert_eq!(extract_origin_host(""), "external");
    }

    #[test]
    fn corpus_to_replay_session_emits_deterministic_ordered_hops_and_nodes() {
        let long_json = format!("{{\"payload\":\"{}\"}}", "x".repeat(400));
        let corpus = ReplayCorpus {
            corpus_id: "corp-checkout".to_string(),
            created_at_utc: "2026-05-01T10:00:00.000Z".to_string(),
            pii_scrubbed: true,
            exchanges: vec![
                RecordedExchange {
                    exchange_id: "ex-1".to_string(),
                    recorded_at_utc: "2026-05-01T10:00:00.000Z".to_string(),
                    inbound_request: HttpMessage {
                        method: Some("POST".to_string()),
                        path: Some("/api/checkout".to_string()),
                        status: None,
                        headers: BTreeMap::new(),
                        body_utf8: long_json.clone(),
                    },
                    recorded_response: HttpMessage {
                        method: None,
                        path: None,
                        status: Some(201),
                        headers: BTreeMap::new(),
                        body_utf8: "{\"order_id\":\"ord_1\"}".to_string(),
                    },
                    outbound_calls: vec![OutboundCall {
                        target_origin: "https://api.stripe.com".to_string(),
                        method: "POST".to_string(),
                        path_and_query: "/v1/payment_intents".to_string(),
                        request_body_sha256: "abc123".to_string(),
                        status: 200,
                        response_headers: BTreeMap::new(),
                        response_body_utf8: "{\"id\":\"pi_1\"}".to_string(),
                    }],
                    sql_query_count: Some(3),
                },
                RecordedExchange {
                    exchange_id: "ex-2".to_string(),
                    recorded_at_utc: "2026-05-01T10:00:00.000Z".to_string(), // Identical timestamp tests fallback!
                    inbound_request: HttpMessage {
                        method: Some("GET".to_string()),
                        path: Some("/api/orders/ord_1".to_string()),
                        status: None,
                        headers: BTreeMap::new(),
                        body_utf8: String::new(),
                    },
                    recorded_response: HttpMessage {
                        method: None,
                        path: None,
                        status: Some(200),
                        headers: BTreeMap::new(),
                        body_utf8: "{\"status\":\"paid\"}".to_string(),
                    },
                    outbound_calls: vec![],
                    sql_query_count: Some(0),
                },
            ],
        };

        let session = corpus_to_replay_session(
            &corpus,
            "checkout-api",
            None,
            Some("run-42".to_string()),
            Some("fork-99".to_string()),
        );

        assert_eq!(session.source, "replay_corpus");
        assert!(session.pii_scrubbed);
        assert_eq!(session.linked_run_id.as_deref(), Some("run-42"));
        assert_eq!(session.linked_fork_id.as_deref(), Some("fork-99"));

        let node_ids: Vec<&str> = session.nodes.iter().map(|n| n.node_id.as_str()).collect();
        assert_eq!(
            node_ids,
            vec!["client", "service", "database", "egress:api.stripe.com"]
        );

        // ex-1 emits 4 hops (HTTP, SQL, EGRESS, RESP) + ex-2 emits 2 hops (HTTP, RESP) = 6 hops
        assert_eq!(session.hops.len(), 6);
        assert_eq!(session.hops[0].protocol, "HTTP");
        assert_eq!(session.hops[0].method, "POST");
        assert_eq!(session.hops[0].from_node, "client");
        assert_eq!(session.hops[0].to_node, "service");
        assert!(
            session.hops[0]
                .request_preview
                .as_ref()
                .unwrap()
                .chars()
                .count()
                <= 240
        );

        assert_eq!(session.hops[1].protocol, "SQL");
        assert_eq!(session.hops[1].route, "3 queries");
        assert_eq!(session.hops[1].sql_queries, 3);
        assert_eq!(session.hops[1].to_node, "database");

        assert_eq!(session.hops[2].protocol, "EGRESS");
        assert_eq!(session.hops[2].to_node, "egress:api.stripe.com");
        assert_eq!(session.hops[2].route, "/v1/payment_intents");

        assert_eq!(session.hops[3].protocol, "HTTP");
        assert_eq!(session.hops[3].method, "RESP");
        assert_eq!(session.hops[3].status, 201);
        assert_eq!(session.hops[3].sql_queries, 3);

        for pair in session.hops.windows(2) {
            assert!(
                pair[1].offset_ms > pair[0].offset_ms,
                "offsets must step monotonically: {} vs {}",
                pair[0].offset_ms,
                pair[1].offset_ms
            );
        }
        assert!(session.hops.last().unwrap().offset_ms <= session.total_duration_ms);
        assert_eq!(
            session.hops[0].payload_sha256.as_deref(),
            Some(&mf_protocol::sha256_hex(long_json.as_bytes())[..16])
        );
        assert!(session.hops[1]
            .sql_statement
            .as_deref()
            .unwrap()
            .contains("3 recorded SQL queries"));
        assert_eq!(session.hops[2].payload_sha256.as_deref(), Some("abc123"));
    }

    #[test]
    fn corpus_and_otel_hops_populate_headers_sha256_trace_span_and_filter_internal_headers() {
        let mut req_headers = BTreeMap::new();
        req_headers.insert("content-type".to_string(), "application/json".to_string());
        req_headers.insert("x-request-id".to_string(), "req-77".to_string());
        req_headers.insert("__mf_internal_token".to_string(), "secret".to_string());
        req_headers.insert(
            "__mf_sql_statement".to_string(),
            "SELECT * FROM orders WHERE id = $1".to_string(),
        );

        let mut resp_headers = BTreeMap::new();
        resp_headers.insert("x-cache".to_string(), "HIT".to_string());

        let mut egress_headers = BTreeMap::new();
        egress_headers.insert("stripe-version".to_string(), "2026-01-01".to_string());

        let corpus = ReplayCorpus {
            corpus_id: "enriched".to_string(),
            created_at_utc: "2026-06-01T00:00:00Z".to_string(),
            pii_scrubbed: true,
            exchanges: vec![RecordedExchange {
                exchange_id: "ex-a".to_string(),
                recorded_at_utc: "2026-06-01T00:00:00Z".to_string(),
                inbound_request: HttpMessage {
                    method: Some("POST".to_string()),
                    path: Some("/v1/orders".to_string()),
                    status: None,
                    headers: req_headers,
                    body_utf8: r#"{"item":"pro"}"#.to_string(),
                },
                recorded_response: HttpMessage {
                    method: None,
                    path: None,
                    status: Some(200),
                    headers: resp_headers,
                    body_utf8: r#"{"ok":true}"#.to_string(),
                },
                outbound_calls: vec![OutboundCall {
                    target_origin: "https://api.stripe.test".to_string(),
                    method: "POST".to_string(),
                    path_and_query: "/v1/charges".to_string(),
                    request_body_sha256: "deadbeef01234567".to_string(),
                    status: 200,
                    response_headers: egress_headers,
                    response_body_utf8: r#"{"charged":true}"#.to_string(),
                }],
                sql_query_count: Some(1),
            }],
        };

        let sess = corpus_to_replay_session(&corpus, "orders-api", None, None, None);
        assert_eq!(sess.hops.len(), 4);
        assert!(!sess.hops[0]
            .request_headers
            .contains_key("__mf_internal_token"));
        assert!(!sess.hops[0]
            .request_headers
            .contains_key("__mf_sql_statement"));
        assert_eq!(
            sess.hops[0]
                .request_headers
                .get("content-type")
                .map(String::as_str),
            Some("application/json")
        );
        assert_eq!(
            sess.hops[0]
                .response_headers
                .get("x-cache")
                .map(String::as_str),
            Some("HIT")
        );
        assert_eq!(sess.hops[0].payload_sha256.as_ref().unwrap().len(), 16);
        assert_eq!(
            sess.hops[1].sql_statement.as_deref(),
            Some("SELECT * FROM orders WHERE id = $1")
        );
        assert_eq!(
            sess.hops[2]
                .response_headers
                .get("stripe-version")
                .map(String::as_str),
            Some("2026-01-01")
        );
        assert_eq!(
            sess.hops[2].payload_sha256.as_deref(),
            Some("deadbeef01234567")
        );

        let dir = tempfile::tempdir().unwrap();
        let store = TelemetryStore::open(dir.path().join("tel.db")).unwrap();
        let mut attrs = BTreeMap::new();
        attrs.insert("http.method".to_string(), "POST".to_string());
        attrs.insert(
            "http.user_agent".to_string(),
            "makefast-probe/1.0".to_string(),
        );
        attrs.insert("rpc.service".to_string(), "OrderService".to_string());
        attrs.insert(
            "sql.query".to_string(),
            "INSERT INTO orders VALUES ($1)".to_string(),
        );
        store
            .insert_spans(&[SpanRecord {
                trace_id: "trace-abcdef123456".to_string(),
                span_id: "span-0001".to_string(),
                service_name: "orders-api".to_string(),
                operation_name: "POST /v1/orders".to_string(),
                http_route: Some("/v1/orders".to_string()),
                status_code: 201,
                is_error: false,
                duration_ms: 8.4,
                recorded_at_utc: "2026-06-01T00:00:01Z".to_string(),
                attributes: attrs,
            }])
            .unwrap();

        let otel = build_otel_replay_sessions(&store, 5).unwrap();
        assert_eq!(otel.len(), 1);
        let hop = &otel[0].hops[0];
        assert_eq!(hop.trace_id.as_deref(), Some("trace-abcdef123456"));
        assert_eq!(hop.span_id.as_deref(), Some("span-0001"));
        assert_eq!(
            hop.sql_statement.as_deref(),
            Some("INSERT INTO orders VALUES ($1)")
        );
        assert_eq!(
            hop.request_headers.get("http.method").map(String::as_str),
            Some("POST")
        );
        assert_eq!(
            hop.request_headers.get("http.route").map(String::as_str),
            Some("/v1/orders")
        );
        assert_eq!(
            hop.request_headers
                .get("http.user_agent")
                .map(String::as_str),
            Some("makefast-probe/1.0")
        );
        assert_eq!(
            hop.request_headers.get("rpc.service").map(String::as_str),
            Some("OrderService")
        );
    }

    #[test]
    fn otlp_json_multi_service_nested_tree_preserves_order_depth_self_time_and_protocols() {
        // Children finish BEFORE their parent in real OTLP traces; verify start-time DFS ordering!
        let payload = serde_json::json!({
            "resourceSpans": [
                {
                    "resource": {
                        "attributes": [
                            { "key": "service.name", "value": { "stringValue": "web-app" } }
                        ]
                    },
                    "scopeSpans": [{
                        "spans": [
                            {
                                "traceId": "0123456789abcdef0123456789abcdef",
                                "spanId": "sql1111111111111",
                                "parentSpanId": "stage11111111111",
                                "name": "SELECT listings",
                                "kind": 3,
                                "startTimeUnixNano": "1700000000010000000",
                                "endTimeUnixNano": "1700000000025000000",
                                "attributes": [
                                    { "key": "db.system", "value": { "stringValue": "postgresql" } },
                                    { "key": "db.statement", "value": { "stringValue": "SELECT id, price FROM listings LIMIT 50" } }
                                ]
                            },
                            {
                                "traceId": "0123456789abcdef0123456789abcdef",
                                "spanId": "stage11111111111",
                                "parentSpanId": "root111111111111",
                                "name": "loadMarketScan",
                                "kind": 1,
                                "startTimeUnixNano": "1700000000005000000",
                                "endTimeUnixNano": "1700000000040000000",
                                "attributes": [
                                    { "key": "feature.stage", "value": { "stringValue": "market-scan" } }
                                ]
                            },
                            {
                                "traceId": "0123456789abcdef0123456789abcdef",
                                "spanId": "root111111111111",
                                "name": "GET /demo",
                                "kind": 2,
                                "startTimeUnixNano": "1700000000000000000",
                                "endTimeUnixNano": "1700000000060000000",
                                "attributes": [
                                    { "key": "http.request.method", "value": { "stringValue": "GET" } },
                                    { "key": "http.route", "value": { "stringValue": "/demo" } },
                                    { "key": "http.response.status_code", "value": { "intValue": "200" } }
                                ]
                            }
                        ]
                    }]
                },
                {
                    "resource": {
                        "attributes": [
                            { "key": "service.name", "value": { "stringValue": "pricing-svc" } }
                        ]
                    },
                    "scopeSpans": [{
                        "spans": [
                            {
                                "traceId": "0123456789abcdef0123456789abcdef",
                                "spanId": "svc2222222222222",
                                "parentSpanId": "root111111111111",
                                "name": "POST /internal/score",
                                "kind": 2,
                                "startTimeUnixNano": "1700000000042000000",
                                "endTimeUnixNano": "1700000000055000000",
                                "attributes": [
                                    { "key": "http.request.method", "value": { "stringValue": "POST" } },
                                    { "key": "http.route", "value": { "stringValue": "/internal/score" } },
                                    { "key": "http.response.status_code", "value": { "intValue": "200" } }
                                ]
                            }
                        ]
                    }]
                }
            ]
        });

        let spans = crate::parse_otlp_traces_json(&serde_json::to_vec(&payload).unwrap()).unwrap();
        assert_eq!(spans.len(), 4);
        let store = TelemetryStore::open_in_memory().unwrap();
        store.insert_spans(&spans).unwrap();

        let sessions = build_otel_replay_sessions(&store, 5).unwrap();
        assert_eq!(sessions.len(), 1);
        let hops = &sessions[0].hops;
        assert_eq!(hops.len(), 4);

        // Exact DFS pre-order by start time:
        // 0: GET /demo (depth 0, offset 0ms, dur 60ms, children: loadMarketScan [5..40] + pricing-svc [42..55] => self = 60 - 35 - 13 = 12ms)
        assert_eq!(hops[0].route, "/demo");
        assert_eq!(hops[0].depth, 0);
        assert_eq!(hops[0].child_count, 2);
        assert_eq!(hops[0].offset_ms, 0.0);
        assert_eq!(hops[0].self_duration_ms, Some(12.0));

        // 1: loadMarketScan (depth 1, INTERNAL, offset 5ms, dur 35ms, child SQL [10..25] => self = 20ms)
        assert_eq!(hops[1].protocol, "INTERNAL");
        assert_eq!(hops[1].route, "loadMarketScan");
        assert_eq!(hops[1].depth, 1);
        assert_eq!(hops[1].child_count, 1);
        assert_eq!(hops[1].offset_ms, 5.0);
        assert_eq!(hops[1].self_duration_ms, Some(20.0));

        // 2: SELECT listings (depth 2, SQL, service:web-app -> database:postgresql)
        assert_eq!(hops[2].protocol, "SQL");
        assert_eq!(hops[2].depth, 2);
        assert_eq!(hops[2].from_node, "service:web-app");
        assert_eq!(hops[2].to_node, "database:postgresql");
        assert_eq!(hops[2].offset_ms, 10.0);

        // 3: POST /internal/score (depth 1, cross-service web-app -> pricing-svc)
        assert_eq!(hops[3].protocol, "HTTP");
        assert_eq!(hops[3].depth, 1);
        assert_eq!(hops[3].from_node, "service:web-app");
        assert_eq!(hops[3].to_node, "service:pricing-svc");
        assert_eq!(hops[3].offset_ms, 42.0);
    }
}
