//! Security, correctness, DoS, and integrity regression & property tests for `mf-rollout`:
//! - `flagd`: JSONLogic step budget (DAG bomb DoS), `cat` 256 KiB output cap, `$evaluators`
//!   DFS cycle detection, MurmurHash3 32-bit fractional bucketing, `+Inf`/non-numeric weight
//!   rejection, dynamic bucket/key expressions, `sem_ver` compound operator rejection &
//!   SemVer 2.0.0 §10 build metadata equivalence, OFREP Bearer auth & header timeout.
//! - `merge_queue`: empty-batch return `[]`, concurrent evaluator serialization, re-enqueue
//!   preserving FIFO & `ReadyToMerge` and tail-requeuing evicted PRs.
//! - `canary`: `NaN`/non-finite threshold rejection, `baseline_p99_ms <= 0.0` fail-closed,
//!   SLO server header read timeout & connection draining.
//! - `finops_feedback`: non-USD currency separation & warnings, `ChargeCategory`/`ResourceId`/
//!   `RegionId` preservation, empty `ServiceName` on credit/adjustment/tax rows, RFC 4180
//!   malformed trailing characters after closing quote rejection.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, Barrier, Mutex};
use std::time::Duration;

use bytes::Bytes;
use http::{header, Method, Request, StatusCode};
use http_body_util::{BodyExt, Empty, Full};
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use mf_protocol::{CanaryDecisionKind, CloudProvider, MergeQueueEntryStatus};
use mf_rollout::{
    evaluate_canary_slo, ingest_focus_1_2_csv, ingest_focus_1_2_csv_detailed, murmurhash3_x86_32,
    provider_spend_usd, start_flagd_ofrep_server_with_auth, start_flagd_ofrep_server_with_config,
    CanaryTelemetryWindow, FlagEvalReason, FlagEvaluator, FlagdConfig, FlagdOfrepServerConfig,
    RolloutError, SloWebhookServer, SpeculativeMergeQueue,
};
use proptest::prelude::*;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

// ===========================================================================
// 1. `flagd` Security, DoS & Spec Conformance Regression Tests
// ===========================================================================

#[test]
fn flagd_jsonlogic_dag_step_budget_blocks_exponential_expansion() {
    // Construct a shallow (depth < 64) 16-level binary DAG over `$evaluators`:
    // `e0` references `e1` twice, ..., `e15` references `e16` twice => 2^16 = 65,536 visits.
    let mut evaluators = serde_json::Map::new();
    for level in 0..16 {
        let next = format!("e{}", level + 1);
        evaluators.insert(
            format!("e{level}"),
            json!({
                "and": [
                    { "$ref": next },
                    { "$ref": next }
                ]
            }),
        );
    }
    evaluators.insert("e16".to_string(), json!(true));

    let cfg = json!({
        "$evaluators": evaluators,
        "flags": {
            "dag-bomb": {
                "state": "ENABLED",
                "variants": { "on": true, "off": false },
                "defaultVariant": "off",
                "targeting": {
                    "if": [
                        { "$ref": "e0" },
                        "on",
                        "off"
                    ]
                }
            }
        }
    });

    let evaluator = FlagEvaluator::from_json_str(&cfg.to_string()).expect("acyclic DAG parses");
    let err = evaluator
        .evaluate_flag("dag-bomb", &json!({}))
        .expect_err("exponential DAG expansion must exceed step budget");
    assert!(
        matches!(err, RolloutError::InvalidInput(ref m) if m.contains("step budget")),
        "expected step budget error, got {err:?}"
    );
}

#[test]
fn flagd_cat_enforces_256_kib_output_cap() {
    // 10-level doubling via `$ref` on a 1 KiB seed => 1024 * 2^10 = 1 MiB > 256 KiB.
    let mut evaluators = serde_json::Map::new();
    evaluators.insert("s0".to_string(), json!("A".repeat(1024)));
    for level in 1..=10 {
        let prev = format!("s{}", level - 1);
        evaluators.insert(
            format!("s{level}"),
            json!({ "cat": [{ "$ref": prev }, { "$ref": prev }] }),
        );
    }

    let cfg = json!({
        "$evaluators": evaluators,
        "flags": {
            "cat-bomb": {
                "state": "ENABLED",
                "variants": { "ok": true, "no": false },
                "defaultVariant": "no",
                "targeting": {
                    "if": [
                        { "starts_with": [{ "$ref": "s10" }, "A"] },
                        "ok",
                        "no"
                    ]
                }
            },
            "cat-safe": {
                "state": "ENABLED",
                "variants": { "ok": true, "no": false },
                "defaultVariant": "no",
                "targeting": {
                    "if": [
                        { "starts_with": [{ "$ref": "s7" }, "A"] },
                        "ok",
                        "no"
                    ]
                }
            }
        }
    });

    let evaluator = FlagEvaluator::from_json_str(&cfg.to_string()).expect("valid config");
    // s7 = 128 KiB <= 256 KiB -> succeeds
    let safe = evaluator
        .evaluate_flag("cat-safe", &json!({}))
        .expect("128 KiB cat must succeed");
    assert_eq!(safe.variant.as_deref(), Some("ok"));

    // s10 = 1 MiB > 256 KiB -> rejected
    let err = evaluator
        .evaluate_flag("cat-bomb", &json!({}))
        .expect_err("cat > 256 KiB must be rejected");
    assert!(
        matches!(err, RolloutError::InvalidInput(ref m) if m.contains("`cat` output exceeded")),
        "expected cat cap error, got {err:?}"
    );
}

