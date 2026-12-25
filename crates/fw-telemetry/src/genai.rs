//! OpenTelemetry GenAI (`gen_ai.*`) pricing, span analytics, A/B deltas, and budget checks.

use std::collections::{BTreeMap, HashMap};

use fw_protocol::{now_utc_rfc3339, GenAiBudgetConfig, GenAiDelta, GenAiMetrics, OtelGenAiSpan};

use crate::{SpanRecord, TelemetryError, TelemetryStore};

/// USD pricing per 1,000,000 tokens: `(input_usd, output_usd, cache_read_usd)`.
#[derive(Debug, Clone, Copy)]
struct ModelPrice {
    prefix: &'static str,
    input_per_m: f64,
    output_per_m: f64,
    cache_read_per_m: f64,
}

/// Static local model pricing table (zero network / zero API keys).
/// Ordered most-specific prefix first so e.g. `gpt-4o-mini` matches before `gpt-4o`.
const MODEL_PRICES: &[ModelPrice] = &[
    // OpenAI
    ModelPrice {
        prefix: "gpt-5-mini",
        input_per_m: 0.25,
        output_per_m: 2.00,
        cache_read_per_m: 0.025,
    },
    ModelPrice {
        prefix: "gpt-5-nano",
        input_per_m: 0.05,
        output_per_m: 0.40,
        cache_read_per_m: 0.005,
    },
    ModelPrice {
        prefix: "gpt-5",
        input_per_m: 1.25,
        output_per_m: 10.00,
        cache_read_per_m: 0.125,
    },
    ModelPrice {
        prefix: "gpt-4.1-mini",
        input_per_m: 0.40,
        output_per_m: 1.60,
        cache_read_per_m: 0.10,
    },
    ModelPrice {
        prefix: "gpt-4.1-nano",
        input_per_m: 0.10,
        output_per_m: 0.40,
        cache_read_per_m: 0.025,
    },
    ModelPrice {
        prefix: "gpt-4.1",
        input_per_m: 2.00,
        output_per_m: 8.00,
        cache_read_per_m: 0.50,
    },
    ModelPrice {
        prefix: "gpt-4o-mini",
        input_per_m: 0.15,
        output_per_m: 0.60,
        cache_read_per_m: 0.075,
    },
    ModelPrice {
        prefix: "gpt-4o",
        input_per_m: 2.50,
        output_per_m: 10.00,
        cache_read_per_m: 1.25,
    },
    ModelPrice {
        prefix: "o4-mini",
        input_per_m: 1.10,
        output_per_m: 4.40,
        cache_read_per_m: 0.275,
    },
    ModelPrice {
        prefix: "o3-mini",
        input_per_m: 1.10,
        output_per_m: 4.40,
        cache_read_per_m: 0.55,
    },
    ModelPrice {
        prefix: "o3",
        input_per_m: 2.00,
        output_per_m: 8.00,
        cache_read_per_m: 0.50,
    },
    // Anthropic
    ModelPrice {
        prefix: "claude-opus-4",
        input_per_m: 15.00,
        output_per_m: 75.00,
        cache_read_per_m: 1.50,
    },
    ModelPrice {
        prefix: "claude-sonnet-4",
        input_per_m: 3.00,
        output_per_m: 15.00,
        cache_read_per_m: 0.30,
    },
    ModelPrice {
        prefix: "claude-3-7-sonnet",
        input_per_m: 3.00,
        output_per_m: 15.00,
        cache_read_per_m: 0.30,
    },
    ModelPrice {
        prefix: "claude-3.7-sonnet",
        input_per_m: 3.00,
        output_per_m: 15.00,
        cache_read_per_m: 0.30,
    },
    ModelPrice {
        prefix: "claude-3-5-sonnet",
        input_per_m: 3.00,
        output_per_m: 15.00,
        cache_read_per_m: 0.30,
    },
    ModelPrice {
        prefix: "claude-3.5-sonnet",
        input_per_m: 3.00,
        output_per_m: 15.00,
        cache_read_per_m: 0.30,
    },
    ModelPrice {
        prefix: "claude-3-5-haiku",
        input_per_m: 0.80,
        output_per_m: 4.00,
        cache_read_per_m: 0.08,
    },
    ModelPrice {
        prefix: "claude-3.5-haiku",
        input_per_m: 0.80,
        output_per_m: 4.00,
        cache_read_per_m: 0.08,
    },
    ModelPrice {
        prefix: "claude-haiku-4",
        input_per_m: 1.00,
        output_per_m: 5.00,
        cache_read_per_m: 0.10,
    },
    // Google Gemini
    ModelPrice {
        prefix: "gemini-2.5-pro",
        input_per_m: 1.25,
        output_per_m: 10.00,
        cache_read_per_m: 0.3125,
    },
    ModelPrice {
        prefix: "gemini-2.5-flash-lite",
        input_per_m: 0.10,
        output_per_m: 0.40,
        cache_read_per_m: 0.025,
    },
    ModelPrice {
        prefix: "gemini-2.5-flash",
        input_per_m: 0.30,
        output_per_m: 2.50,
        cache_read_per_m: 0.075,
    },
    ModelPrice {
        prefix: "gemini-2.0-flash",
        input_per_m: 0.10,
        output_per_m: 0.40,
        cache_read_per_m: 0.025,
    },
];

