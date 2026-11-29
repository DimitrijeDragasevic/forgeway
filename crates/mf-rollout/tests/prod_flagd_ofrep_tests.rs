//! Production integration tests for `flagd` JSONLogic + custom operators
//! (`fractional`, `sem_ver`, `starts_with`, `ends_with`, `$evaluators`) and the
//! OpenFeature Remote Evaluation Protocol (OFREP) HTTP server.

use std::net::SocketAddr;

use bytes::Bytes;
use http::{header, Method, Request, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use mf_rollout::{
    start_flagd_ofrep_server, FlagEvalReason, FlagEvaluationResult, FlagEvaluator,
    OfrepBulkEvaluationResponse,
};
use serde_json::{json, Value};

fn sample_flagd_json() -> &'static str {
    r#"{
      "$schema": "https://flagd.dev/schema/v0/flags.json",
      "$evaluators": {
        "isInternalCorpEmail": {
          "ends_with": [{ "var": "email" }, "@makefast.dev"]
        }
      },
      "flags": {
        "checkout-v2-rollout": {
          "state": "ENABLED",
          "variants": {
            "control": false,
            "treatment": true
          },
          "defaultVariant": "control",
          "targeting": {
            "if": [
              { "$ref": "isInternalCorpEmail" },
              "treatment",
              {
                "fractional": [
                  ["treatment", 30],
                  ["control", 70]
                ]
              }
            ]
          }
        },
        "agent-sdk-protocol": {
          "state": "ENABLED",
          "variants": {
            "legacy": "v1-json",
            "streaming": "v2-bidi-stream",
            "experimental": "v3-quic"
          },
          "defaultVariant": "legacy",
          "targeting": {
            "if": [
              {
                "and": [
                  { "starts_with": [{ "var": "region" }, "us-"] },
                  { "sem_ver": [{ "var": "sdkVersion" }, "^", "2.1.0"] }
                ]
              },
              "streaming",
              {
                "sem_ver": [{ "var": "sdkVersion" }, ">=", "3.0.0"]
              },
              "experimental",
              null
            ]
          }
        },
        "static-banner-copy": {
          "state": "ENABLED",
          "variants": {
            "ga": { "headline": "Zero-diff Cloud Delivery", "badge": "GA" },
            "beta": { "headline": "Preview", "badge": "BETA" }
          },
          "defaultVariant": "ga",
          "targeting": {}
        },
        "killswitch-legacy-sync": {
          "state": "DISABLED",
          "variants": {
            "on": true,
            "off": false
          },
          "defaultVariant": "off",
          "targeting": {
            "if": [true, "on", "off"]
          }
        }
      }
    }"#
}

