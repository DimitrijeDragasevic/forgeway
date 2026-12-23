//! Mathematical, Property-Based (`proptest`), Differential (`stdio == Streamable HTTP`),
//! Quotient-Matrix, Bundle-Sync, and Coalgebraic Model-Based Testing (MBT) suite for
//! Makefast MCP Apps (`SEP-1865` / `ui://makefast/console.html` / `--ui-apps`).
//!
//! Proves 4 core theorems:
//! 1. **Exact 12-Cell Quotient Dispatch Matrix** (`3 McpToolProfile × 2 ui_app_tools × 2 Transports`
//!    across all `30` registered tools + unknown probes = `372` dispatch cells):
//!    - Exact total catalog sizes `(6, 6, 12, 17, 25, 30)` and invariance of LLM model-visible
//!      tool counts `(6, 12, 25)` regardless of `--ui-apps`.
//!    - Exact bijection `t ∈ tools/list(P, U) ⟺ tools/call(P, U, t) != -32602("Unknown tool")`.
//!    - Exact `_meta.ui` (`resourceUri`, `visibility: ["model", "app"]` vs `["app"]`) and
//!      Antigravity `aux_pane` / `global` entrypoint partition.
//! 2. **Algebraic Protocol Version Negotiation (`proptest`)**:
//!    - Supported host versions `["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25", "2026-07-28"]`
//!      are projected identically; arbitrary unknown/malformed/missing `protocolVersion` or
//!      `params` project onto `MCP_PROTOCOL_VERSION` (`"2026-07-28"`), with `stdio == HTTP`.
//! 3. **`resources/list` & `resources/read` Determinism, Air-Gap, URI Fuzzing (`proptest`), & Bundle Parity**:
//!    - Arbitrary non-matching/traversal/malformed URIs always fail closed with `-32602`.
//!    - `ui/dist-mcp/mcp-app.html` embeds the exact current `ui/dist/assets/*.css` and `*.js`
//!      bundles with `<meta name="makefast-surface" content="mcp-app" />` and zero external URLs.
//! 4. **Coalgebraic Stateful MBT & `serve_stdio == POST /mcp` Differential Parity (`proptest`)**:
//!    - Randomized sequences of MCP Apps lifecycle, resource, tool, and mixed JSON-RPC batch
//!      operations execute identically across `serve_stdio` and live `start_http_server`,
//!      converging to a pure reference state oracle with identical `McpToolCallEvent` audit logs
//!      and fail-closed non-vacuity assertions.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Cursor;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use http::{header, Method, Request, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use mf_forge_mcp::{
    MakefastPlatformExtensions, McpServer, McpToolCallEvent, McpToolProfile, PrApprovalRecord,
    MCP_APP_RESOURCE_MIME, MCP_APP_RESOURCE_URI, MCP_PROTOCOL_VERSION,
};
use mf_gate::{sign_receipt, ReceiptSigner, SignedChangeLogEntry};
use mf_protocol::{
    ApprovalMode, AutoMeasureAgentSummary, AutoMeasureDiscoveryReport, AutoMeasureRequest,
    AutoMeasureResponse, BrowserProofReport, BrowserProveRequest, CiOptimizationReport,
    CiOptimizationRequest, CompareBranchRequest, CompareBranchResponse, DashboardSnapshot,
    ExportProfileTestsRequest, ExportProfileTestsResponse, FeatureComparisonDelta,
    FeatureComparisonProfile, ForkHandle, ForkSpec, GateAction, GateDecision, HostHardwareProfile,
    IacBlastRadiusReport, IncidentReport, InspectTraceRequest, InspectTraceResponse,
    MakefastOperations, ProofBundleInput, ProtocolError, ReplayTrafficRequest, RiskLevel,
    SignedAuditReceipt, SqlMigrationLintReport, SqlProveRequest, SqlProveResponse,
    StorageBackendKind, TestReplayAssertion, TestReplayRequest, TestReplayResult,
    TestSourceInspection, TriForkProofReport, VerifyDiffMutationsRequest,
    VerifyDiffMutationsResponse, VerifyPropertiesRequest, VerifyPropertiesResponse,
    WorkloadProfile,
};
use mf_telemetry::ActiveAlarm;
use proptest::prelude::*;
use serde_json::{json, Value};

const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &[
    "2024-11-05",
    "2025-03-26",
    "2025-06-18",
    "2025-11-25",
    MCP_PROTOCOL_VERSION,
];

const CORE_6_TOOLS: &[&str] = &[
    "fork_create",
    "fork_list",
    "fork_destroy",
    "plan_score",
    "prove_evaluate",
    "receipt_verify",
];

