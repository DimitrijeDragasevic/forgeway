//! Slice 10 comprehensive integration tests for `mf-rollout`:
//! 1. Progressive canary rollout evaluation (`Promote` -> `Rollback` on SLO breach) over
//!    live HTTP `start_slo_webhook_server` and live telemetry provider
//!    `start_slo_webhook_server_with_telemetry` / `SloWebhookServer`.
//! 2. `ReleaseFeedbackStore` recording a canary rollback linked to its offending PR and
//!    retrieving high-risk feedback hints for future code reviews.
//! 3. `SpeculativeMergeQueue::evaluate_batch_with_bisection` isolating a single bad PR out
//!    of a 4-PR speculative batch in `O(log N)` evaluations while merging the 3 clean PRs.
//! 4. `execute_impacted_tests_and_record_flakes` executing real shell test commands,
//!    detecting and automatically quarantining a same-SHA flaky test while gating
//!    deterministic regressions.
//! 5. Tri-cloud FinOps FOCUS 1.2 CSV ingestion & attribution across Azure (`Microsoft` +
//!    `Azure`), AWS, and GCP.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use http::StatusCode;
use http_body_util::{BodyExt, Empty};
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use mf_protocol::{CanaryDecisionKind, CloudProvider, MergeQueueEntryStatus, RiskLevel};
use mf_rollout::{
    canonical_cloud_provider_from_focus, execute_impacted_tests_and_record_flakes,
    ingest_focus_1_2_csv, provider_spend_usd, start_slo_webhook_server,
    start_slo_webhook_server_with_telemetry, CallbackSloTelemetryProvider, CanaryTelemetryWindow,
    FlakyTestStore, LayeredSloTelemetryProvider, ReleaseFeedbackStore, RolloutError,
    SloQueryResponse, SloWebhookServer, SpeculativeMergeQueue, TestQuarantineStatus,
    TiaTestCommand,
};

async fn query_slo(
    client: &Client<hyper_util::client::legacy::connect::HttpConnector, Empty<Bytes>>,
    addr: SocketAddr,
    service: &str,
) -> (StatusCode, Bytes) {
    let uri: http::Uri = format!("http://{addr}/api/v1/slo-query?service={service}")
        .parse()
        .expect("valid slo-query uri");
    let resp = client.get(uri).await.expect("GET /api/v1/slo-query");
    let status = resp.status();
    let body = resp
        .into_body()
        .collect()
        .await
        .expect("collect response body")
        .to_bytes();
    (status, body)
}

// ---------------------------------------------------------------------------
// 1. Progressive Canary Rollout (`Promote` -> `Rollback`) via Live HTTP SLO Webhook
// ---------------------------------------------------------------------------

#[tokio::test]
async fn progressive_canary_rollout_promotes_then_rolls_back_on_slo_breach_over_http() {
    let store: Arc<Mutex<BTreeMap<String, CanaryTelemetryWindow>>> =
        Arc::new(Mutex::new(BTreeMap::new()));

    // Step 1 (10% weight): healthy canary metrics -> Promote
    store.lock().expect("lock").insert(
        "orders-api".to_string(),
        CanaryTelemetryWindow {
            service: "orders-api".to_string(),
            step_weight_pct: 10,
            sample_count: 1_200,
            min_required_samples: 500,
            baseline_error_rate: 0.002,
            canary_error_rate: 0.003,
            max_error_rate_delta: 0.01,
            baseline_p99_ms: 80.0,
            canary_p99_ms: 88.0,
            max_p99_ratio: 1.25,
        },
    );

    let bind: SocketAddr = "127.0.0.1:0".parse().expect("valid bind addr");
    let handle = start_slo_webhook_server(bind, Arc::clone(&store))
        .await
        .expect("start_slo_webhook_server");
    let addr = handle.local_addr();
    let client: Client<_, Empty<Bytes>> = Client::builder(TokioExecutor::new()).build_http();

    let (status_10, body_10) = query_slo(&client, addr, "orders-api").await;
    assert_eq!(status_10, StatusCode::OK);
    let resp_10: SloQueryResponse = serde_json::from_slice(&body_10).expect("parse step 10%");
    assert!(resp_10.ok);
    assert!(resp_10.promote);
    assert!(!resp_10.rollback);
    assert_eq!(resp_10.evaluation.step_weight_pct, 10);
    assert_eq!(resp_10.evaluation.decision, CanaryDecisionKind::Promote);

    // Step 2 (50% weight): latency + error-rate SLO breach -> Rollback
    store.lock().expect("lock").insert(
        "orders-api".to_string(),
        CanaryTelemetryWindow {
            service: "orders-api".to_string(),
            step_weight_pct: 50,
            sample_count: 4_800,
            min_required_samples: 500,
            baseline_error_rate: 0.002,
            canary_error_rate: 0.031,
            max_error_rate_delta: 0.01,
            baseline_p99_ms: 80.0,
            canary_p99_ms: 175.0,
            max_p99_ratio: 1.25,
        },
    );

    let (status_50, body_50) = query_slo(&client, addr, "orders-api").await;
    assert_eq!(status_50, StatusCode::OK);
    let resp_50: SloQueryResponse = serde_json::from_slice(&body_50).expect("parse step 50%");
    assert!(!resp_50.ok);
    assert!(!resp_50.promote);
    assert!(resp_50.rollback);
    assert_eq!(resp_50.evaluation.step_weight_pct, 50);
    assert_eq!(resp_50.evaluation.decision, CanaryDecisionKind::Rollback);
    assert!(resp_50.evaluation.reason.contains("SLO breach"));

    handle.shutdown().await;
}

