//! Comprehensive unit and async HTTP integration tests for `mf-rollout`.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use http::{Request, StatusCode};
use http_body_util::{BodyExt, Empty};
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use mf_protocol::{CanaryDecisionKind, MergeQueueEntryStatus, ProtocolError, RiskLevel};
use mf_rollout::canary::{
    evaluate_canary_slo, start_slo_webhook_server, CanaryTelemetryWindow, SloQueryResponse,
};
use mf_rollout::finops_feedback::{ingest_focus_1_2_csv, ReleaseFeedbackStore};
use mf_rollout::merge_queue::SpeculativeMergeQueue;
use mf_rollout::tia::select_impacted_tests;
use mf_rollout::RolloutError;

// ---------------------------------------------------------------------------
// 1. Canary Rollout SLO Analyzer + Argo Rollouts / KEDA HTTP Webhook Tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn argo_rollouts_slo_query_promote_hold_rollback_and_errors() {
    let store: Arc<Mutex<BTreeMap<String, CanaryTelemetryWindow>>> =
        Arc::new(Mutex::new(BTreeMap::new()));

    store.lock().expect("lock").insert(
        "checkout-api".to_string(),
        CanaryTelemetryWindow {
            service: "checkout-api".to_string(),
            step_weight_pct: 20,
            sample_count: 1_500,
            min_required_samples: 500,
            baseline_error_rate: 0.002,
            canary_error_rate: 0.003,
            max_error_rate_delta: 0.01,
            baseline_p99_ms: 85.0,
            canary_p99_ms: 92.0,
            max_p99_ratio: 1.25,
        },
    );

    store.lock().expect("lock").insert(
        "low-traffic-svc".to_string(),
        CanaryTelemetryWindow {
            service: "low-traffic-svc".to_string(),
            step_weight_pct: 10,
            sample_count: 42,
            min_required_samples: 200,
            baseline_error_rate: 0.001,
            canary_error_rate: 0.001,
            max_error_rate_delta: 0.01,
            baseline_p99_ms: 40.0,
            canary_p99_ms: 41.0,
            max_p99_ratio: 1.20,
        },
    );

    store.lock().expect("lock").insert(
        "payments-ledger".to_string(),
        CanaryTelemetryWindow {
            service: "payments-ledger".to_string(),
            step_weight_pct: 25,
            sample_count: 2_000,
            min_required_samples: 500,
            baseline_error_rate: 0.005,
            canary_error_rate: 0.048,
            max_error_rate_delta: 0.01,
            baseline_p99_ms: 110.0,
            canary_p99_ms: 280.0,
            max_p99_ratio: 1.50,
        },
    );

    let bind_addr: SocketAddr = "127.0.0.1:0".parse().expect("valid addr");
    let handle = start_slo_webhook_server(bind_addr, Arc::clone(&store))
        .await
        .expect("start slo server");
    let addr = handle.local_addr();
    let client: Client<_, Empty<Bytes>> = Client::builder(TokioExecutor::new()).build_http();

    // 1. Promote decision (`ok: true, promote: true, rollback: false`)
    let promote_uri: http::Uri = format!("http://{addr}/api/v1/slo-query?service=checkout-api")
        .parse()
        .expect("uri");
    let res = client.get(promote_uri).await.expect("promote http get");
    assert_eq!(res.status(), StatusCode::OK);
    let bytes = res.into_body().collect().await.expect("body").to_bytes();
    let promote_body: SloQueryResponse = serde_json::from_slice(&bytes).expect("parse promote");
    assert!(promote_body.ok);
    assert!(promote_body.promote);
    assert!(!promote_body.rollback);
    assert_eq!(
        promote_body.evaluation.decision,
        CanaryDecisionKind::Promote
    );
    assert_eq!(promote_body.evaluation.service, "checkout-api");

    // 2. Hold decision (`ok: false, promote: false, rollback: false`)
    let hold_uri: http::Uri = format!("http://{addr}/api/v1/slo-query?service=low-traffic-svc")
        .parse()
        .expect("uri");
    let res = client.get(hold_uri).await.expect("hold http get");
    assert_eq!(res.status(), StatusCode::OK);
    let bytes = res.into_body().collect().await.expect("body").to_bytes();
    let hold_body: SloQueryResponse = serde_json::from_slice(&bytes).expect("parse hold");
    assert!(!hold_body.ok);
    assert!(!hold_body.promote);
    assert!(!hold_body.rollback);
    assert_eq!(hold_body.evaluation.decision, CanaryDecisionKind::Hold);

    // 3. Rollback decision (`ok: false, promote: false, rollback: true`)
    let rb_uri: http::Uri = format!("http://{addr}/api/v1/slo-query?service=payments-ledger")
        .parse()
        .expect("uri");
    let res = client.get(rb_uri).await.expect("rollback http get");
    assert_eq!(res.status(), StatusCode::OK);
    let bytes = res.into_body().collect().await.expect("body").to_bytes();
    let rb_body: SloQueryResponse = serde_json::from_slice(&bytes).expect("parse rollback");
    assert!(!rb_body.ok);
    assert!(!rb_body.promote);
    assert!(rb_body.rollback);
    assert_eq!(rb_body.evaluation.decision, CanaryDecisionKind::Rollback);
    assert!(rb_body.evaluation.reason.contains("error rate delta"));
    assert!(rb_body.evaluation.reason.contains("p99 latency ratio"));

    // 4. Unknown service -> 404, missing query param -> 400, POST -> 405
    let missing_svc_uri: http::Uri = format!("http://{addr}/api/v1/slo-query?service=ghost")
        .parse()
        .expect("uri");
    let res = client.get(missing_svc_uri).await.expect("404 get");
    assert_eq!(res.status(), StatusCode::NOT_FOUND);

    let bad_req_uri: http::Uri = format!("http://{addr}/api/v1/slo-query")
        .parse()
        .expect("uri");
    let res = client.get(bad_req_uri.clone()).await.expect("400 get");
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);

    let post_req = Request::builder()
        .method("POST")
        .uri(bad_req_uri)
        .body(Empty::<Bytes>::new())
        .expect("post req");
    let res = client.request(post_req).await.expect("405 post");
    assert_eq!(res.status(), StatusCode::METHOD_NOT_ALLOWED);

    handle.shutdown().await;
}