const ORACLE_12_TOOLS: &[&str] = &[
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

const UI_APP_5_TOOLS: &[&str] = &[
    "ui_extended_snapshot",
    "ui_test_source",
    "ui_replay_test",
    "ui_auto_measure",
    "ui_export_tests",
];

const ALL_30_TOOLS: &[&str] = &[
    // Core (6)
    "fork_create",
    "fork_list",
    "fork_destroy",
    "plan_score",
    "prove_evaluate",
    "receipt_verify",
    // Platform Extensions (12)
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
    // Verification Oracle Extras (7)
    "compare_branch",
    "sql_prove",
    "replay_traffic",
    "browser_prove",
    "inspect_trace",
    "verify_properties",
    "verify_diff_mutations",
    // App-only Workbench Tools (5)
    "ui_extended_snapshot",
    "ui_test_source",
    "ui_replay_test",
    "ui_auto_measure",
    "ui_export_tests",
];

#[derive(Default)]
struct MathMcpHarness {
    forks: Mutex<BTreeMap<String, ForkHandle>>,
    profiles: Mutex<Vec<FeatureComparisonProfile>>,
}

static SHARED_DETERMINISTIC_RECEIPT: std::sync::OnceLock<SignedAuditReceipt> =
    std::sync::OnceLock::new();

impl MathMcpHarness {
    fn sample_profile(feature: &str) -> FeatureComparisonProfile {
        let wl = WorkloadProfile {
            label: "base".to_string(),
            origin: "http://127.0.0.1:4100".to_string(),
            total_requests: 16,
            total_errors: 0,
            error_rate: 0.0,
            p50_ms: 4.0,
            p95_ms: 8.0,
            p99_ms: 10.0,
            max_ms: 12.0,
            throughput_rps: 200.0,
            peak_rss_mb: 36.0,
            estimated_cpu_cores_used: 0.2,
            sql_queries_total: 2,
            endpoints: Vec::new(),
            cpu_profile: None,
            aws_edge_metrics: None,
        };
        FeatureComparisonProfile {
            profile_id: format!("prof-{feature}"),
            created_at_utc: "2026-12-23T02:00:00Z".to_string(),
            app_name: "math-mcp-shop".to_string(),
            feature_name: feature.to_string(),
            baseline_ref: "main".to_string(),
            candidate_ref: "HEAD".to_string(),
            fork_latency_ms: Some(11),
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
                disk_free_gib: 256.0,
                load_avg_1m: 0.4,
                load_avg_5m: 0.4,
                load_avg_15m: 0.4,
                compute_power_index: 2.4,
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
                verdict: "ship_ready".to_string(),
                summary: "Clean".to_string(),
                failure_reasons: Vec::new(),
            },
            recommendations: Vec::new(),
            ci_steps: Vec::new(),
            receipt_id: Some("rcpt-math".to_string()),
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
}

impl MakefastOperations for MathMcpHarness {
    fn fork_create(&self, spec: ForkSpec) -> Result<ForkHandle, ProtocolError> {
        let handle = ForkHandle {
            fork_id: spec.fork_id.clone(),
            created_at_utc: "2026-12-23T02:00:00Z".to_string(),
            source_dir: spec.source_dir,
            fork_dir: format!("{}/{}", spec.target_root, spec.fork_id),
            backend_used: StorageBackendKind::ApfsClone,
            duration_ms: 10,
            physical_delta_bytes: 0,
            logical_bytes: 4096,
            db_port: spec.db_port,
            virtual_time_offset_sec: spec.virtual_time_offset_sec,
            network_sealed: true,
            egress_stub_endpoint: spec.egress_stub_endpoint,
            masking: None,
        };
        self.forks
            .lock()
            .unwrap()
            .insert(spec.fork_id, handle.clone());
        Ok(handle)
    }

    fn fork_list(&self) -> Result<Vec<ForkHandle>, ProtocolError> {
        Ok(self.forks.lock().unwrap().values().cloned().collect())
    }

    fn fork_destroy(&self, fork_id: &str) -> Result<bool, ProtocolError> {
        Ok(self.forks.lock().unwrap().remove(fork_id).is_some())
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
        bundle: ProofBundleInput,
    ) -> Result<(GateDecision, SignedAuditReceipt, String), ProtocolError> {
        let signer = ReceiptSigner::from_seed_bytes([0x33u8; 32]);
        let decision = GateDecision {
            effective_mode: ApprovalMode::Auto,
            computed_risk: RiskLevel::Low,
            checks_passed: true,
            distinct_approver_satisfied: true,
            action: GateAction::AutoMergeAllowed,
            reasons: Vec::new(),
        };
        let receipt = SHARED_DETERMINISTIC_RECEIPT
            .get_or_init(|| sign_receipt(&signer, &bundle, decision.clone()).expect("sign receipt"))
            .clone();
        Ok((decision, receipt, "## Proof".to_string()))
    }

    fn receipt_verify(
        &self,
        _receipt: &SignedAuditReceipt,
        _public_key_hex: &str,
    ) -> Result<bool, ProtocolError> {
        Ok(true)
    }
}

impl MakefastPlatformExtensions for MathMcpHarness {
    fn status_snapshot(&self) -> Result<DashboardSnapshot, ProtocolError> {
        Ok(DashboardSnapshot {
            project_name: "math-mcp-shop".to_string(),
            approval_mode: ApprovalMode::Ask,
            cloud: None,
            public_key_hex: "33".repeat(32),
            active_forks: self.fork_list()?,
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
            recorded_at_utc: "2026-12-23T02:00:00Z".to_string(),
        })
    }

    fn profile_auto_measure(
        &self,
        req: AutoMeasureRequest,
    ) -> Result<AutoMeasureResponse, ProtocolError> {
        let feat = req.feature_name.unwrap_or_else(|| "auto".to_string());
        let profile = Self::sample_profile(&feat);
        let mut guard = self.profiles.lock().unwrap();
        guard.retain(|p| p.profile_id != profile.profile_id);
        guard.insert(0, profile.clone());
        Ok(AutoMeasureResponse {
            profile,
            discovery: AutoMeasureDiscoveryReport {
                mode: "deterministic".to_string(),
                baseline_ref: req.baseline_ref.unwrap_or_else(|| "main".to_string()),
                candidate_ref: req.candidate_ref.unwrap_or_else(|| "HEAD".to_string()),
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
        })
    }

    fn ci_optimize_pipeline(
        &self,
        _req: CiOptimizationRequest,
    ) -> Result<CiOptimizationReport, ProtocolError> {
        Ok(CiOptimizationReport {
            report_id: "ci-opt-1".to_string(),
            generated_at_utc: "2026-12-23T02:00:00Z".to_string(),
            source_workflow_path: ".github/workflows/ci.yml".to_string(),
            hardware_profile: Self::sample_profile("ci").hardware,
            findings: Vec::new(),
            baseline_critical_path_ms: 100,
            optimized_critical_path_ms: 80,
            speedup_factor: 1.25,
            savings_pct: 20.0,
            baseline_steps: Vec::new(),
            optimized_steps: Vec::new(),
            verified_empirically: false,
            preserved_test_count: 1,
            runner_sizing: Vec::new(),
            original_yaml: "name: ci\n".to_string(),
            optimized_yaml: "name: ci\n".to_string(),
            unified_diff: String::new(),
            written_path: None,
            proposed_branch: None,
        })
    }

    fn compare_branch(
        &self,
        req: CompareBranchRequest,
    ) -> Result<CompareBranchResponse, ProtocolError> {
        let auto = self.profile_auto_measure(AutoMeasureRequest {
            feature_name: req.feature_name,
            baseline_ref: req.baseline_ref,
            candidate_ref: req.candidate_ref,
            ..AutoMeasureRequest::default()
        })?;
        Ok(CompareBranchResponse {
            profile: auto.profile,
            discovery: auto.discovery,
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
            receipt_id: "rcpt-math".to_string(),
            receipt_verified: true,
            verdict: "ship_ready".to_string(),
            passed: true,
            failure_reasons: Vec::new(),
            markdown_report: "## Report".to_string(),
        })
    }

    fn sql_prove(&self, _req: SqlProveRequest) -> Result<SqlProveResponse, ProtocolError> {
        Ok(SqlProveResponse {
            sql_lint: SqlMigrationLintReport {
                files_checked: 1,
                statements_checked: 1,
                findings: Vec::new(),
                risk_floor: RiskLevel::Low,
                passed: true,
            },
            engine: "static".to_string(),
            db_lock_proof: None,
            passed: true,
            failure_reasons: Vec::new(),
        })
    }

    fn replay_traffic(
        &self,
        _req: ReplayTrafficRequest,
    ) -> Result<TriForkProofReport, ProtocolError> {
        Ok(TriForkProofReport {
            total_exchanges: 1,
            identical_count: 1,
            auto_masked_noise_paths: Vec::new(),
            deltas: Vec::new(),
            breaking_deltas: 0,
            base_5xx_count: 0,
            candidate_5xx_count: 0,
            base_sql_queries: 1,
            candidate_sql_queries: 1,
            db_lock_proof: None,
            passed: true,
        })
    }

    fn browser_prove(
        &self,
        _req: BrowserProveRequest,
    ) -> Result<BrowserProofReport, ProtocolError> {
        Ok(BrowserProofReport {
            seed: 1,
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
            profiles: self.profiles.lock().unwrap().clone(),
            replay_sessions: Vec::new(),
            active_forks: self.fork_list()?,
        })
    }

    fn verify_properties(
        &self,
        _req: VerifyPropertiesRequest,
    ) -> Result<VerifyPropertiesResponse, ProtocolError> {
        Ok(VerifyPropertiesResponse {
            property_exploration: None,
            db_post_state_diff: None,
            invariants: None,
            race_proof: None,
            passed: true,
            failure_reasons: Vec::new(),
        })
    }

    fn verify_diff_mutations(
        &self,
        _req: VerifyDiffMutationsRequest,
    ) -> Result<VerifyDiffMutationsResponse, ProtocolError> {
        Ok(VerifyDiffMutationsResponse {
            report: mf_protocol::DiffMutationReport {
                files_scanned: 1,
                total_mutants: 2,
                killed_mutants: 2,
                survived_mutants: 0,
                mutation_score_pct: 100.0,
                min_required_score_pct: Some(80.0),
                parallel_workers: 2,
                mutants: Vec::new(),
                passed: true,
                summary: "2/2 killed".to_string(),
            },
            passed: true,
            failure_reasons: Vec::new(),
        })
    }

    fn ui_extended_snapshot(&self) -> Result<Value, ProtocolError> {
        let snapshot = self.status_snapshot()?;
        let profiles = self.profiles.lock().unwrap().clone();
        Ok(json!({
            "snapshot": snapshot,
            "active_alarms": [],
            "dashboards": [],
            "changelog": [],
            "pr_approvals": [],
            "push_subscriptions_count": 0,
            "feature_profiles": profiles,
            "replay_sessions": [],
            "workspace_root": "/workspace/math-mcp-shop"
        }))
    }

    fn ui_test_source(
        &self,
        test_id: &str,
        test_name: &str,
    ) -> Result<TestSourceInspection, ProtocolError> {
        Ok(TestSourceInspection {
            test_id: test_id.to_string(),
            test_name: test_name.to_string(),
            file_path: format!("tests/{test_id}.rs"),
            start_line: 10,
            language: "rust".to_string(),
            source_code: format!("assert!({test_name}());"),
            cli_command: format!("cargo test {test_name}"),
        })
    }

    fn ui_replay_test(&self, req: TestReplayRequest) -> Result<TestReplayResult, ProtocolError> {
        let passed = !req.test_name.contains("fail");
        Ok(TestReplayResult {
            test_id: req.test_id,
            test_name: req.test_name.clone(),
            fork_id: req.fork_id,
            session_id: req.session_id,
            passed,
            duration_ms: 14.0,
            executed_at_utc: "2026-12-23T02:00:00Z".to_string(),
            cli_command: format!("cargo test {}", req.test_name),
            assertions: vec![TestReplayAssertion {
                check: "exit_code == 0".to_string(),
                passed,
                detail: "ok".to_string(),
            }],
            output_log: "test ok".to_string(),
            executed_command: None,
            exit_code: Some(if passed { 0 } else { 1 }),
            peak_rss_mb: None,
            stdout_utf8: None,
            stderr_utf8: None,
            sandbox_backend: None,
        })
    }

    fn ui_export_tests(
        &self,
        req: ExportProfileTestsRequest,
    ) -> Result<ExportProfileTestsResponse, ProtocolError> {
        let dir = req
            .target_dir
            .unwrap_or_else(|| "tests/makefast".to_string());
        if dir.contains("..") || dir.starts_with('/') {
            return Err(ProtocolError::InvalidConfig(
                "target_dir escapes workspace root".to_string(),
            ));
        }
        Ok(ExportProfileTestsResponse {
            profile_id: req.profile_id.clone(),
            target_dir: dir.clone(),
            exported_files: vec![format!("{dir}/gen_{}.rs", req.profile_id)],
            exported_corpus_path: None,
        })
    }
}

type ConfiguredMathServer = (
    Arc<MathMcpHarness>,
    Arc<McpServer<MathMcpHarness>>,
    Arc<Mutex<Vec<McpToolCallEvent>>>,
);

fn build_configured_server(
    profile: McpToolProfile,
    ui_apps: bool,
    bearer: &str,
) -> ConfiguredMathServer {
    let harness = Arc::new(MathMcpHarness::default());
    let events = Arc::new(Mutex::new(Vec::new()));
    let events_sink = Arc::clone(&events);

    let mut srv = McpServer::new(Arc::clone(&harness))
        .with_bearer_token(bearer)
        .with_ui_app_tools(ui_apps)
        .with_tool_observer(move |ev| {
            events_sink.lock().unwrap().push(ev.clone());
        });

    srv = match profile {
        McpToolProfile::CoreOnly => srv,
        McpToolProfile::VerificationOracle => {
            let ext: Arc<dyn MakefastPlatformExtensions> = harness.clone();
            srv.with_verification_oracle(ext)
        }
        McpToolProfile::FullPlatform => {
            let ext: Arc<dyn MakefastPlatformExtensions> = harness.clone();
            srv.with_platform_extensions(ext)
        }
    };

    (harness, Arc::new(srv), events)
}

fn call_stdio_single(server: &McpServer<MathMcpHarness>, payload: &Value) -> Option<Value> {
    let line = format!("{payload}\n");
    let mut out = Vec::new();
    server
        .serve_stdio(Cursor::new(line.into_bytes()), &mut out)
        .expect("serve_stdio");
    let text = String::from_utf8(out).expect("utf8");
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(serde_json::from_str(trimmed).expect("valid jsonrpc"))
    }
}

async fn call_http_single(
    addr: SocketAddr,
    bearer: &str,
    payload: &Value,
) -> (StatusCode, Option<Value>) {
    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build_http();
    let req = Request::builder()
        .method(Method::POST)
        .uri(format!("http://{addr}/mcp"))
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
        .body(Full::new(Bytes::from(payload.to_string())))
        .expect("build http req");
    let resp = client.request(req).await.expect("send http req");
    let status = resp.status();
    let bytes = resp.into_body().collect().await.expect("body").to_bytes();
    if bytes.is_empty() {
        (status, None)
    } else {
        (
            status,
            Some(serde_json::from_slice(&bytes).expect("valid http jsonrpc")),
        )
    }
}

fn valid_sample_args_for_tool(tool_name: &str) -> Value {
    let signer = ReceiptSigner::from_seed_bytes([0x33u8; 32]);
    let bundle = ProofBundleInput {
        repo: "acme/shop".to_string(),
        pr_number: Some(1),
        base_commit: "aaa".to_string(),
        candidate_commit: "bbb".to_string(),
        change_category: None,
        environment: None,
        triggering_actor: "alice".to_string(),
        approving_actor: Some("bob".to_string()),
        tri_fork: None,
        browser: None,
        iac: None,
        sql_lint: None,
        external_signals: Vec::new(),
    };
    let decision = GateDecision {
        effective_mode: ApprovalMode::Auto,
        computed_risk: RiskLevel::Low,
        checks_passed: true,
        distinct_approver_satisfied: true,
        action: GateAction::AutoMergeAllowed,
        reasons: Vec::new(),
    };
    let receipt = sign_receipt(&signer, &bundle, decision).expect("sign sample receipt");

    match tool_name {
        "fork_create" => json!({
            "fork_id": "fk-probe",
            "source_dir": "/golden",
            "target_root": "/forks",
            "backend": "auto",
            "mask_pii": true,
            "mask_salt": "salt1",
            "virtual_time_offset_sec": 0
        }),
        "fork_list" | "status_snapshot" | "stack_audit" | "ui_extended_snapshot" => json!({}),
        "fork_destroy" => json!({ "fork_id": "fk-probe" }),
        "plan_score" => json!({ "plan_json": "{}" }),
        "prove_evaluate" => serde_json::to_value(&bundle).unwrap(),
        "receipt_verify" => json!({
            "receipt": receipt,
            "public_key_hex": signer.public_key_hex()
        }),
        "alarm_list" => json!({ "active_only": true }),
        "alarm_ack" => json!({ "alarm_id": "alm-1", "actor": "sre" }),
        "incident_list" | "changelog_list" => json!({ "limit": 5 }),
        "pr_approve" => json!({
            "repo": "acme/shop",
            "pr_number": 7,
            "commit_sha": "abc1234",
            "actor": "reviewer",
            "approved": true
        }),
        "policy_eval" => json!({
            "rules_json": "[]",
            "input_json": "{}"
        }),
        "drift_detect" => json!({
            "cloud": "aws",
            "inventory_json": "[]"
        }),
        "canary_eval" => json!({
            "window_json": serde_json::to_string(&json!({
                "service": "api",
                "step_weight_pct": 10,
                "sample_count": 200,
                "min_required_samples": 100,
                "baseline_error_rate": 0.01,
                "canary_error_rate": 0.01,
                "max_error_rate_delta": 0.02,
                "baseline_p99_ms": 20.0,
                "canary_p99_ms": 21.0,
                "max_p99_ratio": 1.25
            })).unwrap()
        }),
        "profile_auto_measure" | "ui_auto_measure" => json!({
            "feature_name": "probe-feat",
            "rounds": 2,
            "export_tests_dir": "tests/auto"
        }),
        "ci_optimize_pipeline" => json!({ "verify_in_forks": false }),
        "compare_branch" => json!({ "feature_name": "cmp-probe" }),
        "sql_prove" => json!({ "migrations_dir": "migrations" }),
        "replay_traffic" => json!({
            "corpus_path": "c.json",
            "base_a": "http://127.0.0.1:1",
            "base_b": "http://127.0.0.1:2",
            "candidate": "http://127.0.0.1:3"
        }),
        "browser_prove" => json!({
            "base_url": "http://127.0.0.1:1",
            "candidate_url": "http://127.0.0.1:2"
        }),
        "inspect_trace" => json!({ "limit": 10 }),
        "verify_properties" => json!({ "explore_cases": 5 }),
        "verify_diff_mutations" => json!({ "max_mutants": 4 }),
        "ui_test_source" => json!({ "test_id": "t1", "test_name": "check_1" }),
        "ui_replay_test" => {
            json!({ "test_id": "t1", "test_name": "check_1", "fork_id": "fk-probe" })
        }
        "ui_export_tests" => json!({ "profile_id": "prof-1", "target_dir": "tests/out" }),
        _ => json!({}),
    }
}

fn expected_tools_for(profile: McpToolProfile, ui_apps: bool) -> BTreeSet<&'static str> {
    let mut set: BTreeSet<&'static str> = match profile {
        McpToolProfile::CoreOnly => CORE_6_TOOLS.iter().copied().collect(),
        McpToolProfile::VerificationOracle => ORACLE_12_TOOLS.iter().copied().collect(),
        McpToolProfile::FullPlatform => ALL_30_TOOLS
            .iter()
            .copied()
            .filter(|t| !UI_APP_5_TOOLS.contains(t))
            .collect(),
    };
    if ui_apps && profile != McpToolProfile::CoreOnly {
        for &t in UI_APP_5_TOOLS {
            set.insert(t);
        }
    }
    set
}