#[tokio::test]
async fn live_telemetry_slo_webhook_evaluates_dynamic_provider_and_static_fallback() {
    let call_counter = Arc::new(AtomicUsize::new(0));
    let counter_clone = Arc::clone(&call_counter);

    // Live provider transitions `payments-api` from Hold -> Promote -> Rollback across polls,
    // returns `Ok(None)` for `static-svc` (triggering static fallback), and `Err` for `broken-svc`.
    let live_provider = Arc::new(CallbackSloTelemetryProvider::new(move |service: &str| {
        match service {
            "payments-api" => {
                let tick = counter_clone.fetch_add(1, Ordering::SeqCst);
                let (weight, samples, canary_err, canary_p99) = match tick {
                    0 => (5, 100, 0.002, 50.0),     // Hold (100 < 500 samples)
                    1 => (25, 1_500, 0.003, 54.0),  // Promote
                    _ => (50, 3_000, 0.060, 210.0), // Rollback
                };
                Ok(Some(CanaryTelemetryWindow {
                    service: service.to_string(),
                    step_weight_pct: weight,
                    sample_count: samples,
                    min_required_samples: 500,
                    baseline_error_rate: 0.002,
                    canary_error_rate: canary_err,
                    max_error_rate_delta: 0.01,
                    baseline_p99_ms: 50.0,
                    canary_p99_ms: canary_p99,
                    max_p99_ratio: 1.30,
                }))
            }
            "broken-svc" => Err(RolloutError::InvalidInput(
                "simulated telemetry store unavailable".to_string(),
            )),
            _ => Ok(None),
        }
    }));

    let static_fallback: Arc<Mutex<BTreeMap<String, CanaryTelemetryWindow>>> =
        Arc::new(Mutex::new(BTreeMap::new()));
    static_fallback.lock().expect("lock").insert(
        "static-svc".to_string(),
        CanaryTelemetryWindow {
            service: "static-svc".to_string(),
            step_weight_pct: 100,
            sample_count: 1_000,
            min_required_samples: 200,
            baseline_error_rate: 0.001,
            canary_error_rate: 0.001,
            max_error_rate_delta: 0.01,
            baseline_p99_ms: 30.0,
            canary_p99_ms: 31.0,
            max_p99_ratio: 1.25,
        },
    );

    let layered = Arc::new(LayeredSloTelemetryProvider::new(
        live_provider,
        Arc::clone(&static_fallback),
    ));
    let bind: SocketAddr = "127.0.0.1:0".parse().expect("valid bind");
    let handle = start_slo_webhook_server_with_telemetry(bind, layered)
        .await
        .expect("start live telemetry SLO server");
    let addr = handle.local_addr();
    let client: Client<_, Empty<Bytes>> = Client::builder(TokioExecutor::new()).build_http();

    // Tick 0 -> Hold
    let (st0, b0) = query_slo(&client, addr, "payments-api").await;
    assert_eq!(st0, StatusCode::OK);
    let r0: SloQueryResponse = serde_json::from_slice(&b0).expect("parse tick 0");
    assert_eq!(r0.evaluation.decision, CanaryDecisionKind::Hold);
    assert!(!r0.ok && !r0.promote && !r0.rollback);

    // Tick 1 -> Promote
    let (st1, b1) = query_slo(&client, addr, "payments-api").await;
    assert_eq!(st1, StatusCode::OK);
    let r1: SloQueryResponse = serde_json::from_slice(&b1).expect("parse tick 1");
    assert_eq!(r1.evaluation.decision, CanaryDecisionKind::Promote);
    assert!(r1.ok && r1.promote && !r1.rollback);

    // Tick 2 -> Rollback
    let (st2, b2) = query_slo(&client, addr, "payments-api").await;
    assert_eq!(st2, StatusCode::OK);
    let r2: SloQueryResponse = serde_json::from_slice(&b2).expect("parse tick 2");
    assert_eq!(r2.evaluation.decision, CanaryDecisionKind::Rollback);
    assert!(!r2.ok && !r2.promote && r2.rollback);

    // Fallback to static snapshot for `static-svc`
    let (st_static, b_static) = query_slo(&client, addr, "static-svc").await;
    assert_eq!(st_static, StatusCode::OK);
    let r_static: SloQueryResponse = serde_json::from_slice(&b_static).expect("parse static");
    assert_eq!(r_static.evaluation.decision, CanaryDecisionKind::Promote);

    // Provider error -> 500
    let (st_err, _) = query_slo(&client, addr, "broken-svc").await;
    assert_eq!(st_err, StatusCode::INTERNAL_SERVER_ERROR);

    // Unknown service -> 404
    let (st_404, _) = query_slo(&client, addr, "unknown-svc").await;
    assert_eq!(st_404, StatusCode::NOT_FOUND);

    handle.shutdown().await;

    // Also smoke-test the `SloWebhookServer` builder API directly.
    let builder_handle = SloWebhookServer::from_callback(|svc| {
        if svc == "edge-gw" {
            Ok(Some(CanaryTelemetryWindow {
                service: svc.to_string(),
                step_weight_pct: 20,
                sample_count: 800,
                min_required_samples: 500,
                baseline_error_rate: 0.001,
                canary_error_rate: 0.001,
                max_error_rate_delta: 0.01,
                baseline_p99_ms: 20.0,
                canary_p99_ms: 21.0,
                max_p99_ratio: 1.25,
            }))
        } else {
            Ok(None)
        }
    })
    .with_static_fallback(static_fallback)
    .start(bind)
    .await
    .expect("start SloWebhookServer builder");
    let (st_edge, b_edge) = query_slo(&client, builder_handle.local_addr(), "edge-gw").await;
    assert_eq!(st_edge, StatusCode::OK);
    let r_edge: SloQueryResponse = serde_json::from_slice(&b_edge).expect("parse edge-gw");
    assert_eq!(r_edge.evaluation.decision, CanaryDecisionKind::Promote);
    builder_handle.shutdown().await;
}

