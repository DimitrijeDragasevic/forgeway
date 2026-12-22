use std::convert::Infallible;
use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use mf_replay::{
    detect_adya_isolation_cycles, explore_api_properties_async, load_corpus, parse_openapi_routes,
    prove_endpoint_concurrency_races_async, shrink_choice_sequence_async, ChoiceReader,
    ChoiceSequence, DetRng, PropertyExploreConfig, RaceProverConfig, TxAccessKind,
    TxOperationEvent, STEP_CHOICE_STRIDE,
};
use proptest::prelude::*;
use rusqlite::Connection;
use serde_json::Value;
use tempfile::tempdir;
use tokio::net::TcpListener;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn choice_sequence_shrinker_produces_shortlex_minimal_single_step_counterexample(
        seed in any::<u64>(),
        num_steps in 3usize..=7usize,
    ) {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        let mut rng = DetRng::new(seed);
        let mut seq = ChoiceSequence::random(&mut rng, num_steps);
        // Guarantee at least one step triggers failure predicate: slot 3 (payload_mode) >= 10
        let target_step = (seed as usize) % num_steps;
        seq.choices[target_step * STEP_CHOICE_STRIDE + 3] = 42;

        let predicate = |cand: ChoiceSequence| async move {
            let mut reader = ChoiceReader::new(&cand);
            while reader.has_remaining_step() {
                let _r = reader.draw_raw();
                let _id = reader.draw_raw();
                let _q = reader.draw_raw();
                let mode = reader.draw_raw();
                let _v = reader.draw_raw();
                let _e = reader.draw_raw();
                if mode >= 10 {
                    return true;
                }
            }
            false
        };

        let (shrunk, _probes) = rt.block_on(shrink_choice_sequence_async(&seq, 80, predicate));
        prop_assert!(predicate(shrunk.clone()).now_or_never_bool());
        prop_assert_eq!(shrunk.step_count(), 1, "expected 1 minimal step, got {:?}", shrunk);
        prop_assert!(!seq.is_shortlex_smaller_than(&shrunk));
        // Non-triggering slots in the single surviving step must have shrunk to 0!
        prop_assert_eq!(shrunk.choices[0], 0);
        prop_assert_eq!(shrunk.choices[1], 0);
        prop_assert_eq!(shrunk.choices[2], 0);
        prop_assert_eq!(shrunk.choices[3], 10);
    }

    #[test]
    fn adya_dsg_never_flags_serial_histories_with_monotonic_versions(
        tx_count in 2usize..=8usize,
    ) {
        let mut events = Vec::new();
        for i in 0..tx_count {
            let tid = format!("T{i}");
            let base_t = (i as u64) * 1000;
            if i > 0 {
                events.push(TxOperationEvent {
                    tx_id: tid.clone(),
                    kind: TxAccessKind::Read,
                    resource: "accounts".to_string(),
                    version: Some((i - 1) as u64),
                    start_ns: base_t,
                    commit_ns: base_t + 500,
                });
            }
            events.push(TxOperationEvent {
                tx_id: tid,
                kind: TxAccessKind::Write,
                resource: "accounts".to_string(),
                version: Some(i as u64),
                start_ns: base_t + 100,
                commit_ns: base_t + 500,
            });
        }
        let cycles = detect_adya_isolation_cycles(&events);
        prop_assert!(cycles.is_empty(), "serial schedule must be acyclic: {:?}", cycles);
    }
}

trait FutureBoolNow {
    fn now_or_never_bool(self) -> bool;
}

impl<F: std::future::Future<Output = bool>> FutureBoolNow for F {
    fn now_or_never_bool(self) -> bool {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(self)
    }
}