#[test]
fn flagd_validate_detects_direct_and_indirect_evaluator_cycles() {
    // 1. Direct self-cycle: a -> a
    let self_cycle = json!({
        "$evaluators": {
            "a": { "$ref": "a" }
        },
        "flags": {}
    });
    let err = FlagdConfig::from_json_str(&self_cycle.to_string())
        .expect_err("direct self-cycle must fail validation");
    assert!(
        matches!(err, RolloutError::InvalidInput(ref m) if m.contains("cyclic `$evaluators`")),
        "got {err:?}"
    );

    // 2. Mutual 3-cycle: a -> b -> c -> a
    let three_cycle = json!({
        "$evaluators": {
            "a": { "and": [true, { "$ref": "b" }] },
            "b": { "or": [false, { "$ref": "c" }] },
            "c": { "!": [{ "$ref": "a" }] }
        },
        "flags": {}
    });
    let err = FlagdConfig::from_json_str(&three_cycle.to_string())
        .expect_err("3-node cycle must fail validation");
    assert!(
        matches!(err, RolloutError::InvalidInput(ref m) if m.contains("cyclic `$evaluators`")),
        "got {err:?}"
    );

    // 3. Acyclic diamond DAG: a -> {b, c}, b -> d, c -> d => valid!
    let diamond = json!({
        "$evaluators": {
            "a": { "and": [{ "$ref": "b" }, { "$ref": "c" }] },
            "b": { "$ref": "d" },
            "c": { "$ref": "d" },
            "d": { "==": [{ "var": "x" }, 1] }
        },
        "flags": {}
    });
    FlagdConfig::from_json_str(&diamond.to_string()).expect("acyclic diamond DAG must validate");
}

#[test]
fn flagd_fractional_murmurhash3_vectors_and_spec_bucketing() {
    // Standard MurmurHash3 x86 32-bit (seed 0) reference vectors
    assert_eq!(murmurhash3_x86_32(b"", 0), 0x0000_0000);
    assert_eq!(murmurhash3_x86_32(b"hello", 0), 0x248b_fa47);
    assert_eq!(murmurhash3_x86_32(b"hello, world", 0), 0x149b_bb7f);
    assert_eq!(
        murmurhash3_x86_32(b"The quick brown fox jumps over the lazy dog", 0),
        0x2e4f_f723
    );

    // Verify FlagEvaluator fractional matches exact MurmurHash3 signed-i32 flagd formula
    let cfg = json!({
        "flags": {
            "rollout": {
                "state": "ENABLED",
                "variants": { "a": "alpha", "b": "beta", "c": "gamma" },
                "defaultVariant": "a",
                "targeting": {
                    "fractional": [
                        ["a", 25],
                        ["b", 50],
                        ["c", 25]
                    ]
                }
            }
        }
    });
    let eval = FlagEvaluator::from_json_str(&cfg.to_string()).expect("valid flagd");
    for key in ["user-1", "user-2", "user-3", "tenant-42", "abc", "xyz-999"] {
        let seed = format!("rollout{key}");
        let hash_i32 = murmurhash3_x86_32(seed.as_bytes(), 0) as i32;
        let ratio = ((hash_i32 as f64).abs() / (i32::MAX as f64)).min(1.0) * 100.0;
        let expected = if ratio < 25.0 {
            "a"
        } else if ratio < 75.0 {
            "b"
        } else {
            "c"
        };
        let actual = eval
            .evaluate_flag("rollout", &json!({ "targetingKey": key }))
            .expect("eval fractional");
        assert_eq!(actual.variant.as_deref(), Some(expected), "key={key}");
    }
}