// ---------------------------------------------------------------------------
// 2. ReleaseFeedbackStore: Rollback Attribution & High-Risk Review Hints
// ---------------------------------------------------------------------------

#[test]
fn release_feedback_store_records_rollback_and_returns_high_risk_review_hints() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let store = ReleaseFeedbackStore::open(tmp.path().join("release_feedback.sqlite"))
        .expect("open ReleaseFeedbackStore");

    // 1. Baseline: clean files produce Low risk with no offending PRs.
    let clean_hint = store
        .feedback_hints_for_files(&["crates/payments/src/settlement.rs".to_string()])
        .expect("clean hint");
    assert_eq!(clean_hint.risk_floor, RiskLevel::Low);
    assert!(clean_hint.offending_pr_numbers.is_empty());
    assert!(clean_hint.incident_ids.is_empty());
    assert!(clean_hint.hotspot_files.is_empty());

    // 2. Record first canary rollback linked to offending PR #412.
    store
        .record_canary_rollback(
            412,
            "sha-pr412-bad",
            "ROLLBACK-orders-api-2026-01",
            &[
                "crates/payments/src/settlement.rs".to_string(),
                "crates/payments/src/retry.rs".to_string(),
            ],
        )
        .expect("record first canary rollback");

    let med_hint = store
        .feedback_hints_for_files(&["crates/payments/src/settlement.rs".to_string()])
        .expect("medium hint");
    assert_eq!(med_hint.risk_floor, RiskLevel::Medium);
    assert_eq!(med_hint.offending_pr_numbers, vec![412]);
    assert_eq!(
        med_hint.incident_ids,
        vec!["ROLLBACK-orders-api-2026-01".to_string()]
    );
    assert_eq!(
        med_hint.hotspot_files,
        vec!["crates/payments/src/settlement.rs".to_string()]
    );
    assert!(med_hint.summary.contains("#412"));

    // 3. Record second canary rollback on the same hotspot file from PR #438 -> High risk floor!
    store
        .record_canary_rollback(
            438,
            "sha-pr438-p99-spike",
            "ROLLBACK-orders-api-2026-02",
            &["./crates/payments/src/settlement.rs".to_string()],
        )
        .expect("record second canary rollback");

    let high_hint = store
        .feedback_hints_for_files(&[
            "crates/payments/src/settlement.rs".to_string(),
            "crates/payments/src/readme.md".to_string(),
        ])
        .expect("high-risk feedback hint");
    assert_eq!(high_hint.risk_floor, RiskLevel::High);
    assert_eq!(high_hint.offending_pr_numbers, vec![412, 438]);
    assert_eq!(
        high_hint.incident_ids,
        vec![
            "ROLLBACK-orders-api-2026-01".to_string(),
            "ROLLBACK-orders-api-2026-02".to_string(),
        ]
    );
    assert_eq!(
        high_hint.hotspot_files,
        vec!["crates/payments/src/settlement.rs".to_string()]
    );
    assert!(high_hint.summary.contains("High"));
    assert!(high_hint.summary.contains("#412"));
    assert!(high_hint.summary.contains("#438"));

    let (floor, prs) = store
        .historical_risk_floor_for_files(&["crates/payments/src/settlement.rs".to_string()])
        .expect("historical_risk_floor_for_files");
    assert_eq!(floor, RiskLevel::High);
    assert_eq!(prs, vec![412, 438]);
}