/// Normalizes provider-prefixed model names (Bedrock `us.anthropic.`, Vertex `models/`, etc.).
fn normalize_model_name(raw: &str) -> String {
    let mut s = raw.trim().to_ascii_lowercase();
    for prefix in [
        "us.anthropic.",
        "eu.anthropic.",
        "apac.anthropic.",
        "anthropic.",
        "openai/",
        "anthropic/",
        "google/",
        "models/",
        "publishers/google/models/",
        "publishers/anthropic/models/",
    ] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.to_string();
        }
    }
    s
}

/// Estimates USD cost from model name and token counts using the local pricing table.
pub fn estimate_llm_cost_usd(
    model: &str,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
) -> f64 {
    let norm = normalize_model_name(model);
    let Some(p) = MODEL_PRICES
        .iter()
        .find(|entry| norm.starts_with(entry.prefix))
    else {
        return 0.0;
    };
    let cached = cache_read_tokens.min(input_tokens);
    let uncached = input_tokens.saturating_sub(cached);
    let cost = (uncached as f64 * p.input_per_m
        + cached as f64 * p.cache_read_per_m
        + output_tokens as f64 * p.output_per_m)
        / 1_000_000.0;
    round6(cost.max(0.0))
}

/// Parsed GenAI attributes extracted from an OpenTelemetry [`SpanRecord`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SpanGenAiInfo {
    pub operation: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub agent: Option<String>,
    pub tool: Option<String>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cache_read_tokens: Option<u64>,
    pub cost_usd: Option<f64>,
    pub guardrail_triggered: bool,
    pub eval_scores: BTreeMap<String, f64>,
}

/// Returns `true` when `span` carries standard OpenTelemetry `gen_ai.*` attributes.
pub fn is_genai_span(span: &SpanRecord) -> bool {
    span.attributes.keys().any(|k| {
        k.starts_with("gen_ai.")
            || k == "guardrail.triggered"
            || k == "forgeway.security.injection_attempts_stripped"
    })
}