#[test]
fn flagd_fractional_rejects_overflow_total_weight_and_non_numeric_weights() {
    // 1. Total weight overflow to +Inf (1e308 + 1e308)
    let inf_cfg = json!({
        "flags": {
            "overflow": {
                "state": "ENABLED",
                "variants": { "a": 1, "b": 2 },
                "defaultVariant": "a",
                "targeting": {
                    "fractional": [
                        ["a", 1.0e308],
                        ["b", 1.0e308]
                    ]
                }
            }
        }
    });
    let eval_inf = FlagEvaluator::from_json_str(&inf_cfg.to_string()).expect("parse");
    let err = eval_inf
        .evaluate_flag("overflow", &json!({ "targetingKey": "u-1" }))
        .expect_err("total weight +Inf must error");
    assert!(
        matches!(err, RolloutError::InvalidInput(ref m) if m.contains("non-finite")),
        "got {err:?}"
    );

    // 2. Non-numeric weight in first bucket tuple
    let bad_weight_cfg = json!({
        "flags": {
            "bad-weight": {
                "state": "ENABLED",
                "variants": { "a": 1, "b": 2 },
                "defaultVariant": "a",
                "targeting": {
                    "fractional": [
                        ["a", "not-a-number"],
                        ["b", 50]
                    ]
                }
            }
        }
    });
    let eval_bad = FlagEvaluator::from_json_str(&bad_weight_cfg.to_string()).expect("parse");
    let err = eval_bad
        .evaluate_flag("bad-weight", &json!({ "targetingKey": "u-1" }))
        .expect_err("non-numeric weight must error instead of defaulting to 0");
    assert!(
        matches!(err, RolloutError::InvalidInput(ref m) if m.contains("finite number")),
        "got {err:?}"
    );

    // 3. Dynamic null weight in second bucket tuple
    let null_weight_cfg = json!({
        "flags": {
            "null-weight": {
                "state": "ENABLED",
                "variants": { "a": 1, "b": 2 },
                "defaultVariant": "a",
                "targeting": {
                    "fractional": [
                        ["a", 50],
                        ["b", { "var": "missingWeight" }]
                    ]
                }
            }
        }
    });
    let eval_null = FlagEvaluator::from_json_str(&null_weight_cfg.to_string()).expect("parse");
    let err = eval_null
        .evaluate_flag("null-weight", &json!({ "targetingKey": "u-1" }))
        .expect_err("null weight must error");
    assert!(matches!(err, RolloutError::InvalidInput(_)));
}

#[test]
fn flagd_fractional_handles_dynamic_bucket_expressions_and_dynamic_key_expressions() {
    // 1. Dynamic bucketing key expression (`{"cat": [...]}`) as first argument
    let dynamic_key_cfg = json!({
        "flags": {
            "dyn-key": {
                "state": "ENABLED",
                "variants": { "v1": "one", "v2": "two" },
                "defaultVariant": "v1",
                "targeting": {
                    "fractional": [
                        { "cat": [{ "var": "$flagd.flagKey" }, ":", { "var": "tenantId" }] },
                        ["v1", 50],
                        ["v2", 50]
                    ]
                }
            }
        }
    });
    let eval_key = FlagEvaluator::from_json_str(&dynamic_key_cfg.to_string()).expect("parse");
    let res = eval_key
        .evaluate_flag("dyn-key", &json!({ "tenantId": "acme-corp" }))
        .expect("dynamic cat key should evaluate");
    assert_eq!(res.reason, FlagEvalReason::TargetingMatch);
    assert!(matches!(res.variant.as_deref(), Some("v1" | "v2")));

    // 2. Dynamic variant expression (`[{"var": "firstVar"}, 100]`) as FIRST bucket tuple
    //    (must be recognized as a bucket tuple, NOT misclassified as a bucketing key!)
    let dynamic_tuple_cfg = json!({
        "flags": {
            "dyn-tuple": {
                "state": "ENABLED",
                "variants": { "alpha": 1, "beta": 2 },
                "defaultVariant": "alpha",
                "targeting": {
                    "fractional": [
                        [{ "var": "primaryVariant" }, { "var": "primaryWeight" }],
                        ["alpha", 0]
                    ]
                }
            }
        }
    });
    let eval_tuple = FlagEvaluator::from_json_str(&dynamic_tuple_cfg.to_string()).expect("parse");
    let res = eval_tuple
        .evaluate_flag(
            "dyn-tuple",
            &json!({
                "targetingKey": "user-99",
                "primaryVariant": "beta",
                "primaryWeight": 100
            }),
        )
        .expect("dynamic bucket tuple must evaluate");
    assert_eq!(res.reason, FlagEvalReason::TargetingMatch);
    assert_eq!(res.variant.as_deref(), Some("beta"));
    assert_eq!(res.value, json!(2));
}

