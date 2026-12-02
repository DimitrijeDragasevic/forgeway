use std::io::Cursor;
use std::net::SocketAddr;
use std::sync::Arc;

use bytes::Bytes;
use http::{Method, Request, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use mf_forge_mcp::{
    build_check_run_payload, plan_pr_comment_upsert, render_pr_proof_comment, CommentUpsertPlan,
    ForgeMcpError, McpHttpHandle, McpServer, StateStore, MCP_PROTOCOL_VERSION,
    PROOF_COMMENT_MARKER,
};
use mf_protocol::{
    ApprovalMode, BehavioralDiffKind, BrowserProofReport, BrowserRouteProof, DbLockProof,
    DsseEnvelope, DsseSignature, EndpointDelta, ExternalCheckSignal, FlakeVerdict, ForkHandle,
    ForkSpec, GateAction, GateDecision, IacBlastRadiusReport, MakefastOperations, MaskingReport,
    ProofBundleInput, ProofRunSummary, ProtocolError, ResourceActionCounts, RiskLevel,
    SignedAuditReceipt, SqlLintFinding, SqlMigrationLintReport, StorageBackendKind,
    TriForkProofReport,
};
use serde_json::{json, Value};

fn assert_send_sync<T: Send + Sync + 'static>() {}

#[test]
fn exported_types_are_send_and_sync() {
    assert_send_sync::<ForgeMcpError>();
    assert_send_sync::<StateStore>();
    assert_send_sync::<McpServer<TestMakefastOps>>();
    assert_send_sync::<McpHttpHandle>();
}

fn sample_fork_handle(fork_id: &str, created_at: &str, port: u16) -> ForkHandle {
    ForkHandle {
        fork_id: fork_id.to_string(),
        created_at_utc: created_at.to_string(),
        source_dir: "/var/lib/makefast/golden".to_string(),
        fork_dir: format!("/var/lib/makefast/forks/{fork_id}"),
        backend_used: StorageBackendKind::ApfsClone,
        duration_ms: 14,
        physical_delta_bytes: 4_096,
        logical_bytes: 10_737_418_240,
        db_port: Some(port),
        virtual_time_offset_sec: 3600,
        network_sealed: true,
        egress_stub_endpoint: Some("http://127.0.0.1:19090".to_string()),
        masking: Some(MaskingReport {
            files_scanned: 12,
            fields_masked: 48,
            secrets_scrubbed: 3,
            seeded_accounts: vec!["alice@shadow.invalid".to_string()],
        }),
    }
}

fn sample_decision(
    action: GateAction,
    mode: ApprovalMode,
    risk: RiskLevel,
    passed: bool,
) -> GateDecision {
    GateDecision {
        effective_mode: mode,
        computed_risk: risk,
        checks_passed: passed,
        distinct_approver_satisfied: action != GateAction::BlockedSelfApproval,
        action,
        reasons: vec![
            "Tri-fork L7 replay verified 120/120 exchanges.".to_string(),
            "Deterministic browser harness verified 4/4 routes.".to_string(),
        ],
    }
}

fn sample_receipt(
    receipt_id: &str,
    created_at: &str,
    decision: GateDecision,
) -> SignedAuditReceipt {
    SignedAuditReceipt {
        receipt_id: receipt_id.to_string(),
        created_at_utc: created_at.to_string(),
        statement_sha256: "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"
            .to_string(),
        compliance_controls: vec!["SOC2-CC8.1".to_string(), "ISO27001-A.8.32".to_string()],
        decision,
        envelope: DsseEnvelope {
            payload_type: "application/vnd.in-toto+json".to_string(),
            payload_base64: "eyJfdHlwZSI6Imh0dHBzOi8vaW4tdG90by5pby9TdGF0ZW1lbnQvdjEifQ=="
                .to_string(),
            signatures: vec![DsseSignature {
                keyid: "ed25519-prod-key-01".to_string(),
                sig_base64: "c2lnbmF0dXJlLXRlc3QtYmFzZTY0".to_string(),
            }],
        },
    }
}

fn sample_proof_bundle() -> ProofBundleInput {
    ProofBundleInput {
        repo: "acme/payments-service".to_string(),
        pr_number: Some(128),
        base_commit: "a1b2c3d".to_string(),
        candidate_commit: "f6e5d4c".to_string(),
        change_category: Some("schema_migration".to_string()),
        environment: Some("production".to_string()),
        triggering_actor: "agent-bot".to_string(),
        approving_actor: Some("staff-reviewer".to_string()),
        tri_fork: Some(TriForkProofReport {
            total_exchanges: 120,
            identical_count: 119,
            auto_masked_noise_paths: vec![
                "$.meta.request_id".to_string(),
                "$.meta.server_time".to_string(),
            ],
            deltas: vec![EndpointDelta {
                exchange_id: "ex-042".to_string(),
                method: "GET".to_string(),
                path: "/v1/invoices".to_string(),
                base_status: 200,
                candidate_status: 200,
                kind: BehavioralDiffKind::JsonFieldAdded,
                json_path: "$.items[0].currency_minor_units".to_string(),
                base_summary: "missing".to_string(),
                candidate_summary: "integer(2)".to_string(),
                is_breaking: false,
            }],
            breaking_deltas: 0,
            base_5xx_count: 0,
            candidate_5xx_count: 0,
            base_sql_queries: 240,
            candidate_sql_queries: 240,
            db_lock_proof: Some(DbLockProof {
                migration_files_applied: 1,
                max_access_exclusive_ms: 19,
                max_allowed_lock_ms: 250,
                blocked_queries_observed: 0,
                passed: true,
            }),
            passed: true,
        }),
        browser: Some(BrowserProofReport {
            seed: 0x4d41_4b45_4641_5354,
            viewport: (1280, 720),
            routes_checked: 4,
            pixel_identical_routes: 4,
            true_regressions: 0,
            flakes_quarantined: 1,
            route_proofs: vec![BrowserRouteProof {
                route: "/checkout".to_string(),
                base_dom_sha256: "1111".to_string(),
                candidate_dom_sha256: "1111".to_string(),
                base_png_sha256: "2222".to_string(),
                candidate_png_sha256: "2222".to_string(),
                diff_pixels: 0,
                console_errors_added: 0,
                unmatched_network_requests: 0,
                verdict: FlakeVerdict::DeterministicPass,
            }],
            passed: true,
        }),
        iac: Some(IacBlastRadiusReport {
            engine: "opentofu".to_string(),
            actions: ResourceActionCounts {
                create: 2,
                update: 1,
                replace: 0,
                delete: 0,
                no_op: 18,
            },
            destructive_resources: vec![],
            iam_or_network_changes: vec!["aws_iam_role_policy.payments_reader".to_string()],
            estimated_monthly_delta_usd: 24.50,
            risk_floor: RiskLevel::Medium,
            passed_policy: true,
        }),
        sql_lint: Some(SqlMigrationLintReport {
            files_checked: 1,
            statements_checked: 3,
            findings: vec![SqlLintFinding {
                file: "migrations/20261127_add_idx.sql".to_string(),
                statement_index: 0,
                rule_id: "PG-CONCURRENT-INDEX".to_string(),
                severity: RiskLevel::Low,
                message: "CREATE INDEX CONCURRENTLY verified".to_string(),
            }],
            risk_floor: RiskLevel::Low,
            passed: true,
        }),
        external_signals: vec![ExternalCheckSignal {
            source: "semgrep-pro".to_string(),
            passed: true,
            raised_risk: None,
            summary: "0 blocking findings".to_string(),
        }],
    }
}

// ---------------------------------------------------------------------------
// 1. StateStore SQLite WAL Persistence & Query Tests
// ---------------------------------------------------------------------------

#[test]
fn sqlite_state_store_wal_persistence_and_crud() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("nested/state/makefast.db");

    {
        let store = StateStore::open(&db_path).expect("open sqlite store");
        assert_eq!(store.journal_mode().expect("journal_mode"), "wal");

        // Forks CRUD + idempotent upsert
        let mut f1 = sample_fork_handle("fork-alpha", "2026-11-27T10:00:00Z", 15432);
        let f2 = sample_fork_handle("fork-beta", "2026-11-27T10:05:00Z", 15433);
        store.upsert_fork(&f1).expect("insert f1");
        store.upsert_fork(&f2).expect("insert f2");

        f1.physical_delta_bytes = 65_536;
        store.upsert_fork(&f1).expect("update f1 in place");

        let listed = store.list_forks().expect("list forks");
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].fork_id, "fork-alpha");
        assert_eq!(listed[0].physical_delta_bytes, 65_536);
        assert_eq!(listed[1].fork_id, "fork-beta");

        assert!(store.remove_fork("fork-alpha").expect("remove existing"));
        assert!(!store.remove_fork("fork-alpha").expect("remove missing"));
        assert_eq!(store.list_forks().expect("list remaining").len(), 1);

        // Proof runs + ordering + limit
        let d_shadow = sample_decision(
            GateAction::ShadowReportOnly,
            ApprovalMode::Shadow,
            RiskLevel::Low,
            true,
        );
        let d_auto = sample_decision(
            GateAction::AutoMergeAllowed,
            ApprovalMode::Auto,
            RiskLevel::Low,
            true,
        );
        store
            .record_proof_run(&ProofRunSummary {
                run_id: "run-01".to_string(),
                created_at_utc: "2026-11-27T11:00:00Z".to_string(),
                repo: "acme/payments-service".to_string(),
                pr_number: Some(10),
                candidate_commit: "1111111".to_string(),
                decision: d_shadow,
                receipt_id: Some("rcpt-01".to_string()),
            })
            .expect("record run-01");
        store
            .record_proof_run(&ProofRunSummary {
                run_id: "run-02".to_string(),
                created_at_utc: "2026-11-27T12:00:00Z".to_string(),
                repo: "acme/payments-service".to_string(),
                pr_number: Some(11),
                candidate_commit: "2222222".to_string(),
                decision: d_auto.clone(),
                receipt_id: Some("rcpt-02".to_string()),
            })
            .expect("record run-02");

        // Receipts save / get / list
        let r1 = sample_receipt("rcpt-01", "2026-11-27T11:00:00Z", d_auto.clone());
        let r2 = sample_receipt("rcpt-02", "2026-11-27T12:00:00Z", d_auto);
        store.save_receipt(&r1).expect("save rcpt-01");
        store.save_receipt(&r2).expect("save rcpt-02");
    }

    // Reopen from disk and verify durable persistence
    let reopened = StateStore::open(&db_path).expect("reopen sqlite store");
    assert_eq!(reopened.journal_mode().expect("journal_mode"), "wal");
    assert_eq!(reopened.list_forks().expect("persisted forks").len(), 1);

    let runs_top_1 = reopened.list_proof_runs(1).expect("list top 1 run");
    assert_eq!(runs_top_1.len(), 1);
    assert_eq!(runs_top_1[0].run_id, "run-02");
    assert_eq!(reopened.list_proof_runs(0).expect("limit 0").len(), 0);

    let fetched_r1 = reopened
        .get_receipt("rcpt-01")
        .expect("get_receipt")
        .expect("rcpt-01 exists");
    assert_eq!(
        fetched_r1.compliance_controls,
        vec!["SOC2-CC8.1".to_string(), "ISO27001-A.8.32".to_string()]
    );
    assert!(reopened
        .get_receipt("rcpt-missing")
        .expect("missing")
        .is_none());

    let receipts = reopened.list_receipts(10).expect("list receipts");
    assert_eq!(receipts.len(), 2);
    assert_eq!(receipts[0].receipt_id, "rcpt-02");
    assert_eq!(receipts[1].receipt_id, "rcpt-01");
}