#[test]
fn canary_slo_evaluator_handles_exact_boundary_and_zero_baseline_p99() {
    let win = CanaryTelemetryWindow {
        service: "gateway".to_string(),
        step_weight_pct: 50,
        sample_count: 500,
        min_required_samples: 500,
        baseline_error_rate: 0.02,
        canary_error_rate: 0.07,
        max_error_rate_delta: 0.05,
        baseline_p99_ms: 15.0,
        canary_p99_ms: 18.0,
        max_p99_ratio: 1.2,
    };
    let eval = evaluate_canary_slo(&win);
    assert_eq!(eval.decision, CanaryDecisionKind::Promote);

    // Zero baseline p99 fails closed (Hold) instead of blindly promoting.
    let zero_baseline = CanaryTelemetryWindow {
        baseline_p99_ms: 0.0,
        canary_p99_ms: 15.0,
        ..win.clone()
    };
    let zero_eval = evaluate_canary_slo(&zero_baseline);
    assert_eq!(zero_eval.decision, CanaryDecisionKind::Hold);

    let p99_spike = CanaryTelemetryWindow {
        baseline_p99_ms: 50.0,
        canary_p99_ms: 75.0,
        max_p99_ratio: 1.25,
        ..win
    };
    let spike_eval = evaluate_canary_slo(&p99_spike);
    assert_eq!(spike_eval.decision, CanaryDecisionKind::Rollback);
}

// ---------------------------------------------------------------------------
// 2. Speculative Bisecting Merge Queue Tests
// ---------------------------------------------------------------------------

#[test]
fn speculative_merge_queue_happy_path_proves_full_train_in_single_check() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("mq.sqlite");
    let queue = SpeculativeMergeQueue::open(&db_path).expect("open wal queue");
    assert_eq!(queue.journal_mode().expect("journal mode"), "wal");

    for pr in 1..=6 {
        queue
            .enqueue(pr, &format!("sha-{pr:04}"), &format!("dev-{pr}"))
            .expect("enqueue");
    }

    let mut proof_calls = 0usize;
    let outcomes = queue
        .evaluate_batch_with_bisection(|batch| {
            proof_calls += 1;
            assert_eq!(batch.len(), 6);
            true
        })
        .expect("evaluate happy path");

    assert_eq!(
        proof_calls, 1,
        "happy path must prove full batch in 1 check"
    );
    assert_eq!(outcomes.len(), 6);
    assert!(outcomes
        .iter()
        .all(|item| item.status == MergeQueueEntryStatus::ReadyToMerge));
}