#[test]
fn flagd_semver_rejects_compound_operators_and_ignores_build_metadata() {
    // 1. Compound operator / comma / whitespace injection inside `^` and `~`
    for injected in [
        "1.0.0, >=0.0.0",
        "1.0.0, <9.0.0",
        "1.0.0 >=0.0.0",
        ">=1.0.0",
        "^1.0.0",
        "~1.0.0",
        "=1.0.0",
        "*",
    ] {
        for op in ["^", "~"] {
            let cfg = json!({
                "flags": {
                    "sv": {
                        "state": "ENABLED",
                        "variants": { "ok": true, "no": false },
                        "defaultVariant": "no",
                        "targeting": {
                            "if": [
                                { "sem_ver": [{ "var": "v" }, op, injected] },
                                "ok",
                                "no"
                            ]
                        }
                    }
                }
            });
            let eval = FlagEvaluator::from_json_str(&cfg.to_string()).expect("parse");
            let err = eval
                .evaluate_flag("sv", &json!({ "v": "1.2.3" }))
                .expect_err(&format!("expected rejection for op={op}, rhs={injected:?}"));
            assert!(
                matches!(err, RolloutError::InvalidInput(_)),
                "op={op}, rhs={injected:?}: got {err:?}"
            );
        }
    }

    // 2. SemVer 2.0.0 §10 build metadata equivalence across all operators
    let build_cfg = json!({
        "flags": {
            "build-eq": {
                "state": "ENABLED",
                "variants": { "pass": true, "fail": false },
                "defaultVariant": "fail",
                "targeting": {
                    "if": [
                        {
                            "and": [
                                { "sem_ver": ["1.2.3+build.1", "=", "1.2.3+build.2"] },
                                { "sem_ver": ["1.2.3+sha.aaa", "==", "1.2.3+sha.bbb"] },
                                { "!": [{ "sem_ver": ["1.2.3+build.1", "!=", "1.2.3+build.2"] }] },
                                { "!": [{ "sem_ver": ["1.2.3+build.1", "<", "1.2.3+build.2"] }] },
                                { "!": [{ "sem_ver": ["1.2.3+build.1", ">", "1.2.3+build.2"] }] },
                                { "sem_ver": ["1.2.3+build.1", "<=", "1.2.3+build.2"] },
                                { "sem_ver": ["1.2.3+build.1", ">=", "1.2.3+build.2"] },
                                { "sem_ver": ["1.4.0+ci.99", "^", "1.2.0+meta.1"] },
                                { "sem_ver": ["1.2.9+ci.99", "~", "1.2.0+meta.1"] }
                            ]
                        },
                        "pass",
                        "fail"
                    ]
                }
            }
        }
    });
    let eval = FlagEvaluator::from_json_str(&build_cfg.to_string()).expect("parse");
    let res = eval.evaluate_flag("build-eq", &json!({})).expect("eval");
    assert_eq!(res.variant.as_deref(), Some("pass"));
    assert_eq!(res.value, json!(true));
}

#[tokio::test]
async fn flagd_ofrep_server_enforces_bearer_auth_and_header_read_timeout() {
    let cfg = json!({
        "flags": {
            "feature-a": {
                "state": "ENABLED",
                "variants": { "on": true },
                "defaultVariant": "on",
                "targeting": {}
            }
        }
    });
    let evaluator = FlagEvaluator::from_json_str(&cfg.to_string()).expect("valid flagd");
    let bind: SocketAddr = "127.0.0.1:0".parse().unwrap();

    // Empty bearer token must be rejected at startup.
    assert!(
        start_flagd_ofrep_server_with_auth(bind, evaluator.clone(), Some("   ".to_string()))
            .await
            .is_err()
    );

    // Start authenticated server with short header timeout for Slowloris test.
    let server = start_flagd_ofrep_server_with_config(
        bind,
        evaluator,
        FlagdOfrepServerConfig {
            bearer_token: Some("s3cr3t-ofrep-token".to_string()),
            max_concurrent_connections: 16,
            header_read_timeout: Duration::from_millis(150),
            body_read_timeout: Duration::from_secs(5),
        },
    )
    .await
    .expect("start authenticated OFREP server");
    let addr = server.local_addr();
    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build_http();

    // 1. `/healthz` works without token
    let health = client
        .request(
            Request::builder()
                .method(Method::GET)
                .uri(format!("http://{addr}/healthz"))
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .expect("healthz");
    assert_eq!(health.status(), StatusCode::OK);

    // 2. Missing Authorization -> 401 Unauthorized + WWW-Authenticate: Bearer
    let unauth = client
        .request(
            Request::builder()
                .method(Method::POST)
                .uri(format!("http://{addr}/ofrep/v1/evaluate/flags/feature-a"))
                .body(Full::new(Bytes::from_static(b"{\"context\":{}}")))
                .unwrap(),
        )
        .await
        .expect("unauth request");
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        unauth
            .headers()
            .get(header::WWW_AUTHENTICATE)
            .and_then(|v| v.to_str().ok()),
        Some("Bearer")
    );

    // 3. Wrong Bearer token -> 401 Unauthorized
    let wrong_auth = client
        .request(
            Request::builder()
                .method(Method::POST)
                .uri(format!("http://{addr}/ofrep/v1/evaluate/flags"))
                .header(header::AUTHORIZATION, "Bearer wrong-token")
                .body(Full::new(Bytes::from_static(b"{\"context\":{}}")))
                .unwrap(),
        )
        .await
        .expect("wrong auth");
    assert_eq!(wrong_auth.status(), StatusCode::UNAUTHORIZED);

    // 4. Correct Bearer token -> 200 OK
    let ok_resp = client
        .request(
            Request::builder()
                .method(Method::POST)
                .uri(format!("http://{addr}/ofrep/v1/evaluate/flags/feature-a"))
                .header(header::AUTHORIZATION, "Bearer s3cr3t-ofrep-token")
                .body(Full::new(Bytes::from_static(b"{\"context\":{}}")))
                .unwrap(),
        )
        .await
        .expect("authorized request");
    assert_eq!(ok_resp.status(), StatusCode::OK);

    // 5. Slowloris partial HTTP header must be terminated by `header_read_timeout`
    let mut slow_stream = TcpStream::connect(addr).await.expect("connect slowloris");
    slow_stream
        .write_all(b"POST /ofrep/v1/evaluate/flags HTTP/1.1\r\nHost: localhost\r\n")
        .await
        .expect("write partial headers");
    let mut buf = [0u8; 256];
    let read_res = tokio::time::timeout(Duration::from_secs(2), slow_stream.read(&mut buf))
        .await
        .expect("server must close slowloris connection before 2s");
    // Connection closed (0 bytes) or 408 timeout response from hyper
    match read_res {
        Ok(0) => {}
        Ok(n) => {
            let text = String::from_utf8_lossy(&buf[..n]);
            assert!(
                text.contains("408") || text.is_empty(),
                "unexpected slowloris response: {text}"
            );
        }
        Err(_) => {}
    }

    server.shutdown().await;
}

