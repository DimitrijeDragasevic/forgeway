//! Differential tests for `mf-forge-mcp`:
//! - `McpServer` **stdio JSON-RPC 2.0** (`serve_stdio`) vs. **Streamable HTTP** (`POST /mcp`)
//!   returning identical 16-tool catalogs and identical `tools/call` responses across
//!   `status_snapshot`, `stack_audit`, `fork_list`, `alarm_list`, `incident_list`,
//!   `changelog_list`, `policy_eval`, and `canary_eval`.

use std::collections::BTreeMap;
use std::io::Cursor;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use http::{header, Method, Request, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use mf_forge_mcp::{
    render_pr_proof_comment, MakefastPlatformExtensions, McpServer, PrApprovalRecord, StateStore,
    MCP_PROTOCOL_VERSION,
};
use mf_gate::{
    evaluate_gate, score_plan_json, sign_changelog_entry, sign_receipt, verify_receipt,
    ChangeLogRecordInput, ReceiptSigner, SignedChangeLogEntry,
};
use mf_protocol::{
    now_utc_rfc3339, AlertSource, ApprovalMode, CloudProvider, DashboardSnapshot, ForkHandle,
    ForkSpec, GateAction, GateDecision, IacBlastRadiusReport, IncidentAlert, IncidentReport,
    IncidentReproStatus, MakefastConfig, MakefastOperations, ProofBundleInput, ProtocolError,
    RiskLevel, SignedAuditReceipt, StorageBackendKind,
};
use mf_telemetry::{ActiveAlarm, AlarmEngine, AlarmState, AlarmStore};
use proptest::prelude::*;
use serde_json::{json, Value};

struct DifferentialPlatformHarness {
    state_store: Arc<StateStore>,
    alarm_engine: AlarmEngine,
    incidents: Mutex<Vec<IncidentReport>>,
    config: MakefastConfig,
    signer: ReceiptSigner,
}

impl DifferentialPlatformHarness {
    fn new() -> Self {
        let state_store = Arc::new(StateStore::open_in_memory().expect("state store"));
        let alarm_store = Arc::new(AlarmStore::open_in_memory().expect("alarm store"));
        let signer = ReceiptSigner::from_seed_bytes([0x42u8; 32]);

        // Seed 2 deterministic forks
        for (idx, id) in ["fork-alpha", "fork-beta"].iter().enumerate() {
            state_store
                .upsert_fork(&ForkHandle {
                    fork_id: (*id).to_string(),
                    created_at_utc: format!("2026-11-28T01:0{idx}:00Z"),
                    source_dir: "/golden/pg16".to_string(),
                    fork_dir: format!("/forks/{id}"),
                    backend_used: StorageBackendKind::ApfsClone,
                    duration_ms: 9 + idx as u64,
                    physical_delta_bytes: 0,
                    logical_bytes: 1_048_576,
                    db_port: Some(5432 + idx as u16),
                    virtual_time_offset_sec: 0,
                    network_sealed: true,
                    egress_stub_endpoint: None,
                    masking: None,
                })
                .expect("seed fork");
        }

        // Seed 1 Firing alarm and 1 Resolved alarm
        alarm_store
            .save_alarm(&ActiveAlarm {
                alarm_id: "alm-diff-1".to_string(),
                rule_id: "checkout-slo-burn".to_string(),
                service: "checkout-api".to_string(),
                severity: RiskLevel::High,
                state: AlarmState::Firing,
                title: "[SLO Breach] checkout-api p99 exceeded 250ms".to_string(),
                summary: "p99=380ms".to_string(),
                error_rate: 0.015,
                p99_ms: 380.0,
                failing_route: Some("POST /checkout".to_string()),
                triggered_at_utc: "2026-11-28T03:00:00Z".to_string(),
                acknowledged_by: None,
                acknowledged_at_utc: None,
                escalation_level: 0,
                assigned_oncall: Some("sre-oncall".to_string()),
            })
            .expect("seed firing alarm");
        alarm_store
            .save_alarm(&ActiveAlarm {
                alarm_id: "alm-diff-2".to_string(),
                rule_id: "ledger-slo-burn".to_string(),
                service: "ledger-api".to_string(),
                severity: RiskLevel::Medium,
                state: AlarmState::Resolved,
                title: "[SLO Breach] ledger-api recovered".to_string(),
                summary: "Recovered".to_string(),
                error_rate: 0.0,
                p99_ms: 40.0,
                failing_route: None,
                triggered_at_utc: "2026-11-28T02:00:00Z".to_string(),
                acknowledged_by: Some("alice".to_string()),
                acknowledged_at_utc: Some("2026-11-28T02:05:00Z".to_string()),
                escalation_level: 0,
                assigned_oncall: Some("alice".to_string()),
            })
            .expect("seed resolved alarm");

        // Seed 2 signed changelog entries
        for pr in [101u64, 102u64] {
            let entry = sign_changelog_entry(
                &signer,
                ChangeLogRecordInput {
                    repo: "acme/checkout".to_string(),
                    pr_number: Some(pr),
                    commit_sha: format!("cafebabe{pr}"),
                    what_changed: format!("PR #{pr} optimization"),
                    why_changed: "Reduce tail latency".to_string(),
                    checks_ran: vec!["tri-fork-replay".to_string()],
                    ai_council_passed: true,
                    approved_by: "tech-lead".to_string(),
                    approval_source: "mcp".to_string(),
                    gate_action: GateAction::AutoMergeAllowed,
                    receipt_id: None,
                },
            )
            .expect("sign changelog");
            state_store
                .save_changelog_entry(&entry)
                .expect("save changelog");
        }

        // Seed 2 incidents
        let incidents = vec![
            IncidentReport {
                incident_id: "inc-diff-1".to_string(),
                alert: IncidentAlert {
                    incident_id: "inc-diff-1".to_string(),
                    source: AlertSource::OpenTelemetry,
                    service: "checkout-api".to_string(),
                    title: "Pool saturation".to_string(),
                    triggered_at_utc: "2026-11-28T02:50:00Z".to_string(),
                    failing_route: Some("/checkout".to_string()),
                    error_rate_pct: Some(2.4),
                    metadata: BTreeMap::new(),
                },
                selected_snapshot_id: Some("snap-01".to_string()),
                repro_fork_id: Some("fork-alpha".to_string()),
                status: IncidentReproStatus::FixProven,
                failing_exchange_ids: vec!["ex-1".to_string()],
                before_5xx_count: 5,
                after_5xx_count: Some(0),
                proven_fix_commit: Some("cafebabe101".to_string()),
                receipt_id: None,
                pr_title: None,
                pr_body_markdown: None,
            },
            IncidentReport {
                incident_id: "inc-diff-2".to_string(),
                alert: IncidentAlert {
                    incident_id: "inc-diff-2".to_string(),
                    source: AlertSource::OpenTelemetry,
                    service: "ledger-api".to_string(),
                    title: "Lock wait timeout".to_string(),
                    triggered_at_utc: "2026-11-28T01:30:00Z".to_string(),
                    failing_route: Some("/ledger/post".to_string()),
                    error_rate_pct: Some(1.1),
                    metadata: BTreeMap::new(),
                },
                selected_snapshot_id: Some("snap-00".to_string()),
                repro_fork_id: Some("fork-beta".to_string()),
                status: IncidentReproStatus::Reproduced,
                failing_exchange_ids: vec!["ex-2".to_string()],
                before_5xx_count: 3,
                after_5xx_count: None,
                proven_fix_commit: None,
                receipt_id: None,
                pr_title: None,
                pr_body_markdown: None,
            },
        ];

        Self {
            state_store,
            alarm_engine: AlarmEngine::new(alarm_store),
            incidents: Mutex::new(incidents),
            config: MakefastConfig::named("checkout-platform"),
            signer,
        }
    }
}

impl MakefastOperations for DifferentialPlatformHarness {
    fn fork_create(&self, spec: ForkSpec) -> Result<ForkHandle, ProtocolError> {
        let handle = ForkHandle {
            fork_id: spec.fork_id.clone(),
            created_at_utc: now_utc_rfc3339(),
            source_dir: spec.source_dir,
            fork_dir: format!("{}/{}", spec.target_root, spec.fork_id),
            backend_used: StorageBackendKind::ApfsClone,
            duration_ms: 8,
            physical_delta_bytes: 0,
            logical_bytes: 524_288,
            db_port: spec.db_port,
            virtual_time_offset_sec: spec.virtual_time_offset_sec,
            network_sealed: true,
            egress_stub_endpoint: spec.egress_stub_endpoint,
            masking: None,
        };
        self.state_store
            .upsert_fork(&handle)
            .map_err(|e| ProtocolError::Operation(e.to_string()))?;
        Ok(handle)
    }

    fn fork_list(&self) -> Result<Vec<ForkHandle>, ProtocolError> {
        self.state_store
            .list_forks()
            .map_err(|e| ProtocolError::Operation(e.to_string()))
    }

    fn fork_destroy(&self, fork_id: &str) -> Result<bool, ProtocolError> {
        self.state_store
            .remove_fork(fork_id)
            .map_err(|e| ProtocolError::Operation(e.to_string()))
    }

    fn plan_score(&self, raw_plan_json: &str) -> Result<IacBlastRadiusReport, ProtocolError> {
        Ok(score_plan_json(raw_plan_json, None)?)
    }

    fn prove_evaluate(
        &self,
        bundle: ProofBundleInput,
    ) -> Result<(GateDecision, SignedAuditReceipt, String), ProtocolError> {
        let decision = evaluate_gate(&self.config, &bundle);
        let receipt = sign_receipt(&self.signer, &bundle, decision.clone())?;
        let markdown = render_pr_proof_comment(&bundle, &decision, Some(&receipt));
        self.state_store
            .save_receipt(&receipt)
            .map_err(|e| ProtocolError::Operation(e.to_string()))?;
        Ok((decision, receipt, markdown))
    }

    fn receipt_verify(
        &self,
        receipt: &SignedAuditReceipt,
        public_key_hex: &str,
    ) -> Result<bool, ProtocolError> {
        Ok(verify_receipt(receipt, public_key_hex)?)
    }
}

impl MakefastPlatformExtensions for DifferentialPlatformHarness {
    fn status_snapshot(&self) -> Result<DashboardSnapshot, ProtocolError> {
        let active_forks = self.fork_list()?;
        let recent_incidents = self.incident_list(50)?;
        Ok(DashboardSnapshot {
            project_name: "checkout-platform".to_string(),
            approval_mode: ApprovalMode::Ask,
            cloud: Some(CloudProvider::Aws),
            public_key_hex: self.signer.public_key_hex(),
            active_forks,
            recent_runs: Vec::new(),
            recent_receipts: Vec::new(),
            recent_incidents,
            queued_jobs: Vec::new(),
        })
    }

    fn alarm_list(&self, active_only: bool) -> Result<Vec<ActiveAlarm>, ProtocolError> {
        if active_only {
            Ok(self.alarm_engine.store().list_active_alarms()?)
        } else {
            Ok(self.alarm_engine.store().list_alarms(None)?)
        }
    }

    fn alarm_ack(&self, alarm_id: &str, actor: &str) -> Result<ActiveAlarm, ProtocolError> {
        Ok(self.alarm_engine.acknowledge_alarm(alarm_id, actor)?)
    }

    fn incident_list(&self, limit: usize) -> Result<Vec<IncidentReport>, ProtocolError> {
        let guard = self.incidents.lock().unwrap();
        Ok(guard.iter().take(limit).cloned().collect())
    }

    fn changelog_list(&self, limit: usize) -> Result<Vec<SignedChangeLogEntry>, ProtocolError> {
        self.state_store
            .list_changelog_entries(limit)
            .map_err(|e| ProtocolError::Operation(e.to_string()))
    }

    fn pr_approve(
        &self,
        repo: &str,
        pr_number: u64,
        commit_sha: &str,
        actor: &str,
        approved: bool,
    ) -> Result<PrApprovalRecord, ProtocolError> {
        let rec = PrApprovalRecord {
            repo: repo.to_string(),
            pr_number,
            commit_sha: commit_sha.to_string(),
            actor_handle: actor.to_string(),
            approved,
            source: "mcp".to_string(),
            recorded_at_utc: now_utc_rfc3339(),
        };
        self.state_store
            .record_pr_approval(&rec)
            .map_err(|e| ProtocolError::Operation(e.to_string()))?;
        Ok(rec)
    }
}

fn call_stdio_batch(
    server: &McpServer<DifferentialPlatformHarness>,
    requests: &[Value],
) -> Vec<Value> {
    let mut input = String::new();
    for req in requests {
        input.push_str(&req.to_string());
        input.push('\n');
    }
    let mut out_bytes = Vec::new();
    server
        .serve_stdio(Cursor::new(input.into_bytes()), &mut out_bytes)
        .expect("serve_stdio");
    let out_text = String::from_utf8(out_bytes).expect("valid UTF-8 stdio output");
    out_text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<Value>(l).expect("valid JSON-RPC line"))
        .collect()
}