/// Extracts normalized GenAI metadata, cost, guardrail flag, and evaluation scores from a span.
pub fn extract_span_genai_info(span: &SpanRecord) -> Option<SpanGenAiInfo> {
    if !is_genai_span(span) {
        return None;
    }
    let attrs = &span.attributes;

    let operation = get_nonempty(attrs, &["gen_ai.operation.name"]);
    let provider = get_nonempty(attrs, &["gen_ai.provider.name", "gen_ai.system"]);
    let model = get_nonempty(attrs, &["gen_ai.response.model", "gen_ai.request.model"]);
    let agent = get_nonempty(attrs, &["gen_ai.agent.name", "gen_ai.agent.id"]);
    let tool = get_nonempty(attrs, &["gen_ai.tool.name"]);

    let input_tokens = parse_u64(
        attrs,
        &["gen_ai.usage.input_tokens", "gen_ai.usage.prompt_tokens"],
    );
    let output_tokens = parse_u64(
        attrs,
        &[
            "gen_ai.usage.output_tokens",
            "gen_ai.usage.completion_tokens",
        ],
    );
    let cache_read_tokens = parse_u64(
        attrs,
        &[
            "gen_ai.usage.cache_read.input_tokens",
            "gen_ai.usage.cached_tokens",
        ],
    );

    let explicit_cost = parse_f64(attrs, &["gen_ai.usage.cost", "gen_ai.usage.cost_usd"]);
    let cost_usd = explicit_cost.or_else(|| {
        let m = model.as_deref()?;
        if input_tokens.is_none() && output_tokens.is_none() {
            return None;
        }
        let est = estimate_llm_cost_usd(
            m,
            input_tokens.unwrap_or(0),
            output_tokens.unwrap_or(0),
            cache_read_tokens.unwrap_or(0),
        );
        if est > 0.0 {
            Some(est)
        } else {
            None
        }
    });

    let guardrail_triggered = attrs
        .get("guardrail.triggered")
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "true" | "1" | "yes"))
        || attrs
            .get("gen_ai.response.finish_reasons")
            .is_some_and(|v| v.to_ascii_lowercase().contains("content_filter"))
        || parse_u64(attrs, &["forgeway.security.injection_attempts_stripped"])
            .is_some_and(|n| n > 0);

    let mut eval_scores = BTreeMap::new();
    if let Some(name) = get_nonempty(attrs, &["gen_ai.evaluation.name"]) {
        if let Some(val) = parse_eval_score(
            attrs
                .get("gen_ai.evaluation.score.value")
                .map(String::as_str),
            attrs
                .get("gen_ai.evaluation.score.label")
                .map(String::as_str),
        ) {
            eval_scores.insert(name, val);
        }
    }
    for (k, v) in attrs {
        if let Some(name) = k.strip_prefix("gen_ai.eval.") {
            let trimmed = name.trim();
            if !trimmed.is_empty() {
                if let Some(val) = parse_eval_score(Some(v.as_str()), Some(v.as_str())) {
                    eval_scores.insert(trimmed.to_string(), val);
                }
            }
        }
    }

    Some(SpanGenAiInfo {
        operation,
        provider,
        model,
        agent,
        tool,
        input_tokens,
        output_tokens,
        cache_read_tokens,
        cost_usd,
        guardrail_triggered,
        eval_scores,
    })
}

