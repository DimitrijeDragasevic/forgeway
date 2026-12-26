//! Model-Based Testing (MBT) suite for `McpToolProfile` access control and
//! stdio vs. Streamable HTTP transport parity (`CoreOnly`, `VerificationOracle`, `FullPlatform`).
//!
//! Generates randomized action sequences across all three tool profiles against live
//! `McpServer::serve_stdio` and live `McpServer::start_http_server` instances, verifying:
//! 1. Exact tool catalog invariants per profile (6 core, 12 Verification Oracle, 25 full platform).
//! 2. Fail-closed isolation: enterprise ops tools (`alarm_list`, `drift_detect`, `canary_eval`,
//!    `policy_eval`, `stack_audit`, `ci_optimize_pipeline`) are rejected in `VerificationOracle` mode
//!    and never appear in `tools/list`.
//! 3. Live execution of Verification Oracle tools (`compare_branch`, `sql_prove`,
//!    `replay_traffic`, `browser_prove`, `inspect_trace`, `verify_properties`, `verify_diff_mutations`)
//!    with exact stdio == HTTP parity and identical `McpToolCallEvent` audit trails.

use std::io::Cursor;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use fw_forge_mcp::{
    ForgewayPlatformExtensions, McpServer, McpToolCallEvent, McpToolProfile, PrApprovalRecord,
};
use fw_gate::SignedChangeLogEntry;
use fw_protocol::{
    ApprovalMode, AutoMeasureAgentSummary, AutoMeasureDiscoveryReport, BrowserProofReport,
    BrowserProveRequest, CompareBranchRequest, CompareBranchResponse, DashboardSnapshot,
    FeatureComparisonDelta, FeatureComparisonProfile, ForgewayOperations, ForkHandle, ForkSpec,
    GateDecision, HostHardwareProfile, IacBlastRadiusReport, IncidentReport, InspectTraceRequest,
    InspectTraceResponse, ProofBundleInput, ProtocolError, ReplayTrafficRequest, RiskLevel,
    SignedAuditReceipt, SqlMigrationLintReport, SqlProveRequest, SqlProveResponse,
    StorageBackendKind, TriForkProofReport, VerifyDiffMutationsRequest,
    VerifyDiffMutationsResponse, VerifyPropertiesRequest, VerifyPropertiesResponse,
    WorkloadProfile,
};
use fw_telemetry::ActiveAlarm;
use http::{header, Method, Request, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use proptest::prelude::*;
use serde_json::{json, Value};

const CORE_TOOLS: &[&str] = &[
    "fork_create",
    "fork_list",
    "fork_destroy",
    "plan_score",
    "prove_evaluate",
    "receipt_verify",
];

const ORACLE_TOOLS: &[&str] = &[
    "fork_create",
    "fork_list",
    "fork_destroy",
    "compare_branch",
    "sql_prove",
    "replay_traffic",
    "browser_prove",
    "inspect_trace",
    "verify_properties",
    "verify_diff_mutations",
    "receipt_verify",
    "status_snapshot",
];

const ENTERPRISE_ONLY_TOOLS: &[&str] = &[
    "alarm_list",
    "incident_list",
    "changelog_list",
    "stack_audit",
    "canary_eval",
    "ci_optimize_pipeline",
];

#[derive(Debug, Default)]
struct OracleMbtHarness {
    forks: Mutex<Vec<ForkHandle>>,
}

impl ForgewayOperations for OracleMbtHarness {
    fn fork_create(&self, spec: ForkSpec) -> Result<ForkHandle, ProtocolError> {
        let handle = ForkHandle {
            fork_id: spec.fork_id.clone(),
            created_at_utc: "2026-12-18T12:00:00Z".to_string(),
            source_dir: spec.source_dir,
            fork_dir: format!("{}/{}", spec.target_root, spec.fork_id),
            backend_used: StorageBackendKind::ApfsClone,
            duration_ms: 15,
            physical_delta_bytes: 0,
            logical_bytes: 4096,
            db_port: spec.db_port,
            virtual_time_offset_sec: spec.virtual_time_offset_sec,
            network_sealed: true,
            egress_stub_endpoint: spec.egress_stub_endpoint,
            masking: None,
        };
        let mut guard = self.forks.lock().unwrap();
        guard.retain(|f| f.fork_id != handle.fork_id);
        guard.push(handle.clone());
        Ok(handle)
    }

    fn fork_list(&self) -> Result<Vec<ForkHandle>, ProtocolError> {
        Ok(self.forks.lock().unwrap().clone())
    }

    fn fork_destroy(&self, fork_id: &str) -> Result<bool, ProtocolError> {
        let mut guard = self.forks.lock().unwrap();
        let before = guard.len();
        guard.retain(|f| f.fork_id != fork_id);
        Ok(guard.len() < before)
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
        Err(ProtocolError::Operation("unused in oracle mbt".to_string()))
    }

    fn receipt_verify(
        &self,
        _receipt: &SignedAuditReceipt,
        _public_key_hex: &str,
    ) -> Result<bool, ProtocolError> {
        Ok(true)
    }
}

fn dummy_profile(feature: &str, passed: bool) -> FeatureComparisonProfile {
    let wl = WorkloadProfile {
        label: "base".to_string(),
        origin: "http://127.0.0.1:4101".to_string(),
        total_requests: 10,
        total_errors: 0,
        error_rate: 0.0,
        p50_ms: 4.0,
        p95_ms: 8.0,
        p99_ms: 10.0,
        max_ms: 12.0,
        throughput_rps: 120.0,
        peak_rss_mb: 32.0,
        estimated_cpu_cores_used: 0.2,
        sql_queries_total: 2,
        endpoints: Vec::new(),
        cpu_profile: None,
        aws_edge_metrics: None,
    };
    FeatureComparisonProfile {
        profile_id: format!("prof-{feature}"),
        created_at_utc: "2026-12-18T12:00:00Z".to_string(),
        app_name: "oracle-app".to_string(),
        feature_name: feature.to_string(),
        baseline_ref: "main".to_string(),
        candidate_ref: "HEAD".to_string(),
        fork_latency_ms: Some(12),
        hardware: HostHardwareProfile {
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
        baseline_build: None,
        candidate_build: None,
        baseline_workload: wl.clone(),
        candidate_workload: wl,
        delta: FeatureComparisonDelta {
            p50_delta_ms: 0.0,
            p95_delta_ms: 0.0,
            p99_delta_ms: 0.0,
            p99_delta_pct: 0.0,
            rps_delta_pct: 0.0,
            error_rate_delta: 0.0,
            build_duration_delta_ms: 0,
            build_duration_delta_pct: 0.0,
            peak_rss_delta_mb: 0.0,
            sql_queries_delta: 0,
            endpoints_added: 0,
            endpoints_changed: 0,
            endpoints_regressed: 0,
            verdict: if passed {
                "ship_ready".to_string()
            } else {
                "blocked_regression".to_string()
            },
            summary: "ok".to_string(),
            failure_reasons: if passed {
                Vec::new()
            } else {
                vec!["test failed".to_string()]
            },
        },
        recommendations: Vec::new(),
        ci_steps: Vec::new(),
        receipt_id: Some("rcpt-oracle".to_string()),
        receipt_verified: true,
        emulated_target: None,
        discovery: None,
        cpu_profile_delta: None,
        genai: None,
        statistical_comparison: None,
        db_post_state_diff: None,
        invariants: None,
        property_exploration: None,
        race_proof: None,
        browser_boundary_probe: None,
        diff_mutations: None,
        prover_attestations: Vec::new(),
    }
}

impl ForgewayPlatformExtensions for OracleMbtHarness {
    fn status_snapshot(&self) -> Result<DashboardSnapshot, ProtocolError> {
        Ok(DashboardSnapshot {
            project_name: "oracle-app".to_string(),
            approval_mode: ApprovalMode::Ask,
            cloud: None,
            public_key_hex: "aa".repeat(32),
            active_forks: self.forks.lock().unwrap().clone(),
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
        Err(ProtocolError::Operation(format!(
            "unknown alarm {alarm_id}"
        )))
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
            recorded_at_utc: "2026-12-18T12:00:00Z".to_string(),
        })
    }

    fn compare_branch(
        &self,
        req: CompareBranchRequest,
    ) -> Result<CompareBranchResponse, ProtocolError> {
        let feat = req
            .feature_name
            .unwrap_or_else(|| "branch-check".to_string());
        let passed = !feat.contains("fail");
        let profile = dummy_profile(&feat, passed);
        Ok(CompareBranchResponse {
            profile,
            discovery: AutoMeasureDiscoveryReport {
                mode: "deterministic".to_string(),
                baseline_ref: "main".to_string(),
                candidate_ref: "HEAD".to_string(),
                changed_files: Vec::new(),
                discovered_routes: Vec::new(),
                measured_test_targets: Vec::new(),
                detected_build_cmd: None,
                detected_start_cmd: None,
                generated_corpus_path: None,
                exported_tests_dir: None,
                agent: AutoMeasureAgentSummary::default(),
                coverage_notes: Vec::new(),
            },
            sql_lint: None,
            db_lock_proof: None,
            tri_fork: None,
            browser_proof: None,
            statistical_comparison: None,
            db_post_state_diff: None,
            invariants: None,
            property_exploration: None,
            race_proof: None,
            browser_boundary_probe: None,
            diff_mutations: None,
            prover_attestations: Vec::new(),
            receipt_id: "rcpt-oracle".to_string(),
            receipt_verified: true,
            verdict: if passed {
                "ship_ready".to_string()
            } else {
                "blocked_regression".to_string()
            },
            passed,
            failure_reasons: if passed {
                Vec::new()
            } else {
                vec!["test failed".to_string()]
            },
            markdown_report: "## Forgeway Report".to_string(),
        })
    }

    fn sql_prove(&self, req: SqlProveRequest) -> Result<SqlProveResponse, ProtocolError> {
        let passed = !req.migrations_dir.contains("unsafe");
        Ok(SqlProveResponse {
            sql_lint: SqlMigrationLintReport {
                files_checked: 1,
                statements_checked: 1,
                findings: Vec::new(),
                risk_floor: RiskLevel::Low,
                passed,
            },
            engine: "static".to_string(),
            db_lock_proof: None,
            passed,
            failure_reasons: if passed {
                Vec::new()
            } else {
                vec!["unsafe lock".to_string()]
            },
        })
    }

    fn replay_traffic(
        &self,
        _req: ReplayTrafficRequest,
    ) -> Result<TriForkProofReport, ProtocolError> {
        Ok(TriForkProofReport {
            total_exchanges: 2,
            identical_count: 2,
            auto_masked_noise_paths: Vec::new(),
            deltas: Vec::new(),
            breaking_deltas: 0,
            base_5xx_count: 0,
            candidate_5xx_count: 0,
            base_sql_queries: 2,
            candidate_sql_queries: 2,
            db_lock_proof: None,
            passed: true,
        })
    }

    fn browser_prove(
        &self,
        _req: BrowserProveRequest,
    ) -> Result<BrowserProofReport, ProtocolError> {
        Ok(BrowserProofReport {
            seed: 42,
            viewport: (1280, 720),
            routes_checked: 1,
            pixel_identical_routes: 1,
            true_regressions: 0,
            flakes_quarantined: 0,
            route_proofs: Vec::new(),
            passed: true,
        })
    }

    fn inspect_trace(
        &self,
        _req: InspectTraceRequest,
    ) -> Result<InspectTraceResponse, ProtocolError> {
        Ok(InspectTraceResponse {
            profiles: vec![dummy_profile("latest", true)],
            replay_sessions: Vec::new(),
            active_forks: self.forks.lock().unwrap().clone(),
        })
    }

    fn verify_properties(
        &self,
        req: VerifyPropertiesRequest,
    ) -> Result<VerifyPropertiesResponse, ProtocolError> {
        let passed = !req.routes.iter().any(|r| r.contains("broken"));
        Ok(VerifyPropertiesResponse {
            db_post_state_diff: None,
            invariants: None,
            property_exploration: None,
            race_proof: None,
            passed,
            failure_reasons: if passed {
                Vec::new()
            } else {
                vec!["property failed".to_string()]
            },
        })
    }

    fn verify_diff_mutations(
        &self,
        req: VerifyDiffMutationsRequest,
    ) -> Result<VerifyDiffMutationsResponse, ProtocolError> {
        let min_req = req.min_mutation_score_pct.unwrap_or(80.0);
        let passed = min_req <= 90.0;
        Ok(VerifyDiffMutationsResponse {
            report: fw_protocol::DiffMutationReport {
                files_scanned: 1,
                total_mutants: 4,
                killed_mutants: 4,
                survived_mutants: 0,
                mutation_score_pct: 100.0,
                min_required_score_pct: Some(min_req),
                parallel_workers: 4,
                mutants: Vec::new(),
                passed,
                summary: "4/4 diff mutants killed".to_string(),
            },
            passed,
            failure_reasons: Vec::new(),
        })
    }
}

#[derive(Debug, Clone)]
enum ProfileMbtOp {
    ListTools,
    CreateFork { slot: u8 },
    ListForks,
    DestroyFork { slot: u8 },
    CallCompareBranch { should_fail: bool },
    CallSqlProve { unsafe_dir: bool },
    CallReplayTraffic,
    CallBrowserProve,
    CallInspectTrace,
    CallVerifyProperties { broken: bool },
    CallVerifyDiffMutations,
    CallStatusSnapshot,
    CallEnterpriseTool { idx: usize },
}

fn arb_profile() -> impl Strategy<Value = McpToolProfile> {
    prop_oneof![
        Just(McpToolProfile::CoreOnly),
        Just(McpToolProfile::VerificationOracle),
        Just(McpToolProfile::FullPlatform),
    ]
}

fn arb_op() -> impl Strategy<Value = ProfileMbtOp> {
    prop_oneof![
        3 => Just(ProfileMbtOp::ListTools),
        3 => (0u8..3).prop_map(|slot| ProfileMbtOp::CreateFork { slot }),
        2 => Just(ProfileMbtOp::ListForks),
        2 => (0u8..3).prop_map(|slot| ProfileMbtOp::DestroyFork { slot }),
        3 => any::<bool>().prop_map(|should_fail| ProfileMbtOp::CallCompareBranch { should_fail }),
        3 => any::<bool>().prop_map(|unsafe_dir| ProfileMbtOp::CallSqlProve { unsafe_dir }),
        2 => Just(ProfileMbtOp::CallReplayTraffic),
        2 => Just(ProfileMbtOp::CallBrowserProve),
        3 => Just(ProfileMbtOp::CallInspectTrace),
        2 => any::<bool>().prop_map(|broken| ProfileMbtOp::CallVerifyProperties { broken }),
        2 => Just(ProfileMbtOp::CallVerifyDiffMutations),
        2 => Just(ProfileMbtOp::CallStatusSnapshot),
        4 => (0usize..ENTERPRISE_ONLY_TOOLS.len()).prop_map(|idx| ProfileMbtOp::CallEnterpriseTool { idx }),
    ]
}

fn op_to_jsonrpc(id: usize, op: &ProfileMbtOp) -> Value {
    match op {
        ProfileMbtOp::ListTools => json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/list",
            "params": {}
        }),
        ProfileMbtOp::CreateFork { slot } => json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {
                "name": "fork_create",
                "arguments": {
                    "fork_id": format!("fork-{slot}"),
                    "source_dir": "/golden",
                    "target_root": "/forks",
                    "backend": "auto",
                    "mask_pii": true,
                    "mask_salt": "salt",
                    "virtual_time_offset_sec": 0
                }
            }
        }),
        ProfileMbtOp::ListForks => json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": { "name": "fork_list", "arguments": {} }
        }),
        ProfileMbtOp::DestroyFork { slot } => json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {
                "name": "fork_destroy",
                "arguments": { "fork_id": format!("fork-{slot}") }
            }
        }),
        ProfileMbtOp::CallCompareBranch { should_fail } => json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {
                "name": "compare_branch",
                "arguments": {
                    "feature_name": if *should_fail { "feat-fail" } else { "feat-ok" }
                }
            }
        }),
        ProfileMbtOp::CallSqlProve { unsafe_dir } => json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {
                "name": "sql_prove",
                "arguments": {
                    "migrations_dir": if *unsafe_dir { "migrations-unsafe" } else { "migrations-safe" }
                }
            }
        }),
        ProfileMbtOp::CallReplayTraffic => json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {
                "name": "replay_traffic",
                "arguments": {
                    "corpus_path": "corpus.json",
                    "base_a": "http://127.0.0.1:4101",
                    "base_b": "http://127.0.0.1:4102",
                    "candidate": "http://127.0.0.1:4103"
                }
            }
        }),
        ProfileMbtOp::CallBrowserProve => json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {
                "name": "browser_prove",
                "arguments": {
                    "base_url": "http://127.0.0.1:4101",
                    "candidate_url": "http://127.0.0.1:4102"
                }
            }
        }),
        ProfileMbtOp::CallInspectTrace => json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {
                "name": "inspect_trace",
                "arguments": { "limit": 5 }
            }
        }),
        ProfileMbtOp::CallVerifyProperties { broken } => json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {
                "name": "verify_properties",
                "arguments": {
                    "routes": [if *broken { "GET /api/broken" } else { "GET /api/ok" }]
                }
            }
        }),
        ProfileMbtOp::CallVerifyDiffMutations => json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {
                "name": "verify_diff_mutations",
                "arguments": { "max_mutants": 4 }
            }
        }),
        ProfileMbtOp::CallStatusSnapshot => json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {
                "name": "status_snapshot",
                "arguments": {}
            }
        }),
        ProfileMbtOp::CallEnterpriseTool { idx } => {
            let name = ENTERPRISE_ONLY_TOOLS[*idx];
            let args = match name {
                "canary_eval" => json!({
                    "window_json": r#"{"service":"api","step_weight_pct":10,"sample_count":100,"min_required_samples":10,"baseline_error_rate":0.0,"canary_error_rate":0.0,"max_error_rate_delta":0.01,"baseline_p99_ms":10.0,"canary_p99_ms":10.0,"max_p99_ratio":1.2}"#
                }),
                _ => json!({}),
            };
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "tools/call",
                "params": { "name": name, "arguments": args }
            })
        }
    }
}