// ===========================================================================
// 2. `merge_queue` Regression Tests
// ===========================================================================

#[test]
fn merge_queue_empty_batch_returns_empty_not_historical_prs() {
    let queue = SpeculativeMergeQueue::open_in_memory().expect("open queue");
    for pr in 1..=3 {
        queue
            .enqueue(pr, &format!("sha-{pr}"), "alice")
            .expect("enqueue");
    }

    let first = queue
        .evaluate_batch_with_bisection_report(|_| true)
        .expect("first eval");
    assert_eq!(first.merged_prs, vec![1, 2, 3]);
    assert_eq!(first.evaluations_run, 1);

    // Second evaluation with no active (Queued/Speculating) PRs must return empty!
    let second = queue
        .evaluate_batch_with_bisection_report(|_| {
            panic!("proof callback must not run on empty active batch")
        })
        .expect("second eval");
    assert!(second.items.is_empty());
    assert!(second.merged_prs.is_empty());
    assert!(second.evicted_prs.is_empty());
    assert_eq!(second.evaluations_run, 0);

    // Historical PRs are still persisted in `list()`.
    assert_eq!(queue.list().expect("list").len(), 3);
}

#[test]
fn merge_queue_concurrent_evaluators_are_serialized_without_speculating_race() {
    let queue = Arc::new(SpeculativeMergeQueue::open_in_memory().expect("open queue"));
    for pr in 1..=4 {
        queue
            .enqueue(pr, &format!("sha-{pr}"), "bob")
            .expect("enqueue");
    }

    let barrier = Arc::new(Barrier::new(2));
    let q1 = Arc::clone(&queue);
    let b1 = Arc::clone(&barrier);
    let t1 = std::thread::spawn(move || {
        b1.wait();
        q1.evaluate_batch_with_bisection_report(|_| {
            std::thread::sleep(Duration::from_millis(80));
            true
        })
        .expect("t1 eval")
    });

    let q2 = Arc::clone(&queue);
    let b2 = Arc::clone(&barrier);
    let t2 = std::thread::spawn(move || {
        b2.wait();
        q2.evaluate_batch_with_bisection_report(|_| {
            std::thread::sleep(Duration::from_millis(80));
            true
        })
        .expect("t2 eval")
    });

    let r1 = t1.join().expect("join t1");
    let r2 = t2.join().expect("join t2");

    // Exactly one evaluator claimed and evaluated the 4 PRs; the second waited and got an empty batch.
    assert_eq!(r1.evaluations_run + r2.evaluations_run, 1);
    assert_eq!(r1.items.len() + r2.items.len(), 4);
    assert!(r1.items.is_empty() || r2.items.is_empty());
}

