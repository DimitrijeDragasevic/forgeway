use std::collections::BTreeMap;

use fw_protocol::{
    AlertSource, AppConfig, AppDatabase, AppService, ApprovalConfig, ApprovalMode,
    BehavioralDiffKind, BrowserPolicyConfig, BrowserProofReport, BrowserRouteProof, CloudProvider,
    DatabaseSpec, DbLockProof, DsseEnvelope, DsseSignature, EndpointDelta, ExternalCheckSignal,
    FlakeVerdict, ForgewayConfig, ForkComputeMode, ForkObjectEdge, ForkObjectKind, ForkObjectNode,
    ForkPolicyConfig, ForkStandinRule, ForkTopologyGraph, GateAction, GateDecision, HttpMessage,
    IacBlastRadiusReport, IacConfig, IacEngineKind, IncidentAlert, OutboundCall, ProjectConfig,
    ProofBundleInput, RecordedExchange, ReplayCorpus, ReplayDiagramNode, ReplayFlowHop,
    ReplayPolicyConfig, ReplayTimelineSession, ResourceActionCounts, RiskLevel, ServiceSpec,
    SignedAuditReceipt, SqlLintFinding, SqlMigrationLintReport, StorageBackendPreference,
    TriForkProofReport,
};
use proptest::prelude::*;
use serde::{de::DeserializeOwned, Serialize};

fn arb_non_empty_ident() -> impl Strategy<Value = String> {
    "[a-z][a-z0-9_-]{0,19}".prop_map(|s| s)
}

fn arb_path_str() -> impl Strategy<Value = String> {
    "/[a-z0-9_/-]{0,24}".prop_map(|s| s)
}

fn arb_safe_text() -> impl Strategy<Value = String> {
    "[a-zA-Z0-9 _.:/@-]{1,32}".prop_map(|s| s)
}

fn arb_hex_str(len: usize) -> impl Strategy<Value = String> {
    proptest::collection::vec(prop::sample::select(b"0123456789abcdef".to_vec()), len)
        .prop_map(|bytes| String::from_utf8(bytes).expect("ascii hex"))
}

