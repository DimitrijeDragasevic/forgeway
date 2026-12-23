//! Integration tests for Subsystem 6 (`mf-forge-mcp`):
//! - Bearer-authenticated stateless `2026-07-28` MCP Streamable HTTP server (`401` vs `200`)
//! - Full 16-tool `tools/list` schema & end-to-end `tools/call` execution
//! - Tool audit observer (`with_tool_observer`) recording every invocation

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use http::{header, Method, Request, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use mf_forge_mcp::{
    render_pr_proof_comment, MakefastPlatformExtensions, McpServer, McpToolCallEvent,
    PrApprovalRecord, StateStore, MCP_PROTOCOL_VERSION,
};
use mf_gate::{
    evaluate_gate, score_plan_json, sign_changelog_entry, sign_receipt, verify_receipt,
    ChangeLogRecordInput, ReceiptSigner, SignedChangeLogEntry,
};
use mf_protocol::{
    now_utc_rfc3339, AlertSource, ApprovalMode, CanaryDecisionKind, CloudProvider,
    DashboardSnapshot, ForkHandle, ForkSpec, GateAction, GateDecision, IacBlastRadiusReport,
    IncidentAlert, IncidentReport, IncidentReproStatus, MakefastConfig, MakefastOperations,
    ProofBundleInput, ProtocolError, RiskLevel, SignedAuditReceipt, StorageBackendKind,
};
use mf_telemetry::{ActiveAlarm, AlarmEngine, AlarmState, AlarmStore};
use serde_json::{json, Value};

struct FullPlatformHarness {
    state_store: Arc<StateStore>,
    alarm_engine: AlarmEngine,
    incidents: Mutex<Vec<IncidentReport>>,
    config: MakefastConfig,
    signer: ReceiptSigner,
}

impl FullPlatformHarness {
    fn new() -> Self {
        let state_store = Arc::new(StateStore::open_in_memory().expect("state store"));
        let alarm_store = Arc::new(AlarmStore::open_in_memory().expect("alarm store"));
        let signer = ReceiptSigner::from_seed_bytes([0xCCu8; 32]);

        alarm_store
            .save_alarm(&ActiveAlarm {
                alarm_id: "alm-mcp-1".to_string(),
                rule_id: "checkout-slo-burn".to_string(),
                service: "checkout-api".to_string(),
                severity: RiskLevel::High,
                state: AlarmState::Firing,
                title: "[SLO Breach] checkout-api p99 exceeded 250ms".to_string(),
                summary: "p99=390ms".to_string(),
                error_rate: 0.002,
                p99_ms: 390.0,
                failing_route: Some("POST /checkout".to_string()),
                triggered_at_utc: "2026-11-28T03:00:00Z".to_string(),
                acknowledged_by: None,
                acknowledged_at_utc: None,
                escalation_level: 0,
                assigned_oncall: Some("sre-bot".to_string()),
            })
            .expect("seed alarm");

        let chg = sign_changelog_entry(
            &signer,
            ChangeLogRecordInput {
                repo: "acme/checkout".to_string(),
                pr_number: Some(88),
                commit_sha: "deadbeef88".to_string(),
                what_changed: "Tune connection pool".to_string(),
                why_changed: "Reduce checkout p99 tail latency".to_string(),
                checks_ran: vec!["tri-fork-replay".to_string()],
                ai_council_passed: true,
                approved_by: "tech-lead".to_string(),
                approval_source: "mcp".to_string(),
                gate_action: GateAction::AutoMergeAllowed,
                receipt_id: None,
            },
        )
        .expect("sign changelog");
        state_store.save_changelog_entry(&chg).unwrap();

        let incidents = vec![IncidentReport {
            incident_id: "inc-mcp-7".to_string(),
            alert: IncidentAlert {
                incident_id: "inc-mcp-7".to_string(),
                source: AlertSource::OpenTelemetry,
                service: "checkout-api".to_string(),
                title: "Pool exhaustion spike".to_string(),
                triggered_at_utc: "2026-11-28T02:50:00Z".to_string(),
                failing_route: Some("/checkout".to_string()),
                error_rate_pct: Some(3.5),
                metadata: BTreeMap::new(),
            },
            selected_snapshot_id: Some("snap-01".to_string()),
            repro_fork_id: Some("fork-inc-7".to_string()),
            status: IncidentReproStatus::FixProven,
            failing_exchange_ids: vec!["ex-1".to_string()],
            before_5xx_count: 7,
            after_5xx_count: Some(0),
            proven_fix_commit: Some("deadbeef88".to_string()),
            receipt_id: None,
            pr_title: None,
            pr_body_markdown: None,
        }];

        Self {
            state_store,
            alarm_engine: AlarmEngine::new(alarm_store),
            incidents: Mutex::new(incidents),
            config: MakefastConfig::named("checkout-platform"),
            signer,
        }
    }
}

impl MakefastOperations for FullPlatformHarness {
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

impl MakefastPlatformExtensions for FullPlatformHarness {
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

async fn post_mcp(
    addr: SocketAddr,
    bearer: Option<&str>,
    origin: Option<&str>,
    payload: Value,
) -> (StatusCode, Value) {
    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build_http();
    let mut builder = Request::builder()
        .method(Method::POST)
        .uri(format!("http://{addr}/mcp"))
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(tok) = bearer {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {tok}"));
    }
    if let Some(orig) = origin {
        builder = builder.header(header::ORIGIN, orig);
    }
    let req = builder
        .body(Full::new(Bytes::from(payload.to_string())))
        .unwrap();
    let resp = client.request(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let json_val: Value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).expect("valid JSON response")
    };
    (status, json_val)
}

#[tokio::test]
async fn bearer_authenticated_mcp_exposes_all_16_platform_tools_and_records_audit_events() {
    let harness = Arc::new(FullPlatformHarness::new());
    let observed_calls: Arc<Mutex<Vec<McpToolCallEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let observed_clone = Arc::clone(&observed_calls);

    let mcp_token = "ci-mcp-secret-token-9000";
    let server = Arc::new(
        McpServer::new(Arc::clone(&harness))
            .with_bearer_token(mcp_token)
            .with_platform_extensions(harness.clone())
            .with_tool_observer(move |ev: &McpToolCallEvent| {
                observed_clone.lock().unwrap().push(ev.clone());
            }),
    );

    let bind: SocketAddr = "127.0.0.1:0".parse().unwrap();
    let handle = server
        .start_http_server(bind)
        .await
        .expect("start mcp http");
    let addr = handle.local_addr();

    // 1. Missing or invalid Bearer token -> 401 Unauthorized
    let (status_missing, _) = post_mcp(
        addr,
        None,
        None,
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
    )
    .await;
    assert_eq!(status_missing, StatusCode::UNAUTHORIZED);

    let (status_wrong, _) = post_mcp(
        addr,
        Some("wrong-token"),
        None,
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
    )
    .await;
    assert_eq!(status_wrong, StatusCode::UNAUTHORIZED);

    // Cross-origin Origin header -> 403 Forbidden
    let (status_csrf, _) = post_mcp(
        addr,
        Some(mcp_token),
        Some("https://attacker.example"),
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
    )
    .await;
    assert_eq!(status_csrf, StatusCode::FORBIDDEN);

    // 2. initialize & tools/list with valid Bearer token -> 200 OK & all 16 tools
    let (status_init, init_val) = post_mcp(
        addr,
        Some(mcp_token),
        None,
        json!({
            "jsonrpc": "2.0",
            "id": "init",
            "method": "initialize",
            "params": { "protocolVersion": MCP_PROTOCOL_VERSION }
        }),
    )
    .await;
    assert_eq!(status_init, StatusCode::OK);
    assert_eq!(init_val["result"]["protocolVersion"], MCP_PROTOCOL_VERSION);

    let (status_list, list_val) = post_mcp(
        addr,
        Some(mcp_token),
        None,
        json!({ "jsonrpc": "2.0", "id": "list", "method": "tools/list" }),
    )
    .await;
    assert_eq!(status_list, StatusCode::OK);
    let tools = list_val["result"]["tools"].as_array().expect("tools array");
    assert_eq!(tools.len(), 25);

    let tool_names: Vec<&str> = tools
        .iter()
        .map(|t| t["name"].as_str().expect("tool name"))
        .collect();
    assert_eq!(
        tool_names,
        vec![
            "fork_create",
            "fork_list",
            "fork_destroy",
            "plan_score",
            "prove_evaluate",
            "receipt_verify",
            "status_snapshot",
            "alarm_list",
            "alarm_ack",
            "incident_list",
            "changelog_list",
            "pr_approve",
            "stack_audit",
            "policy_eval",
            "drift_detect",
            "canary_eval",
            "profile_auto_measure",
            "ci_optimize_pipeline",
            "compare_branch",
            "sql_prove",
            "replay_traffic",
            "browser_prove",
            "inspect_trace",
            "verify_properties",
            "verify_diff_mutations",
        ]
    );

    // 3. Invoke all 10 new platform tools (+ core fork_create) end-to-end
    // 3.1 fork_create
    let (_, fc_resp) = post_mcp(
        addr,
        Some(mcp_token),
        None,
        json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": {
                "name": "fork_create",
                "arguments": {
                    "fork_id": "mcp-fork-16",
                    "source_dir": "/golden",
                    "target_root": "/forks",
                    "backend": "apfs",
                    "mask_pii": true,
                    "mask_salt": "salt",
                    "virtual_time_offset_sec": 0,
                    "db_port": 15432,
                    "egress_stub_endpoint": null
                }
            }
        }),
    )
    .await;
    assert_eq!(fc_resp["result"]["isError"], false);

    // 3.2 status_snapshot
    let (_, snap_resp) = post_mcp(
        addr,
        Some(mcp_token),
        None,
        json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": { "name": "status_snapshot", "arguments": {} }
        }),
    )
    .await;
    assert_eq!(snap_resp["result"]["isError"], false);
    assert_eq!(
        snap_resp["result"]["structuredContent"]["project_name"],
        "checkout-platform"
    );
    assert_eq!(
        snap_resp["result"]["structuredContent"]["active_forks"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // 3.3 alarm_list
    let (_, al_resp) = post_mcp(
        addr,
        Some(mcp_token),
        None,
        json!({
            "jsonrpc": "2.0",
            "id": 12,
            "method": "tools/call",
            "params": { "name": "alarm_list", "arguments": { "active_only": true } }
        }),
    )
    .await;
    assert_eq!(al_resp["result"]["isError"], false);
    assert_eq!(
        al_resp["result"]["structuredContent"]["alarms"][0]["state"],
        "firing"
    );

    // 3.4 alarm_ack
    let (_, ack_resp) = post_mcp(
        addr,
        Some(mcp_token),
        None,
        json!({
            "jsonrpc": "2.0",
            "id": 13,
            "method": "tools/call",
            "params": {
                "name": "alarm_ack",
                "arguments": { "alarm_id": "alm-mcp-1", "actor": "oncall-bob" }
            }
        }),
    )
    .await;
    assert_eq!(ack_resp["result"]["isError"], false);
    assert_eq!(
        ack_resp["result"]["structuredContent"]["state"],
        "acknowledged"
    );
    assert_eq!(
        ack_resp["result"]["structuredContent"]["acknowledged_by"],
        "oncall-bob"
    );

    // 3.5 incident_list
    let (_, inc_resp) = post_mcp(
        addr,
        Some(mcp_token),
        None,
        json!({
            "jsonrpc": "2.0",
            "id": 14,
            "method": "tools/call",
            "params": { "name": "incident_list", "arguments": { "limit": 10 } }
        }),
    )
    .await;
    assert_eq!(inc_resp["result"]["isError"], false);
    assert_eq!(
        inc_resp["result"]["structuredContent"]["incidents"][0]["incident_id"],
        "inc-mcp-7"
    );

    // 3.6 changelog_list
    let (_, chg_resp) = post_mcp(
        addr,
        Some(mcp_token),
        None,
        json!({
            "jsonrpc": "2.0",
            "id": 15,
            "method": "tools/call",
            "params": { "name": "changelog_list", "arguments": { "limit": 10 } }
        }),
    )
    .await;
    assert_eq!(chg_resp["result"]["isError"], false);
    assert_eq!(
        chg_resp["result"]["structuredContent"]["entries"][0]["repo"],
        "acme/checkout"
    );

    // 3.7 pr_approve
    let (_, apr_resp) = post_mcp(
        addr,
        Some(mcp_token),
        None,
        json!({
            "jsonrpc": "2.0",
            "id": 16,
            "method": "tools/call",
            "params": {
                "name": "pr_approve",
                "arguments": {
                    "repo": "acme/checkout",
                    "pr_number": 99,
                    "commit_sha": "abc999",
                    "actor": "reviewer-carol",
                    "approved": true
                }
            }
        }),
    )
    .await;
    assert_eq!(apr_resp["result"]["isError"], false);
    assert_eq!(apr_resp["result"]["structuredContent"]["approved"], true);
    assert!(harness
        .state_store
        .get_pr_approval("acme/checkout", 99, "abc999")
        .unwrap()
        .is_some());

    // 3.8 stack_audit
    let (_, stk_resp) = post_mcp(
        addr,
        Some(mcp_token),
        None,
        json!({
            "jsonrpc": "2.0",
            "id": 17,
            "method": "tools/call",
            "params": { "name": "stack_audit", "arguments": {} }
        }),
    )
    .await;
    assert_eq!(stk_resp["result"]["isError"], false);
    assert_eq!(stk_resp["result"]["structuredContent"]["passed"], true);
    assert!(
        stk_resp["result"]["structuredContent"]["component_count"]
            .as_u64()
            .unwrap()
            >= 13
    );

    // 3.9 policy_eval
    let rules_json = json!([
        {
            "id": "no-deletes",
            "description": "Forbid resource deletions in prod",
            "expression": "iac.actions.delete == 0",
            "severity": "high"
        }
    ])
    .to_string();
    let input_json = json!({ "iac": { "actions": { "delete": 0 } } }).to_string();
    let (_, pol_resp) = post_mcp(
        addr,
        Some(mcp_token),
        None,
        json!({
            "jsonrpc": "2.0",
            "id": 18,
            "method": "tools/call",
            "params": {
                "name": "policy_eval",
                "arguments": {
                    "rules_json": rules_json,
                    "input_json": input_json
                }
            }
        }),
    )
    .await;
    assert_eq!(pol_resp["result"]["isError"], false);
    assert_eq!(pol_resp["result"]["structuredContent"]["passed"], true);

    // 3.10 drift_detect
    let inventory_json = json!([
        {
            "resource_type": "aws_s3_bucket",
            "resource_id": "acme-prod-artifacts",
            "suggested_name": "prod_artifacts",
            "attributes": { "bucket": "acme-prod-artifacts" }
        }
    ])
    .to_string();
    let (_, drf_resp) = post_mcp(
        addr,
        Some(mcp_token),
        None,
        json!({
            "jsonrpc": "2.0",
            "id": 19,
            "method": "tools/call",
            "params": {
                "name": "drift_detect",
                "arguments": {
                    "cloud": "aws",
                    "inventory_json": inventory_json,
                    "tfstate_json": null
                }
            }
        }),
    )
    .await;
    assert_eq!(drf_resp["result"]["isError"], false);
    let hcl = drf_resp["result"]["structuredContent"]["generated_import_hcl"]
        .as_str()
        .unwrap();
    assert!(hcl.contains("import {"));
    assert!(hcl.contains("aws_s3_bucket.prod_artifacts"));

    // 3.11 canary_eval (Promote & Rollback)
    let promote_window = json!({
        "service": "checkout-api",
        "step_weight_pct": 25,
        "sample_count": 500,
        "min_required_samples": 100,
        "baseline_error_rate": 0.001,
        "canary_error_rate": 0.0012,
        "max_error_rate_delta": 0.005,
        "baseline_p99_ms": 120.0,
        "canary_p99_ms": 125.0,
        "max_p99_ratio": 1.25
    })
    .to_string();
    let (_, can_promote) = post_mcp(
        addr,
        Some(mcp_token),
        None,
        json!({
            "jsonrpc": "2.0",
            "id": 20,
            "method": "tools/call",
            "params": {
                "name": "canary_eval",
                "arguments": { "window_json": promote_window }
            }
        }),
    )
    .await;
    assert_eq!(can_promote["result"]["isError"], false);
    assert_eq!(
        serde_json::from_value::<CanaryDecisionKind>(
            can_promote["result"]["structuredContent"]["decision"].clone()
        )
        .unwrap(),
        CanaryDecisionKind::Promote
    );

    let rollback_window = json!({
        "service": "checkout-api",
        "step_weight_pct": 25,
        "sample_count": 500,
        "min_required_samples": 100,
        "baseline_error_rate": 0.001,
        "canary_error_rate": 0.08,
        "max_error_rate_delta": 0.005,
        "baseline_p99_ms": 120.0,
        "canary_p99_ms": 480.0,
        "max_p99_ratio": 1.25
    })
    .to_string();
    let (_, can_rollback) = post_mcp(
        addr,
        Some(mcp_token),
        None,
        json!({
            "jsonrpc": "2.0",
            "id": 21,
            "method": "tools/call",
            "params": {
                "name": "canary_eval",
                "arguments": { "window_json": rollback_window }
            }
        }),
    )
    .await;
    assert_eq!(can_rollback["result"]["isError"], false);
    assert_eq!(
        serde_json::from_value::<CanaryDecisionKind>(
            can_rollback["result"]["structuredContent"]["decision"].clone()
        )
        .unwrap(),
        CanaryDecisionKind::Rollback
    );

    // 4. Verify tool audit observer captured all 12 tool invocations accurately
    let recorded = observed_calls.lock().unwrap().clone();
    assert_eq!(recorded.len(), 12);
    assert!(recorded
        .iter()
        .all(|ev| ev.succeeded && ev.error_message.is_none()));
    let recorded_names: Vec<&str> = recorded.iter().map(|ev| ev.tool_name.as_str()).collect();
    assert_eq!(
        recorded_names,
        vec![
            "fork_create",
            "status_snapshot",
            "alarm_list",
            "alarm_ack",
            "incident_list",
            "changelog_list",
            "pr_approve",
            "stack_audit",
            "policy_eval",
            "drift_detect",
            "canary_eval",
            "canary_eval",
        ]
    );

    handle.shutdown().await;
}