// ---------------------------------------------------------------------------
// 3. SpeculativeMergeQueue: O(log N) Bisection on 4-PR Speculative Batch
// ---------------------------------------------------------------------------

#[test]
fn speculative_merge_queue_isolates_single_bad_pr_in_4_pr_batch_in_o_log_n_evaluations() {
    // Verify O(log N) bisection for every possible single bad PR position in a 4-PR batch.
    for bad_pr in [101u64, 102, 103, 104] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let queue =
            SpeculativeMergeQueue::open(tmp.path().join("mq.sqlite")).expect("open WAL queue");
        assert_eq!(queue.journal_mode().expect("journal mode"), "wal");

        for pr in [101u64, 102, 103, 104] {
            queue
                .enqueue(pr, &format!("commit-{pr}"), &format!("author-{pr}"))
                .expect("enqueue PR");
        }

        let mut observed_batches: Vec<Vec<u64>> = Vec::new();
        let report = queue
            .evaluate_batch_with_bisection_report(|batch| {
                let prs: Vec<u64> = batch.iter().map(|i| i.pr_number).collect();
                observed_batches.push(prs.clone());
                !prs.contains(&bad_pr)
            })
            .expect("bisect 4-PR speculative batch");

        // O(log N) bound for N = 4: 1 full-batch check + ceil(log2(4))=2 binary-search checks
        // + at most 1 final confirmation check (0 when bad_pr is the tail PR) => <= 4 evals.
        assert!(
            report.evaluations_run <= 4,
            "bad_pr={bad_pr}: expected <= 4 O(log N) evaluations, got {} ({:?})",
            report.evaluations_run,
            observed_batches
        );
        assert_eq!(report.evicted_prs, vec![bad_pr]);

        let expected_merged: Vec<u64> = [101u64, 102, 103, 104]
            .into_iter()
            .filter(|&p| p != bad_pr)
            .collect();
        assert_eq!(report.merged_prs, expected_merged);
        assert_eq!(report.merged_prs.len(), 3);

        // Verify persisted queue entries match the returned bisection report.
        let persisted = queue.list().expect("list persisted queue");
        assert_eq!(persisted.len(), 4);
        for item in persisted {
            if item.pr_number == bad_pr {
                assert_eq!(item.status, MergeQueueEntryStatus::EvictedRegression);
                assert!(item
                    .eviction_reason
                    .as_deref()
                    .unwrap_or("")
                    .contains(&format!("PR #{bad_pr}")));
            } else {
                assert_eq!(item.status, MergeQueueEntryStatus::ReadyToMerge);
                assert!(item.eviction_reason.is_none());
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 4. TIA Execution + Automatic Same-SHA Flaky Test Detection & Quarantine
// ---------------------------------------------------------------------------

#[test]
fn execute_impacted_tests_and_record_flakes_quarantines_same_sha_flaky_test() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let work_dir = tmp.path();
    let flaky_store = FlakyTestStore::open(work_dir.join("flaky.sqlite")).expect("open flaky db");
    let commit_sha = "sha-slice10-abcdef1234";

    // A deterministic shell test that alternates pass -> fail using a local marker file to
    // simulate a flaky test executing twice on the identical `commit_sha`.
    let flaky_script = "if [ -f .flake_marker ]; then echo 'transient race' >&2; exit 1; else touch .flake_marker; echo 'ok'; exit 0; fi";

    // Run 1: healthy test passes, flaky test passes on first try.
    let commands_run1 = vec![
        TiaTestCommand::shell("tests/stable_checkout.rs", "rust", "echo 'stable ok'"),
        TiaTestCommand::shell("tests/flaky_clock.test.ts", "typescript", flaky_script),
    ];

    let report_1 = execute_impacted_tests_and_record_flakes(
        work_dir,
        commit_sha,
        &commands_run1,
        &flaky_store,
    )
    .expect("run 1");
    assert!(report_1.gate_passed);
    assert_eq!(report_1.total_executed, 2);
    assert_eq!(report_1.passed_count, 2);
    assert_eq!(report_1.failed_count, 0);
    assert!(report_1.newly_quarantined_tests.is_empty());
    assert!(!flaky_store
        .is_quarantined("tests/flaky_clock.test.ts")
        .expect("not yet quarantined"));

    // Run 2 on the SAME commit_sha: flaky test now fails -> automatically quarantined as a
    // non-blocking flake! Meanwhile `tests/real_regression.py` fails deterministically -> blocks gate.
    let commands_run2 = vec![
        TiaTestCommand::shell("tests/stable_checkout.rs", "rust", "echo 'stable ok'"),
        TiaTestCommand::shell("tests/flaky_clock.test.ts", "typescript", flaky_script),
        TiaTestCommand::shell(
            "tests/real_regression.py",
            "python",
            "echo 'assertion failed' >&2; exit 1",
        ),
    ];

    let report_2 = execute_impacted_tests_and_record_flakes(
        work_dir,
        commit_sha,
        &commands_run2,
        &flaky_store,
    )
    .expect("run 2");
    assert_eq!(report_2.total_executed, 3);
    assert_eq!(report_2.passed_count, 1);
    assert_eq!(report_2.failed_count, 2);
    assert_eq!(
        report_2.newly_quarantined_tests,
        vec!["tests/flaky_clock.test.ts".to_string()]
    );
    assert_eq!(
        report_2.quarantined_tests,
        vec!["tests/flaky_clock.test.ts".to_string()]
    );
    // Only the deterministic regression blocks the merge gate; the quarantined flake does not!
    assert_eq!(
        report_2.blocking_failures,
        vec!["tests/real_regression.py".to_string()]
    );
    assert!(!report_2.gate_passed);

    assert!(flaky_store
        .is_quarantined("tests/flaky_clock.test.ts")
        .expect("flaky test quarantined"));
    assert!(!flaky_store
        .is_quarantined("tests/real_regression.py")
        .expect("deterministic failure not quarantined"));
    assert_eq!(
        flaky_store
            .commit_observation_counts("tests/flaky_clock.test.ts", commit_sha)
            .expect("counts"),
        (1, 1)
    );

    let exec_flaky = report_2
        .executions
        .iter()
        .find(|e| e.test_name == "tests/flaky_clock.test.ts")
        .expect("flaky execution record");
    assert_eq!(
        exec_flaky.quarantine_status,
        TestQuarantineStatus::QuarantinedFlake
    );
    assert!(exec_flaky.quarantined);
    assert_eq!(exec_flaky.exit_code, Some(1));
    assert!(exec_flaky.stderr.contains("transient race"));

    // Run 3 without the deterministic regression: even though the quarantined flaky test fails,
    // `gate_passed` is `true` because zero non-quarantined tests failed.
    let commands_run3 = vec![
        TiaTestCommand::shell("tests/stable_checkout.rs", "rust", "echo 'stable ok'"),
        TiaTestCommand::shell("tests/flaky_clock.test.ts", "typescript", flaky_script),
    ];
    let report_3 = execute_impacted_tests_and_record_flakes(
        work_dir,
        commit_sha,
        &commands_run3,
        &flaky_store,
    )
    .expect("run 3");
    assert!(report_3.gate_passed);
    assert!(report_3.blocking_failures.is_empty());
    assert!(report_3.newly_quarantined_tests.is_empty());
    assert_eq!(
        report_3.quarantined_tests,
        vec!["tests/flaky_clock.test.ts".to_string()]
    );
}

// ---------------------------------------------------------------------------
// 5. Tri-Cloud FinOps FOCUS 1.2 CSV Ingestion & Cost Attribution
// ---------------------------------------------------------------------------

#[test]
fn tri_cloud_focus_1_2_csv_ingestion_attributes_azure_aws_and_gcp_costs() {
    let focus_csv = "\u{feff}\
ProviderName,ServiceName,BilledCost,EffectiveCost,ResourceId,RegionId\r\n\
Microsoft,\"Azure Virtual Machines, Standard_D8s_v5\",320.00,275.50,\"/subscriptions/sub-01/resourceGroups/prod-rg/providers/Microsoft.Compute/virtualMachines/worker-1\",eastus2\r\n\
Azure,Azure Database for PostgreSQL,145.00,124.50,\"/subscriptions/sub-01/resourceGroups/prod-rg/providers/Microsoft.DBforPostgreSQL/flexibleServers/ledger\",eastus2\r\n\
AWS,\"Amazon Elastic Compute Cloud, \"\"Graviton3\"\"\",210.25,180.00,\"arn:aws:ec2:us-east-1:111122223333:instance/i-0abc123\",us-east-1\r\n\
Amazon Web Services,Amazon Aurora PostgreSQL,95.75,85.00,\"arn:aws:rds:us-east-1:111122223333:cluster:orders\",us-east-1\r\n\
GCP,Cloud Run,62.50,55.25,\"projects/acme-prod/locations/us-central1/services/checkout\",us-central1\r\n\
Google Cloud,Cloud SQL,116.50,99.75,\"projects/acme-prod/instances/primary-pg\",us-central1\r\n";

    let summary = ingest_focus_1_2_csv(focus_csv).expect("ingest tri-cloud FOCUS 1.2 CSV");
    assert_eq!(summary.records_ingested, 6);
    assert!((summary.total_billed_usd - 950.00).abs() < 1e-9);
    assert!((summary.total_effective_usd - 820.00).abs() < 1e-9);

    // Canonical cloud provider attribution merges aliases (`Microsoft` + `Azure`, `AWS` + `Amazon Web Services`, `GCP` + `Google Cloud`).
    assert_eq!(
        canonical_cloud_provider_from_focus("Microsoft"),
        Some(CloudProvider::Azure)
    );
    assert_eq!(
        canonical_cloud_provider_from_focus("Azure"),
        Some(CloudProvider::Azure)
    );
    assert_eq!(
        canonical_cloud_provider_from_focus("Amazon Web Services"),
        Some(CloudProvider::Aws)
    );
    assert_eq!(
        canonical_cloud_provider_from_focus("Google Cloud"),
        Some(CloudProvider::Gcp)
    );

    assert!((provider_spend_usd(&summary, CloudProvider::Azure) - 400.00).abs() < 1e-9);
    assert!((provider_spend_usd(&summary, CloudProvider::Aws) - 265.00).abs() < 1e-9);
    assert!((provider_spend_usd(&summary, CloudProvider::Gcp) - 155.00).abs() < 1e-9);

    // Verify per-service effective cost attribution including RFC 4180 escaped quotes & commas.
    assert!(
        (summary.by_service_usd["Azure Virtual Machines, Standard_D8s_v5"] - 275.50).abs() < 1e-9
    );
    assert!(
        (summary.by_service_usd["Amazon Elastic Compute Cloud, \"Graviton3\""] - 180.00).abs()
            < 1e-9
    );
    assert!((summary.by_service_usd["Cloud SQL"] - 99.75).abs() < 1e-9);
}