async fn post_http_mcp(addr: SocketAddr, bearer: &str, payload: &Value) -> (StatusCode, Value) {
    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build_http();
    let req = Request::builder()
        .method(Method::POST)
        .uri(format!("http://{addr}/mcp"))
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
        .body(Full::new(Bytes::from(payload.to_string())))
        .expect("build HTTP MCP request");
    let resp = client.request(req).await.expect("send HTTP MCP request");
    let status = resp.status();
    let bytes = resp
        .into_body()
        .collect()
        .await
        .expect("collect HTTP MCP body")
        .to_bytes();
    let val = serde_json::from_slice(&bytes).expect("parse HTTP MCP JSON");
    (status, val)
}

#[tokio::test]
async fn mcp_stdio_vs_streamable_http_differential_catalog_and_tools_call_parity() {
    let harness = Arc::new(DifferentialPlatformHarness::new());
    let bearer_token = "diff-mcp-bearer-token";
    let server = Arc::new(
        McpServer::new(Arc::clone(&harness))
            .with_bearer_token(bearer_token)
            .with_platform_extensions(harness.clone()),
    );

    let handle = Arc::clone(&server)
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .expect("start Streamable HTTP MCP server");
    let addr = handle.local_addr();

    let requests = vec![
        json!({
            "jsonrpc": "2.0",
            "id": "init-1",
            "method": "initialize",
            "params": { "protocolVersion": MCP_PROTOCOL_VERSION }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": "list-1",
            "method": "tools/list"
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": "status_snapshot", "arguments": {} }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": "stack_audit", "arguments": {} }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": { "name": "fork_list", "arguments": {} }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": { "name": "alarm_list", "arguments": { "active_only": true } }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": { "name": "alarm_list", "arguments": { "active_only": false } }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "tools/call",
            "params": { "name": "incident_list", "arguments": { "limit": 10 } }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": { "name": "changelog_list", "arguments": { "limit": 10 } }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 8,
            "method": "tools/call",
            "params": { "name": "nonexistent_tool", "arguments": {} }
        }),
    ];

    // Execute every request through stdio transport (`serve_stdio`)
    let stdio_responses = call_stdio_batch(&server, &requests);
    assert_eq!(stdio_responses.len(), requests.len());

    // Execute every request through Streamable HTTP transport (`POST /mcp`)
    let mut http_responses = Vec::with_capacity(requests.len());
    for req in &requests {
        let (status, resp) = post_http_mcp(addr, bearer_token, req).await;
        assert_eq!(status, StatusCode::OK);
        http_responses.push(resp);
    }

    // 1. Verify full 17-tool catalog identity (names, descriptions, schemas)
    let stdio_tools = stdio_responses[1]["result"]["tools"]
        .as_array()
        .expect("stdio tools array");
    let http_tools = http_responses[1]["result"]["tools"]
        .as_array()
        .expect("http tools array");
    assert_eq!(stdio_tools.len(), 25);
    assert!(stdio_tools.iter().any(|t| t["name"] == "compare_branch"));
    assert!(stdio_tools.iter().any(|t| t["name"] == "sql_prove"));
    assert!(stdio_tools.iter().any(|t| t["name"] == "verify_properties"));
    assert!(stdio_tools
        .iter()
        .any(|t| t["name"] == "verify_diff_mutations"));
    assert!(stdio_tools
        .iter()
        .any(|t| t["name"] == "profile_auto_measure"));
    assert!(stdio_tools
        .iter()
        .any(|t| t["name"] == "ci_optimize_pipeline"));
    assert_eq!(stdio_tools, http_tools);

    // 2. Verify every single JSON-RPC 2.0 response is 100% identical across both transports!
    for (idx, (stdio_resp, http_resp)) in stdio_responses
        .iter()
        .zip(http_responses.iter())
        .enumerate()
    {
        assert_eq!(
            stdio_resp, http_resp,
            "stdio vs Streamable HTTP mismatch at request #{idx} ({})",
            requests[idx]
        );
    }

    // Spot-check structured contents to ensure real populated domain responses were compared
    assert_eq!(
        stdio_responses[2]["result"]["structuredContent"]["project_name"],
        "checkout-platform"
    );
    assert_eq!(
        stdio_responses[3]["result"]["structuredContent"]["passed"],
        true
    );
    assert_eq!(
        stdio_responses[4]["result"]["structuredContent"]["forks"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        stdio_responses[5]["result"]["structuredContent"]["alarms"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        stdio_responses[6]["result"]["structuredContent"]["alarms"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        stdio_responses[7]["result"]["structuredContent"]["incidents"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        stdio_responses[8]["result"]["structuredContent"]["entries"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    handle.shutdown().await;
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn mcp_stdio_and_http_agree_on_randomized_canary_and_policy_tool_calls(
        sample_count in 0u64..=500u64,
        canary_err_bps in 0u32..=2_000u32,
        delete_count in 0u32..=5u32,
        req_id in 1i64..=100_000i64,
    ) {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build tokio runtime");

        let harness = Arc::new(DifferentialPlatformHarness::new());
        let token = "prop-mcp-token";
        let server = Arc::new(
            McpServer::new(Arc::clone(&harness))
                .with_bearer_token(token)
                .with_platform_extensions(harness.clone()),
        );

        let window_json = json!({
            "service": "checkout-api",
            "step_weight_pct": 25,
            "sample_count": sample_count,
            "min_required_samples": 100,
            "baseline_error_rate": 0.005,
            "canary_error_rate": (canary_err_bps as f64) / 10_000.0,
            "max_error_rate_delta": 0.02,
            "baseline_p99_ms": 100.0,
            "canary_p99_ms": 115.0,
            "max_p99_ratio": 1.3
        })
        .to_string();

        let rules_json = json!([{
            "id": "no-deletes",
            "description": "No deletes allowed",
            "expression": "iac.actions.delete == 0",
            "severity": "high"
        }])
        .to_string();
        let input_json = json!({ "iac": { "actions": { "delete": delete_count } } }).to_string();

        let reqs = vec![
            json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "method": "tools/call",
                "params": { "name": "canary_eval", "arguments": { "window_json": window_json } }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": req_id + 1,
                "method": "tools/call",
                "params": {
                    "name": "policy_eval",
                    "arguments": { "rules_json": rules_json, "input_json": input_json }
                }
            }),
        ];

        let stdio_out = call_stdio_batch(&server, &reqs);
        let http_out = rt.block_on(async {
            let handle = Arc::clone(&server)
                .start_http_server("127.0.0.1:0".parse().unwrap())
                .await
                .expect("start http mcp");
            let addr = handle.local_addr();
            let mut out = Vec::with_capacity(reqs.len());
            for r in &reqs {
                let (status, val) = post_http_mcp(addr, token, r).await;
                assert_eq!(status, StatusCode::OK);
                out.push(val);
            }
            handle.shutdown().await;
            out
        });

        prop_assert_eq!(stdio_out, http_out);
    }
}