#[test]
fn in_memory_state_store_works() {
    let store = StateStore::open_in_memory().expect("in-memory store");
    let fork = sample_fork_handle("fork-mem", "2026-11-27T13:00:00Z", 25432);
    store.upsert_fork(&fork).expect("upsert");
    assert_eq!(store.list_forks().expect("list").len(), 1);
}

// ---------------------------------------------------------------------------
// 2. GitHub Single-Comment Proof Renderer & Check-Run Tests
// ---------------------------------------------------------------------------

#[test]
fn github_pr_comment_rendering_idempotent_upsert_and_check_runs() {
    let bundle = sample_proof_bundle();
    let ask_decision = sample_decision(
        GateAction::AwaitHumanApproval,
        ApprovalMode::Ask,
        RiskLevel::Medium,
        true,
    );
    let receipt = sample_receipt("rcpt-900", "2026-11-27T14:00:00Z", ask_decision.clone());

    let body_v1 = render_pr_proof_comment(&bundle, &ask_decision, Some(&receipt));
    assert!(body_v1.starts_with(PROOF_COMMENT_MARKER));
    assert!(body_v1.contains("AWAITING HUMAN APPROVAL"));
    assert!(body_v1.contains("a1b2c3d..f6e5d4c"));
    assert!(body_v1.contains("`ask`"));
    assert!(body_v1.contains("`medium`"));
    assert!(body_v1.contains("**Tri-Fork Replay**"));
    assert!(body_v1.contains("`119/120` identical"));
    assert!(body_v1.contains("`pg_locks` max `ACCESS EXCLUSIVE` `19ms`"));
    assert!(body_v1.contains("$.meta.request_id"));
    assert!(body_v1.contains("**Deterministic Browser**"));
    assert!(body_v1.contains("`4/4` pixel-identical"));
    assert!(body_v1.contains("`true_regressions`: `0`"));
    assert!(body_v1.contains("`flakes_quarantined`: `1`"));
    assert!(body_v1.contains("**IaC Blast Radius**"));
    assert!(body_v1.contains("engine `opentofu`"));
    assert!(body_v1.contains("+$24.50/mo"));
    assert!(body_v1.contains("**SQL Migration Lint**"));
    assert!(body_v1.contains("PG-CONCURRENT-INDEX"));
    assert!(body_v1.contains("rcpt-900"));
    assert!(body_v1.contains(&receipt.statement_sha256));
    assert!(body_v1.contains("`SOC2-CC8.1`"));
    assert!(body_v1.contains("`ISO27001-A.8.32`"));

    // First push: no existing Makefast comment -> Create
    let pr_comments_initial = vec![
        (1001, "Looks promising, waiting on CI.".to_string()),
        (1002, "Can we double check index lock duration?".to_string()),
    ];
    let plan_first = plan_pr_comment_upsert(&pr_comments_initial, &body_v1);
    assert_eq!(
        plan_first,
        CommentUpsertPlan::Create {
            body: body_v1.clone()
        }
    );

    // Second push: comment #1042 contains PROOF_COMMENT_MARKER -> Update in place
    let pass_decision = sample_decision(
        GateAction::AutoMergeAllowed,
        ApprovalMode::Auto,
        RiskLevel::Low,
        true,
    );
    let body_v2 = render_pr_proof_comment(&bundle, &pass_decision, Some(&receipt));
    assert!(body_v2.starts_with(PROOF_COMMENT_MARKER));
    assert!(body_v2.contains("**[PASS]**"));

    let pr_comments_subsequent = vec![
        (1001, "Looks promising, waiting on CI.".to_string()),
        (1042, body_v1.clone()),
        (1055, "LGTM!".to_string()),
    ];
    let plan_second = plan_pr_comment_upsert(&pr_comments_subsequent, &body_v2);
    assert_eq!(
        plan_second,
        CommentUpsertPlan::Update {
            comment_id: 1042,
            body: body_v2.clone()
        }
    );

    // Check-Run conclusion mappings across all GateAction variants
    let shadow_decision = sample_decision(
        GateAction::ShadowReportOnly,
        ApprovalMode::Shadow,
        RiskLevel::Medium,
        false,
    );
    let shadow_body = render_pr_proof_comment(&bundle, &shadow_decision, None);
    assert!(shadow_body.contains("**[SHADOW]**"));
    let shadow_check = build_check_run_payload(&bundle, &shadow_decision, &shadow_body);
    assert_eq!(shadow_check["conclusion"], "neutral");
    assert_eq!(shadow_check["head_sha"], "f6e5d4c");
    assert_eq!(shadow_check["status"], "completed");

    let blocked_failed = sample_decision(
        GateAction::BlockedFailedChecks,
        ApprovalMode::Ask,
        RiskLevel::High,
        false,
    );
    let blocked_body = render_pr_proof_comment(&bundle, &blocked_failed, None);
    assert!(blocked_body.contains("**[BLOCKED]**"));
    let blocked_check = build_check_run_payload(&bundle, &blocked_failed, &blocked_body);
    assert_eq!(blocked_check["conclusion"], "failure");

    let blocked_self = sample_decision(
        GateAction::BlockedSelfApproval,
        ApprovalMode::Ask,
        RiskLevel::Medium,
        true,
    );
    let self_check = build_check_run_payload(&bundle, &blocked_self, &blocked_body);
    assert_eq!(self_check["conclusion"], "failure");

    let auto_check = build_check_run_payload(&bundle, &pass_decision, &body_v2);
    assert_eq!(auto_check["conclusion"], "success");

    let ask_check = build_check_run_payload(&bundle, &ask_decision, &body_v1);
    assert_eq!(ask_check["conclusion"], "success");
    assert!(ask_check["output"]["title"]
        .as_str()
        .expect("title string")
        .contains("AWAITING HUMAN APPROVAL"));
}