#[test]
fn speculative_merge_queue_bisects_and_evicts_pr3_of_6_while_merging_other_5() {
    let queue = SpeculativeMergeQueue::open_in_memory().expect("open in-memory queue");
    for pr in 1..=6 {
        queue
            .enqueue(pr, &format!("commit-{pr}"), &format!("author-{pr}"))
            .expect("enqueue");
    }

    let mut observed_batches: Vec<Vec<u64>> = Vec::new();
    let outcomes = queue
        .evaluate_batch_with_bisection(|batch| {
            let prs: Vec<u64> = batch.iter().map(|i| i.pr_number).collect();
            observed_batches.push(prs.clone());
            // PR #3 introduces a regression; every other PR is healthy!
            !prs.contains(&3)
        })
        .expect("bisecting batch evaluation");

    // 1 initial full-train check + 2 binary-search checks (`[1..=3]`, `[1..=2]`) + 1 final
    // check on the healthy remaining train `[1, 2, 4, 5, 6]` = 4 total checks (`O(log N)`).
    assert_eq!(observed_batches.len(), 4);
    assert_eq!(observed_batches[0], vec![1, 2, 3, 4, 5, 6]);
    assert_eq!(observed_batches[1], vec![1, 2, 3]);
    assert_eq!(observed_batches[2], vec![1, 2]);
    assert_eq!(observed_batches[3], vec![1, 2, 4, 5, 6]);

    assert_eq!(outcomes.len(), 6);
    for item in &outcomes {
        if item.pr_number == 3 {
            assert_eq!(item.status, MergeQueueEntryStatus::EvictedRegression);
            assert!(item
                .eviction_reason
                .as_deref()
                .unwrap_or("")
                .contains("PR #3"));
        } else {
            assert_eq!(item.status, MergeQueueEntryStatus::ReadyToMerge);
            assert!(item.eviction_reason.is_none());
        }
    }

    // Verify durable persistence via `list()`.
    let persisted = queue.list().expect("list persisted");
    assert_eq!(persisted.len(), 6);
    assert_eq!(persisted[2].pr_number, 3);
    assert_eq!(
        persisted[2].status,
        MergeQueueEntryStatus::EvictedRegression
    );
    assert_eq!(persisted[5].pr_number, 6);
    assert_eq!(persisted[5].status, MergeQueueEntryStatus::ReadyToMerge);
}

#[test]
fn speculative_merge_queue_isolates_multiple_culprits_and_tail_regression() {
    let queue = SpeculativeMergeQueue::open_in_memory().expect("open in-memory queue");
    for pr in 1..=7 {
        queue
            .enqueue(pr, &format!("sha-{pr}"), &format!("eng-{pr}"))
            .expect("enqueue");
    }

    let outcomes = queue
        .evaluate_batch_with_bisection(|batch| {
            let prs: Vec<u64> = batch.iter().map(|i| i.pr_number).collect();
            !prs.contains(&2) && !prs.contains(&7)
        })
        .expect("multi-culprit bisection");

    assert_eq!(outcomes.len(), 7);
    for item in &outcomes {
        if item.pr_number == 2 || item.pr_number == 7 {
            assert_eq!(item.status, MergeQueueEntryStatus::EvictedRegression);
        } else {
            assert_eq!(item.status, MergeQueueEntryStatus::ReadyToMerge);
        }
    }
}

// ---------------------------------------------------------------------------
// 3. Cross-Language Test-Impact Selection (TIA) Tests
// ---------------------------------------------------------------------------

fn write_repo_file(root: &Path, rel: &str, content: &str) {
    let full = root.join(rel);
    if let Some(parent) = full.parent() {
        std::fs::create_dir_all(parent).expect("mkdir");
    }
    std::fs::write(full, content).expect("write file");
}