#[test]
fn adya_dsg_classifies_g0_dirty_write_g1c_lost_update_and_g2_write_skew() {
    // 1. G2-item Write Skew (two doctors concurrently reading both on-call flags and each going off-call)
    let write_skew = vec![
        TxOperationEvent {
            tx_id: "T1".into(),
            kind: TxAccessKind::Read,
            resource: "doctor_alice".into(),
            version: Some(0),
            start_ns: 10,
            commit_ns: 100,
        },
        TxOperationEvent {
            tx_id: "T1".into(),
            kind: TxAccessKind::Read,
            resource: "doctor_bob".into(),
            version: Some(0),
            start_ns: 12,
            commit_ns: 100,
        },
        TxOperationEvent {
            tx_id: "T1".into(),
            kind: TxAccessKind::Write,
            resource: "doctor_alice".into(),
            version: Some(1),
            start_ns: 50,
            commit_ns: 100,
        },
        TxOperationEvent {
            tx_id: "T2".into(),
            kind: TxAccessKind::Read,
            resource: "doctor_alice".into(),
            version: Some(0),
            start_ns: 15,
            commit_ns: 110,
        },
        TxOperationEvent {
            tx_id: "T2".into(),
            kind: TxAccessKind::Read,
            resource: "doctor_bob".into(),
            version: Some(0),
            start_ns: 18,
            commit_ns: 110,
        },
        TxOperationEvent {
            tx_id: "T2".into(),
            kind: TxAccessKind::Write,
            resource: "doctor_bob".into(),
            version: Some(1),
            start_ns: 60,
            commit_ns: 110,
        },
    ];
    let skew_cycles = detect_adya_isolation_cycles(&write_skew);
    assert_eq!(skew_cycles.len(), 1);
    assert_eq!(skew_cycles[0].anomaly_kind, "write_skew_g2_item");
    assert_eq!(skew_cycles[0].transactions, vec!["T1", "T2"]);

    // 2. G1c Lost Update on single counter
    let lost_update = vec![
        TxOperationEvent {
            tx_id: "T1".into(),
            kind: TxAccessKind::Read,
            resource: "coupon:1".into(),
            version: Some(0),
            start_ns: 10,
            commit_ns: 100,
        },
        TxOperationEvent {
            tx_id: "T2".into(),
            kind: TxAccessKind::Read,
            resource: "coupon:1".into(),
            version: Some(0),
            start_ns: 15,
            commit_ns: 80,
        },
        TxOperationEvent {
            tx_id: "T2".into(),
            kind: TxAccessKind::Write,
            resource: "coupon:1".into(),
            version: Some(1),
            start_ns: 40,
            commit_ns: 80,
        },
        TxOperationEvent {
            tx_id: "T1".into(),
            kind: TxAccessKind::Write,
            resource: "coupon:1".into(),
            version: Some(2),
            start_ns: 70,
            commit_ns: 100,
        },
    ];
    let lu_cycles = detect_adya_isolation_cycles(&lost_update);
    assert_eq!(lu_cycles.len(), 1);
    assert_eq!(lu_cycles[0].anomaly_kind, "lost_update_g1c");

    // 3. G0 Dirty Write (T1 writes x@1 then y@2; T2 writes y@1 then x@2)
    let dirty_write = vec![
        TxOperationEvent {
            tx_id: "T1".into(),
            kind: TxAccessKind::Write,
            resource: "x".into(),
            version: Some(1),
            start_ns: 10,
            commit_ns: 100,
        },
        TxOperationEvent {
            tx_id: "T2".into(),
            kind: TxAccessKind::Write,
            resource: "x".into(),
            version: Some(2),
            start_ns: 20,
            commit_ns: 90,
        },
        TxOperationEvent {
            tx_id: "T2".into(),
            kind: TxAccessKind::Write,
            resource: "y".into(),
            version: Some(1),
            start_ns: 15,
            commit_ns: 90,
        },
        TxOperationEvent {
            tx_id: "T1".into(),
            kind: TxAccessKind::Write,
            resource: "y".into(),
            version: Some(2),
            start_ns: 30,
            commit_ns: 100,
        },
    ];
    let dw_cycles = detect_adya_isolation_cycles(&dirty_write);
    assert_eq!(dw_cycles.len(), 1);
    assert_eq!(dw_cycles[0].anomaly_kind, "dirty_write_g0");
}

