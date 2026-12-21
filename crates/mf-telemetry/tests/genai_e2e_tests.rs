//! E2E tests for OpenTelemetry GenAI (`gen_ai.*`) ingestion, waterfall classification,
//! A/B cost/token/handoff/guardrail/eval deltas, and budget gates.

use std::sync::Arc;

use mf_protocol::{
    GenAiBudgetConfig, HostHardwareProfile, MakefastConfig, OtelGenAiSpan, WorkloadProfile,
};
use mf_telemetry::{
    build_feature_comparison_profile, compute_genai_delta, evaluate_genai_budgets,
    load_replay_sessions_for_console, record_genai_span, render_feature_profile_markdown,
    summarize_genai_spans, TelemetryGatewayServer, TelemetryStore,
};
use serde_json::json;

#[tokio::test]
async fn e2e_otlp_genai_spans_flow_into_waterfall_deltas_budgets_and_markdown() {
    let store = Arc::new(TelemetryStore::open_in_memory().expect("in-memory store"));
    let gw = Arc::new(TelemetryGatewayServer::new(Arc::clone(&store)))
        .start_http_server("127.0.0.1:0".parse().expect("bind addr"))
        .await
        .expect("start OTLP gateway");
    let client = reqwest::Client::new();
    let url = format!("http://{}/v1/traces", gw.local_addr());

    // Baseline trace: planner -> chat (gpt-4o-mini) -> executor handoff (OK)
    let base_payload = json!({
        "resourceSpans": [{
            "resource": {
                "attributes": [
                    { "key": "service.name", "value": { "stringValue": "agent-app" } }
                ]
            },
            "scopeSpans": [{
                "spans": [
                    {
                        "traceId": "11111111111111111111111111111111",
                        "spanId": "aaaaaaaaaaaaaaaa",
                        "name": "invoke_agent planner",
                        "kind": 1,
                        "startTimeUnixNano": "1700000000000000000",
                        "endTimeUnixNano": "1700000000150000000",
                        "attributes": [
                            { "key": "gen_ai.operation.name", "value": { "stringValue": "invoke_agent" } },
                            { "key": "gen_ai.agent.name", "value": { "stringValue": "planner" } }
                        ]
                    },
                    {
                        "traceId": "11111111111111111111111111111111",
                        "spanId": "bbbbbbbbbbbbbbbb",
                        "parentSpanId": "aaaaaaaaaaaaaaaa",
                        "name": "chat gpt-4o-mini",
                        "kind": 3,
                        "startTimeUnixNano": "1700000000010000000",
                        "endTimeUnixNano": "1700000000055000000",
                        "attributes": [
                            { "key": "gen_ai.operation.name", "value": { "stringValue": "chat" } },
                            { "key": "gen_ai.provider.name", "value": { "stringValue": "openai" } },
                            { "key": "gen_ai.request.model", "value": { "stringValue": "gpt-4o-mini" } },
                            { "key": "gen_ai.usage.input_tokens", "value": { "intValue": 1000 } },
                            { "key": "gen_ai.usage.output_tokens", "value": { "intValue": 200 } },
                            { "key": "gen_ai.usage.cache_read.input_tokens", "value": { "intValue": 500 } }
                        ],
                        "events": [
                            {
                                "name": "gen_ai.evaluation.result",
                                "attributes": [
                                    { "key": "gen_ai.evaluation.name", "value": { "stringValue": "TaskCompletion" } },
                                    { "key": "gen_ai.evaluation.score.label", "value": { "stringValue": "Pass" } }
                                ]
                            }
                        ]
                    },
                    {
                        "traceId": "11111111111111111111111111111111",
                        "spanId": "cccccccccccccccc",
                        "parentSpanId": "aaaaaaaaaaaaaaaa",
                        "name": "invoke_agent executor",
                        "kind": 1,
                        "startTimeUnixNano": "1700000000060000000",
                        "endTimeUnixNano": "1700000000140000000",
                        "attributes": [
                            { "key": "gen_ai.operation.name", "value": { "stringValue": "invoke_agent" } },
                            { "key": "gen_ai.agent.name", "value": { "stringValue": "executor" } }
                        ]
                    }
                ]
            }]
        }]
    });

    // Candidate trace: regressed cost/tokens (gpt-4o), failed handoff, guardrail triggered
    let cand_payload = json!({
        "resourceSpans": [{
            "resource": {
                "attributes": [
                    { "key": "service.name", "value": { "stringValue": "agent-app" } }
                ]
            },
            "scopeSpans": [{
                "spans": [
                    {
                        "traceId": "22222222222222222222222222222222",
                        "spanId": "dddddddddddddddd",
                        "name": "invoke_agent planner",
                        "kind": 1,
                        "startTimeUnixNano": "1700000001000000000",
                        "endTimeUnixNano": "1700000001250000000",
                        "attributes": [
                            { "key": "gen_ai.operation.name", "value": { "stringValue": "invoke_agent" } },
                            { "key": "gen_ai.agent.name", "value": { "stringValue": "planner" } }
                        ]
                    },
                    {
                        "traceId": "22222222222222222222222222222222",
                        "spanId": "eeeeeeeeeeeeeeee",
                        "parentSpanId": "dddddddddddddddd",
                        "name": "chat gpt-4o",
                        "kind": 3,
                        "startTimeUnixNano": "1700000001020000000",
                        "endTimeUnixNano": "1700000001120000000",
                        "attributes": [
                            { "key": "gen_ai.operation.name", "value": { "stringValue": "chat" } },
                            { "key": "gen_ai.provider.name", "value": { "stringValue": "openai" } },
                            { "key": "gen_ai.request.model", "value": { "stringValue": "gpt-4o" } },
                            { "key": "gen_ai.usage.input_tokens", "value": { "intValue": 3000 } },
                            { "key": "gen_ai.usage.output_tokens", "value": { "intValue": 600 } }
                        ],
                        "events": [
                            {
                                "name": "guardrail.violation",
                                "attributes": [
                                    { "key": "guardrail.triggered", "value": { "boolValue": true } }
                                ]
                            },
                            {
                                "name": "gen_ai.evaluation.result",
                                "attributes": [
                                    { "key": "gen_ai.evaluation.name", "value": { "stringValue": "TaskCompletion" } },
                                    { "key": "gen_ai.evaluation.score.value", "value": { "doubleValue": 0.5 } }
                                ]
                            }
                        ]
                    },
                    {
                        "traceId": "22222222222222222222222222222222",
                        "spanId": "ffffffffffffffff",
                        "parentSpanId": "dddddddddddddddd",
                        "name": "invoke_agent executor",
                        "kind": 1,
                        "status": { "code": 2, "message": "handoff schema mismatch" },
                        "startTimeUnixNano": "1700000001130000000",
                        "endTimeUnixNano": "1700000001240000000",
                        "attributes": [
                            { "key": "gen_ai.operation.name", "value": { "stringValue": "invoke_agent" } },
                            { "key": "gen_ai.agent.name", "value": { "stringValue": "executor" } }
                        ]
                    }
                ]
            }]
        }]
    });

    for payload in [&base_payload, &cand_payload] {
        let resp = client
            .post(&url)
            .json(payload)
            .send()
            .await
            .expect("post OTLP traces");
        assert!(resp.status().is_success());
    }

    // Also persist an internal OtelGenAiSpan via record_genai_span.
    let internal_span = OtelGenAiSpan {
        trace_id: "33333333333333333333333333333333".to_string(),
        span_id: "9999999999999999".to_string(),
        gen_ai_system: "anthropic".to_string(),
        request_model: "claude-sonnet-4-20250514".to_string(),
        input_tokens: 2000,
        output_tokens: 400,
        duration_ms: 82.5,
        cost_usd: 0.012,
        quarantine_nonce: "none".to_string(),
        injection_attempts_stripped: 0,
        pii_redacted_count: 0,
    };
    record_genai_span(&store, "makefast-agent", &internal_span).expect("record genai span");

    // 1. Verify waterfall classifies GENAI spans and attaches model/tokens/cost.
    let tmp = tempfile::tempdir().expect("tempdir");
    let cfg = MakefastConfig::named("agent-app");
    let sessions = load_replay_sessions_for_console(Some(tmp.path()), &cfg, &[], &[], Some(&store));
    let genai_hops: Vec<_> = sessions
        .iter()
        .flat_map(|s| s.hops.iter())
        .filter(|h| h.protocol == "GENAI")
        .collect();
    assert!(
        genai_hops.len() >= 6,
        "expected GENAI hops in waterfall, got {}",
        genai_hops.len()
    );
    assert!(genai_hops.iter().any(
        |h| h.genai_model.as_deref() == Some("gpt-4o") && h.genai_cost_usd.unwrap_or(0.0) > 0.0
    ));

    // 2. Compute baseline vs candidate GenAI delta and verify budget gate triggers.
    let all = store.all_spans_with_epoch().expect("all spans");
    let base_spans: Vec<_> = all
        .iter()
        .filter(|(s, _)| s.trace_id == "11111111111111111111111111111111")
        .cloned()
        .collect();
    let cand_spans: Vec<_> = all
        .iter()
        .filter(|(s, _)| s.trace_id == "22222222222222222222222222222222")
        .cloned()
        .collect();

    let base_m = summarize_genai_spans(&base_spans, 1).expect("base metrics");
    let cand_m = summarize_genai_spans(&cand_spans, 1).expect("cand metrics");
    let delta = compute_genai_delta(base_m, cand_m);

    assert!(delta.cost_delta_pct > 100.0);
    assert!(delta.tokens_delta_pct > 100.0);
    assert_eq!(delta.base.handoff_success_rate, 1.0);
    assert_eq!(delta.candidate.handoff_success_rate, 0.0);
    assert_eq!(delta.candidate.guardrail_violations, 1);
    assert_eq!(delta.base.eval_scores.get("TaskCompletion"), Some(&1.0));
    assert_eq!(
        delta.candidate.eval_scores.get("TaskCompletion"),
        Some(&0.5)
    );
    assert_eq!(delta.eval_deltas.get("TaskCompletion"), Some(&-0.5));

    let failures = evaluate_genai_budgets(
        &delta,
        &GenAiBudgetConfig {
            max_cost_regression_pct: Some(20.0),
            max_token_regression_pct: Some(25.0),
            max_guardrail_rate: Some(0.05),
            min_handoff_success_rate: Some(0.95),
        },
    );
    assert_eq!(failures.len(), 4);

    // 3. Verify Markdown report renders concise AI table.
    let wl = WorkloadProfile {
        label: "run".to_string(),
        origin: "http://127.0.0.1:8080".to_string(),
        total_requests: 1,
        total_errors: 0,
        error_rate: 0.0,
        p50_ms: 100.0,
        p95_ms: 145.0,
        p99_ms: 150.0,
        max_ms: 150.0,
        throughput_rps: 10.0,
        peak_rss_mb: 64.0,
        estimated_cpu_cores_used: 0.5,
        sql_queries_total: 0,
        endpoints: Vec::new(),
        aws_edge_metrics: None,
        cpu_profile: None,
    };
    let mut profile = build_feature_comparison_profile(
        "agent-app",
        "feat/agent",
        "main",
        "HEAD",
        Some(15),
        HostHardwareProfile {
            hostname: "local".to_string(),
            os: "macos".to_string(),
            arch: "aarch64".to_string(),
            cpu_model: "Apple Silicon".to_string(),
            physical_cores: 8,
            logical_cores: 8,
            total_ram_gib: 32.0,
            available_ram_gib: 24.0,
            disk_total_gib: 512.0,
            disk_free_gib: 200.0,
            load_avg_1m: 0.5,
            load_avg_5m: 0.5,
            load_avg_15m: 0.5,
            compute_power_index: 2.0,
            machine_tier: "workstation".to_string(),
        },
        None,
        None,
        wl.clone(),
        wl,
        Vec::new(),
        None,
        false,
    );
    profile.genai = Some(delta);
    let md = render_feature_profile_markdown(&profile);
    assert!(md.contains("### AI"));
    assert!(md.contains("| Cost/req |"));
    assert!(md.contains("| Tokens/req |"));
    assert!(md.contains("| Handoff OK |"));
    assert!(md.contains("| Guardrails |"));
    assert!(md.contains("| `TaskCompletion` |"));

    gw.shutdown().await;
}