#[test]
fn tia_selects_impacted_tests_across_rust_ts_python_go_and_cargo_toml_fallback() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();

    // Rust workspace files
    write_repo_file(
        root,
        "Cargo.toml",
        "[package]\nname = \"shop-core\"\nversion = \"0.1.0\"\n",
    );
    write_repo_file(
        root,
        "src/lib.rs",
        "pub mod pricing;\npub mod checkout;\npub mod notifications;\n",
    );
    write_repo_file(
        root,
        "src/pricing.rs",
        "pub fn apply_discount(cents: u64) -> u64 { cents * 9 / 10 }\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn unit_discount() {}\n}\n",
    );
    write_repo_file(
        root,
        "src/checkout.rs",
        "use crate::pricing::apply_discount;\npub fn total(cents: u64) -> u64 { apply_discount(cents) }\n",
    );
    write_repo_file(
        root,
        "src/notifications.rs",
        "pub fn format_subject(order_id: u64) -> String { format!(\"Order #{order_id}\") }\n",
    );
    write_repo_file(
        root,
        "tests/checkout_flow.rs",
        "use shop_core::checkout::total;\n#[test]\nfn full_checkout() { assert_eq!(total(100), 90); }\n",
    );
    write_repo_file(
        root,
        "tests/notifications_flow.rs",
        "use shop_core::notifications::format_subject;\n#[test]\nfn email_subject() { assert!(!format_subject(1).is_empty()); }\n",
    );

    // TypeScript files
    write_repo_file(
        root,
        "web/currency.ts",
        "export function formatUsd(cents: number): string { return `$${(cents / 100).toFixed(2)}`; }\n",
    );
    write_repo_file(
        root,
        "web/cart.ts",
        "import { formatUsd } from './currency';\nexport const renderTotal = (c: number) => formatUsd(c);\n",
    );
    write_repo_file(
        root,
        "web/cart.test.ts",
        "import { renderTotal } from './cart';\nconsole.log(renderTotal(500));\n",
    );
    write_repo_file(
        root,
        "web/profile.spec.ts",
        "export const checkProfile = () => true;\n",
    );

    // Python files
    write_repo_file(root, "py_services/__init__.py", "");
    write_repo_file(
        root,
        "py_services/fraud_rules.py",
        "def score_tx(amount: float) -> float:\n    return amount * 0.01\n",
    );
    write_repo_file(
        root,
        "py_services/authorizer.py",
        "from py_services.fraud_rules import score_tx\n\ndef allow(amount: float) -> bool:\n    return score_tx(amount) < 10.0\n",
    );
    write_repo_file(
        root,
        "py_services/test_authorizer.py",
        "from py_services.authorizer import allow\n\ndef test_allow():\n    assert allow(100.0)\n",
    );
    write_repo_file(
        root,
        "py_services/test_reporting.py",
        "def test_report():\n    assert True\n",
    );

    // Go files
    write_repo_file(root, "go.mod", "module example.com/shop\n\ngo 1.22\n");
    write_repo_file(
        root,
        "go/shipping/rates.go",
        "package shipping\nfunc FlatRate() int { return 500 }\n",
    );
    write_repo_file(
        root,
        "go/shipping/rates_test.go",
        "package shipping\nimport \"testing\"\nfunc TestFlatRate(t *testing.T) {}\n",
    );

    // 1. Rust transitive change (`src/pricing.rs` -> `src/pricing.rs` + `src/checkout.rs` -> `tests/checkout_flow.rs`)
    let rust_impacted =
        select_impacted_tests(root, &["src/pricing.rs".to_string()]).expect("rust tia");
    assert_eq!(
        rust_impacted,
        vec![
            "src/pricing.rs".to_string(),
            "tests/checkout_flow.rs".to_string()
        ]
    );

    // 2. Multi-language change (`web/currency.ts` + `py_services/fraud_rules.py` + `go/shipping/rates.go`)
    let polyglot_impacted = select_impacted_tests(
        root,
        &[
            "web/currency.ts".to_string(),
            "py_services/fraud_rules.py".to_string(),
            "go/shipping/rates.go".to_string(),
        ],
    )
    .expect("polyglot tia");
    assert_eq!(
        polyglot_impacted,
        vec![
            "go/shipping/rates_test.go".to_string(),
            "py_services/test_authorizer.py".to_string(),
            "web/cart.test.ts".to_string(),
        ]
    );

    // 3. Global config `Cargo.toml` change -> conservative 0-miss full-suite fallback!
    let all_impacted =
        select_impacted_tests(root, &["Cargo.toml".to_string()]).expect("cargo.toml fallback");
    assert_eq!(
        all_impacted,
        vec![
            "go/shipping/rates_test.go".to_string(),
            "py_services/test_authorizer.py".to_string(),
            "py_services/test_reporting.py".to_string(),
            "src/pricing.rs".to_string(),
            "tests/checkout_flow.rs".to_string(),
            "tests/notifications_flow.rs".to_string(),
            "web/cart.test.ts".to_string(),
            "web/profile.spec.ts".to_string(),
        ]
    );
}