// ---------------------------------------------------------------------------
// 3. Stateless MCP 2026-07-28 Tests (Stdio & Live Streamable HTTP)
// ---------------------------------------------------------------------------

struct TestMakefastOps {
    store: StateStore,
}

impl TestMakefastOps {
    fn new() -> Self {
        Self {
            store: StateStore::open_in_memory().expect("in-memory store"),
        }
    }
}

impl MakefastOperations for TestMakefastOps {
    fn fork_create(&self, spec: ForkSpec) -> Result<ForkHandle, ProtocolError> {
        if spec.fork_id == "boom" {
            return Err(ProtocolError::Operation(
                "simulated CoW storage failure".to_string(),
            ));
        }
        let handle = ForkHandle {
            fork_id: spec.fork_id.clone(),
            created_at_utc: "2026-11-27T15:00:00Z".to_string(),
            source_dir: spec.source_dir,
            fork_dir: format!("{}/{}", spec.target_root, spec.fork_id),
            backend_used: StorageBackendKind::ApfsClone,
            duration_ms: 9,
            physical_delta_bytes: 0,
            logical_bytes: 1_048_576,
            db_port: spec.db_port,
            virtual_time_offset_sec: spec.virtual_time_offset_sec,
            network_sealed: true,
            egress_stub_endpoint: spec.egress_stub_endpoint,
            masking: if spec.mask_pii {
                Some(MaskingReport {
                    files_scanned: 4,
                    fields_masked: 12,
                    secrets_scrubbed: 1,
                    seeded_accounts: vec!["user1@shadow.invalid".to_string()],
                })
            } else {
                None
            },
        };
        self.store
            .upsert_fork(&handle)
            .map_err(|e| ProtocolError::Operation(e.to_string()))?;
        Ok(handle)
    }