#[test]
fn merge_queue_reenqueue_preserves_fifo_and_ready_to_merge_and_requeues_evicted_at_tail() {
    let queue = SpeculativeMergeQueue::open_in_memory().expect("open queue");
    queue.enqueue(10, "sha-10-v1", "alice").expect("enqueue 10");
    queue.enqueue(20, "sha-20-v1", "bob").expect("enqueue 20");
    queue.enqueue(30, "sha-30-v1", "carol").expect("enqueue 30");

    // 1. Re-enqueuing an already-Queued PR updates SHA in place while preserving FIFO position.
    let updated = queue
        .enqueue(10, "sha-10-v2", "alice")
        .expect("re-enqueue queued 10");
    assert_eq!(updated.status, MergeQueueEntryStatus::Queued);
    assert_eq!(updated.commit_sha, "sha-10-v2");
    let order_before: Vec<u64> = queue
        .list()
        .expect("list")
        .into_iter()
        .map(|i| i.pr_number)
        .collect();
    assert_eq!(order_before, vec![10, 20, 30]);

    // 2. Evaluate batch where PR #20 regresses -> 10 & 30 become ReadyToMerge, 20 EvictedRegression.
    let report = queue
        .evaluate_batch_with_bisection_report(|batch| batch.iter().all(|i| i.pr_number != 20))
        .expect("bisect");
    assert_eq!(report.merged_prs, vec![10, 30]);
    assert_eq!(report.evicted_prs, vec![20]);

    // 3. Re-enqueuing ReadyToMerge PR #10 must NOT reset it to Queued or overwrite its proven SHA!
    let rtm = queue
        .enqueue(10, "sha-10-overwrite-attempt", "mallory")
        .expect("re-enqueue ReadyToMerge 10");
    assert_eq!(rtm.status, MergeQueueEntryStatus::ReadyToMerge);
    assert_eq!(rtm.commit_sha, "sha-10-v2");
    assert_eq!(rtm.author, "alice");

    // 4. Enqueue PR #40, then re-enqueue previously EvictedRegression PR #20 with a fix:
    //    PR #20 must move to the TAIL after PR #40 (FIFO fairness).
    queue.enqueue(40, "sha-40-v1", "dave").expect("enqueue 40");
    let requeued_20 = queue
        .enqueue(20, "sha-20-fix", "bob")
        .expect("re-enqueue evicted 20");
    assert_eq!(requeued_20.status, MergeQueueEntryStatus::Queued);
    assert_eq!(requeued_20.commit_sha, "sha-20-fix");
    assert!(requeued_20.eviction_reason.is_none());

    let listed = queue.list().expect("list after tail requeue");
    let pr_order: Vec<u64> = listed.iter().map(|i| i.pr_number).collect();
    assert_eq!(pr_order, vec![10, 30, 40, 20]);
    assert_eq!(listed[0].status, MergeQueueEntryStatus::ReadyToMerge);
    assert_eq!(listed[1].status, MergeQueueEntryStatus::ReadyToMerge);
    assert_eq!(listed[2].status, MergeQueueEntryStatus::Queued);
    assert_eq!(listed[3].status, MergeQueueEntryStatus::Queued);
}

// ===========================================================================
// 3. `canary` Regression & Property Tests
// ===========================================================================

fn healthy_window() -> CanaryTelemetryWindow {
    CanaryTelemetryWindow {
        service: "checkout".to_string(),
        step_weight_pct: 20,
        sample_count: 1_000,
        min_required_samples: 500,
        baseline_error_rate: 0.002,
        canary_error_rate: 0.002,
        max_error_rate_delta: 0.01,
        baseline_p99_ms: 40.0,
        canary_p99_ms: 42.0,
        max_p99_ratio: 1.25,
    }
}

#[test]
fn canary_slo_rejects_nan_thresholds_and_fails_closed_on_non_positive_baseline() {
    let base = healthy_window();
    assert_eq!(
        evaluate_canary_slo(&base).decision,
        CanaryDecisionKind::Promote
    );

    // NaN / Inf / negative thresholds must NEVER promote (fail closed -> Rollback)
    for bad_window in [
        CanaryTelemetryWindow {
            max_error_rate_delta: f64::NAN,
            ..base.clone()
        },
        CanaryTelemetryWindow {
            max_error_rate_delta: f64::INFINITY,
            ..base.clone()
        },
        CanaryTelemetryWindow {
            max_error_rate_delta: -0.01,
            ..base.clone()
        },
        CanaryTelemetryWindow {
            max_p99_ratio: f64::NAN,
            ..base.clone()
        },
        CanaryTelemetryWindow {
            max_p99_ratio: f64::INFINITY,
            ..base.clone()
        },
        CanaryTelemetryWindow {
            max_p99_ratio: 0.0,
            ..base.clone()
        },
        CanaryTelemetryWindow {
            max_p99_ratio: -1.5,
            ..base.clone()
        },
        CanaryTelemetryWindow {
            baseline_p99_ms: -10.0,
            ..base.clone()
        },
        CanaryTelemetryWindow {
            canary_p99_ms: -1.0,
            ..base.clone()
        },
        CanaryTelemetryWindow {
            baseline_p99_ms: f64::NAN,
            ..base.clone()
        },
        CanaryTelemetryWindow {
            canary_p99_ms: f64::NAN,
            ..base.clone()
        },
    ] {
        let eval = evaluate_canary_slo(&bad_window);
        assert_eq!(
            eval.decision,
            CanaryDecisionKind::Rollback,
            "expected Rollback for {bad_window:?}, got {eval:?}"
        );
    }

    // Zero baseline p99 with healthy error rate must Hold (never Promote)
    let zero_baseline = CanaryTelemetryWindow {
        baseline_p99_ms: 0.0,
        canary_p99_ms: 50.0,
        ..base.clone()
    };
    assert_eq!(
        evaluate_canary_slo(&zero_baseline).decision,
        CanaryDecisionKind::Hold
    );

    // Zero baseline p99 WITH error rate breach must still Rollback
    let zero_baseline_with_err = CanaryTelemetryWindow {
        baseline_p99_ms: 0.0,
        canary_error_rate: 0.50,
        ..base
    };
    assert_eq!(
        evaluate_canary_slo(&zero_baseline_with_err).decision,
        CanaryDecisionKind::Rollback
    );
}