/// Aggregates GenAI observability, cost, efficiency, handoff, guardrail, and eval metrics
/// across a slice of `(SpanRecord, recorded_epoch_ms)`. Returns `None` if no GenAI spans exist.
pub fn summarize_genai_spans(
    spans: &[(SpanRecord, i64)],
    total_requests: u64,
) -> Option<GenAiMetrics> {
    let mut infos: Vec<(&SpanRecord, i64, SpanGenAiInfo)> = Vec::new();
    for (sp, epoch) in spans {
        if let Some(info) = extract_span_genai_info(sp) {
            infos.push((sp, *epoch, info));
        }
    }
    if infos.is_empty() {
        return None;
    }

    // Index all spans by span_id for parent agent lookup.
    let mut agent_by_span_id: HashMap<&str, (&str, f64)> = HashMap::new();
    let mut op_by_span_id: HashMap<&str, &str> = HashMap::new();
    for (sp, epoch, info) in &infos {
        let start_ms = span_start_ms(sp, *epoch);
        if let Some(ref agent) = info.agent {
            agent_by_span_id.insert(sp.span_id.as_str(), (agent.as_str(), start_ms));
        }
        if let Some(ref op) = info.operation {
            op_by_span_id.insert(sp.span_id.as_str(), op.as_str());
        }
    }

    let mut calls = 0u64;
    let mut input_tokens = 0u64;
    let mut output_tokens = 0u64;
    let mut cache_read_tokens = 0u64;
    let mut total_cost_usd = 0.0_f64;
    let mut llm_durations: Vec<f64> = Vec::new();

    let mut handoffs = 0u64;
    let mut handoff_ok = 0u64;
    let mut handoff_latencies: Vec<f64> = Vec::new();

    let mut guardrail_violations = 0u64;
    let mut guardrail_checked = 0u64;
    let mut eval_buckets: BTreeMap<String, Vec<f64>> = BTreeMap::new();

    for (sp, epoch, info) in &infos {
        let is_llm_call = info.input_tokens.is_some()
            || info.output_tokens.is_some()
            || matches!(
                info.operation.as_deref(),
                Some("chat" | "text_completion" | "embeddings" | "generate_content")
            );
        if is_llm_call {
            calls += 1;
            input_tokens = input_tokens.saturating_add(info.input_tokens.unwrap_or(0));
            output_tokens = output_tokens.saturating_add(info.output_tokens.unwrap_or(0));
            cache_read_tokens =
                cache_read_tokens.saturating_add(info.cache_read_tokens.unwrap_or(0));
            total_cost_usd += info.cost_usd.unwrap_or(0.0);
            if sp.duration_ms.is_finite() && sp.duration_ms >= 0.0 {
                llm_durations.push(sp.duration_ms);
            }
        }

        // Detect agent-to-agent handoffs:
        // 1) Explicit `gen_ai.operation.name == "handoff"` or `gen_ai.handoff.latency_ms`
        // 2) Child `invoke_agent` / agent span whose parent belongs to a different agent or `invoke_workflow`
        let parent_id = sp
            .attributes
            .get("parent_span_id")
            .or_else(|| sp.attributes.get("otel.parent_span_id"))
            .map(String::as_str)
            .filter(|s| !s.is_empty() && !s.chars().all(|c| c == '0'));

        let explicit_handoff = info.operation.as_deref() == Some("handoff")
            || sp.attributes.contains_key("gen_ai.handoff.latency_ms");
        let parent_agent_handoff =
            if let (Some(pid), Some(child_agent)) = (parent_id, info.agent.as_deref()) {
                let is_agent_op =
                    info.operation.as_deref() == Some("invoke_agent") || info.operation.is_none();
                if is_agent_op {
                    if let Some((parent_agent, _)) = agent_by_span_id.get(pid) {
                        *parent_agent != child_agent
                    } else {
                        op_by_span_id.get(pid).copied() == Some("invoke_workflow")
                    }
                } else {
                    false
                }
            } else {
                false
            };

        if explicit_handoff || parent_agent_handoff {
            handoffs += 1;
            if !sp.is_error
                && (sp.status_code == 0 || (sp.status_code < 400 && sp.status_code != 599))
            {
                handoff_ok += 1;
            }
            let lat_ms =
                parse_f64(&sp.attributes, &["gen_ai.handoff.latency_ms"]).unwrap_or_else(|| {
                    if let Some(pid) = parent_id {
                        if let Some((_, p_start)) = agent_by_span_id.get(pid) {
                            let gap = span_start_ms(sp, *epoch) - p_start;
                            if explicit_handoff {
                                sp.duration_ms.max(0.0)
                            } else if gap > 0.0 && gap < sp.duration_ms.max(60_000.0) {
                                gap
                            } else {
                                sp.duration_ms.max(0.0)
                            }
                        } else {
                            sp.duration_ms.max(0.0)
                        }
                    } else {
                        sp.duration_ms.max(0.0)
                    }
                });
            if lat_ms.is_finite() && lat_ms >= 0.0 {
                handoff_latencies.push(lat_ms);
            }
        }

        if is_llm_call
            || info.guardrail_triggered
            || sp.attributes.contains_key("guardrail.triggered")
        {
            guardrail_checked += 1;
            if info.guardrail_triggered {
                guardrail_violations += 1;
            }
        }

        for (metric, score) in &info.eval_scores {
            if score.is_finite() {
                eval_buckets.entry(metric.clone()).or_default().push(*score);
            }
        }
    }

    let denom_reqs = if total_requests > 0 {
        total_requests as f64
    } else {
        calls.max(1) as f64
    };
    let total_tokens = input_tokens.saturating_add(output_tokens) as f64;
    let tokens_per_req = round2(total_tokens / denom_reqs);
    let cache_hit_rate = if input_tokens > 0 {
        round4((cache_read_tokens.min(input_tokens) as f64) / (input_tokens as f64))
    } else {
        0.0
    };
    let cost_per_req_usd = round6(total_cost_usd / denom_reqs);
    let llm_p95_ms = round2(quantile_r7(&mut llm_durations, 0.95));
    let handoff_p95_ms = round2(quantile_r7(&mut handoff_latencies, 0.95));
    let handoff_success_rate = if handoffs > 0 {
        round4(handoff_ok as f64 / handoffs as f64)
    } else {
        1.0
    };
    let guardrail_rate = if guardrail_checked > 0 {
        round4(guardrail_violations as f64 / guardrail_checked as f64)
    } else {
        0.0
    };

    let mut eval_scores = BTreeMap::new();
    for (k, vals) in eval_buckets {
        if !vals.is_empty() {
            let avg = vals.iter().sum::<f64>() / vals.len() as f64;
            eval_scores.insert(k, round4(avg));
        }
    }

    Some(GenAiMetrics {
        calls,
        input_tokens,
        output_tokens,
        cache_read_tokens,
        tokens_per_req,
        cache_hit_rate,
        total_cost_usd: round6(total_cost_usd),
        cost_per_req_usd,
        llm_p95_ms,
        handoffs,
        handoff_p95_ms,
        handoff_success_rate,
        guardrail_violations,
        guardrail_rate,
        eval_scores,
    })
}