async fn spawn_coupon_test_server(
    db_path: PathBuf,
    atomic_redeem: bool,
    crash_on_zero_amount: bool,
) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    // Mutex only around individual SQL statements (simulating two separate pooled DB connections
    // executing SELECT then UPDATE without row locking when `atomic_redeem == false`!).
    let write_lock = Arc::new(Mutex::new(()));

    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let db = db_path.clone();
            let wl = Arc::clone(&write_lock);
            tokio::spawn(async move {
                let io = TokioIo::new(stream);
                let svc = service_fn(move |req: Request<hyper::body::Incoming>| {
                    let db = db.clone();
                    let wl = Arc::clone(&wl);
                    async move {
                        let method = req.method().clone();
                        let path = req.uri().path().to_string();
                        let raw_body = req.into_body().collect().await.unwrap().to_bytes();
                        let body_str = String::from_utf8_lossy(&raw_body).to_string();

                        if method == Method::GET && path == "/api/coupons" {
                            let redeemed: i64 = {
                                let _g = wl.lock().unwrap();
                                let conn = Connection::open(&db).unwrap();
                                conn.query_row(
                                    "SELECT redeem_count FROM coupons WHERE code = 'PROMO-1'",
                                    [],
                                    |r| r.get(0),
                                )
                                .unwrap_or(0)
                            };
                            let json = format!(r#"{{"code":"PROMO-1","redeem_count":{redeemed}}}"#);
                            return Ok::<_, Infallible>(
                                Response::builder()
                                    .status(StatusCode::OK)
                                    .header("content-type", "application/json")
                                    .body(Full::new(Bytes::from(json)))
                                    .unwrap(),
                            );
                        }

                        if method == Method::POST && path == "/api/quote" {
                            let parsed: Value =
                                serde_json::from_str(&body_str).unwrap_or(Value::Null);
                            let amount = parsed.get("amount").and_then(Value::as_i64).unwrap_or(1);
                            if crash_on_zero_amount && amount <= 0 {
                                return Ok(Response::builder()
                                    .status(StatusCode::INTERNAL_SERVER_ERROR)
                                    .body(Full::new(Bytes::from_static(
                                        b"ZeroDivisionError: division by amount <= 0",
                                    )))
                                    .unwrap());
                            }
                            return Ok(Response::builder()
                                .status(StatusCode::OK)
                                .header("content-type", "application/json")
                                .body(Full::new(Bytes::from(format!(
                                    r#"{{"unit_cost":{}}}"#,
                                    1000 / amount.max(1)
                                ))))
                                .unwrap());
                        }

                        if method == Method::POST && path == "/api/redeem" {
                            if atomic_redeem {
                                let updated = {
                                    let _g = wl.lock().unwrap();
                                    let conn = Connection::open(&db).unwrap();
                                    conn.execute(
                                        "UPDATE coupons SET redeemed = 1, redeem_count = redeem_count + 1 \
                                         WHERE code = 'PROMO-1' AND redeemed = 0",
                                        [],
                                    )
                                    .unwrap()
                                };
                                if updated == 1 {
                                    return Ok(Response::builder()
                                        .status(StatusCode::OK)
                                        .body(Full::new(Bytes::from_static(
                                            br#"{"redeemed":true}"#,
                                        )))
                                        .unwrap());
                                } else {
                                    return Ok(Response::builder()
                                        .status(StatusCode::CONFLICT)
                                        .body(Full::new(Bytes::from_static(
                                            br#"{"error":"already_redeemed"}"#,
                                        )))
                                        .unwrap());
                                }
                            } else {
                                // Classic TOCTOU bug: SELECT outside atomic WHERE guard, yield, then UPDATE!
                                let cur_redeemed: i64 = {
                                    let _g = wl.lock().unwrap();
                                    let conn = Connection::open(&db).unwrap();
                                    conn.query_row(
                                        "SELECT redeemed FROM coupons WHERE code = 'PROMO-1'",
                                        [],
                                        |r| r.get(0),
                                    )
                                    .unwrap_or(1)
                                };
                                if cur_redeemed != 0 {
                                    return Ok(Response::builder()
                                        .status(StatusCode::CONFLICT)
                                        .body(Full::new(Bytes::from_static(
                                            br#"{"error":"already_redeemed"}"#,
                                        )))
                                        .unwrap());
                                }
                                // Small async I/O gap between SELECT and UPDATE where concurrent requests interleave!
                                tokio::time::sleep(Duration::from_millis(25)).await;
                                {
                                    let _g = wl.lock().unwrap();
                                    let conn = Connection::open(&db).unwrap();
                                    conn.execute(
                                        "UPDATE coupons SET redeemed = 1, redeem_count = redeem_count + 1 WHERE code = 'PROMO-1'",
                                        [],
                                    )
                                    .unwrap();
                                }
                                return Ok(Response::builder()
                                    .status(StatusCode::OK)
                                    .body(Full::new(Bytes::from_static(br#"{"redeemed":true}"#)))
                                    .unwrap());
                            }
                        }

                        Ok(Response::builder()
                            .status(StatusCode::NOT_FOUND)
                            .body(Full::new(Bytes::from_static(b"not found")))
                            .unwrap())
                    }
                });
                let _ = http1::Builder::new().serve_connection(io, svc).await;
            });
        }
    });
    addr
}