#[test]
fn flagd_fractional_is_100_percent_deterministic_and_matches_weights_across_500_keys() {
    let evaluator = FlagEvaluator::from_json_str(sample_flagd_json()).expect("valid flagd JSON");

    // 1. 1,000 repeated evaluations for the same `targetingKey` MUST match 100% deterministically!
    let ctx = json!({
        "targetingKey": "tenant-prod-customer-0042",
        "email": "ops@customer.example.com"
    });
    let first = evaluator
        .evaluate_flag("checkout-v2-rollout", &ctx)
        .expect("first eval");
    assert_eq!(first.reason, FlagEvalReason::TargetingMatch);
    assert!(matches!(
        first.variant.as_deref(),
        Some("control" | "treatment")
    ));

    for _ in 0..1_000 {
        let next = evaluator
            .evaluate_flag("checkout-v2-rollout", &ctx)
            .expect("repeat eval");
        assert_eq!(next, first);
    }

    // 2. Across 500 distinct keys (`30` treatment / `70` control), bucket distribution matches weights within tolerance!
    let mut treatment_count = 0usize;
    let mut control_count = 0usize;
    for idx in 0..500 {
        let user_ctx = json!({
            "targetingKey": format!("external-user-{idx:04}"),
            "email": format!("user-{idx}@external.org")
        });
        let res = evaluator
            .evaluate_flag("checkout-v2-rollout", &user_ctx)
            .expect("fractional eval");
        assert_eq!(res.reason, FlagEvalReason::TargetingMatch);
        match res.variant.as_deref() {
            Some("treatment") => {
                assert_eq!(res.value, json!(true));
                treatment_count += 1;
            }
            Some("control") => {
                assert_eq!(res.value, json!(false));
                control_count += 1;
            }
            other => panic!("unexpected variant {other:?}"),
        }
    }
    assert_eq!(treatment_count + control_count, 500);
    // Expected treatment = 150 (30% of 500); standard deviation ~ 10.2 -> [110, 190] is ~4 sigma
    assert!(
        (110..=190).contains(&treatment_count),
        "expected ~30% (150/500) treatment bucket allocation, got {treatment_count}/500"
    );

    // 3. Missing `targetingKey` in `fractional` falls back to `defaultVariant` with `DEFAULT` reason
    let anon_res = evaluator
        .evaluate_flag(
            "checkout-v2-rollout",
            &json!({ "email": "anon@external.org" }),
        )
        .expect("missing targetingKey eval");
    assert_eq!(anon_res.variant.as_deref(), Some("control"));
    assert_eq!(anon_res.value, json!(false));
    assert_eq!(anon_res.reason, FlagEvalReason::Default);

    // 4. Explicit first-argument bucket expression in `fractional`
    let explicit_bucket_cfg = r#"{
      "flags": {
        "org-tier-split": {
          "state": "ENABLED",
          "variants": { "a": "alpha", "b": "beta" },
          "defaultVariant": "a",
          "targeting": {
            "fractional": [
              { "var": "orgId" },
              ["a", 50],
              ["b", 50]
            ]
          }
        }
      }
    }"#;
    let org_eval = FlagEvaluator::from_json_str(explicit_bucket_cfg).expect("explicit fractional");
    let org_first = org_eval
        .evaluate_flag("org-tier-split", &json!({ "orgId": "org-777" }))
        .unwrap();
    assert_eq!(org_first.reason, FlagEvalReason::TargetingMatch);
    for _ in 0..100 {
        assert_eq!(
            org_eval
                .evaluate_flag("org-tier-split", &json!({ "orgId": "org-777" }))
                .unwrap(),
            org_first
        );
    }
}