/// Computes baseline-vs-candidate GenAI deltas.
pub fn compute_genai_delta(base: GenAiMetrics, candidate: GenAiMetrics) -> GenAiDelta {
    let cost_delta_pct = pct_delta(base.cost_per_req_usd, candidate.cost_per_req_usd);
    let tokens_delta_pct = pct_delta(base.tokens_per_req, candidate.tokens_per_req);
    let llm_p95_delta_ms = round2(candidate.llm_p95_ms - base.llm_p95_ms);
    let handoff_p95_delta_ms = round2(candidate.handoff_p95_ms - base.handoff_p95_ms);
    let handoff_success_delta = round4(candidate.handoff_success_rate - base.handoff_success_rate);
    let guardrail_rate_delta = round4(candidate.guardrail_rate - base.guardrail_rate);

    let mut eval_deltas = BTreeMap::new();
    for (k, cand_val) in &candidate.eval_scores {
        if let Some(base_val) = base.eval_scores.get(k) {
            eval_deltas.insert(k.clone(), round4(cand_val - base_val));
        }
    }

    GenAiDelta {
        base,
        candidate,
        cost_delta_pct,
        tokens_delta_pct,
        llm_p95_delta_ms,
        handoff_p95_delta_ms,
        handoff_success_delta,
        guardrail_rate_delta,
        eval_deltas,
    }
}

