//! Integration tests for Forgeway MCP Apps (`SEP-1865` / `@modelcontextprotocol/ext-apps`) support:
//! - `initialize` protocolVersion negotiation (`2024-11-05`..`2026-07-28`), `resources` capability,
//!   and `io.modelcontextprotocol/ui` extension advertisement.
//! - `resources/list` and `resources/read` serving air-gapped single-file `ui://forgeway/console.html`
//!   (`text/html;profile=mcp-app`, < 10 MiB, zero external CDN/https:// links).
//! - `_meta.ui.resourceUri` and Antigravity `aux_pane` / `global` entrypoints on `inspect_trace`
//!   without altering default 12-tool `VerificationOracle` count, plus opt-in `visibility: ["app"]`
//!   workbench tools when `.with_ui_app_tools(true)` (`forgeway mcp --ui-apps`) is enabled.

use std::io::Cursor;
use std::sync::Arc;

use fw_forge_mcp::{
    ForgewayPlatformExtensions, McpServer, PrApprovalRecord, MCP_APP_RESOURCE_MIME,
    MCP_APP_RESOURCE_URI, MCP_PROTOCOL_VERSION,
};
use fw_gate::SignedChangeLogEntry;
use fw_protocol::{
    ApprovalMode, DashboardSnapshot, ForgewayOperations, ForkHandle, ForkSpec, GateDecision,
    IacBlastRadiusReport, IncidentReport, ProofBundleInput, ProtocolError, RiskLevel,
    SignedAuditReceipt, StorageBackendKind, TestSourceInspection,
};
use fw_telemetry::ActiveAlarm;
use serde_json::{json, Value};

struct UiMcpTestHarness;

impl ForgewayOperations for UiMcpTestHarness {
    fn fork_create(&self, spec: ForkSpec) -> Result<ForkHandle, ProtocolError> {
        Ok(ForkHandle {
            fork_id: spec.fork_id,
            created_at_utc: "2026-12-23T01:00:00Z".to_string(),
            source_dir: spec.source_dir,
            fork_dir: spec.target_root,
            backend_used: StorageBackendKind::ApfsClone,
            duration_ms: 12,
            physical_delta_bytes: 0,
            logical_bytes: 4096,
            db_port: spec.db_port,
            virtual_time_offset_sec: 0,
            network_sealed: true,
            egress_stub_endpoint: None,
            masking: None,
        })
    }

    fn fork_list(&self) -> Result<Vec<ForkHandle>, ProtocolError> {
        Ok(Vec::new())
    }

    fn fork_destroy(&self, _fork_id: &str) -> Result<bool, ProtocolError> {
        Ok(true)
    }

    fn plan_score(&self, _plan_json: &str) -> Result<IacBlastRadiusReport, ProtocolError> {
        Ok(IacBlastRadiusReport {
            engine: "opentofu".to_string(),
            actions: Default::default(),
            destructive_resources: Vec::new(),
            iam_or_network_changes: Vec::new(),
            risk_floor: RiskLevel::Low,
            passed_policy: true,
        })
    }

    fn prove_evaluate(
        &self,
        _input: ProofBundleInput,
    ) -> Result<(GateDecision, SignedAuditReceipt, String), ProtocolError> {
        Err(ProtocolError::Operation("unused".to_string()))
    }

    fn receipt_verify(
        &self,
        _receipt: &SignedAuditReceipt,
        _public_key_hex: &str,
    ) -> Result<bool, ProtocolError> {
        Ok(true)
    }
}

impl ForgewayPlatformExtensions for UiMcpTestHarness {
    fn status_snapshot(&self) -> Result<DashboardSnapshot, ProtocolError> {
        Ok(DashboardSnapshot {
            project_name: "mcp-app-shop".to_string(),
            approval_mode: ApprovalMode::Ask,
            cloud: None,
            public_key_hex: "11".repeat(32),
            active_forks: Vec::new(),
            recent_runs: Vec::new(),
            recent_receipts: Vec::new(),
            recent_incidents: Vec::new(),
            queued_jobs: Vec::new(),
        })
    }

    fn alarm_list(&self, _active_only: bool) -> Result<Vec<ActiveAlarm>, ProtocolError> {
        Ok(Vec::new())
    }

    fn alarm_ack(&self, alarm_id: &str, _actor: &str) -> Result<ActiveAlarm, ProtocolError> {
        Err(ProtocolError::Operation(format!("unknown {alarm_id}")))
    }