fn arb_rfc3339() -> impl Strategy<Value = String> {
    (
        2020u32..=2030u32,
        1u32..=12u32,
        1u32..=28u32,
        0u32..=23u32,
        0u32..=59u32,
        0u32..=59u32,
    )
        .prop_map(|(y, mo, d, h, mi, s)| format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z"))
}

/// Finite, exact-decimal `f64` values that round-trip cleanly across JSON and TOML.
fn arb_exact_f64() -> impl Strategy<Value = f64> {
    (-100_000i32..=100_000i32).prop_map(|n| (n as f64) * 0.25)
}

/// `u64` values within `0..=i64::MAX` so TOML (signed 64-bit integer) round-trips losslessly.
fn arb_toml_u64() -> impl Strategy<Value = u64> {
    0u64..=(i64::MAX as u64)
}

fn arb_cloud_provider() -> impl Strategy<Value = CloudProvider> {
    prop_oneof![
        Just(CloudProvider::Aws),
        Just(CloudProvider::Gcp),
        Just(CloudProvider::Azure),
    ]
}

fn arb_approval_mode() -> impl Strategy<Value = ApprovalMode> {
    prop_oneof![
        Just(ApprovalMode::Shadow),
        Just(ApprovalMode::Ask),
        Just(ApprovalMode::Auto),
        Just(ApprovalMode::Propose),
    ]
}

fn arb_storage_backend_pref() -> impl Strategy<Value = StorageBackendPreference> {
    prop_oneof![
        Just(StorageBackendPreference::Auto),
        Just(StorageBackendPreference::Btrfs),
        Just(StorageBackendPreference::Zfs),
        Just(StorageBackendPreference::Apfs),
        Just(StorageBackendPreference::XfsReflink),
        Just(StorageBackendPreference::Copy),
    ]
}

fn arb_fork_compute_mode() -> impl Strategy<Value = ForkComputeMode> {
    prop_oneof![
        Just(ForkComputeMode::Auto),
        Just(ForkComputeMode::Process),
        Just(ForkComputeMode::Criu),
        Just(ForkComputeMode::Firecracker),
        Just(ForkComputeMode::Cluster),
    ]
}

fn arb_iac_engine_kind() -> impl Strategy<Value = IacEngineKind> {
    prop_oneof![
        Just(IacEngineKind::OpenTofu),
        Just(IacEngineKind::Terraform)
    ]
}

fn arb_risk_level() -> impl Strategy<Value = RiskLevel> {
    prop_oneof![
        Just(RiskLevel::Low),
        Just(RiskLevel::Medium),
        Just(RiskLevel::High),
        Just(RiskLevel::Critical),
    ]
}

fn arb_gate_action() -> impl Strategy<Value = GateAction> {
    prop_oneof![
        Just(GateAction::ShadowReportOnly),
        Just(GateAction::ProposeOnly),
        Just(GateAction::AwaitHumanApproval),
        Just(GateAction::AutoMergeAllowed),
        Just(GateAction::BlockedFailedChecks),
        Just(GateAction::BlockedSelfApproval),
    ]
}

fn arb_alert_source() -> impl Strategy<Value = AlertSource> {
    prop_oneof![
        Just(AlertSource::PagerDuty),
        Just(AlertSource::Datadog),
        Just(AlertSource::OpenTelemetry),
        Just(AlertSource::Generic),
    ]
}

fn arb_diff_kind() -> impl Strategy<Value = BehavioralDiffKind> {
    prop_oneof![
        Just(BehavioralDiffKind::StatusChanged),
        Just(BehavioralDiffKind::JsonFieldAdded),
        Just(BehavioralDiffKind::JsonFieldRemoved),
        Just(BehavioralDiffKind::JsonTypeChanged),
        Just(BehavioralDiffKind::JsonValueChanged),
        Just(BehavioralDiffKind::BodyTextChanged),
        Just(BehavioralDiffKind::SqlQueryRegression),
    ]
}

fn arb_flake_verdict() -> impl Strategy<Value = FlakeVerdict> {
    prop_oneof![
        Just(FlakeVerdict::DeterministicPass),
        Just(FlakeVerdict::TrueCandidateRegression),
        Just(FlakeVerdict::PreExistingBaseFlake),
    ]
}

fn arb_string_map(max_len: usize) -> impl Strategy<Value = BTreeMap<String, String>> {
    proptest::collection::btree_map(arb_non_empty_ident(), arb_safe_text(), 0..=max_len)
}

fn arb_approval_config() -> impl Strategy<Value = ApprovalConfig> {
    (
        arb_approval_mode(),
        any::<bool>(),
        proptest::collection::btree_map(arb_non_empty_ident(), arb_approval_mode(), 0..=6),
    )
        .prop_map(
            |(mode, require_distinct_approver, overrides)| ApprovalConfig {
                mode,
                require_distinct_approver,
                overrides,
            },
        )
}

fn arb_fork_standin_rule() -> impl Strategy<Value = ForkStandinRule> {
    (
        arb_safe_text(),
        arb_path_str(),
        200u16..=599u16,
        prop_oneof![
            Just("application/json".to_string()),
            Just("text/plain".to_string())
        ],
        arb_safe_text(),
    )
        .prop_map(
            |(host_pattern, path_prefix, status, content_type, body)| ForkStandinRule {
                host_pattern,
                path_prefix,
                status,
                content_type,
                body,
            },
        )
}

fn arb_fork_policy_config() -> impl Strategy<Value = ForkPolicyConfig> {
    (
        arb_storage_backend_pref(),
        arb_fork_compute_mode(),
        proptest::option::of(arb_path_str()),
        proptest::option::of(arb_path_str()),
        proptest::option::of(arb_path_str()),
        any::<bool>(),
        arb_toml_u64(),
        proptest::collection::vec(arb_fork_standin_rule(), 0..=3),
    )
        .prop_map(
            |(
                backend,
                compute,
                data_dir,
                target_root,
                golden_parent_path,
                mask_pii,
                max_lock_ms,
                standin_rules,
            )| ForkPolicyConfig {
                backend,
                compute,
                data_dir,
                target_root,
                golden_parent_path,
                mask_pii,
                max_lock_ms,
                standin_rules,
            },
        )
}

fn arb_project_config() -> impl Strategy<Value = ProjectConfig> {
    (
        arb_non_empty_ident(),
        arb_non_empty_ident(),
        proptest::option::of(arb_cloud_provider()),
    )
        .prop_map(|(name, default_branch, cloud)| ProjectConfig {
            name,
            default_branch,
            cloud,
        })
}

fn arb_iac_config() -> impl Strategy<Value = IacConfig> {
    (
        proptest::option::of(arb_iac_engine_kind()),
        arb_non_empty_ident(),
        proptest::option::of(arb_path_str()),
        proptest::collection::vec(arb_non_empty_ident(), 0..=3),
        proptest::collection::vec(arb_safe_text(), 0..=3),
        proptest::option::of(prop_oneof![
            Just("15m".to_string()),
            Just("45m".to_string())
        ]),
    )
        .prop_map(
            |(engine, dir, binary, var_files, backend_config, timeout)| IacConfig {
                engine,
                dir,
                binary,
                var_files,
                backend_config,
                timeout,
            },
        )
}

fn arb_app_service() -> impl Strategy<Value = AppService> {
    (
        arb_non_empty_ident(),
        arb_non_empty_ident(),
        proptest::option::of(arb_non_empty_ident()),
        proptest::option::of(arb_non_empty_ident()),
        proptest::option::of(arb_safe_text()),
    )
        .prop_map(
            |(name, df, compose_file, compose_service, image)| AppService {
                name,
                dockerfile: Some(format!("{df}/Dockerfile")),
                compose_file,
                compose_service,
                image,
            },
        )
}

fn arb_app_database() -> impl Strategy<Value = AppDatabase> {
    (
        arb_non_empty_ident(),
        prop_oneof![
            Just("postgres".to_string()),
            Just("mysql".to_string()),
            Just("redis".to_string())
        ],
        arb_non_empty_ident(),
        proptest::option::of(arb_non_empty_ident()),
        proptest::option::of(arb_non_empty_ident()),
    )
        .prop_map(
            |(name, engine, tag, compose_file, compose_service)| AppDatabase {
                name,
                engine: engine.clone(),
                image: Some(format!("{engine}:{tag}")),
                compose_file,
                compose_service,
            },
        )
}

fn arb_app_config() -> impl Strategy<Value = AppConfig> {
    (
        proptest::collection::vec(arb_app_service(), 0..=2),
        proptest::collection::vec(arb_app_database(), 0..=2),
    )
        .prop_map(|(services, databases)| AppConfig {
            services,
            databases,
        })
}

fn arb_database_spec() -> impl Strategy<Value = DatabaseSpec> {
    (
        prop_oneof![Just("postgres".to_string()), Just("mysql".to_string())],
        1024u16..=65535u16,
        proptest::option::of(arb_path_str()),
        proptest::option::of(arb_path_str()),
    )
        .prop_map(|(engine, port, data_dir, migrations_dir)| DatabaseSpec {
            engine,
            port,
            data_dir,
            migrations_dir,
        })
}

fn arb_service_spec() -> impl Strategy<Value = ServiceSpec> {
    (
        arb_non_empty_ident(),
        arb_safe_text(),
        1024u16..=65535u16,
        arb_path_str(),
        arb_string_map(3),
    )
        .prop_map(|(name, command, port, health_path, env)| ServiceSpec {
            name,
            command,
            port,
            health_path,
            env,
        })
}

fn arb_replay_policy_config() -> impl Strategy<Value = ReplayPolicyConfig> {
    (
        0i64..=100i64,
        any::<bool>(),
        any::<bool>(),
        proptest::collection::vec(arb_non_empty_ident(), 0..=4),
    )
        .prop_map(
            |(
                max_added_queries_per_req,
                fail_on_5xx_increase,
                fail_on_schema_break,
                ignore_headers,
            )| {
                ReplayPolicyConfig {
                    max_added_queries_per_req,
                    fail_on_5xx_increase,
                    fail_on_schema_break,
                    ignore_headers,
                    canonical_json_matching: false,
                }
            },
        )
}

fn arb_browser_policy_config() -> impl Strategy<Value = BrowserPolicyConfig> {
    (
        proptest::option::of(arb_path_str()),
        320u32..=3840u32,
        240u32..=2160u32,
        arb_toml_u64(),
        0u64..=100_000u64,
        proptest::collection::vec(arb_path_str(), 0..=3),
    )
        .prop_map(
            |(binary_path, viewport_width, viewport_height, seed, max_pixel_diff, routes)| {
                BrowserPolicyConfig {
                    binary_path,
                    viewport_width,
                    viewport_height,
                    seed,
                    max_pixel_diff,
                    routes,
                }
            },
        )
}

fn arb_forgeway_config() -> impl Strategy<Value = ForgewayConfig> {
    (
        arb_project_config(),
        arb_iac_config(),
        arb_approval_config(),
        arb_app_config(),
        arb_fork_policy_config(),
        proptest::option::of(arb_database_spec()),
        proptest::collection::vec(arb_service_spec(), 0..=2),
        arb_replay_policy_config(),
        arb_browser_policy_config(),
    )
        .prop_map(
            |(project, iac, approval, app, fork, database, services, replay, browser)| {
                ForgewayConfig {
                    project,
                    iac,
                    approval,
                    app,
                    fork,
                    database,
                    services,
                    replay,
                    browser,
                    aws: Default::default(),
                    genai: Default::default(),
                    verify: Default::default(),
                    invariants: Vec::new(),
                }
            },
        )
}

fn arb_http_message() -> impl Strategy<Value = HttpMessage> {
    (
        proptest::option::of(prop_oneof![
            Just("GET".to_string()),
            Just("POST".to_string()),
            Just("PUT".to_string()),
            Just("DELETE".to_string()),
        ]),
        proptest::option::of(arb_path_str()),
        proptest::option::of(100u16..=599u16),
        arb_string_map(4),
        arb_safe_text(),
    )
        .prop_map(|(method, path, status, headers, body_utf8)| HttpMessage {
            method,
            path,
            status,
            headers,
            body_utf8,
        })
}

fn arb_outbound_call() -> impl Strategy<Value = OutboundCall> {
    (
        arb_non_empty_ident().prop_map(|h| format!("https://{h}.example.com")),
        prop_oneof![Just("GET".to_string()), Just("POST".to_string())],
        arb_path_str(),
        arb_hex_str(64),
        200u16..=599u16,
        arb_string_map(3),
        arb_safe_text(),
    )
        .prop_map(
            |(
                target_origin,
                method,
                path_and_query,
                request_body_sha256,
                status,
                response_headers,
                response_body_utf8,
            )| OutboundCall {
                target_origin,
                method,
                path_and_query,
                request_body_sha256,
                status,
                response_headers,
                response_body_utf8,
            },
        )
}

fn arb_recorded_exchange() -> impl Strategy<Value = RecordedExchange> {
    (
        arb_non_empty_ident(),
        arb_rfc3339(),
        arb_http_message(),
        arb_http_message(),
        proptest::collection::vec(arb_outbound_call(), 0..=2),
        proptest::option::of(0u64..=10_000u64),
    )
        .prop_map(
            |(
                exchange_id,
                recorded_at_utc,
                inbound_request,
                recorded_response,
                outbound_calls,
                sql_query_count,
            )| RecordedExchange {
                exchange_id,
                recorded_at_utc,
                inbound_request,
                recorded_response,
                outbound_calls,
                sql_query_count,
            },
        )
}

fn arb_replay_corpus() -> impl Strategy<Value = ReplayCorpus> {
    (
        arb_non_empty_ident(),
        arb_rfc3339(),
        any::<bool>(),
        proptest::collection::vec(arb_recorded_exchange(), 0..=3),
    )
        .prop_map(
            |(corpus_id, created_at_utc, pii_scrubbed, exchanges)| ReplayCorpus {
                corpus_id,
                created_at_utc,
                pii_scrubbed,
                exchanges,
            },
        )
}

fn arb_endpoint_delta() -> impl Strategy<Value = EndpointDelta> {
    (
        arb_non_empty_ident(),
        prop_oneof![Just("GET".to_string()), Just("POST".to_string())],
        arb_path_str(),
        200u16..=599u16,
        200u16..=599u16,
        arb_diff_kind(),
        arb_non_empty_ident().prop_map(|k| format!("$.{k}")),
        arb_safe_text(),
        arb_safe_text(),
        any::<bool>(),
    )
        .prop_map(
            |(
                exchange_id,
                method,
                path,
                base_status,
                candidate_status,
                kind,
                json_path,
                base_summary,
                candidate_summary,
                is_breaking,
            )| EndpointDelta {
                exchange_id,
                method,
                path,
                base_status,
                candidate_status,
                kind,
                json_path,
                base_summary,
                candidate_summary,
                is_breaking,
            },
        )
}

fn arb_db_lock_proof() -> impl Strategy<Value = DbLockProof> {
    (
        0usize..=20usize,
        0u64..=5_000u64,
        1u64..=5_000u64,
        0u64..=100u64,
        any::<bool>(),
    )
        .prop_map(
            |(
                migration_files_applied,
                max_access_exclusive_ms,
                max_allowed_lock_ms,
                blocked_queries_observed,
                passed,
            )| DbLockProof {
                migration_files_applied,
                max_access_exclusive_ms,
                max_allowed_lock_ms,
                blocked_queries_observed,
                passed,
            },
        )
}

fn arb_tri_fork_report() -> impl Strategy<Value = TriForkProofReport> {
    (
        0usize..=100usize,
        0usize..=100usize,
        proptest::collection::vec(arb_non_empty_ident().prop_map(|k| format!("$.{k}")), 0..=3),
        proptest::collection::vec(arb_endpoint_delta(), 0..=2),
        0usize..=10usize,
        0usize..=10usize,
        0usize..=10usize,
        0u64..=1_000u64,
        0u64..=1_000u64,
        proptest::option::of(arb_db_lock_proof()),
        any::<bool>(),
    )
        .prop_map(
            |(
                total_exchanges,
                identical_count,
                auto_masked_noise_paths,
                deltas,
                breaking_deltas,
                base_5xx_count,
                candidate_5xx_count,
                base_sql_queries,
                candidate_sql_queries,
                db_lock_proof,
                passed,
            )| TriForkProofReport {
                total_exchanges,
                identical_count,
                auto_masked_noise_paths,
                deltas,
                breaking_deltas,
                base_5xx_count,
                candidate_5xx_count,
                base_sql_queries,
                candidate_sql_queries,
                db_lock_proof,
                passed,
            },
        )
}

fn arb_browser_route_proof() -> impl Strategy<Value = BrowserRouteProof> {
    (
        arb_path_str(),
        arb_hex_str(64),
        arb_hex_str(64),
        arb_hex_str(64),
        arb_hex_str(64),
        0u64..=10_000u64,
        0usize..=20usize,
        0usize..=20usize,
        arb_flake_verdict(),
    )
        .prop_map(
            |(
                route,
                base_dom_sha256,
                candidate_dom_sha256,
                base_png_sha256,
                candidate_png_sha256,
                diff_pixels,
                console_errors_added,
                unmatched_network_requests,
                verdict,
            )| BrowserRouteProof {
                route,
                base_dom_sha256,
                candidate_dom_sha256,
                base_png_sha256,
                candidate_png_sha256,
                diff_pixels,
                console_errors_added,
                unmatched_network_requests,
                verdict,
            },
        )
}

fn arb_browser_proof_report() -> impl Strategy<Value = BrowserProofReport> {
    (
        arb_toml_u64(),
        (320u32..=2560u32, 240u32..=1440u32),
        0usize..=20usize,
        0usize..=20usize,
        0usize..=5usize,
        0usize..=5usize,
        proptest::collection::vec(arb_browser_route_proof(), 0..=2),
        any::<bool>(),
    )
        .prop_map(
            |(
                seed,
                viewport,
                routes_checked,
                pixel_identical_routes,
                true_regressions,
                flakes_quarantined,
                route_proofs,
                passed,
            )| BrowserProofReport {
                seed,
                viewport,
                routes_checked,
                pixel_identical_routes,
                true_regressions,
                flakes_quarantined,
                route_proofs,
                passed,
            },
        )
}

fn arb_iac_report() -> impl Strategy<Value = IacBlastRadiusReport> {
    (
        prop_oneof![Just("opentofu".to_string()), Just("terraform".to_string())],
        (
            0usize..=20,
            0usize..=20,
            0usize..=20,
            0usize..=20,
            0usize..=20,
        ),
        proptest::collection::vec(arb_non_empty_ident(), 0..=2),
        proptest::collection::vec(arb_non_empty_ident(), 0..=2),
        arb_risk_level(),
        any::<bool>(),
    )
        .prop_map(
            |(
                engine,
                (create, update, replace, delete, no_op),
                destructive_resources,
                iam_or_network_changes,
                risk_floor,
                passed_policy,
            )| IacBlastRadiusReport {
                engine,
                actions: ResourceActionCounts {
                    create,
                    update,
                    replace,
                    delete,
                    no_op,
                },
                destructive_resources,
                iam_or_network_changes,
                risk_floor,
                passed_policy,
            },
        )
}

fn arb_sql_lint_report() -> impl Strategy<Value = SqlMigrationLintReport> {
    let finding = (
        arb_non_empty_ident().prop_map(|n| format!("{n}.sql")),
        0usize..=20usize,
        prop_oneof![
            Just("FW-SQL-001".to_string()),
            Just("FW-SQL-002".to_string()),
            Just("FW-SQL-003".to_string()),
            Just("FW-SQL-005".to_string()),
        ],
        arb_risk_level(),
        arb_safe_text(),
    )
        .prop_map(
            |(file, statement_index, rule_id, severity, message)| SqlLintFinding {
                file,
                statement_index,
                rule_id,
                severity,
                message,
            },
        );

    (
        0usize..=10usize,
        0usize..=50usize,
        proptest::collection::vec(finding, 0..=2),
        arb_risk_level(),
        any::<bool>(),
    )
        .prop_map(
            |(files_checked, statements_checked, findings, risk_floor, passed)| {
                SqlMigrationLintReport {
                    files_checked,
                    statements_checked,
                    findings,
                    risk_floor,
                    passed,
                }
            },
        )
}

fn arb_external_signal() -> impl Strategy<Value = ExternalCheckSignal> {
    (
        arb_non_empty_ident(),
        any::<bool>(),
        proptest::option::of(arb_risk_level()),
        arb_safe_text(),
    )
        .prop_map(
            |(source, passed, raised_risk, summary)| ExternalCheckSignal {
                source,
                passed,
                raised_risk,
                summary,
            },
        )
}

fn arb_proof_bundle_input() -> impl Strategy<Value = ProofBundleInput> {
    (
        (
            arb_non_empty_ident().prop_map(|r| format!("acme/{r}")),
            proptest::option::of(arb_toml_u64()),
            arb_hex_str(40),
            arb_hex_str(40),
            proptest::option::of(arb_non_empty_ident()),
            proptest::option::of(arb_non_empty_ident()),
            arb_non_empty_ident(),
            proptest::option::of(arb_non_empty_ident()),
        ),
        (
            proptest::option::of(arb_tri_fork_report()),
            proptest::option::of(arb_browser_proof_report()),
            proptest::option::of(arb_iac_report()),
            proptest::option::of(arb_sql_lint_report()),
            proptest::collection::vec(arb_external_signal(), 0..=2),
        ),
    )
        .prop_map(
            |(
                (
                    repo,
                    pr_number,
                    base_commit,
                    candidate_commit,
                    change_category,
                    environment,
                    triggering_actor,
                    approving_actor,
                ),
                (tri_fork, browser, iac, sql_lint, external_signals),
            )| ProofBundleInput {
                repo,
                pr_number,
                base_commit,
                candidate_commit,
                change_category,
                environment,
                triggering_actor,
                approving_actor,
                tri_fork,
                browser,
                iac,
                sql_lint,
                external_signals,
            },
        )
}

fn arb_gate_decision() -> impl Strategy<Value = GateDecision> {
    (
        arb_approval_mode(),
        arb_risk_level(),
        any::<bool>(),
        any::<bool>(),
        arb_gate_action(),
        proptest::collection::vec(arb_safe_text(), 0..=4),
    )
        .prop_map(
            |(
                effective_mode,
                computed_risk,
                checks_passed,
                distinct_approver_satisfied,
                action,
                reasons,
            )| GateDecision {
                effective_mode,
                computed_risk,
                checks_passed,
                distinct_approver_satisfied,
                action,
                reasons,
            },
        )
}

fn arb_signed_audit_receipt() -> impl Strategy<Value = SignedAuditReceipt> {
    let sig = (arb_non_empty_ident(), arb_safe_text())
        .prop_map(|(keyid, sig_base64)| DsseSignature { keyid, sig_base64 });
    let envelope = (
        Just("application/vnd.in-toto+json".to_string()),
        arb_safe_text(),
        proptest::collection::vec(sig, 1..=3),
    )
        .prop_map(|(payload_type, payload_base64, signatures)| DsseEnvelope {
            payload_type,
            payload_base64,
            signatures,
        });

    (
        arb_hex_str(16).prop_map(|h| format!("rcpt-{h}")),
        arb_rfc3339(),
        arb_hex_str(64),
        proptest::collection::vec(arb_non_empty_ident(), 0..=3),
        arb_gate_decision(),
        envelope,
    )
        .prop_map(
            |(
                receipt_id,
                created_at_utc,
                statement_sha256,
                compliance_controls,
                decision,
                envelope,
            )| SignedAuditReceipt {
                receipt_id,
                created_at_utc,
                statement_sha256,
                compliance_controls,
                decision,
                envelope,
            },
        )
}

fn arb_incident_alert() -> impl Strategy<Value = IncidentAlert> {
    (
        arb_non_empty_ident(),
        arb_alert_source(),
        arb_non_empty_ident(),
        arb_safe_text(),
        arb_rfc3339(),
        proptest::option::of(arb_path_str()),
        proptest::option::of(arb_exact_f64()),
        arb_string_map(4),
    )
        .prop_map(
            |(
                incident_id,
                source,
                service,
                title,
                triggered_at_utc,
                failing_route,
                error_rate_pct,
                metadata,
            )| IncidentAlert {
                incident_id,
                source,
                service,
                title,
                triggered_at_utc,
                failing_route,
                error_rate_pct,
                metadata,
            },
        )
}

fn assert_json_roundtrip<T: Serialize + DeserializeOwned>(value: &T) {
    let json = serde_json::to_string(value).expect("serialize JSON");
    let decoded: T = serde_json::from_str(&json).expect("deserialize JSON");
    let orig_val = serde_json::to_value(value).expect("orig to Value");
    let dec_val = serde_json::to_value(&decoded).expect("decoded to Value");
    assert_eq!(orig_val, dec_val, "JSON round-trip mismatch");
}

fn assert_toml_direct_roundtrip<T: Serialize + DeserializeOwned>(value: &T) {
    let toml_str = toml::to_string_pretty(value).expect("serialize TOML");
    let decoded: T = toml::from_str(&toml_str).expect("deserialize TOML");
    let orig_val = serde_json::to_value(value).expect("orig to Value");
    let dec_val = serde_json::to_value(&decoded).expect("decoded to Value");
    assert_eq!(orig_val, dec_val, "TOML round-trip mismatch");
}

/// Converts via `toml::Value` first so structs whose Rust field order places a
/// table/array-of-tables before a scalar field still emit valid TOML tables.
fn assert_toml_value_roundtrip<T: Serialize + DeserializeOwned>(value: &T) {
    let tv = toml::Value::try_from(value).expect("serialize to toml::Value");
    let toml_str = toml::to_string_pretty(&tv).expect("format TOML string");
    let decoded: T = toml::from_str(&toml_str).expect("deserialize from TOML");
    let orig_val = serde_json::to_value(value).expect("orig to Value");
    let dec_val = serde_json::to_value(&decoded).expect("decoded to Value");
    assert_eq!(orig_val, dec_val, "TOML value round-trip mismatch");
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    #[test]
    fn prop_forgeway_config_json_and_toml_roundtrip(cfg in arb_forgeway_config()) {
        assert_json_roundtrip(&cfg);

        let toml_str = cfg.to_toml_pretty().expect("ForgewayConfig::to_toml_pretty");
        let parsed = ForgewayConfig::from_toml_str(&toml_str)
            .expect("ForgewayConfig::from_toml_str");
        let orig_val = serde_json::to_value(&cfg).expect("orig to Value");
        let parsed_val = serde_json::to_value(&parsed).expect("parsed to Value");
        prop_assert_eq!(orig_val, parsed_val);
    }

    #[test]
    fn prop_approval_config_json_and_toml_roundtrip(cfg in arb_approval_config()) {
        assert_json_roundtrip(&cfg);
        assert_toml_direct_roundtrip(&cfg);
    }

    #[test]
    fn prop_fork_policy_config_json_and_toml_roundtrip(cfg in arb_fork_policy_config()) {
        assert_json_roundtrip(&cfg);
        assert_toml_direct_roundtrip(&cfg);
    }

    #[test]
    fn prop_proof_bundle_input_json_and_toml_roundtrip(bundle in arb_proof_bundle_input()) {
        assert_json_roundtrip(&bundle);
        assert_toml_value_roundtrip(&bundle);
    }

    #[test]
    fn prop_signed_audit_receipt_json_and_toml_roundtrip(receipt in arb_signed_audit_receipt()) {
        assert_json_roundtrip(&receipt);
        assert_toml_direct_roundtrip(&receipt);
    }

    #[test]
    fn prop_incident_alert_json_and_toml_roundtrip(alert in arb_incident_alert()) {
        assert_json_roundtrip(&alert);
        assert_toml_direct_roundtrip(&alert);
    }

    #[test]
    fn prop_recorded_exchange_json_and_toml_roundtrip(exchange in arb_recorded_exchange()) {
        assert_json_roundtrip(&exchange);
        assert_toml_value_roundtrip(&exchange);
    }

    #[test]
    fn prop_replay_corpus_json_and_toml_roundtrip(corpus in arb_replay_corpus()) {
        assert_json_roundtrip(&corpus);
        assert_toml_value_roundtrip(&corpus);
    }

    #[test]
    fn prop_fork_topology_and_replay_timeline_json_roundtrip(
        obj_id in arb_non_empty_ident(),
        svc_name in arb_non_empty_ident(),
        route in arb_path_str(),
        ts in arb_rfc3339(),
        status in 200u16..=599u16,
    ) {
        let graph = ForkTopologyGraph {
            nodes: vec![
                ForkObjectNode {
                    object_id: format!("src-{obj_id}"),
                    fork_id: None,
                    name: "golden-parent".to_string(),
                    kind: ForkObjectKind::SourceSnapshot,
                    parent_id: None,
                    source_label: "/var/lib/forgeway/golden".to_string(),
                    status: "ready".to_string(),
                    endpoint_or_path: Some("/var/lib/forgeway/golden".to_string()),
                    metadata: BTreeMap::new(),
                },
                ForkObjectNode {
                    object_id: obj_id.clone(),
                    fork_id: Some(format!("fork-{obj_id}")),
                    name: svc_name.clone(),
                    kind: ForkObjectKind::Service,
                    parent_id: Some(format!("src-{obj_id}")),
                    source_label: "golden-parent".to_string(),
                    status: "sealed".to_string(),
                    endpoint_or_path: Some("http://127.0.0.1:4100".to_string()),
                    metadata: BTreeMap::from([("backend".to_string(), "apfs_clone".to_string())]),
                },
            ],
            edges: vec![ForkObjectEdge {
                from_id: format!("src-{obj_id}"),
                to_id: obj_id.clone(),
                relation: "cow_clone".to_string(),
            }],
        };
        assert_json_roundtrip(&graph);

        let session = ReplayTimelineSession {
            session_id: format!("sess-{obj_id}"),
            title: format!("Replay {svc_name}"),
            source: "replay_corpus".to_string(),
            created_at_utc: ts.clone(),
            pii_scrubbed: true,
            total_duration_ms: 42.5,
            linked_run_id: None,
            linked_fork_id: Some(format!("fork-{obj_id}")),
            nodes: vec![
                ReplayDiagramNode {
                    node_id: "client".to_string(),
                    label: "Ingress".to_string(),
                    role: "client".to_string(),
                    detail: None,
                },
                ReplayDiagramNode {
                    node_id: svc_name.clone(),
                    label: svc_name.clone(),
                    role: "service".to_string(),
                    detail: Some("HTTP/1.1".to_string()),
                },
            ],
            hops: vec![ReplayFlowHop {
                hop_id: "hop-1".to_string(),
                seq: 1,
                offset_ms: 0.0,
                duration_ms: 12.5,
                recorded_at_utc: ts,
                from_node: "client".to_string(),
                to_node: svc_name,
                protocol: "HTTP".to_string(),
                method: "GET".to_string(),
                route,
                status,
                sql_queries: 2,
                request_preview: None,
                response_preview: Some("{\"ok\":true}".to_string()),
                diff_note: None,
                ..Default::default()
            }],
            cpu_profile: None,
        };
        assert_json_roundtrip(&session);
    }

    #[test]
    fn prop_resolve_approval_mode_precedence_and_fallback(
        default_mode in arb_approval_mode(),
        env_key in arb_non_empty_ident(),
        env_mode in arb_approval_mode(),
        cat_key in arb_non_empty_ident(),
        cat_mode in arb_approval_mode(),
        unknown_env in "[a-z]{5,12}",
        unknown_cat in "[a-z]{5,12}",
    ) {
        prop_assume!(env_key != cat_key);
        prop_assume!(unknown_env != env_key && unknown_env != cat_key);
        prop_assume!(unknown_cat != env_key && unknown_cat != cat_key);

        let mut cfg = ForgewayConfig::named("prop-service");
        cfg.approval.mode = default_mode;
        cfg.approval.overrides.insert(env_key.clone(), env_mode);
        cfg.approval.overrides.insert(cat_key.clone(), cat_mode);

        // 1. Environment override always wins over both category override and default mode.
        prop_assert_eq!(
            cfg.resolve_approval_mode(Some(&cat_key), Some(&env_key)),
            env_mode
        );
        prop_assert_eq!(
            cfg.resolve_approval_mode(None, Some(&env_key)),
            env_mode
        );
        prop_assert_eq!(
            cfg.resolve_approval_mode(Some(&unknown_cat), Some(&env_key)),
            env_mode
        );

        // 2. Category override wins over default mode when environment is absent or unknown.
        prop_assert_eq!(
            cfg.resolve_approval_mode(Some(&cat_key), None),
            cat_mode
        );
        prop_assert_eq!(
            cfg.resolve_approval_mode(Some(&cat_key), Some(&unknown_env)),
            cat_mode
        );

        // 3. Unknown environment and unknown/absent category always fall back to default mode.
        prop_assert_eq!(
            cfg.resolve_approval_mode(None, Some(&unknown_env)),
            default_mode
        );
        prop_assert_eq!(
            cfg.resolve_approval_mode(Some(&unknown_cat), Some(&unknown_env)),
            default_mode
        );
        prop_assert_eq!(cfg.resolve_approval_mode(None, None), default_mode);
    }

    #[test]
    fn prop_forgeway_config_rejects_blank_project_name(
        ws in "[ \t\r\n]{0,8}",
        mode in arb_approval_mode(),
    ) {
        let mut cfg = ForgewayConfig::named("placeholder");
        cfg.project.name = ws;
        cfg.approval.mode = mode;
        let toml_str = cfg.to_toml_pretty().expect("serialize toml");
        prop_assert!(ForgewayConfig::from_toml_str(&toml_str).is_err());
    }
}