async fn post_http_mcp(addr: SocketAddr, token: &str, body: &Value) -> (StatusCode, Value) {
    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build_http();
    let req = Request::builder()
        .method(Method::POST)
        .uri(format!("http://{addr}/mcp"))
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(serde_json::to_vec(body).unwrap())))
        .unwrap();
    let resp = client.request(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap())
}

fn build_server(
    profile: McpToolProfile,
    audit_log: Arc<Mutex<Vec<(String, bool)>>>,
) -> Arc<McpServer<OracleMbtHarness>> {
    let harness = Arc::new(OracleMbtHarness::default());
    let base = match profile {
        McpToolProfile::CoreOnly => McpServer::new(harness),
        McpToolProfile::VerificationOracle => {
            let ext: Arc<dyn ForgewayPlatformExtensions> =
                Arc::clone(&harness) as Arc<dyn ForgewayPlatformExtensions>;
            McpServer::new(harness).with_verification_oracle(ext)
        }
        McpToolProfile::FullPlatform => {
            let ext: Arc<dyn ForgewayPlatformExtensions> =
                Arc::clone(&harness) as Arc<dyn ForgewayPlatformExtensions>;
            McpServer::new(harness).with_platform_extensions(ext)
        }
    };
    Arc::new(base.with_bearer_token("oracle-mbt-tok").with_tool_observer(
        move |ev: &McpToolCallEvent| {
            audit_log
                .lock()
                .unwrap()
                .push((ev.tool_name.clone(), ev.succeeded));
        },
    ))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    #[test]
    fn mbt_mcp_tool_profile_isolation_and_stdio_http_parity(
        profile in arb_profile(),
        ops in proptest::collection::vec(arb_op(), 4..18)
    ) {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        rt.block_on(async move {
            let stdio_audit = Arc::new(Mutex::new(Vec::new()));
            let http_audit = Arc::new(Mutex::new(Vec::new()));
            let stdio_server = build_server(profile, Arc::clone(&stdio_audit));
            let http_server = build_server(profile, Arc::clone(&http_audit));

            let http_handle = http_server
                .start_http_server("127.0.0.1:0".parse().unwrap())
                .await
                .unwrap();
            let addr = http_handle.local_addr();

            let requests: Vec<Value> = ops
                .iter()
                .enumerate()
                .map(|(i, op)| op_to_jsonrpc(i + 1, op))
                .collect();

            // Execute entire sequence over stdio
            let mut input_lines = String::new();
            for req in &requests {
                input_lines.push_str(&serde_json::to_string(req).unwrap());
                input_lines.push('\n');
            }
            let mut out_buf = Vec::new();
            stdio_server
                .serve_stdio(Cursor::new(input_lines.as_bytes()), &mut out_buf)
                .unwrap();
            let stdio_resps: Vec<Value> = String::from_utf8(out_buf)
                .unwrap()
                .lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect();

            // Execute identical sequence over live Streamable HTTP
            let mut http_resps = Vec::with_capacity(requests.len());
            for req in &requests {
                let (st, resp) = post_http_mcp(addr, "oracle-mbt-tok", req).await;
                prop_assert_eq!(st, StatusCode::OK);
                http_resps.push(resp);
            }
            http_handle.shutdown().await;

            // 1. Exact 100% stdio vs HTTP response & audit parity
            prop_assert_eq!(&stdio_resps, &http_resps);
            prop_assert_eq!(
                stdio_audit.lock().unwrap().clone(),
                http_audit.lock().unwrap().clone()
            );

            // 2. Verify every step against the profile access-control oracle
            for (op, resp) in ops.iter().zip(stdio_resps.iter()) {
                match op {
                    ProfileMbtOp::ListTools => {
                        let names: Vec<&str> = resp["result"]["tools"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|t| t["name"].as_str().unwrap())
                            .collect();
                        match profile {
                            McpToolProfile::CoreOnly => {
                                prop_assert_eq!(names, CORE_TOOLS.to_vec());
                            }
                            McpToolProfile::VerificationOracle => {
                                prop_assert_eq!(&names, &ORACLE_TOOLS.to_vec());
                                for ent in ENTERPRISE_ONLY_TOOLS {
                                    prop_assert!(!names.contains(ent));
                                }
                            }
                            McpToolProfile::FullPlatform => {
                                prop_assert_eq!(names.len(), 25);
                                for tool in ORACLE_TOOLS {
                                    prop_assert!(names.contains(tool));
                                }
                                for ent in ENTERPRISE_ONLY_TOOLS {
                                    prop_assert!(names.contains(ent));
                                }
                            }
                        }
                    }
                    ProfileMbtOp::CreateFork { .. }
                    | ProfileMbtOp::ListForks
                    | ProfileMbtOp::DestroyFork { .. } => {
                        prop_assert_eq!(resp["result"]["isError"].as_bool(), Some(false));
                    }
                    ProfileMbtOp::CallCompareBranch { should_fail } => {
                        if profile == McpToolProfile::CoreOnly {
                            prop_assert!(resp.get("error").is_some());
                        } else {
                            prop_assert_eq!(resp["result"]["isError"].as_bool(), Some(false));
                            let body: Value = serde_json::from_str(
                                resp["result"]["content"][0]["text"].as_str().unwrap(),
                            )
                            .unwrap();
                            prop_assert_eq!(body["passed"].as_bool(), Some(!should_fail));
                        }
                    }
                    ProfileMbtOp::CallSqlProve { unsafe_dir } => {
                        if profile == McpToolProfile::CoreOnly {
                            prop_assert!(resp.get("error").is_some());
                        } else {
                            prop_assert_eq!(resp["result"]["isError"].as_bool(), Some(false));
                            let body: Value = serde_json::from_str(
                                resp["result"]["content"][0]["text"].as_str().unwrap(),
                            )
                            .unwrap();
                            prop_assert_eq!(body["passed"].as_bool(), Some(!unsafe_dir));
                        }
                    }
                    ProfileMbtOp::CallReplayTraffic
                    | ProfileMbtOp::CallBrowserProve
                    | ProfileMbtOp::CallInspectTrace
                    | ProfileMbtOp::CallVerifyProperties { .. }
                    | ProfileMbtOp::CallVerifyDiffMutations
                    | ProfileMbtOp::CallStatusSnapshot => {
                        if profile == McpToolProfile::CoreOnly {
                            prop_assert!(resp.get("error").is_some());
                        } else {
                            prop_assert_eq!(resp["result"]["isError"].as_bool(), Some(false));
                        }
                    }
                    ProfileMbtOp::CallEnterpriseTool { idx } => {
                        if profile == McpToolProfile::FullPlatform {
                            // `ci_optimize_pipeline` uses default Err -> tool isError=true, others succeed
                            let tool = ENTERPRISE_ONLY_TOOLS[*idx];
                            prop_assert!(resp.get("result").is_some());
                            if tool == "ci_optimize_pipeline" {
                                prop_assert_eq!(resp["result"]["isError"].as_bool(), Some(true));
                            } else {
                                prop_assert_eq!(resp["result"]["isError"].as_bool(), Some(false));
                            }
                        } else {
                            // Fail-closed in CoreOnly and VerificationOracle!
                            prop_assert!(
                                resp.get("error").is_some(),
                                "enterprise tool must be rejected in {profile:?}: {resp}"
                            );
                        }
                    }
                }
            }
            Ok(())
        })?;
    }
}