/// Evaluates optional `[genai]` budget limits against a [`GenAiDelta`], returning concise failure reasons.
pub fn evaluate_genai_budgets(delta: &GenAiDelta, cfg: &GenAiBudgetConfig) -> Vec<String> {
    let mut reasons = Vec::new();
    if let Some(max_cost_pct) = cfg.max_cost_regression_pct {
        if delta.base.cost_per_req_usd > 0.0 && delta.cost_delta_pct > max_cost_pct {
            reasons.push(format!(
                "LLM cost/req {:+.1}% exceeds +{:.1}% limit (${:.4} -> ${:.4})",
                delta.cost_delta_pct,
                max_cost_pct,
                delta.base.cost_per_req_usd,
                delta.candidate.cost_per_req_usd
            ));
        }
    }
    if let Some(max_tok_pct) = cfg.max_token_regression_pct {
        if delta.base.tokens_per_req > 0.0 && delta.tokens_delta_pct > max_tok_pct {
            reasons.push(format!(
                "Tokens/req {:+.1}% exceeds +{:.1}% limit ({:.0} -> {:.0})",
                delta.tokens_delta_pct,
                max_tok_pct,
                delta.base.tokens_per_req,
                delta.candidate.tokens_per_req
            ));
        }
    }
    if let Some(max_gr) = cfg.max_guardrail_rate {
        if delta.candidate.guardrail_rate > max_gr {
            reasons.push(format!(
                "Guardrail rate {:.1}% exceeds {:.1}% limit ({} violation(s))",
                delta.candidate.guardrail_rate * 100.0,
                max_gr * 100.0,
                delta.candidate.guardrail_violations
            ));
        }
    }
    if let Some(min_handoff) = cfg.min_handoff_success_rate {
        if delta.candidate.handoffs > 0 && delta.candidate.handoff_success_rate < min_handoff {
            reasons.push(format!(
                "Handoff success {:.1}% below {:.1}% minimum ({} handoff(s))",
                delta.candidate.handoff_success_rate * 100.0,
                min_handoff * 100.0,
                delta.candidate.handoffs
            ));
        }
    }
    reasons
}

/// Persists a Forgeway [`OtelGenAiSpan`] into [`TelemetryStore`] as a standard OTLP span record.
pub fn record_genai_span(
    store: &TelemetryStore,
    service_name: &str,
    span: &OtelGenAiSpan,
) -> Result<(), TelemetryError> {
    let mut attributes = BTreeMap::new();
    attributes.insert("gen_ai.operation.name".to_string(), "chat".to_string());
    attributes.insert("gen_ai.system".to_string(), span.gen_ai_system.clone());
    attributes.insert(
        "gen_ai.request.model".to_string(),
        span.request_model.clone(),
    );
    attributes.insert(
        "gen_ai.usage.input_tokens".to_string(),
        span.input_tokens.to_string(),
    );
    attributes.insert(
        "gen_ai.usage.output_tokens".to_string(),
        span.output_tokens.to_string(),
    );
    if span.cost_usd > 0.0 {
        attributes.insert(
            "gen_ai.usage.cost".to_string(),
            format!("{:.6}", span.cost_usd),
        );
    }
    attributes.insert("otel.span_kind".to_string(), "CLIENT".to_string());
    attributes.insert(
        "forgeway.security.quarantine_nonce".to_string(),
        span.quarantine_nonce.clone(),
    );
    attributes.insert(
        "forgeway.security.injection_attempts_stripped".to_string(),
        span.injection_attempts_stripped.to_string(),
    );
    attributes.insert(
        "forgeway.security.pii_redacted_count".to_string(),
        span.pii_redacted_count.to_string(),
    );

    store.insert_spans(&[SpanRecord {
        trace_id: span.trace_id.clone(),
        span_id: span.span_id.clone(),
        service_name: service_name.to_string(),
        operation_name: format!("chat {}", span.request_model),
        http_route: None,
        status_code: 200,
        duration_ms: if span.duration_ms.is_finite() && span.duration_ms >= 0.0 {
            span.duration_ms
        } else {
            0.0
        },
        is_error: false,
        attributes,
        recorded_at_utc: now_utc_rfc3339(),
    }])?;
    Ok(())
}

fn get_nonempty(attrs: &BTreeMap<String, String>, keys: &[&str]) -> Option<String> {
    for k in keys {
        if let Some(v) = attrs.get(*k) {
            let t = v.trim();
            if !t.is_empty() {
                return Some(t.to_string());
            }
        }
    }
    None
}

