//! Property-based and differential tests for `mf-rollout`:
//! - `evaluate_canary_slo`: insufficient samples -> `Hold`; monotonicity under worsening error rate / p99
//! - `FlagEvaluator` fractional targeting determinism and weight proportionality
//! - `SpeculativeMergeQueue` O(log N) bisection vs. brute-force sequential oracle across 1..=10 PRs & bitmasks
//! - Local `FlagEvaluator` vs. live HTTP `flagd` OFREP `/ofrep/v1/evaluate/flags` server differential test

use std::collections::BTreeSet;
use std::net::SocketAddr;

use bytes::Bytes;
use http::{header, Method, Request, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use mf_protocol::{CanaryDecisionKind, MergeQueueEntryStatus};
use mf_rollout::{
    evaluate_canary_slo, start_flagd_ofrep_server, CanaryTelemetryWindow, FlagEvalReason,
    FlagEvaluationResult, FlagEvaluator, OfrepBulkEvaluationResponse, SpeculativeMergeQueue,
};
use proptest::prelude::*;
use serde_json::{json, Value};

/// Independent brute-force sequential oracle for a batch of PRs with a failing PR set:
/// each PR is tested in isolation against the failing set, so healthy PRs merge in order
/// and failing PRs are evicted in order.
fn sequential_merge_oracle(pr_numbers: &[u64], failing: &BTreeSet<u64>) -> (Vec<u64>, Vec<u64>) {
    let mut merged = Vec::new();
    let mut evicted = Vec::new();
    for &pr in pr_numbers {
        if failing.contains(&pr) {
            evicted.push(pr);
        } else {
            merged.push(pr);
        }
    }
    (merged, evicted)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    #[test]
    fn canary_slo_insufficient_samples_always_holds(
        min_req in 1u64..=10_000u64,
        sample_ratio in 0.0f64..1.0f64,
        baseline_err in 0.0f64..=0.5f64,
        canary_err in 0.0f64..=1.0f64,
        baseline_p99 in 1.0f64..=2_000.0f64,
        canary_p99 in 0.0f64..=20_000.0f64,
    ) {
        let sample_count = ((min_req as f64) * sample_ratio).floor() as u64;
        let sample_count = sample_count.min(min_req - 1);
        let window = CanaryTelemetryWindow {
            service: "checkout-api".to_string(),
            step_weight_pct: 10,
            sample_count,
            min_required_samples: min_req,
            baseline_error_rate: baseline_err,
            canary_error_rate: canary_err,
            max_error_rate_delta: 0.01,
            baseline_p99_ms: baseline_p99,
            canary_p99_ms: canary_p99,
            max_p99_ratio: 1.25,
        };
        let eval = evaluate_canary_slo(&window);
        prop_assert_eq!(eval.decision, CanaryDecisionKind::Hold);
    }

    #[test]
    fn canary_slo_worsening_metrics_never_upgrade_rollback_to_promote(
        min_req in 1u64..=500u64,
        extra_samples in 0u64..=2_000u64,
        baseline_err in 0.0f64..=0.25f64,
        canary_err in 0.0f64..=0.60f64,
        delta_err in 0.0f64..=0.40f64,
        max_err_delta in 0.001f64..=0.10f64,
        baseline_p99 in 5.0f64..=1_000.0f64,
        canary_p99 in 5.0f64..=3_000.0f64,
        delta_p99 in 0.0f64..=2_000.0f64,
        max_p99_ratio in 1.05f64..=2.5f64,
    ) {
        let base_window = CanaryTelemetryWindow {
            service: "payments-api".to_string(),
            step_weight_pct: 25,
            sample_count: min_req + extra_samples,
            min_required_samples: min_req,
            baseline_error_rate: baseline_err,
            canary_error_rate: canary_err,
            max_error_rate_delta: max_err_delta,
            baseline_p99_ms: baseline_p99,
            canary_p99_ms: canary_p99,
            max_p99_ratio,
        };
        let worse_window = CanaryTelemetryWindow {
            canary_error_rate: (canary_err + delta_err).min(1.0),
            canary_p99_ms: canary_p99 + delta_p99,
            ..base_window.clone()
        };

        let base_eval = evaluate_canary_slo(&base_window);
        let worse_eval = evaluate_canary_slo(&worse_window);

        // Sufficient samples -> never Hold
        prop_assert_ne!(base_eval.decision, CanaryDecisionKind::Hold);
        prop_assert_ne!(worse_eval.decision, CanaryDecisionKind::Hold);

        // Monotonicity: worsening error rate or p99 latency NEVER upgrades Rollback -> Promote.
        if base_eval.decision == CanaryDecisionKind::Rollback {
            prop_assert_eq!(worse_eval.decision, CanaryDecisionKind::Rollback);
        }
    }

    #[test]
    fn flag_evaluator_fractional_is_deterministic_for_arbitrary_keys_and_weights(
        targeting_key in "[A-Za-z0-9_.:-]{1,40}",
        w_a in 1u32..=100u32,
        w_b in 1u32..=100u32,
        w_c in 1u32..=100u32,
    ) {
        let cfg = json!({
            "flags": {
                "exp-rollout": {
                    "state": "ENABLED",
                    "variants": {
                        "a": "alpha",
                        "b": "beta",
                        "c": "gamma"
                    },
                    "defaultVariant": "a",
                    "targeting": {
                        "fractional": [
                            ["a", w_a],
                            ["b", w_b],
                            ["c", w_c]
                        ]
                    }
                }
            }
        });
        let eval = FlagEvaluator::from_json_str(&cfg.to_string()).expect("valid flagd config");
        let ctx = json!({ "targetingKey": targeting_key });

        let first = eval.evaluate_flag("exp-rollout", &ctx).expect("first eval");
        prop_assert_eq!(first.reason, FlagEvalReason::TargetingMatch);
        prop_assert!(matches!(first.variant.as_deref(), Some("a" | "b" | "c")));

        for _ in 0..8 {
            let repeat = eval.evaluate_flag("exp-rollout", &ctx).expect("repeat eval");
            prop_assert_eq!(&repeat, &first);
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn speculative_merge_queue_bisection_matches_sequential_oracle(
        batch_len in 1usize..=10usize,
        failing_mask in 0u16..1024u16,
    ) {
        let queue = SpeculativeMergeQueue::open_in_memory().expect("open merge queue");
        let pr_numbers: Vec<u64> = (1..=batch_len as u64).map(|i| 100 + i).collect();
        let mut failing_prs = BTreeSet::new();

        for (idx, &pr) in pr_numbers.iter().enumerate() {
            queue
                .enqueue(pr, &format!("sha-{pr:04x}"), &format!("dev-{idx}"))
                .expect("enqueue PR");
            if ((failing_mask >> idx) & 1) == 1 {
                failing_prs.insert(pr);
            }
        }

        let report = queue
            .evaluate_batch_with_bisection_report(|batch| {
                batch.iter().all(|item| !failing_prs.contains(&item.pr_number))
            })
            .expect("bisection evaluation");

        let (oracle_merged, oracle_evicted) = sequential_merge_oracle(&pr_numbers, &failing_prs);

        prop_assert_eq!(&report.merged_prs, &oracle_merged);
        prop_assert_eq!(&report.evicted_prs, &oracle_evicted);
        prop_assert_eq!(report.items.len(), batch_len);

        // Happy path requires exactly 1 cumulative proof evaluation.
        if failing_prs.is_empty() {
            prop_assert_eq!(report.evaluations_run, 1);
        }

        // Every persisted item matches its final oracle disposition.
        for item in queue.list().expect("list persisted queue") {
            if failing_prs.contains(&item.pr_number) {
                prop_assert_eq!(item.status, MergeQueueEntryStatus::EvictedRegression);
                prop_assert!(item.eviction_reason.is_some());
            } else {
                prop_assert_eq!(item.status, MergeQueueEntryStatus::ReadyToMerge);
                prop_assert!(item.eviction_reason.is_none());
            }
        }
    }
}

#[test]
fn flag_evaluator_fractional_weight_proportionality_across_splits() {
    for weight_a in [10u32, 25, 50, 75, 90] {
        let weight_b = 100 - weight_a;
        let cfg = json!({
            "flags": {
                "proportional-flag": {
                    "state": "ENABLED",
                    "variants": { "a": true, "b": false },
                    "defaultVariant": "b",
                    "targeting": {
                        "fractional": [
                            ["a", weight_a],
                            ["b", weight_b]
                        ]
                    }
                }
            }
        });
        let eval = FlagEvaluator::from_json_str(&cfg.to_string()).expect("valid config");
        let n = 600usize;
        let mut count_a = 0usize;
        for i in 0..n {
            let res = eval
                .evaluate_flag(
                    "proportional-flag",
                    &json!({ "targetingKey": format!("split-{weight_a}-user-{i:04}") }),
                )
                .expect("eval fractional");
            if res.variant.as_deref() == Some("a") {
                count_a += 1;
            }
        }
        let observed = (count_a as f64) / (n as f64);
        let expected = (weight_a as f64) / 100.0;
        assert!(
            (observed - expected).abs() <= 0.10,
            "weight_a={weight_a}: expected ~{expected:.2}, observed {observed:.3} ({count_a}/{n})"
        );
    }
}

async fn post_ofrep_json(addr: SocketAddr, path: &str, body: Value) -> (StatusCode, Bytes) {
    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build_http();
    let req = Request::builder()
        .method(Method::POST)
        .uri(format!("http://{addr}{path}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(body.to_string())))
        .expect("build OFREP request");
    let resp = client.request(req).await.expect("send OFREP request");
    let status = resp.status();
    let bytes = resp
        .into_body()
        .collect()
        .await
        .expect("read OFREP body")
        .to_bytes();
    (status, bytes)
}

#[tokio::test]
async fn local_flag_evaluator_matches_live_ofrep_http_server_across_arbitrary_contexts() {
    let cfg_json = r#"{
      "$schema": "https://flagd.dev/schema/v0/flags.json",
      "$evaluators": {
        "isStaff": { "ends_with": [{ "var": "email" }, "@makefast.dev"] }
      },
      "flags": {
        "canary-checkout": {
          "state": "ENABLED",
          "variants": { "control": false, "treatment": true },
          "defaultVariant": "control",
          "targeting": {
            "if": [
              { "$ref": "isStaff" },
              "treatment",
              { "fractional": [["treatment", 40], ["control", 60]] }
            ]
          }
        },
        "sdk-protocol": {
          "state": "ENABLED",
          "variants": { "v1": "http1", "v2": "h2", "v3": "quic" },
          "defaultVariant": "v1",
          "targeting": {
            "if": [
              {
                "and": [
                  { "starts_with": [{ "var": "region" }, "us-"] },
                  { "sem_ver": [{ "var": "sdkVersion" }, "^", "2.0.0"] }
                ]
              },
              "v2",
              { "sem_ver": [{ "var": "sdkVersion" }, ">=", "3.0.0"] },
              "v3",
              null
            ]
          }
        },
        "static-config": {
          "state": "ENABLED",
          "variants": { "ga": { "maxRetries": 3 } },
          "defaultVariant": "ga",
          "targeting": {}
        },
        "disabled-flag": {
          "state": "DISABLED",
          "variants": { "on": true, "off": false },
          "defaultVariant": "off",
          "targeting": { "if": [true, "on", "off"] }
        }
      }
    }"#;

    let local_eval = FlagEvaluator::from_json_str(cfg_json).expect("local evaluator");
    let server_eval = FlagEvaluator::from_json_str(cfg_json).expect("server evaluator");
    let handle = start_flagd_ofrep_server("127.0.0.1:0".parse().unwrap(), server_eval)
        .await
        .expect("start OFREP server");
    let addr = handle.local_addr();

    let regions = ["us-east-1", "us-west-2", "eu-central-1", "ap-south-1"];
    let versions = ["1.4.0", "2.0.1", "2.7.3", "3.0.0", "v3.2.1", "invalid"];
    let domains = ["makefast.dev", "customer.io", "partner.org"];

    // 48 varied targeting contexts testing every branch, operator, and fallback.
    for i in 0..48usize {
        let context = if i % 7 == 0 {
            json!({
                "region": regions[i % regions.len()],
                "sdkVersion": versions[i % versions.len()],
            })
        } else {
            json!({
                "targetingKey": format!("tenant-{i:03}"),
                "email": format!("user{i}@{}", domains[i % domains.len()]),
                "region": regions[i % regions.len()],
                "sdkVersion": versions[i % versions.len()],
            })
        };

        // 1. Bulk evaluation differential: local `evaluate_all` vs HTTP `POST /ofrep/v1/evaluate/flags`
        let local_bulk = local_eval.evaluate_all(&context).expect("local bulk eval");
        let (bulk_status, bulk_bytes) = post_ofrep_json(
            addr,
            "/ofrep/v1/evaluate/flags",
            json!({ "context": context }),
        )
        .await;
        assert_eq!(bulk_status, StatusCode::OK);
        let http_bulk: OfrepBulkEvaluationResponse =
            serde_json::from_slice(&bulk_bytes).expect("parse OFREP bulk response");
        assert_eq!(http_bulk.flags, local_bulk);

        // 2. Single-flag evaluation differential for every flag key
        for flag_key in [
            "canary-checkout",
            "sdk-protocol",
            "static-config",
            "disabled-flag",
        ] {
            let local_single = local_eval
                .evaluate_flag(flag_key, &context)
                .expect("local single eval");
            let (single_status, single_bytes) = post_ofrep_json(
                addr,
                &format!("/ofrep/v1/evaluate/flags/{flag_key}"),
                json!({ "context": context }),
            )
            .await;
            assert_eq!(single_status, StatusCode::OK);
            let http_single: FlagEvaluationResult =
                serde_json::from_slice(&single_bytes).expect("parse OFREP single response");
            assert_eq!(http_single, local_single);
        }
    }

    handle.shutdown().await;
}