    fn incident_list(&self, _limit: usize) -> Result<Vec<IncidentReport>, ProtocolError> {
        Ok(Vec::new())
    }

    fn changelog_list(&self, _limit: usize) -> Result<Vec<SignedChangeLogEntry>, ProtocolError> {
        Ok(Vec::new())
    }

    fn pr_approve(
        &self,
        repo: &str,
        pr_number: u64,
        commit_sha: &str,
        actor: &str,
        approved: bool,
    ) -> Result<PrApprovalRecord, ProtocolError> {
        Ok(PrApprovalRecord {
            repo: repo.to_string(),
            pr_number,
            commit_sha: commit_sha.to_string(),
            actor_handle: actor.to_string(),
            approved,
            source: "mcp".to_string(),
            recorded_at_utc: "2026-12-23T01:00:00Z".to_string(),
        })
    }

    fn ui_test_source(
        &self,
        test_id: &str,
        test_name: &str,
    ) -> Result<TestSourceInspection, ProtocolError> {
        Ok(TestSourceInspection {
            test_id: test_id.to_string(),
            test_name: test_name.to_string(),
            file_path: "tests/checkout_test.rs".to_string(),
            start_line: 24,
            language: "rust".to_string(),
            source_code: "assert_eq!(total, 100);".to_string(),
            cli_command: "cargo test checkout".to_string(),
        })
    }
}

fn eval_rpc<O: ForgewayOperations>(server: &McpServer<O>, req: Value) -> Value {
    let raw = server
        .handle_jsonrpc_str(&req.to_string())
        .expect("JSON-RPC response");
    serde_json::from_str(&raw).expect("valid JSON-RPC output")
}

#[test]
fn mcp_server_serves_air_gapped_mcp_app_resource_and_negotiates_host_versions() {
    let ops = Arc::new(UiMcpTestHarness);
    let ext: Arc<dyn ForgewayPlatformExtensions> = Arc::new(UiMcpTestHarness);
    let server = McpServer::new(ops).with_verification_oracle(ext);

    // 1. Version negotiation across Claude Desktop / Antigravity / Codex MCP client versions
    for requested in [
        "2025-03-26",
        "2025-06-18",
        "2025-11-25",
        MCP_PROTOCOL_VERSION,
    ] {
        let init_resp = eval_rpc(
            &server,
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": requested,
                    "capabilities": {},
                    "clientInfo": { "name": "host-test", "version": "1.0.0" }
                }
            }),
        );
        assert_eq!(init_resp["result"]["protocolVersion"], requested);
        assert_eq!(
            init_resp["result"]["capabilities"]["resources"]["listChanged"],
            false
        );
        assert_eq!(
            init_resp["result"]["capabilities"]["extensions"]["io.modelcontextprotocol/ui"]
                ["mimeTypes"][0],
            MCP_APP_RESOURCE_MIME
        );
    }

    // 2. `resources/list` exposes `ui://forgeway/console.html` with `text/html;profile=mcp-app`
    let list_resp = eval_rpc(
        &server,
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "resources/list",
            "params": {}
        }),
    );
    let resources = list_resp["result"]["resources"]
        .as_array()
        .expect("resources array");
    assert_eq!(resources.len(), 1);
    assert_eq!(resources[0]["uri"], MCP_APP_RESOURCE_URI);
    assert_eq!(resources[0]["mimeType"], MCP_APP_RESOURCE_MIME);

    // 3. `resources/read` returns single-file HTML under 10 MiB with zero external CDN/https:// URLs
    let read_resp = eval_rpc(
        &server,
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "resources/read",
            "params": { "uri": MCP_APP_RESOURCE_URI }
        }),
    );
    let content = &read_resp["result"]["contents"][0];
    assert_eq!(content["uri"], MCP_APP_RESOURCE_URI);
    assert_eq!(content["mimeType"], MCP_APP_RESOURCE_MIME);
    let html = content["text"].as_str().expect("HTML text");
    assert!(
        html.contains(r#"<meta name="forgeway-surface" content="mcp-app" />"#),
        "MCP App HTML must carry mcp-app surface marker"
    );
    assert!(
        html.len() > 20_000 && html.len() < 10 * 1024 * 1024,
        "unexpected MCP App HTML size: {} bytes",
        html.len()
    );
    assert!(
        !html.contains("https://"),
        "MCP App HTML must remain 100% air-gapped with zero external https:// URLs"
    );
    for (idx, _) in html.match_indices("http://") {
        let snippet = &html[idx..(idx + 28).min(html.len())];
        assert!(
            snippet.starts_with("http://www.w3.org/"),
            "unexpected non-W3C http:// URL in MCP App HTML: {snippet}"
        );
    }

    // Unknown URI returns -32602
    let bad_uri = eval_rpc(
        &server,
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "resources/read",
            "params": { "uri": "ui://forgeway/nonexistent.html" }
        }),
    );
    assert_eq!(bad_uri["error"]["code"], -32602);

    // 4. Default `VerificationOracle` stays strictly 12 tools while declaring `_meta.ui` & Antigravity entrypoints
    let tools_resp = eval_rpc(
        &server,
        json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/list",
            "params": {}
        }),
    );
    let tools = tools_resp["result"]["tools"].as_array().expect("tools");
    assert_eq!(tools.len(), 12);

    let inspect_tool = tools
        .iter()
        .find(|t| t["name"] == "inspect_trace")
        .expect("inspect_trace");
    assert_eq!(
        inspect_tool["_meta"]["ui"]["resourceUri"],
        MCP_APP_RESOURCE_URI
    );
    let entrypoints = inspect_tool["_meta"]["com.google.antigravity/ui"]["entrypoints"]
        .as_array()
        .expect("Antigravity entrypoints");
    assert_eq!(entrypoints.len(), 2);
    assert_eq!(entrypoints[0]["type"], "aux_pane");
    assert_eq!(entrypoints[0]["title"], "Forgeway");
    assert_eq!(entrypoints[1]["type"], "global");

    let compare_tool = tools
        .iter()
        .find(|t| t["name"] == "compare_branch")
        .expect("compare_branch");
    assert_eq!(
        compare_tool["_meta"]["ui"]["resourceUri"],
        MCP_APP_RESOURCE_URI
    );

    // Without `.with_ui_app_tools(true)`, app-only workbench tools fail closed
    let blocked_ui_call = eval_rpc(
        &server,
        json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "tools/call",
            "params": { "name": "ui_extended_snapshot", "arguments": {} }
        }),
    );
    assert_eq!(blocked_ui_call["error"]["code"], -32602);
}