#[tokio::test]
async fn theorem_1_exhaustive_12_cell_profile_x_ui_apps_x_transport_bijection_and_meta_matrix() {
    let bearer = "math-matrix-token";
    let configs = [
        (McpToolProfile::CoreOnly, false, 6usize, 6usize),
        (McpToolProfile::CoreOnly, true, 6usize, 6usize),
        (McpToolProfile::VerificationOracle, false, 12usize, 12usize),
        (McpToolProfile::VerificationOracle, true, 17usize, 12usize),
        (McpToolProfile::FullPlatform, false, 25usize, 25usize),
        (McpToolProfile::FullPlatform, true, 30usize, 25usize),
    ];

    let inline_ui_tools: BTreeSet<&str> = [
        "fork_create",
        "fork_list",
        "status_snapshot",
        "compare_branch",
        "inspect_trace",
        "profile_auto_measure",
    ]
    .into_iter()
    .collect();

    for (profile, ui_apps, exp_total, exp_model_visible) in configs {
        let (_, stdio_srv, stdio_ev) = build_configured_server(profile, ui_apps, bearer);
        let (_, http_srv, http_ev) = build_configured_server(profile, ui_apps, bearer);
        let handle = Arc::clone(&http_srv)
            .start_http_server("127.0.0.1:0".parse().unwrap())
            .await
            .expect("bind http mcp");
        let addr = handle.local_addr();

        // 1. tools/list parity + exact counts + _meta.ui / Antigravity entrypoint schemas
        let list_req =
            json!({"jsonrpc": "2.0", "id": "list", "method": "tools/list", "params": {}});
        let stdio_list = call_stdio_single(&stdio_srv, &list_req).unwrap();
        let (status, http_list) = call_http_single(addr, bearer, &list_req).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            stdio_list,
            http_list.unwrap(),
            "tools/list stdio == HTTP mismatch for ({profile:?}, ui_apps={ui_apps})"
        );

        let tools = stdio_list["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), exp_total);

        let listed_names: BTreeSet<&str> =
            tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        let expected_set = expected_tools_for(profile, ui_apps);
        assert_eq!(listed_names, expected_set);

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
            model_visible_count, exp_model_visible,
            "LLM model-visible tool count must stay invariant under --ui-apps"
        );

        for tool in tools {
            let name = tool["name"].as_str().unwrap();
            assert_eq!(
                tool["inputSchema"]["additionalProperties"],
                json!(false),
                "tool {name} must forbid additionalProperties"
            );
            if UI_APP_5_TOOLS.contains(&name) {
                assert_eq!(tool["_meta"]["ui"]["visibility"], json!(["app"]));
                assert!(tool["_meta"]["ui"]["resourceUri"].is_null());
            } else if inline_ui_tools.contains(name) {
                assert_eq!(tool["_meta"]["ui"]["resourceUri"], MCP_APP_RESOURCE_URI);
                assert_eq!(tool["_meta"]["ui"]["visibility"], json!(["model", "app"]));
            } else if name == "fork_destroy" {
                assert_eq!(tool["_meta"]["ui"]["visibility"], json!(["model", "app"]));
                assert!(tool["_meta"]["ui"]["resourceUri"].is_null());
            }

            if name == "inspect_trace" {
                assert_eq!(
                    tool["_meta"]["com.google.antigravity/ui"]["entrypoints"],
                    json!([
                        { "type": "aux_pane", "title": "Makefast" },
                        { "type": "global", "title": "Makefast" }
                    ])
                );
            } else {
                assert!(
                    tool["_meta"]["com.google.antigravity/ui"].is_null(),
                    "only inspect_trace may register Antigravity aux_pane/global entrypoints (found on {name})"
                );
            }
        }

        // 2. Bijection check across ALL 30 tools + 1 completely unknown tool across BOTH stdio and HTTP!
        let mut probe_tools: Vec<&str> = ALL_30_TOOLS.to_vec();
        probe_tools.push("nonexistent_phantom_tool");

        for (idx, tool_name) in probe_tools.into_iter().enumerate() {
            let call_req = json!({
                "jsonrpc": "2.0",
                "id": idx + 1,
                "method": "tools/call",
                "params": {
                    "name": tool_name,
                    "arguments": valid_sample_args_for_tool(tool_name)
                }
            });
            let s_resp = call_stdio_single(&stdio_srv, &call_req).unwrap();
            let (h_status, h_resp_opt) = call_http_single(addr, bearer, &call_req).await;
            assert_eq!(h_status, StatusCode::OK);
            let h_resp = h_resp_opt.unwrap();
            assert_eq!(
                s_resp, h_resp,
                "tools/call stdio == HTTP parity violated on ({profile:?}, ui_apps={ui_apps}, tool={tool_name})"
            );

            let is_listed = expected_set.contains(tool_name);
            if is_listed {
                assert!(
                    s_resp.get("result").is_some(),
                    "listed tool {tool_name} unexpectedly returned JSON-RPC error in ({profile:?}, ui_apps={ui_apps}): {s_resp}"
                );
            } else {
                assert_eq!(
                    s_resp["error"]["code"], -32602,
                    "unlisted tool {tool_name} MUST fail closed with -32602 in ({profile:?}, ui_apps={ui_apps}): {s_resp}"
                );
                assert!(
                    s_resp["error"]["message"]
                        .as_str()
                        .unwrap_or("")
                        .contains("Unknown tool"),
                    "expected Unknown tool error for {tool_name}, got: {s_resp}"
                );
            }
        }

        // 3. Audit trail isomorphism between stdio and HTTP
        assert_eq!(*stdio_ev.lock().unwrap(), *http_ev.lock().unwrap());
        handle.shutdown().await;
    }
}