// ---------------------------------------------------------------------------
// 4. Release Feedback Hotspot Attribution & FOCUS 1.2 Cost Layer Tests
// ---------------------------------------------------------------------------

#[test]
fn release_feedback_hotspot_escalates_risk_floor_across_prior_incidents() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let store =
        ReleaseFeedbackStore::open(tmp.path().join("feedback.sqlite")).expect("open feedback");
    assert_eq!(store.journal_mode().expect("wal"), "wal");

    let (initial_risk, initial_prs) = store
        .historical_risk_floor_for_files(&["src/ledger.rs".to_string()])
        .expect("0 incidents");
    assert_eq!(initial_risk, RiskLevel::Low);
    assert!(initial_prs.is_empty());

    store
        .record_release_incident(
            104,
            "abc104",
            "INC-2026-001",
            &["src/ledger.rs".to_string(), "src/retry.rs".to_string()],
        )
        .expect("record incident 1");

    let (one_hit_risk, one_hit_prs) = store
        .historical_risk_floor_for_files(&["src/ledger.rs".to_string(), "README.md".to_string()])
        .expect("1 incident");
    assert_eq!(one_hit_risk, RiskLevel::Medium);
    assert_eq!(one_hit_prs, vec![104]);

    store
        .record_release_incident(
            119,
            "def119",
            "INC-2026-002",
            &["src/ledger.rs".to_string()],
        )
        .expect("record incident 2");

    let (two_hit_risk, two_hit_prs) = store
        .historical_risk_floor_for_files(&["./src/ledger.rs".to_string()])
        .expect("2 incidents");
    assert_eq!(two_hit_risk, RiskLevel::High);
    assert_eq!(two_hit_prs, vec![104, 119]);
}

#[test]
fn finops_focus_1_2_csv_reconciles_aws_and_gcp_with_quoted_fields() {
    let csv_data = "\
ProviderName,ServiceName,BilledCost,EffectiveCost,ResourceId,RegionId\r\n\
AWS,\"Amazon Elastic Compute Cloud, Compute\",120.50,95.25,\"arn:aws:ec2:us-east-1:123456789012:instance/i-01\",us-east-1\r\n\
AWS,Amazon Relational Database Service,80.00,72.00,\"arn:aws:rds:us-east-1:123456789012:db:orders\",us-east-1\r\n\
GCP,\"Compute Engine, \"\"N2\"\" Series\",64.25,51.75,\"projects/acme/zones/us-central1-a/instances/runner-1\",us-central1\r\n\
GCP,Cloud Spanner,35.25,31.00,\"projects/acme/instances/prod-spanner\",us-central1\r\n";

    let summary = ingest_focus_1_2_csv(csv_data).expect("ingest focus 1.2 csv");
    assert_eq!(summary.records_ingested, 4);
    assert!((summary.total_billed_usd - 300.00).abs() < 1e-9);
    assert!((summary.total_effective_usd - 250.00).abs() < 1e-9);
    assert!((summary.by_provider_usd["AWS"] - 167.25).abs() < 1e-9);
    assert!((summary.by_provider_usd["GCP"] - 82.75).abs() < 1e-9);
    assert!((summary.by_service_usd["Amazon Elastic Compute Cloud, Compute"] - 95.25).abs() < 1e-9);
    assert!((summary.by_service_usd["Compute Engine, \"N2\" Series"] - 51.75).abs() < 1e-9);

    // Verify RolloutError -> ProtocolError conversion
    let err = ingest_focus_1_2_csv("ProviderName,ServiceName\nAWS,EC2\n").unwrap_err();
    assert!(matches!(err, RolloutError::CsvParse(_)));
    let proto_err: ProtocolError = err.into();
    assert!(proto_err.to_string().contains("FOCUS 1.2"));
}