#[test]
fn flagd_semver_starts_with_ends_with_jsonlogic_and_disabled_states_work() {
    let evaluator = FlagEvaluator::from_json_str(sample_flagd_json()).expect("valid flagd JSON");

    // `ends_with` via `$evaluators` `$ref`
    let corp = evaluator
        .evaluate_flag(
            "checkout-v2-rollout",
            &json!({ "targetingKey": "u-1", "email": "sre@makefast.dev" }),
        )
        .unwrap();
    assert_eq!(corp.variant.as_deref(), Some("treatment"));
    assert_eq!(corp.value, json!(true));
    assert_eq!(corp.reason, FlagEvalReason::TargetingMatch);

    // `starts_with` + `sem_ver` (`^2.1.0`)
    let sdk_match = evaluator
        .evaluate_flag(
            "agent-sdk-protocol",
            &json!({ "region": "us-west-2", "sdkVersion": "2.4.1" }),
        )
        .unwrap();
    assert_eq!(sdk_match.variant.as_deref(), Some("streaming"));
    assert_eq!(sdk_match.value, json!("v2-bidi-stream"));
    assert_eq!(sdk_match.reason, FlagEvalReason::TargetingMatch);

    // `sem_ver` `>= 3.0.0` even in non-US region
    let sdk_v3 = evaluator
        .evaluate_flag(
            "agent-sdk-protocol",
            &json!({ "region": "eu-central-1", "sdkVersion": "v3.1.0" }),
        )
        .unwrap();
    assert_eq!(sdk_v3.variant.as_deref(), Some("experimental"));
    assert_eq!(sdk_v3.value, json!("v3-quic"));
    assert_eq!(sdk_v3.reason, FlagEvalReason::TargetingMatch);

    // Old SDK (`1.9.4`) falls through `if` (`null`) -> `defaultVariant` with `DEFAULT` reason
    let sdk_old = evaluator
        .evaluate_flag(
            "agent-sdk-protocol",
            &json!({ "region": "us-east-1", "sdkVersion": "1.9.4" }),
        )
        .unwrap();
    assert_eq!(sdk_old.variant.as_deref(), Some("legacy"));
    assert_eq!(sdk_old.value, json!("v1-json"));
    assert_eq!(sdk_old.reason, FlagEvalReason::Default);

    // All remaining `sem_ver` operators (`=`, `!=`, `<`, `<=`, `>`, `~`) + JSONLogic (`in`, `or`, `!`, `<`)
    let matrix_cfg = r#"{
      "flags": {
        "matrix-check": {
          "state": "ENABLED",
          "variants": { "pass": 100, "fail": 0 },
          "defaultVariant": "fail",
          "targeting": {
            "if": [
              {
                "and": [
                  { "sem_ver": [{ "var": "v_eq" }, "=", "1.2.3"] },
                  { "sem_ver": [{ "var": "v_ne" }, "!=", "1.2.3"] },
                  { "sem_ver": [{ "var": "v_lt" }, "<", "2.0.0"] },
                  { "sem_ver": [{ "var": "v_le" }, "<=", "1.5.0"] },
                  { "sem_ver": [{ "var": "v_gt" }, ">", "1.0.0"] },
                  { "sem_ver": [{ "var": "v_tilde" }, "~", "1.4.0"] },
                  { "in": [{ "var": "plan" }, ["pro", "enterprise"]] },
                  { "<=": [1, { "var": "seats" }, 500] },
                  { "!": [{ "===": [{ "var": "suspended" }, true] }] },
                  { "or": [{ "==": [{ "var": "region" }, "eu"] }, { "!=": [{ "var": "seats" }, 0] }] }
                ]
              },
              "pass",
              "fail"
            ]
          }
        }
      }
    }"#;
    let matrix_eval = FlagEvaluator::from_json_str(matrix_cfg).expect("matrix flagd config");
    let matrix_ok = matrix_eval
        .evaluate_flag(
            "matrix-check",
            &json!({
                "v_eq": "1.2.3",
                "v_ne": "1.2.4",
                "v_lt": "1.9.9",
                "v_le": "1.5.0",
                "v_gt": "1.0.1",
                "v_tilde": "1.4.9",
                "plan": "enterprise",
                "seats": 120,
                "suspended": false,
                "region": "us"
            }),
        )
        .unwrap();
    assert_eq!(matrix_ok.value, json!(100));
    assert_eq!(matrix_ok.reason, FlagEvalReason::TargetingMatch);

    // Tilde minor mismatch (`1.5.0` does not match `~1.4.0`) -> `"fail"`
    let tilde_miss = matrix_eval
        .evaluate_flag(
            "matrix-check",
            &json!({
                "v_eq": "1.2.3",
                "v_ne": "1.2.4",
                "v_lt": "1.9.9",
                "v_le": "1.5.0",
                "v_gt": "1.0.1",
                "v_tilde": "1.5.0",
                "plan": "enterprise",
                "seats": 120,
                "suspended": false,
                "region": "us"
            }),
        )
        .unwrap();
    assert_eq!(tilde_miss.value, json!(0));

    // `STATIC` and `DISABLED` reasons
    let static_res = evaluator
        .evaluate_flag("static-banner-copy", &json!({}))
        .unwrap();
    assert_eq!(static_res.reason, FlagEvalReason::Static);
    assert_eq!(static_res.value["badge"], json!("GA"));

    let disabled_res = evaluator
        .evaluate_flag("killswitch-legacy-sync", &json!({ "targetingKey": "any" }))
        .unwrap();
    assert_eq!(disabled_res.reason, FlagEvalReason::Disabled);
    assert_eq!(disabled_res.variant.as_deref(), Some("off"));
    assert_eq!(disabled_res.value, json!(false));
}