#[test]
fn theorem_3_embedded_mcp_app_bundle_matches_built_dist_assets_and_air_gap_contract() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let repo_root = manifest_dir.parent().unwrap().parent().unwrap();
    let dist_assets_dir = repo_root.join("ui/dist/assets");
    let dist_mcp_html_path = repo_root.join("ui/dist-mcp/mcp-app.html");

    assert!(
        dist_mcp_html_path.is_file(),
        "missing ui/dist-mcp/mcp-app.html"
    );
    let disk_mcp_html = std::fs::read_to_string(&dist_mcp_html_path).unwrap();

    // Query live McpServer `resources/list` + `resources/read`
    let (_, srv, _) = build_configured_server(McpToolProfile::VerificationOracle, true, "tok");
    let list_resp = call_stdio_single(
        &srv,
        &json!({"jsonrpc": "2.0", "id": 1, "method": "resources/list", "params": {}}),
    )
    .unwrap();
    let res0 = &list_resp["result"]["resources"][0];
    assert_eq!(res0["uri"], MCP_APP_RESOURCE_URI);
    assert_eq!(res0["mimeType"], MCP_APP_RESOURCE_MIME);
    assert_eq!(res0["_meta"]["ui"]["prefersBorder"], false);
    assert_eq!(
        res0["_meta"]["com.google.antigravity/ui"]["scrollable"],
        true
    );

    let read_a = call_stdio_single(
        &srv,
        &json!({"jsonrpc": "2.0", "id": 2, "method": "resources/read", "params": {"uri": MCP_APP_RESOURCE_URI}}),
    )
    .unwrap();
    let read_b = call_stdio_single(
        &srv,
        &json!({"jsonrpc": "2.0", "id": 2, "method": "resources/read", "params": {"uri": MCP_APP_RESOURCE_URI}}),
    )
    .unwrap();
    assert_eq!(
        read_a, read_b,
        "resources/read must be strictly deterministic"
    );

    let served_html = read_a["result"]["contents"][0]["text"].as_str().unwrap();
    assert_eq!(
        served_html, disk_mcp_html,
        "embedded MCP_APP_EMBEDDED_HTML must match ui/dist-mcp/mcp-app.html byte-for-byte"
    );
    assert!(served_html.contains(r#"<meta name="makefast-surface" content="mcp-app" />"#));
    assert!(!served_html.contains("https://"));
    for (idx, _) in served_html.match_indices("http://") {
        let snippet = &served_html[idx..(idx + 28).min(served_html.len())];
        assert!(
            snippet.starts_with("http://www.w3.org/"),
            "non-W3C http:// leak in MCP App bundle: {snippet}"
        );
    }

    // Verify every compiled CSS and JS asset in `ui/dist/assets/` is embedded verbatim (modulo `<\/script` escape)
    let mut found_css = false;
    let mut found_js = false;
    for entry in std::fs::read_dir(&dist_assets_dir).expect("read ui/dist/assets") {
        let path = entry.unwrap().path();
        let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
        if ext == "css" {
            found_css = true;
            let css = std::fs::read_to_string(&path).unwrap();
            assert!(
                served_html.contains(css.trim()),
                "ui/dist-mcp/mcp-app.html is out of sync with CSS asset {}",
                path.display()
            );
        } else if ext == "js" {
            found_js = true;
            let js = std::fs::read_to_string(&path)
                .unwrap()
                .replace("</script", "<\\/script");
            assert!(
                served_html.contains(js.trim()),
                "ui/dist-mcp/mcp-app.html is out of sync with JS asset {}",
                path.display()
            );
        }
    }
    assert!(
        found_css && found_js,
        "expected both .css and .js assets in ui/dist/assets"
    );

    // Exhaustive malformed params matrix for `resources/read`
    let bad_reads = [
        json!({"jsonrpc": "2.0", "id": 10, "method": "resources/read"}),
        json!({"jsonrpc": "2.0", "id": 11, "method": "resources/read", "params": null}),
        json!({"jsonrpc": "2.0", "id": 12, "method": "resources/read", "params": []}),
        json!({"jsonrpc": "2.0", "id": 13, "method": "resources/read", "params": {}}),
        json!({"jsonrpc": "2.0", "id": 14, "method": "resources/read", "params": {"uri": 42}}),
        json!({"jsonrpc": "2.0", "id": 15, "method": "resources/read", "params": {"uri": "ui://makefast/../console.html"}}),
        json!({"jsonrpc": "2.0", "id": 16, "method": "resources/read", "params": {"uri": "file:///etc/passwd"}}),
    ];
    for req in &bad_reads {
        let resp = call_stdio_single(&srv, req).unwrap();
        assert_eq!(
            resp["error"]["code"], -32602,
            "expected -32602 on {req}, got {resp}"
        );
    }
}

#[derive(Debug, Clone)]
enum McpAppsMbtOp {
    InitializeSupported(usize),
    InitializeArbitrary(String),
    InitializeMalformedParams(u8),
    Ping,
    ResourcesList,
    ResourcesReadValid,
    ResourcesReadInvalid(String),
    ToolsList,
    ForkCreate(u8),
    ForkList,
    ForkDestroy(u8),
    UiExtendedSnapshot,
    UiTestSource(u8),
    UiReplayTest { id: u8, fail: bool },
    UiAutoMeasure(u8),
    UiExportTests { id: u8, escape: bool },
    EnterpriseAlarmList,
    MixedBatch(u8),
}

fn arb_mcp_apps_op() -> impl Strategy<Value = McpAppsMbtOp> {
    prop_oneof![
        (0..SUPPORTED_PROTOCOL_VERSIONS.len()).prop_map(McpAppsMbtOp::InitializeSupported),
        "[a-zA-Z0-9._/-]{0,24}".prop_map(McpAppsMbtOp::InitializeArbitrary),
        (0u8..4).prop_map(McpAppsMbtOp::InitializeMalformedParams),
        Just(McpAppsMbtOp::Ping),
        Just(McpAppsMbtOp::ResourcesList),
        Just(McpAppsMbtOp::ResourcesReadValid),
        "[a-z0-9:/._-]{0,40}".prop_map(McpAppsMbtOp::ResourcesReadInvalid),
        Just(McpAppsMbtOp::ToolsList),
        (0u8..4).prop_map(McpAppsMbtOp::ForkCreate),
        Just(McpAppsMbtOp::ForkList),
        (0u8..4).prop_map(McpAppsMbtOp::ForkDestroy),
        Just(McpAppsMbtOp::UiExtendedSnapshot),
        (0u8..4).prop_map(McpAppsMbtOp::UiTestSource),
        (0u8..4, any::<bool>()).prop_map(|(id, fail)| McpAppsMbtOp::UiReplayTest { id, fail }),
        (0u8..3).prop_map(McpAppsMbtOp::UiAutoMeasure),
        (0u8..3, any::<bool>()).prop_map(|(id, escape)| McpAppsMbtOp::UiExportTests { id, escape }),
        Just(McpAppsMbtOp::EnterpriseAlarmList),
        (0u8..4).prop_map(McpAppsMbtOp::MixedBatch),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    #[test]
    fn theorem_2_and_4_proptest_version_algebra_uri_fuzzing_and_coalgebraic_stdio_http_mbt(
        profile_idx in 0usize..3,
        ui_apps in any::<bool>(),
        ops in prop::collection::vec(arb_mcp_apps_op(), 10..26)
    ) {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio rt");

        rt.block_on(async move {
            let profile = match profile_idx {
                0 => McpToolProfile::CoreOnly,
                1 => McpToolProfile::VerificationOracle,
                _ => McpToolProfile::FullPlatform,
            };
            let ui_effective = ui_apps && profile != McpToolProfile::CoreOnly;
            let bearer = "mbt-proptest-bearer";

            let (_, stdio_srv, stdio_events) = build_configured_server(profile, ui_apps, bearer);
            let (_, http_srv, http_events) = build_configured_server(profile, ui_apps, bearer);
            let handle = Arc::clone(&http_srv)
                .start_http_server("127.0.0.1:0".parse().unwrap())
                .await
                .expect("start http");
            let addr = handle.local_addr();

            // Pure reference state oracle for active fork IDs
            let mut oracle_forks: BTreeSet<String> = BTreeSet::new();

            for (step_idx, op) in ops.into_iter().enumerate() {
                let req_id = (step_idx + 1) as u64;
                let payload = match &op {
                    McpAppsMbtOp::InitializeSupported(idx) => json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "method": "initialize",
                        "params": { "protocolVersion": SUPPORTED_PROTOCOL_VERSIONS[*idx] }
                    }),
                    McpAppsMbtOp::InitializeArbitrary(ver) => json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "method": "initialize",
                        "params": { "protocolVersion": ver }
                    }),
                    McpAppsMbtOp::InitializeMalformedParams(kind) => match kind % 4 {
                        0 => json!({"jsonrpc": "2.0", "id": req_id, "method": "initialize"}),
                        1 => json!({"jsonrpc": "2.0", "id": req_id, "method": "initialize", "params": null}),
                        2 => json!({"jsonrpc": "2.0", "id": req_id, "method": "initialize", "params": {"protocolVersion": 999}}),
                        _ => json!({"jsonrpc": "2.0", "id": req_id, "method": "initialize", "params": []}),
                    },
                    McpAppsMbtOp::Ping => json!({"jsonrpc": "2.0", "id": req_id, "method": "ping"}),
                    McpAppsMbtOp::ResourcesList => json!({"jsonrpc": "2.0", "id": req_id, "method": "resources/list", "params": {}}),
                    McpAppsMbtOp::ResourcesReadValid => json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "method": "resources/read",
                        "params": { "uri": MCP_APP_RESOURCE_URI }
                    }),
                    McpAppsMbtOp::ResourcesReadInvalid(uri) => {
                        let bad = if uri == MCP_APP_RESOURCE_URI {
                            format!("{uri}.bad")
                        } else {
                            uri.clone()
                        };
                        json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "method": "resources/read",
                            "params": { "uri": bad }
                        })
                    }
                    McpAppsMbtOp::ToolsList => json!({"jsonrpc": "2.0", "id": req_id, "method": "tools/list", "params": {}}),
                    McpAppsMbtOp::ForkCreate(k) => {
                        let fid = format!("fk-{k}");
                        oracle_forks.insert(fid.clone());
                        json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "method": "tools/call",
                            "params": {
                                "name": "fork_create",
                                "arguments": {
                                    "fork_id": fid,
                                    "source_dir": "/golden",
                                    "target_root": "/forks",
                                    "backend": "auto",
                                    "mask_pii": true,
                                    "mask_salt": "s",
                                    "virtual_time_offset_sec": 0
                                }
                            }
                        })
                    }
                    McpAppsMbtOp::ForkList => json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "method": "tools/call",
                        "params": { "name": "fork_list", "arguments": {} }
                    }),
                    McpAppsMbtOp::ForkDestroy(k) => {
                        let fid = format!("fk-{k}");
                        oracle_forks.remove(&fid);
                        json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "method": "tools/call",
                            "params": { "name": "fork_destroy", "arguments": { "fork_id": fid } }
                        })
                    }
                    McpAppsMbtOp::UiExtendedSnapshot => json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "method": "tools/call",
                        "params": { "name": "ui_extended_snapshot", "arguments": {} }
                    }),
                    McpAppsMbtOp::UiTestSource(k) => json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "method": "tools/call",
                        "params": {
                            "name": "ui_test_source",
                            "arguments": { "test_id": format!("t{k}"), "test_name": format!("case_{k}") }
                        }
                    }),
                    McpAppsMbtOp::UiReplayTest { id, fail } => json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "method": "tools/call",
                        "params": {
                            "name": "ui_replay_test",
                            "arguments": {
                                "test_id": format!("t{id}"),
                                "test_name": if *fail { "test_fail" } else { "test_pass" },
                                "fork_id": format!("fk-{id}")
                            }
                        }
                    }),
                    McpAppsMbtOp::UiAutoMeasure(k) => json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "method": "tools/call",
                        "params": {
                            "name": "ui_auto_measure",
                            "arguments": { "feature_name": format!("feat-{k}"), "rounds": 2 }
                        }
                    }),
                    McpAppsMbtOp::UiExportTests { id, escape } => json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "method": "tools/call",
                        "params": {
                            "name": "ui_export_tests",
                            "arguments": {
                                "profile_id": format!("prof-feat-{id}"),
                                "target_dir": if *escape { "../evil" } else { "tests/gen" }
                            }
                        }
                    }),
                    McpAppsMbtOp::EnterpriseAlarmList => json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "method": "tools/call",
                        "params": { "name": "alarm_list", "arguments": { "active_only": true } }
                    }),
                    McpAppsMbtOp::MixedBatch(k) => json!([
                        { "jsonrpc": "2.0", "method": "notifications/initialized" },
                        { "jsonrpc": "2.0", "id": format!("b1-{req_id}"), "method": "resources/list" },
                        {
                            "jsonrpc": "2.0",
                            "id": format!("b2-{req_id}"),
                            "method": "tools/call",
                            "params": { "name": "ui_test_source", "arguments": { "test_id": format!("tb{k}"), "test_name": "batch_case" } }
                        }
                    ]),
                };

                let s_resp = call_stdio_single(&stdio_srv, &payload).expect("stdio response");
                let (h_status, h_resp_opt) = call_http_single(addr, bearer, &payload).await;
                prop_assert_eq!(h_status, StatusCode::OK);
                let h_resp = h_resp_opt.expect("http response");

                // Differential invariant: 100% bit-for-bit JSON equality between stdio and HTTP
                prop_assert_eq!(&s_resp, &h_resp);

                // Algebraic & coalgebraic model assertions per operation
                match op {
                    McpAppsMbtOp::InitializeSupported(idx) => {
                        prop_assert_eq!(
                            s_resp["result"]["protocolVersion"].as_str(),
                            Some(SUPPORTED_PROTOCOL_VERSIONS[idx])
                        );
                        prop_assert_eq!(
                            s_resp["result"]["capabilities"]["extensions"]["io.modelcontextprotocol/ui"]["mimeTypes"][0].as_str(),
                            Some(MCP_APP_RESOURCE_MIME)
                        );
                    }
                    McpAppsMbtOp::InitializeArbitrary(ver) => {
                        let expected_ver = if SUPPORTED_PROTOCOL_VERSIONS.contains(&ver.as_str()) {
                            ver.as_str()
                        } else {
                            MCP_PROTOCOL_VERSION
                        };
                        prop_assert_eq!(s_resp["result"]["protocolVersion"].as_str(), Some(expected_ver));
                    }
                    McpAppsMbtOp::InitializeMalformedParams(_) => {
                        prop_assert_eq!(s_resp["result"]["protocolVersion"].as_str(), Some(MCP_PROTOCOL_VERSION));
                    }
                    McpAppsMbtOp::ResourcesReadValid => {
                        let html = s_resp["result"]["contents"][0]["text"].as_str().unwrap_or("");
                        prop_assert!(html.contains(r#"<meta name="makefast-surface" content="mcp-app" />"#));
                    }
                    McpAppsMbtOp::ResourcesReadInvalid(_) => {
                        prop_assert_eq!(s_resp["error"]["code"].as_i64(), Some(-32602));
                    }
                    McpAppsMbtOp::ForkList => {
                        let actual_forks: BTreeSet<String> = s_resp["result"]["structuredContent"]["forks"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|f| f["fork_id"].as_str().unwrap().to_string())
                            .collect();
                        prop_assert_eq!(actual_forks, oracle_forks.clone());
                    }
                    McpAppsMbtOp::UiExtendedSnapshot
                    | McpAppsMbtOp::UiTestSource(_)
                    | McpAppsMbtOp::UiReplayTest { .. }
                    | McpAppsMbtOp::UiAutoMeasure(_) => {
                        if ui_effective {
                            prop_assert_eq!(s_resp["result"]["isError"].as_bool(), Some(false));
                        } else {
                            prop_assert_eq!(s_resp["error"]["code"].as_i64(), Some(-32602));
                        }
                    }
                    McpAppsMbtOp::UiExportTests { escape, .. } => {
                        if !ui_effective {
                            prop_assert_eq!(s_resp["error"]["code"].as_i64(), Some(-32602));
                        } else if escape {
                            prop_assert_eq!(s_resp["result"]["isError"].as_bool(), Some(true));
                        } else {
                            prop_assert_eq!(s_resp["result"]["isError"].as_bool(), Some(false));
                        }
                    }
                    McpAppsMbtOp::EnterpriseAlarmList => {
                        if profile == McpToolProfile::FullPlatform {
                            prop_assert_eq!(s_resp["result"]["isError"].as_bool(), Some(false));
                        } else {
                            prop_assert_eq!(s_resp["error"]["code"].as_i64(), Some(-32602));
                        }
                    }
                    McpAppsMbtOp::MixedBatch(_) => {
                        let arr = s_resp.as_array().expect("batch array");
                        // Notification omitted -> strictly 2 responses
                        prop_assert_eq!(arr.len(), 2);
                        prop_assert_eq!(arr[0]["result"]["resources"][0]["uri"].as_str(), Some(MCP_APP_RESOURCE_URI));
                        if ui_effective {
                            prop_assert_eq!(arr[1]["result"]["isError"].as_bool(), Some(false));
                        } else {
                            prop_assert_eq!(arr[1]["error"]["code"].as_i64(), Some(-32602));
                        }
                    }
                    _ => {}
                }
            }

            // Audit observer parity across the entire stateful sequence
            prop_assert_eq!(&*stdio_events.lock().unwrap(), &*http_events.lock().unwrap());
            handle.shutdown().await;
            Ok(())
        })?;
    }
}