fn parse_u64(attrs: &BTreeMap<String, String>, keys: &[&str]) -> Option<u64> {
    for k in keys {
        if let Some(v) = attrs.get(*k) {
            if let Ok(n) = v.trim().parse::<u64>() {
                return Some(n);
            }
            if let Ok(f) = v.trim().parse::<f64>() {
                if f.is_finite() && f >= 0.0 {
                    return Some(f.round() as u64);
                }
            }
        }
    }
    None
}

fn parse_f64(attrs: &BTreeMap<String, String>, keys: &[&str]) -> Option<f64> {
    for k in keys {
        if let Some(v) = attrs.get(*k) {
            if let Ok(f) = v.trim().parse::<f64>() {
                if f.is_finite() {
                    return Some(f);
                }
            }
        }
    }
    None
}

fn parse_eval_score(value_raw: Option<&str>, label_raw: Option<&str>) -> Option<f64> {
    if let Some(v) = value_raw {
        if let Ok(f) = v.trim().parse::<f64>() {
            if f.is_finite() {
                return Some(f);
            }
        }
    }
    if let Some(lbl) = label_raw {
        match lbl.trim().to_ascii_lowercase().as_str() {
            "pass" | "passed" | "true" | "ok" | "good" => return Some(1.0),
            "fail" | "failed" | "false" | "poor" => return Some(0.0),
            _ => {}
        }
    }
    None
}

fn span_start_ms(span: &SpanRecord, recorded_epoch_ms: i64) -> f64 {
    span.attributes
        .get("otel.start_epoch_ms")
        .and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(recorded_epoch_ms as f64)
}

fn quantile_r7(values: &mut [f64], q: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    values.sort_by(|a, b| a.total_cmp(b));
    let n = values.len();
    if n == 1 {
        return values[0];
    }
    let idx = q.clamp(0.0, 1.0) * (n - 1) as f64;
    let lo = idx.floor() as usize;
    let hi = idx.ceil() as usize;
    let frac = idx - lo as f64;
    values[lo] + frac * (values[hi] - values[lo])
}

fn pct_delta(base: f64, cand: f64) -> f64 {
    if !base.is_finite() || !cand.is_finite() || base <= 0.0 {
        return 0.0;
    }
    round2(((cand - base) / base) * 100.0)
}

fn round2(v: f64) -> f64 {
    if !v.is_finite() {
        0.0
    } else {
        (v * 100.0).round() / 100.0
    }
}

fn round4(v: f64) -> f64 {
    if !v.is_finite() {
        0.0
    } else {
        (v * 10_000.0).round() / 10_000.0
    }
}