    fn fork_list(&self) -> Result<Vec<ForkHandle>, ProtocolError> {
        self.store
            .list_forks()
            .map_err(|e| ProtocolError::Operation(e.to_string()))
    }

    fn fork_destroy(&self, fork_id: &str) -> Result<bool, ProtocolError> {
        self.store
            .remove_fork(fork_id)
            .map_err(|e| ProtocolError::Operation(e.to_string()))
    }

    fn plan_score(&self, raw_plan_json: &str) -> Result<IacBlastRadiusReport, ProtocolError> {
        let parsed: Value = serde_json::from_str(raw_plan_json)
            .map_err(|e| ProtocolError::InvalidConfig(format!("invalid plan json: {e}")))?;
        let engine = parsed
            .get("engine")
            .and_then(Value::as_str)
            .unwrap_or("terraform")
            .to_string();
        Ok(IacBlastRadiusReport {
            engine,
            actions: ResourceActionCounts {
                create: 1,
                update: 0,
                replace: 0,
                delete: 0,
                no_op: 5,
            },
            destructive_resources: vec![],
            iam_or_network_changes: vec![],
            estimated_monthly_delta_usd: 8.25,
            risk_floor: RiskLevel::Low,
            passed_policy: true,
        })
    }

    fn prove_evaluate(
        &self,
        bundle: ProofBundleInput,
    ) -> Result<(GateDecision, SignedAuditReceipt, String), ProtocolError> {
        let decision = sample_decision(
            GateAction::AutoMergeAllowed,
            ApprovalMode::Auto,
            RiskLevel::Low,
            true,
        );
        let receipt = sample_receipt("rcpt-mcp-01", "2026-11-27T15:05:00Z", decision.clone());
        let markdown = render_pr_proof_comment(&bundle, &decision, Some(&receipt));
        self.store
            .save_receipt(&receipt)
            .map_err(|e| ProtocolError::Operation(e.to_string()))?;
        Ok((decision, receipt, markdown))
    }