fn init_coupon_db(path: &std::path::Path) {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(
        "DROP TABLE IF EXISTS coupons;
         CREATE TABLE coupons (
             code TEXT PRIMARY KEY,
             redeemed INTEGER NOT NULL,
             redeem_count INTEGER NOT NULL
         );
         INSERT INTO coupons (code, redeemed, redeem_count) VALUES ('PROMO-1', 0, 0);",
    )
    .unwrap();
}

#[tokio::test]
async fn stateful_openapi_explorer_shrinks_boundary_500_and_race_prover_catches_double_spend() {
    let dir = tempdir().unwrap();
    let live_db = dir.path().join("coupons.sqlite");
    let clean_backup = dir.path().join("clean_backup.sqlite");
    let replays_dir = dir.path().join("replays");
    init_coupon_db(&live_db);
    fs::copy(&live_db, &clean_backup).unwrap();

    let openapi = r#"{
        "openapi": "3.1.0",
        "info": { "title": "Coupon API", "version": "1.0.0" },
        "paths": {
            "/api/coupons": { "get": {} },
            "/api/quote": {
                "post": {
                    "requestBody": {
                        "content": {
                            "application/json": {
                                "schema": {
                                    "type": "object",
                                    "properties": {
                                        "amount": { "type": "integer" }
                                    }
                                }
                            }
                        }
                    }
                }
            },
            "/api/redeem": {
                "post": {
                    "requestBody": {
                        "content": {
                            "application/json": {
                                "schema": {
                                    "type": "object",
                                    "properties": {
                                        "code": { "type": "string" }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }"#;
    let routes = parse_openapi_routes(openapi).unwrap();
    assert_eq!(routes.len(), 3);

    // 1. Buggy server: boundary 500 on `amount <= 0` AND TOCTOU double-redemption race!
    let buggy_addr = spawn_coupon_test_server(live_db.clone(), false, true).await;
    let buggy_url = format!("http://{buggy_addr}");

    let pbt_rep = explore_api_properties_async(
        &buggy_url,
        None,
        &routes,
        &PropertyExploreConfig {
            seed: 2026,
            cases: 24,
            max_steps_per_case: 4,
            max_shrink_probes: 40,
            candidate_db: Some(live_db.display().to_string()),
            clean_sqlite_backup: Some(clean_backup.clone()),
            sql_invariants: vec![(
                "single-redemption-cap".to_string(),
                "SELECT redeem_count <= 1 FROM coupons WHERE code = 'PROMO-1'".to_string(),
                false,
            )],
            replays_dir: Some(replays_dir.clone()),
        },
    )
    .await
    .unwrap();

    assert!(!pbt_rep.passed, "expected boundary 500 to be caught");
    assert_eq!(pbt_rep.counterexamples.len(), 1);
    let cex = &pbt_rep.counterexamples[0];
    assert_eq!(cex.property, "status_5xx_freedom");
    assert_eq!(
        cex.shrunk_steps, 1,
        "expected counterexample shrunk to 1 minimal step"
    );
    let saved_cassette = cex.replay_corpus_path.as_ref().expect("persisted cassette");
    let loaded = load_corpus(std::path::Path::new(saved_cassette)).unwrap();
    assert_eq!(loaded.exchanges.len(), 1);

    let race_rep = prove_endpoint_concurrency_races_async(
        &buggy_url,
        &routes,
        &RaceProverConfig {
            concurrency: 4,
            pg_wire_barrier_used: false,
            candidate_db: Some(live_db.display().to_string()),
            clean_sqlite_backup: Some(clean_backup.clone()),
            sql_invariants: vec![(
                "single-redemption-cap".to_string(),
                "SELECT redeem_count <= 1 FROM coupons WHERE code = 'PROMO-1'".to_string(),
                false,
            )],
            replays_dir: Some(replays_dir.clone()),
        },
    )
    .await
    .unwrap();

    assert!(
        !race_rep.passed,
        "expected TOCTOU double-redemption race to be caught"
    );
    assert!(
        race_rep
            .anomalies
            .iter()
            .any(|a| a.anomaly_kind == "double_spend_or_conservation"),
        "anomalies: {:?}",
        race_rep.anomalies
    );

    // 2. Fixed server: proper validation + atomic `UPDATE ... WHERE redeemed = 0` passes BOTH checks!
    let fixed_addr = spawn_coupon_test_server(live_db.clone(), true, false).await;
    let fixed_url = format!("http://{fixed_addr}");

    let pbt_ok = explore_api_properties_async(
        &fixed_url,
        None,
        &routes,
        &PropertyExploreConfig {
            seed: 2026,
            cases: 20,
            max_steps_per_case: 4,
            max_shrink_probes: 30,
            candidate_db: Some(live_db.display().to_string()),
            clean_sqlite_backup: Some(clean_backup.clone()),
            sql_invariants: vec![(
                "single-redemption-cap".to_string(),
                "SELECT redeem_count <= 1 FROM coupons WHERE code = 'PROMO-1'".to_string(),
                false,
            )],
            replays_dir: Some(replays_dir.clone()),
        },
    )
    .await
    .unwrap();
    assert!(
        pbt_ok.passed,
        "expected fixed server to pass PBT: {:?}",
        pbt_ok
    );

    let race_ok = prove_endpoint_concurrency_races_async(
        &fixed_url,
        &routes,
        &RaceProverConfig {
            concurrency: 4,
            pg_wire_barrier_used: false,
            candidate_db: Some(live_db.display().to_string()),
            clean_sqlite_backup: Some(clean_backup),
            sql_invariants: vec![(
                "single-redemption-cap".to_string(),
                "SELECT redeem_count <= 1 FROM coupons WHERE code = 'PROMO-1'".to_string(),
                false,
            )],
            replays_dir: Some(replays_dir),
        },
    )
    .await
    .unwrap();
    assert!(
        race_ok.passed,
        "expected atomic SQL server to pass race prover: {:?}",
        race_ok
    );
}