#[test]
fn mcp_server_with_ui_app_tools_exposes_app_only_workbench_endpoints_over_stdio() {
    let ops = Arc::new(UiMcpTestHarness);
    let ext: Arc<dyn ForgewayPlatformExtensions> = Arc::new(UiMcpTestHarness);
    let server = McpServer::new(ops)
        .with_verification_oracle(ext)
        .with_ui_app_tools(true);

    let lines_in = [
        json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}).to_string(),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"ui_extended_snapshot","arguments":{}}}).to_string(),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"ui_test_source","arguments":{"test_id":"t1","test_name":"checkout"}}}).to_string(),
    ];
    let payload = format!("{}\n", lines_in.join("\n"));
    let mut out = Vec::new();
    server
        .serve_stdio(Cursor::new(payload.into_bytes()), &mut out)
        .expect("serve_stdio");

    let replies: Vec<Value> = String::from_utf8(out)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(replies.len(), 3);

    let tools = replies[0]["result"]["tools"].as_array().unwrap();
    // 12 model-visible oracle tools + 5 `visibility: ["app"]` UI workbench tools = 17
    assert_eq!(tools.len(), 17);
    let model_visible_count = tools
        .iter()
        .filter(|t| {
            t["_meta"]["ui"]["visibility"]
                .as_array()
                .map(|arr| arr.iter().any(|v| v == "model"))
                .unwrap_or(true)
        })
        .count();
    assert_eq!(
        model_visible_count, 12,
        "LLM-visible Verification Oracle catalog must remain strictly 12 tools"
    );

    assert_eq!(replies[1]["result"]["isError"], false);
    assert_eq!(
        replies[1]["result"]["structuredContent"]["snapshot"]["project_name"],
        "mcp-app-shop"
    );

    assert_eq!(replies[2]["result"]["isError"], false);
    assert_eq!(
        replies[2]["result"]["structuredContent"]["file_path"],
        "tests/checkout_test.rs"
    );
}