#[tokio::test]
async fn live_ofrep_http_server_serves_single_flag_bulk_evaluation_404_and_healthz() {
    let evaluator = FlagEvaluator::from_json_str(sample_flagd_json()).expect("valid flagd JSON");
    let bind_addr: SocketAddr = "127.0.0.1:0".parse().unwrap();
    let server = start_flagd_ofrep_server(bind_addr, evaluator.clone())
        .await
        .expect("start OFREP server");
    let addr = server.local_addr();

    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build_http();

    // 1. `GET /healthz` -> 200 OK
    let health_req = Request::builder()
        .method(Method::GET)
        .uri(format!("http://{addr}/healthz"))
        .body(Full::new(Bytes::new()))
        .unwrap();
    let health_res = client.request(health_req).await.expect("GET /healthz");
    assert_eq!(health_res.status(), StatusCode::OK);

    // 2. Single flag evaluation: `POST /ofrep/v1/evaluate/flags/agent-sdk-protocol` -> 200 OK `TARGETING_MATCH`
    let eval_body = serde_json::to_vec(&json!({
        "context": {
            "targetingKey": "agent-node-01",
            "region": "us-east-1",
            "sdkVersion": "2.3.0"
        }
    }))
    .unwrap();
    let single_req = Request::builder()
        .method(Method::POST)
        .uri(format!(
            "http://{addr}/ofrep/v1/evaluate/flags/agent-sdk-protocol"
        ))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(eval_body)))
        .unwrap();
    let single_res = client.request(single_req).await.expect("OFREP single eval");
    assert_eq!(single_res.status(), StatusCode::OK);
    let single_bytes = single_res.into_body().collect().await.unwrap().to_bytes();
    let single_parsed: FlagEvaluationResult = serde_json::from_slice(&single_bytes).unwrap();
    assert_eq!(single_parsed.key, "agent-sdk-protocol");
    assert_eq!(single_parsed.value, json!("v2-bidi-stream"));
    assert_eq!(single_parsed.variant.as_deref(), Some("streaming"));
    assert_eq!(single_parsed.reason, FlagEvalReason::TargetingMatch);

    // 3. Unknown flag: `POST /ofrep/v1/evaluate/flags/does-not-exist` -> 404 Not Found `FLAG_NOT_FOUND`
    let missing_req = Request::builder()
        .method(Method::POST)
        .uri(format!(
            "http://{addr}/ofrep/v1/evaluate/flags/does-not-exist"
        ))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from_static(b"{\"context\":{}}")))
        .unwrap();
    let missing_res = client.request(missing_req).await.expect("OFREP 404 eval");
    assert_eq!(missing_res.status(), StatusCode::NOT_FOUND);
    let missing_json: Value =
        serde_json::from_slice(&missing_res.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    assert_eq!(missing_json["errorCode"], json!("FLAG_NOT_FOUND"));
    assert_eq!(missing_json["key"], json!("does-not-exist"));

    // 4. Bulk flag evaluation: `POST /ofrep/v1/evaluate/flags` -> 200 OK `{ "flags": [...] }`
    let bulk_body = serde_json::to_vec(&json!({
        "context": {
            "targetingKey": "sre-lead",
            "email": "lead@makefast.dev",
            "region": "eu-west-1",
            "sdkVersion": "1.0.0"
        }
    }))
    .unwrap();
    let bulk_req = Request::builder()
        .method(Method::POST)
        .uri(format!("http://{addr}/ofrep/v1/evaluate/flags"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(bulk_body)))
        .unwrap();
    let bulk_res = client.request(bulk_req).await.expect("OFREP bulk eval");
    assert_eq!(bulk_res.status(), StatusCode::OK);
    let bulk_parsed: OfrepBulkEvaluationResponse =
        serde_json::from_slice(&bulk_res.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(bulk_parsed.flags.len(), 4);

    let find_flag = |k: &str| {
        bulk_parsed
            .flags
            .iter()
            .find(|f| f.key == k)
            .unwrap_or_else(|| panic!("missing flag {k}"))
    };
    assert_eq!(
        find_flag("agent-sdk-protocol").reason,
        FlagEvalReason::Default
    );
    assert_eq!(
        find_flag("checkout-v2-rollout").reason,
        FlagEvalReason::TargetingMatch
    );
    assert_eq!(
        find_flag("static-banner-copy").reason,
        FlagEvalReason::Static
    );
    assert_eq!(
        find_flag("killswitch-legacy-sync").reason,
        FlagEvalReason::Disabled
    );

    server.shutdown().await;
}