fn round6(v: f64) -> f64 {
    if !v.is_finite() {
        0.0
    } else {
        (v * 1_000_000.0).round() / 1_000_000.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_span(
        span_id: &str,
        duration_ms: f64,
        is_error: bool,
        attrs: &[(&str, &str)],
        epoch_ms: i64,
    ) -> (SpanRecord, i64) {
        let mut map = BTreeMap::new();
        for (k, v) in attrs {
            map.insert((*k).to_string(), (*v).to_string());
        }
        (
            SpanRecord {
                trace_id: "tr-1".to_string(),
                span_id: span_id.to_string(),
                service_name: "agent-svc".to_string(),
                operation_name: "chat".to_string(),
                http_route: None,
                status_code: if is_error { 500 } else { 200 },
                duration_ms,
                is_error,
                attributes: map,
                recorded_at_utc: now_utc_rfc3339(),
            },
            epoch_ms,
        )
    }

    #[test]
    fn estimates_cost_with_provider_prefixes_and_cache() {
        let c1 = estimate_llm_cost_usd("gpt-4o", 1_000_000, 100_000, 0);
        assert!((c1 - 3.5).abs() < 1e-6);

        let c2 = estimate_llm_cost_usd(
            "us.anthropic.claude-3-5-sonnet-20241022",
            1_000_000,
            0,
            500_000,
        );
        // 500k uncached @ $3/M = $1.50 + 500k cached @ $0.30/M = $0.15 => $1.65
        assert!((c2 - 1.65).abs() < 1e-6);

        assert_eq!(
            estimate_llm_cost_usd("unknown-local-model", 1000, 500, 0),
            0.0
        );
    }

    #[test]
    fn summarizes_llm_handoffs_guardrails_and_evals() {
        let spans = vec![
            mk_span(
                "s1",
                120.0,
                false,
                &[
                    ("gen_ai.operation.name", "invoke_agent"),
                    ("gen_ai.agent.name", "planner"),
                    ("otel.start_epoch_ms", "1000"),
                ],
                1000,
            ),
            mk_span(
                "s2",
                45.0,
                false,
                &[
                    ("parent_span_id", "s1"),
                    ("gen_ai.operation.name", "chat"),
                    ("gen_ai.request.model", "gpt-4o-mini"),
                    ("gen_ai.usage.input_tokens", "1000"),
                    ("gen_ai.usage.output_tokens", "200"),
                    ("gen_ai.usage.cache_read.input_tokens", "500"),
                    ("gen_ai.eval.TaskCompletion", "Pass"),
                    ("gen_ai.eval.FactualAccuracy", "0.92"),
                ],
                1010,
            ),
            mk_span(
                "s3",
                60.0,
                false,
                &[
                    ("parent_span_id", "s1"),
                    ("gen_ai.operation.name", "invoke_agent"),
                    ("gen_ai.agent.name", "executor"),
                    ("otel.start_epoch_ms", "1030"),
                ],
                1030,
            ),
            mk_span(
                "s4",
                50.0,
                true,
                &[
                    ("parent_span_id", "s1"),
                    ("gen_ai.operation.name", "invoke_agent"),
                    ("gen_ai.agent.name", "verifier"),
                    ("otel.start_epoch_ms", "1040"),
                    ("guardrail.triggered", "true"),
                ],
                1040,
            ),
        ];

        let m = summarize_genai_spans(&spans, 2).expect("genai summary");
        assert_eq!(m.calls, 1);
        assert_eq!(m.input_tokens, 1000);
        assert_eq!(m.output_tokens, 200);
        assert_eq!(m.cache_read_tokens, 500);
        assert!((m.cache_hit_rate - 0.5).abs() < 1e-4);
        assert_eq!(m.tokens_per_req, 600.0);
        assert!(m.total_cost_usd > 0.0);
        assert_eq!(m.handoffs, 2);
        assert!((m.handoff_success_rate - 0.5).abs() < 1e-4);
        assert_eq!(m.guardrail_violations, 1);
        assert_eq!(m.eval_scores.get("TaskCompletion"), Some(&1.0));
        assert_eq!(m.eval_scores.get("FactualAccuracy"), Some(&0.92));
    }

    #[test]
    fn evaluates_genai_budget_failures() {
        let base = GenAiMetrics {
            calls: 10,
            tokens_per_req: 1000.0,
            cost_per_req_usd: 0.01,
            handoffs: 10,
            handoff_success_rate: 1.0,
            guardrail_rate: 0.0,
            ..Default::default()
        };
        let cand = GenAiMetrics {
            calls: 10,
            tokens_per_req: 1400.0,
            cost_per_req_usd: 0.015,
            handoffs: 10,
            handoff_success_rate: 0.8,
            guardrail_violations: 2,
            guardrail_rate: 0.2,
            ..Default::default()
        };
        let delta = compute_genai_delta(base, cand);
        let cfg = GenAiBudgetConfig {
            max_cost_regression_pct: Some(25.0),
            max_token_regression_pct: Some(25.0),
            max_guardrail_rate: Some(0.05),
            min_handoff_success_rate: Some(0.95),
        };
        let reasons = evaluate_genai_budgets(&delta, &cfg);
        assert_eq!(reasons.len(), 4);
    }
}