    fn receipt_verify(
        &self,
        receipt: &SignedAuditReceipt,
        public_key_hex: &str,
    ) -> Result<bool, ProtocolError> {
        if public_key_hex.len() != 64 {
            return Err(ProtocolError::InvalidConfig(
                "public_key_hex must be 64 hex chars".to_string(),
            ));
        }
        Ok(!receipt.envelope.signatures.is_empty())
    }
}

#[test]
fn mcp_stdio_full_2026_07_28_lifecycle_and_all_six_tools() {
    let ops = Arc::new(TestMakefastOps::new());
    let server = McpServer::new(ops);

    let bundle = sample_proof_bundle();
    let sample_rcpt = sample_receipt(
        "rcpt-verify-stdio",
        "2026-11-27T15:10:00Z",
        sample_decision(
            GateAction::AutoMergeAllowed,
            ApprovalMode::Auto,
            RiskLevel::Low,
            true,
        ),
    );
    let pubkey_hex = "a".repeat(64);

    let input_messages = vec![
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": { "name": "claude-code", "version": "1.0.0" }
            }
        })
        .to_string(),
        // Notification without `id` -> MUST produce NO output line
        json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        })
        .to_string(),
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "ping"
        })
        .to_string(),
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/list"
        })
        .to_string(),
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "fork_create",
                "arguments": {
                    "fork_id": "stdio-fork-1",
                    "source_dir": "/golden",
                    "target_root": "/forks",
                    "backend": "apfs",
                    "mask_pii": true,
                    "mask_salt": "salt-123",
                    "virtual_time_offset_sec": 0,
                    "db_port": 15432,
                    "egress_stub_endpoint": null
                }
            }
        })
        .to_string(),
        json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "fork_list",
                "arguments": {}
            }
        })
        .to_string(),
        json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "tools/call",
            "params": {
                "name": "plan_score",
                "arguments": {
                    "plan_json": "{\"engine\":\"opentofu\"}"
                }
            }
        })
        .to_string(),
        json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {
                "name": "prove_evaluate",
                "arguments": bundle
            }
        })
        .to_string(),
        json!({
            "jsonrpc": "2.0",
            "id": 8,
            "method": "tools/call",
            "params": {
                "name": "receipt_verify",
                "arguments": {
                    "receipt": sample_rcpt,
                    "public_key_hex": pubkey_hex
                }
            }
        })
        .to_string(),
        json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "tools/call",
            "params": {
                "name": "fork_destroy",
                "arguments": {
                    "fork_id": "stdio-fork-1"
                }
            }
        })
        .to_string(),
        // Domain error -> result.isError == true
        json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": {
                "name": "fork_create",
                "arguments": {
                    "fork_id": "boom",
                    "source_dir": "/golden",
                    "target_root": "/forks",
                    "backend": "auto",
                    "mask_pii": false,
                    "mask_salt": "",
                    "virtual_time_offset_sec": 0
                }
            }
        })
        .to_string(),
        // Unknown method -> -32601
        json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "resources/subscribe"
        })
        .to_string(),
        // Bad params -> -32602
        json!({
            "jsonrpc": "2.0",
            "id": 12,
            "method": "tools/call",
            "params": {
                "name": "fork_destroy",
                "arguments": {}
            }
        })
        .to_string(),
        // Malformed JSON -> -32700
        "{not valid json".to_string(),
    ];

    let stdin_payload = format!("{}\n", input_messages.join("\n"));
    let reader = Cursor::new(stdin_payload.into_bytes());
    let mut stdout_buf = Vec::new();

    server
        .serve_stdio(reader, &mut stdout_buf)
        .expect("serve_stdio succeeds");

    let output_str = String::from_utf8(stdout_buf).expect("valid utf8");
    let lines: Vec<&str> = output_str.lines().collect();
    // 14 input lines minus 1 notification = 13 response lines
    assert_eq!(lines.len(), 13);

    let resps: Vec<Value> = lines
        .iter()
        .map(|l| serde_json::from_str(l).expect("valid json line"))
        .collect();

    // 1: initialize
    assert_eq!(resps[0]["id"], 1);
    assert_eq!(resps[0]["result"]["protocolVersion"], MCP_PROTOCOL_VERSION);
    assert_eq!(
        resps[0]["result"]["capabilities"]["tools"]["listChanged"],
        false
    );
    assert_eq!(resps[0]["result"]["serverInfo"]["name"], "makefast");

    // 2: ping
    assert_eq!(resps[1]["id"], 2);
    assert_eq!(resps[1]["result"], json!({}));

    // 3: tools/list
    let tools = resps[2]["result"]["tools"].as_array().expect("tools array");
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
        ]
    );

    // 4: fork_create
    assert_eq!(resps[3]["result"]["isError"], false);
    assert_eq!(
        resps[3]["result"]["structuredContent"]["fork_id"],
        "stdio-fork-1"
    );

    // 5: fork_list
    assert_eq!(resps[4]["result"]["isError"], false);
    assert_eq!(
        resps[4]["result"]["structuredContent"]["forks"]
            .as_array()
            .expect("forks")
            .len(),
        1
    );

    // 6: plan_score
    assert_eq!(resps[5]["result"]["isError"], false);
    assert_eq!(
        resps[5]["result"]["structuredContent"]["engine"],
        "opentofu"
    );

    // 7: prove_evaluate
    assert_eq!(resps[6]["result"]["isError"], false);
    assert!(resps[6]["result"]["structuredContent"]["comment_markdown"]
        .as_str()
        .expect("markdown")
        .starts_with(PROOF_COMMENT_MARKER));

    // 8: receipt_verify
    assert_eq!(resps[7]["result"]["isError"], false);
    assert_eq!(resps[7]["result"]["structuredContent"]["verified"], true);

    // 9: fork_destroy
    assert_eq!(resps[8]["result"]["isError"], false);
    assert_eq!(resps[8]["result"]["structuredContent"]["removed"], true);

    // 10: domain error -> isError: true
    assert_eq!(resps[9]["id"], 10);
    assert_eq!(resps[9]["result"]["isError"], true);
    assert!(resps[9]["result"]["content"][0]["text"]
        .as_str()
        .expect("err text")
        .contains("simulated CoW storage failure"));

    // 11: -32601 Method not found
    assert_eq!(resps[10]["error"]["code"], -32601);
    // 12: -32602 Invalid params
    assert_eq!(resps[11]["error"]["code"], -32602);
    // 13: -32700 Parse error
    assert_eq!(resps[12]["error"]["code"], -32700);
}