#[tokio::test]
async fn canary_slo_webhook_server_enforces_header_read_timeout_and_serves_requests() {
    let store: Arc<Mutex<BTreeMap<String, CanaryTelemetryWindow>>> =
        Arc::new(Mutex::new(BTreeMap::new()));
    store
        .lock()
        .unwrap()
        .insert("checkout".to_string(), healthy_window());

    let bind: SocketAddr = "127.0.0.1:0".parse().unwrap();
    let handle = SloWebhookServer::from_static_store(store)
        .with_max_concurrent_connections(8)
        .with_header_read_timeout(Duration::from_millis(150))
        .start(bind)
        .await
        .expect("start hardened SLO server");
    let addr = handle.local_addr();

    // Slowloris partial header connection must be closed promptly on timeout
    let mut slow = TcpStream::connect(addr).await.expect("connect slowloris");
    slow.write_all(b"GET /api/v1/slo-query?service=checkout HTTP/1.1\r\n")
        .await
        .expect("write partial headers");
    let mut buf = [0u8; 256];
    let read_res = tokio::time::timeout(Duration::from_secs(2), slow.read(&mut buf))
        .await
        .expect("SLO server must close slowloris connection before 2s");
    match read_res {
        Ok(0) => {}
        Ok(n) => {
            let text = String::from_utf8_lossy(&buf[..n]);
            assert!(
                text.contains("408") || text.is_empty(),
                "unexpected slowloris response: {text}"
            );
        }
        Err(_) => {}
    }

    // Normal request still succeeds after slowloris cleanup
    let client: Client<_, Empty<Bytes>> = Client::builder(TokioExecutor::new()).build_http();
    let resp = client
        .get(
            format!("http://{addr}/api/v1/slo-query?service=checkout")
                .parse()
                .unwrap(),
        )
        .await
        .expect("normal GET");
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let parsed: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(parsed["ok"], json!(true));

    handle.shutdown().await;
}

// ===========================================================================
// 4. `finops_feedback` FOCUS 1.2 & RFC 4180 CSV Regression Tests
// ===========================================================================

#[test]
fn finops_focus_separates_non_usd_currencies_and_preserves_metadata() {
    let csv = "\
ProviderName,ServiceName,BilledCost,EffectiveCost,ResourceId,RegionId,BillingCurrency,ChargeCategory\n\
AWS,Amazon EC2,100.00,85.00,arn:aws:ec2:us-east-1:1:instance/i-1,us-east-1,USD,Usage\n\
GCP,Cloud SQL,50.00,45.00,projects/p1/instances/db-1,us-central1,usd,Usage\n\
Azure,Virtual Machines,200.00,180.00,/subscriptions/s1/vm/eu-1,westeurope,EUR,Usage\n\
AWS,Amazon S3,75.00,70.00,arn:aws:s3:::eu-bucket,eu-west-2,GBP,Usage\n";

    let report = ingest_focus_1_2_csv_detailed(csv).expect("detailed focus ingest");

    // USD summary ONLY includes the 2 USD rows (EUR & GBP are NOT mixed into USD totals!)
    assert_eq!(report.usd_summary.records_ingested, 2);
    assert!((report.usd_summary.total_billed_usd - 150.00).abs() < 1e-9);
    assert!((report.usd_summary.total_effective_usd - 130.00).abs() < 1e-9);
    assert!((provider_spend_usd(&report.usd_summary, CloudProvider::Aws) - 85.00).abs() < 1e-9);
    assert!((provider_spend_usd(&report.usd_summary, CloudProvider::Gcp) - 45.00).abs() < 1e-9);
    assert!((provider_spend_usd(&report.usd_summary, CloudProvider::Azure) - 0.0).abs() < 1e-9);

    // Backward-compatible `ingest_focus_1_2_csv` matches `report.usd_summary`
    let compat = ingest_focus_1_2_csv(csv).expect("compat ingest");
    assert_eq!(compat.records_ingested, 2);
    assert!((compat.total_effective_usd - 130.00).abs() < 1e-9);

    // Non-USD currencies are preserved separately with explicit warnings
    assert_eq!(report.warnings.len(), 2);
    assert!(report.warnings[0].contains("EUR"));
    assert!(report.warnings[1].contains("GBP"));
    assert_eq!(report.by_currency["EUR"].record_count, 1);
    assert!((report.by_currency["EUR"].total_effective - 180.00).abs() < 1e-9);
    assert_eq!(report.by_currency["GBP"].record_count, 1);
    assert!((report.by_currency["GBP"].total_effective - 70.00).abs() < 1e-9);

    // ResourceId, RegionId, ChargeCategory preserved on records and USD breakdowns
    assert_eq!(report.records.len(), 4);
    assert_eq!(report.records[2].billing_currency, "EUR");
    assert_eq!(report.records[2].region_id, "westeurope");
    assert_eq!(report.records[2].resource_id, "/subscriptions/s1/vm/eu-1");
    assert_eq!(report.records[2].charge_category.as_deref(), Some("Usage"));
    assert!((report.by_region_usd["us-east-1"] - 85.00).abs() < 1e-9);
    assert!((report.by_resource_usd["projects/p1/instances/db-1"] - 45.00).abs() < 1e-9);
    assert!((report.by_charge_category_usd["Usage"] - 130.00).abs() < 1e-9);
}