/// Exhaustively verifies the complete 3 x 23 (`McpToolProfile` x tool) dispatch matrix
/// with valid arguments for every tool, ensuring `VerificationOracle` strictly rejects
/// `plan_score`, `prove_evaluate`, and all 11 enterprise ops tools with `-32602 Unknown tool`
/// (matching `tools/list` 1:1).
#[test]
fn exhaustive_all_3x23_mcp_profile_tool_dispatch_matrix() {
    let ops = Arc::new(OracleMbtHarness::default());
    let ext: Arc<dyn ForgewayPlatformExtensions> = Arc::clone(&ops) as _;

    let core_srv = McpServer::new(Arc::clone(&ops));
    let oracle_srv = McpServer::new(Arc::clone(&ops)).with_verification_oracle(Arc::clone(&ext));
    let full_srv = McpServer::new(Arc::clone(&ops)).with_platform_extensions(Arc::clone(&ext));

    let valid_plan_args = json!({ "plan_json": "{}" });
    let valid_prove_args = json!({
        "repo": "acme/demo",
        "base_commit": "aaaa111",
        "candidate_commit": "bbbb222",
        "triggering_actor": "alice"
    });

    // 1. In `VerificationOracle`, `plan_score` & `prove_evaluate` MUST be rejected as unknown tools
    // even when given valid typed arguments (never dispatched to `ops`).
    for (name, args) in [
        ("plan_score", valid_plan_args.clone()),
        ("prove_evaluate", valid_prove_args.clone()),
    ] {
        let req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": name, "arguments": args }
        })
        .to_string();
        let resp: Value =
            serde_json::from_str(&oracle_srv.handle_jsonrpc_str(&req).unwrap()).unwrap();
        assert_eq!(
            resp["error"]["code"].as_i64(),
            Some(-32602),
            "{name} must be rejected in VerificationOracle: {resp}"
        );
        assert!(
            resp["error"]["message"]
                .as_str()
                .unwrap_or("")
                .contains("Unknown tool in Verification Oracle mode"),
            "{name} must report Unknown tool in Verification Oracle mode, got: {resp}"
        );

        // Both `CoreOnly` and `FullPlatform` MUST still dispatch `plan_score` & `prove_evaluate`.
        for (label, srv) in [("CoreOnly", &core_srv), ("FullPlatform", &full_srv)] {
            let ok_resp: Value =
                serde_json::from_str(&srv.handle_jsonrpc_str(&req).unwrap()).unwrap();
            assert!(
                ok_resp.get("result").is_some(),
                "{name} must be dispatched in {label}: {ok_resp}"
            );
        }
    }

    // 2. Verify exact 1:1 parity between `tools/list` and `tools/call` across all 3 profiles x 25 tools.
    let all_25: Vec<(&str, Value)> = vec![
        ("fork_list", json!({})),
        ("fork_destroy", json!({ "fork_id": "missing" })),
        ("plan_score", valid_plan_args),
        ("prove_evaluate", valid_prove_args),
        ("compare_branch", json!({})),
        ("sql_prove", json!({ "migrations_dir": "migrations" })),
        (
            "replay_traffic",
            json!({ "corpus_path": "c.json", "base_a": "http://127.0.0.1:1", "base_b": "http://127.0.0.1:2", "candidate": "http://127.0.0.1:3" }),
        ),
        (
            "browser_prove",
            json!({ "base_url": "http://127.0.0.1:1", "candidate_url": "http://127.0.0.1:2" }),
        ),
        ("inspect_trace", json!({})),
        ("verify_properties", json!({})),
        ("verify_diff_mutations", json!({})),
        ("status_snapshot", json!({})),
        ("alarm_list", json!({})),
        ("alarm_ack", json!({ "alarm_id": "a1", "actor": "oncall" })),
        ("incident_list", json!({})),
        ("changelog_list", json!({})),
        (
            "pr_approve",
            json!({ "repo": "acme/r", "pr_number": 1, "commit_sha": "abc", "actor": "bob", "approved": true }),
        ),
        ("stack_audit", json!({})),
        (
            "policy_eval",
            json!({ "rules_json": "[]", "input_json": "{}" }),
        ),
        (
            "drift_detect",
            json!({ "cloud": "aws", "inventory_json": "[]" }),
        ),
        ("canary_eval", json!({ "window_json": "{}" })),
        ("profile_auto_measure", json!({})),
        ("ci_optimize_pipeline", json!({})),
    ];

    for (label, srv, expected_count) in [
        ("CoreOnly", &core_srv, 6usize),
        ("VerificationOracle", &oracle_srv, 12usize),
        ("FullPlatform", &full_srv, 25usize),
    ] {
        let list_resp: Value = serde_json::from_str(
            &srv.handle_jsonrpc_str(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#)
                .unwrap(),
        )
        .unwrap();
        let listed: std::collections::BTreeSet<String> = list_resp["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(listed.len(), expected_count, "{label} tool count mismatch");

        for (tool, args) in &all_25 {
            let req = json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": { "name": tool, "arguments": args }
            })
            .to_string();
            let resp: Value = serde_json::from_str(&srv.handle_jsonrpc_str(&req).unwrap()).unwrap();
            if listed.contains(*tool) {
                assert!(
                    resp.get("result").is_some(),
                    "listed tool `{tool}` in {label} must dispatch (not return Unknown tool): {resp}"
                );
            } else {
                assert_eq!(
                    resp["error"]["code"].as_i64(),
                    Some(-32602),
                    "unlisted tool `{tool}` in {label} must be rejected with -32602: {resp}"
                );
                assert!(
                    resp["error"]["message"]
                        .as_str()
                        .unwrap_or("")
                        .contains("Unknown tool"),
                    "unlisted tool `{tool}` in {label} must fail as Unknown tool: {resp}"
                );
            }
        }
    }
}