const SUITE_MCP_HTTP_TOKEN: &str = "suite-mcp-http-secret-token";

async fn send_http(
    client: &Client<hyper_util::client::legacy::connect::HttpConnector, Full<Bytes>>,
    addr: SocketAddr,
    method: Method,
    path: &str,
    body: impl Into<Bytes>,
) -> (StatusCode, Option<String>, Bytes) {
    let uri = format!("http://{addr}{path}");
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {SUITE_MCP_HTTP_TOKEN}"))
        .body(Full::new(body.into()))
        .expect("build request");
    let resp = client.request(req).await.expect("http request");
    let status = resp.status();
    let content_type = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    // Stateless 2026-07-28 MCP must never require or emit Mcp-Session-Id
    assert!(resp.headers().get("mcp-session-id").is_none());
    let bytes = resp
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    (status, content_type, bytes)
}

#[tokio::test]
async fn mcp_streamable_http_server_live_lifecycle_and_all_six_tools() {
    let ops = Arc::new(TestMakefastOps::new());
    let server = Arc::new(McpServer::new(ops).with_bearer_token(SUITE_MCP_HTTP_TOKEN));
    let bind: SocketAddr = "127.0.0.1:0".parse().expect("addr");
    let handle = server
        .start_http_server(bind)
        .await
        .expect("start http server");
    let addr = handle.local_addr();
    assert_ne!(addr.port(), 0);

    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build_http();

    // 1. Health check
    let (status, ct, body) = send_http(&client, addr, Method::GET, "/healthz", Bytes::new()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(ct.as_deref(), Some("application/json"));
    let health: Value = serde_json::from_slice(&body).expect("health json");
    assert_eq!(health["status"], "ok");
    assert_eq!(health["protocolVersion"], MCP_PROTOCOL_VERSION);

    // 2. initialize
    let (status, ct, body) = send_http(
        &client,
        addr,
        Method::POST,
        "/mcp",
        json!({
            "jsonrpc": "2.0",
            "id": "init-1",
            "method": "initialize",
            "params": { "protocolVersion": MCP_PROTOCOL_VERSION }
        })
        .to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(ct.as_deref(), Some("application/json"));
    let init_resp: Value = serde_json::from_slice(&body).expect("init json");
    assert_eq!(init_resp["result"]["protocolVersion"], MCP_PROTOCOL_VERSION);

    // 3. notifications/initialized -> 202 Accepted with empty body
    let (status, _ct, body) = send_http(
        &client,
        addr,
        Method::POST,
        "/mcp",
        json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        })
        .to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert!(body.is_empty());

    // 4. tools/list
    let (status, _, body) = send_http(
        &client,
        addr,
        Method::POST,
        "/mcp",
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list"
        })
        .to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let list_resp: Value = serde_json::from_slice(&body).expect("tools/list json");
    assert_eq!(
        list_resp["result"]["tools"]
            .as_array()
            .expect("tools")
            .len(),
        6
    );

    // 5. All 6 tools over live HTTP
    // 5a. fork_create
    let (status, _, body) = send_http(
        &client,
        addr,
        Method::POST,
        "/mcp",
        json!({
            "jsonrpc": "2.0",
            "id": 101,
            "method": "tools/call",
            "params": {
                "name": "fork_create",
                "arguments": {
                    "fork_id": "http-fork-1",
                    "source_dir": "/golden",
                    "target_root": "/forks",
                    "backend": "auto",
                    "mask_pii": true,
                    "mask_salt": "http-salt",
                    "virtual_time_offset_sec": 120,
                    "db_port": 25432,
                    "egress_stub_endpoint": "http://127.0.0.1:29090"
                }
            }
        })
        .to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let create_resp: Value = serde_json::from_slice(&body).expect("fork_create json");
    assert_eq!(create_resp["result"]["isError"], false);
    assert_eq!(
        create_resp["result"]["structuredContent"]["fork_id"],
        "http-fork-1"
    );

    // 5b. fork_list
    let (status, _, body) = send_http(
        &client,
        addr,
        Method::POST,
        "/mcp",
        json!({
            "jsonrpc": "2.0",
            "id": 102,
            "method": "tools/call",
            "params": { "name": "fork_list", "arguments": {} }
        })
        .to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let list_forks_resp: Value = serde_json::from_slice(&body).expect("fork_list json");
    assert_eq!(
        list_forks_resp["result"]["structuredContent"]["forks"]
            .as_array()
            .expect("forks")
            .len(),
        1
    );

    // 5c. plan_score
    let (status, _, body) = send_http(
        &client,
        addr,
        Method::POST,
        "/mcp",
        json!({
            "jsonrpc": "2.0",
            "id": 103,
            "method": "tools/call",
            "params": {
                "name": "plan_score",
                "arguments": { "plan_json": "{\"engine\":\"pulumi\"}" }
            }
        })
        .to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let plan_resp: Value = serde_json::from_slice(&body).expect("plan_score json");
    assert_eq!(plan_resp["result"]["structuredContent"]["engine"], "pulumi");

    // 5d. prove_evaluate
    let (status, _, body) = send_http(
        &client,
        addr,
        Method::POST,
        "/mcp",
        json!({
            "jsonrpc": "2.0",
            "id": 104,
            "method": "tools/call",
            "params": {
                "name": "prove_evaluate",
                "arguments": sample_proof_bundle()
            }
        })
        .to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let prove_resp: Value = serde_json::from_slice(&body).expect("prove_evaluate json");
    assert_eq!(prove_resp["result"]["isError"], false);
    let receipt_from_prove = prove_resp["result"]["structuredContent"]["receipt"].clone();

    // 5e. receipt_verify
    let (status, _, body) = send_http(
        &client,
        addr,
        Method::POST,
        "/mcp",
        json!({
            "jsonrpc": "2.0",
            "id": 105,
            "method": "tools/call",
            "params": {
                "name": "receipt_verify",
                "arguments": {
                    "receipt": receipt_from_prove,
                    "public_key_hex": "b".repeat(64)
                }
            }
        })
        .to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let verify_resp: Value = serde_json::from_slice(&body).expect("receipt_verify json");
    assert_eq!(verify_resp["result"]["structuredContent"]["verified"], true);

    // 5f. fork_destroy
    let (status, _, body) = send_http(
        &client,
        addr,
        Method::POST,
        "/mcp",
        json!({
            "jsonrpc": "2.0",
            "id": 106,
            "method": "tools/call",
            "params": {
                "name": "fork_destroy",
                "arguments": { "fork_id": "http-fork-1" }
            }
        })
        .to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let destroy_resp: Value = serde_json::from_slice(&body).expect("fork_destroy json");
    assert_eq!(destroy_resp["result"]["structuredContent"]["removed"], true);

    // 6. HTTP method & route guards
    let (status, _, _) = send_http(&client, addr, Method::GET, "/mcp", Bytes::new()).await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);

    let (status, _, _) = send_http(&client, addr, Method::GET, "/nope", Bytes::new()).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // 7. Graceful shutdown completes cleanly even with pooled keep-alive client alive
    handle.shutdown().await;
}

#[tokio::test]
async fn mcp_http_server_refuses_to_start_open_or_without_oauth_validator_and_enforces_async_validator(
) {
    let bind: SocketAddr = "127.0.0.1:0".parse().expect("addr");

    // 1. Unauthenticated McpServer MUST refuse to start over HTTP.
    let unauth_err = Arc::new(McpServer::new(Arc::new(TestMakefastOps::new())))
        .start_http_server(bind)
        .await
        .expect_err("unauthenticated MCP HTTP server must refuse to start");
    assert!(
        matches!(unauth_err, ForgeMcpError::InvalidInput(ref msg) if msg.contains("refusing to serve open")),
        "expected InvalidInput refusing to serve open, got {unauth_err:?}"
    );

    // 2. Empty/whitespace static bearer token MUST refuse to start.
    let empty_tok_err = Arc::new(
        McpServer::new(Arc::new(TestMakefastOps::new())).with_bearer_token("   \t\n  "),
    )
    .start_http_server(bind)
    .await
    .expect_err("whitespace MCP bearer token must refuse to start");
    assert!(matches!(empty_tok_err, ForgeMcpError::InvalidInput(_)));

    // 3. OAuth Protected Resource Metadata without a token validator MUST refuse to start.
    let oauth_no_validator_err = Arc::new(
        McpServer::new(Arc::new(TestMakefastOps::new())).with_oauth_resource_metadata(
            "https://idp.acme.example",
            "https://mcp.acme.example/mcp",
        ),
    )
    .start_http_server(bind)
    .await
    .expect_err("MCP HTTP server with OAuth metadata but no validator must refuse to start");
    assert!(
        matches!(oauth_no_validator_err, ForgeMcpError::InvalidInput(ref msg) if msg.contains("requires a token validator")),
        "expected validator requirement error, got {oauth_no_validator_err:?}"
    );

    // Even if a static token is set alongside OAuth metadata, missing validator still refuses to start.
    let oauth_static_only_err = Arc::new(
        McpServer::new(Arc::new(TestMakefastOps::new()))
            .with_bearer_token("static-ci-tok")
            .with_oauth_resource_metadata(
                "https://idp.acme.example",
                "https://mcp.acme.example/mcp",
            ),
    )
    .start_http_server(bind)
    .await
    .expect_err("OAuth metadata without validator must refuse to start");
    assert!(matches!(
        oauth_static_only_err,
        ForgeMcpError::InvalidInput(_)
    ));

    // 4. Installing `with_async_bearer_validator` allows startup, keeps RFC 9728 discovery public,
    //    rejects unauthenticated/forged requests with 401 + WWW-Authenticate resource_metadata,
    //    and accepts valid async-verified tokens.
    let server = Arc::new(
        McpServer::new(Arc::new(TestMakefastOps::new()))
            .with_oauth_resource_metadata(
                "https://idp.acme.example",
                "https://mcp.acme.example/mcp",
            )
            .with_async_bearer_validator(|token: String| async move {
                tokio::task::yield_now().await;
                token == "valid-async-oauth-jwt-token"
            }),
    );
    let handle = server
        .start_http_server(bind)
        .await
        .expect("start MCP HTTP server with async validator");
    let addr = handle.local_addr();
    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build_http();

    // Public RFC 9728 discovery endpoint works without Authorization
    let prm_resp = client
        .request(
            Request::builder()
                .method(Method::GET)
                .uri(format!(
                    "http://{addr}/.well-known/oauth-protected-resource"
                ))
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(prm_resp.status(), StatusCode::OK);

    let rpc_body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/list"
    })
    .to_string();

    // Missing Authorization -> 401 with RFC 9728 WWW-Authenticate resource_metadata
    let unauth_resp = client
        .request(
            Request::builder()
                .method(Method::POST)
                .uri(format!("http://{addr}/mcp"))
                .header("content-type", "application/json")
                .body(Full::new(Bytes::from(rpc_body.clone())))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauth_resp.status(), StatusCode::UNAUTHORIZED);
    let www_auth = unauth_resp
        .headers()
        .get("www-authenticate")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        www_auth.contains("Bearer")
            && www_auth.contains("https://mcp.acme.example/.well-known/oauth-protected-resource"),
        "unexpected WWW-Authenticate header: {www_auth}"
    );

    // Forged token -> 401
    let forged_resp = client
        .request(
            Request::builder()
                .method(Method::POST)
                .uri(format!("http://{addr}/mcp"))
                .header("content-type", "application/json")
                .header("authorization", "Bearer forged-invalid-jwt")
                .body(Full::new(Bytes::from(rpc_body.clone())))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(forged_resp.status(), StatusCode::UNAUTHORIZED);

    // Valid async-verified token -> 200 OK
    let ok_resp = client
        .request(
            Request::builder()
                .method(Method::POST)
                .uri(format!("http://{addr}/mcp"))
                .header("content-type", "application/json")
                .header("authorization", "Bearer valid-async-oauth-jwt-token")
                .body(Full::new(Bytes::from(rpc_body)))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok_resp.status(), StatusCode::OK);

    handle.shutdown().await;
}