#[test]
fn finops_focus_allows_empty_service_name_on_credit_adjustment_tax_rows_only() {
    let valid_credit_csv = "\
ProviderName,ServiceName,BilledCost,EffectiveCost,ResourceId,RegionId,ChargeCategory\n\
AWS,Amazon EC2,100.00,100.00,i-1,us-east-1,Usage\n\
AWS,,-20.00,-20.00,,us-east-1,Credit\n\
GCP,,-5.00,-5.00,,global,Adjustment\n\
Azure,,3.50,3.50,,eastus2,Tax\n";

    let report = ingest_focus_1_2_csv_detailed(valid_credit_csv).expect("credit/adj/tax rows ok");
    assert_eq!(report.usd_summary.records_ingested, 4);
    assert!((report.usd_summary.total_effective_usd - 78.50).abs() < 1e-9);
    assert!((report.usd_summary.by_service_usd["<Credit>"] - (-20.00)).abs() < 1e-9);
    assert!((report.usd_summary.by_service_usd["<Adjustment>"] - (-5.00)).abs() < 1e-9);
    assert!((report.usd_summary.by_service_usd["<Tax>"] - 3.50).abs() < 1e-9);
    assert_eq!(report.records[1].service_name, "");
    assert_eq!(report.records[1].charge_category.as_deref(), Some("Credit"));

    // Usage row with empty ServiceName MUST still be rejected!
    let invalid_usage_csv = "\
ProviderName,ServiceName,BilledCost,EffectiveCost,ResourceId,RegionId,ChargeCategory\n\
AWS,,10.00,10.00,i-1,us-east-1,Usage\n";
    let err = ingest_focus_1_2_csv(invalid_usage_csv)
        .expect_err("empty ServiceName on Usage row must fail");
    assert!(matches!(err, RolloutError::CsvParse(ref m) if m.contains("empty ServiceName")));
}

#[test]
fn finops_focus_rejects_malformed_trailing_chars_after_closing_quotes() {
    let cases = [
        "ProviderName,ServiceName,BilledCost,EffectiveCost,ResourceId,RegionId\n\"AWS\"trailing,EC2,10,10,r1,us-east-1\n",
        "ProviderName,ServiceName,BilledCost,EffectiveCost,ResourceId,RegionId\nAWS,\"EC2\"garbage,10,10,r1,us-east-1\n",
        "ProviderName,ServiceName,BilledCost,EffectiveCost,ResourceId,RegionId\nAWS,\"EC2\" ,10,10,r1,us-east-1\n",
        "ProviderName,ServiceName,BilledCost,EffectiveCost,ResourceId,RegionId\nAWS,\"EC2\"\"broken\"x,10,10,r1,us-east-1\n",
    ];
    for csv in cases {
        let err = ingest_focus_1_2_csv(csv)
            .expect_err(&format!("malformed trailing quote CSV must fail: {csv:?}"));
        assert!(
            matches!(err, RolloutError::CsvParse(ref m) if m.contains("trailing character")),
            "expected trailing character CsvParse error, got {err:?}"
        );
    }
}

// ===========================================================================
// 5. Property Tests for Hardened Invariants
// ===========================================================================

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn canary_slo_never_promotes_when_baseline_p99_is_non_positive(
        baseline_p99 in -1000.0f64..=0.0f64,
        canary_p99 in 0.0f64..=500.0f64,
        baseline_err in 0.0f64..=0.1f64,
    ) {
        let win = CanaryTelemetryWindow {
            service: "prop-svc".to_string(),
            step_weight_pct: 10,
            sample_count: 1_000,
            min_required_samples: 100,
            baseline_error_rate: baseline_err,
            canary_error_rate: baseline_err,
            max_error_rate_delta: 0.05,
            baseline_p99_ms: baseline_p99,
            canary_p99_ms: canary_p99,
            max_p99_ratio: 1.5,
        };
        let eval = evaluate_canary_slo(&win);
        prop_assert_ne!(eval.decision, CanaryDecisionKind::Promote);
    }

    #[test]
    fn flagd_murmurhash3_bucketing_handles_arbitrary_utf8_keys_without_panic(
        flag_key in "[a-z0-9-]{1,20}",
        targeting_key in ".{1,40}",
        w1 in 1u32..=1000u32,
        w2 in 1u32..=1000u32,
    ) {
        let cfg = json!({
            "flags": {
                flag_key.clone(): {
                    "state": "ENABLED",
                    "variants": { "a": true, "b": false },
                    "defaultVariant": "a",
                    "targeting": {
                        "fractional": [
                            ["a", w1],
                            ["b", w2]
                        ]
                    }
                }
            }
        });
        let eval = FlagEvaluator::from_json_str(&cfg.to_string()).expect("valid flagd");
        let res = eval
            .evaluate_flag(&flag_key, &json!({ "targetingKey": targeting_key }))
            .expect("fractional eval");
        prop_assert_eq!(res.reason, FlagEvalReason::TargetingMatch);
        prop_assert!(matches!(res.variant.as_deref(), Some("a" | "b")));
    }
}
