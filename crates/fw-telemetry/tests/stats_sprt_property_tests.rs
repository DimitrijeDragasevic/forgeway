use std::convert::Infallible;
use std::net::SocketAddr;
use std::time::Duration;

use bytes::Bytes;
use fw_telemetry::{
    bootstrap_quantile_shift_ci, evaluate_wald_sprt, hodges_lehmann_shift,
    mann_whitney_u_and_cliffs_delta, measure_paired_abba_http_workloads, HttpBenchmarkTarget,
};
use http_body_util::Full;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use proptest::prelude::*;
use tokio::net::TcpListener;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn statistical_estimators_obey_translation_antisymmetry_and_ci_bounds(
        xs in proptest::collection::vec(1.0f64..200.0f64, 6..24),
        ys in proptest::collection::vec(1.0f64..200.0f64, 6..24),
        shift in 0.0f64..100.0f64,
    ) {
        // 1. Identity properties on identical samples
        let (_, p_same, delta_same) = mann_whitney_u_and_cliffs_delta(&xs, &xs);
        prop_assert!((delta_same - 0.0).abs() <= 1e-6);
        prop_assert!((p_same - 1.0).abs() <= 1e-4);

        // 2. Translation equivariance of Hodges-Lehmann shift
        let hl_orig = hodges_lehmann_shift(&xs, &ys);
        let ys_shifted: Vec<f64> = ys.iter().map(|v| v + shift).collect();
        let hl_shifted = hodges_lehmann_shift(&xs, &ys_shifted);
        prop_assert!(
            (hl_shifted - (hl_orig + shift)).abs() <= 0.01,
            "hl_shifted={hl_shifted}, expected={}",
            hl_orig + shift
        );

        // 3. Antisymmetry of Cliff's delta and symmetry of two-sided Mann-Whitney p-value
        let (_u_xy, p_xy, delta_xy) = mann_whitney_u_and_cliffs_delta(&xs, &ys);
        let (_u_yx, p_yx, delta_yx) = mann_whitney_u_and_cliffs_delta(&ys, &xs);
        prop_assert!((delta_xy + delta_yx).abs() <= 0.001);
        prop_assert!((p_xy - p_yx).abs() <= 0.001);
        prop_assert!((-1.0..=1.0).contains(&delta_xy));
        prop_assert!((0.0..=1.0).contains(&p_xy));

        // 4. Bootstrap confidence intervals bracket the point shift and never emit NaN
        let (pt, lo, hi) = bootstrap_quantile_shift_ci(&xs, &ys, 0.95, 0.99, 200);
        prop_assert!(pt.is_finite() && lo.is_finite() && hi.is_finite());
        prop_assert!(lo <= pt && pt <= hi, "lo={lo}, pt={pt}, hi={hi}");
    }
}

#[test]
fn wald_sprt_separates_clean_and_regressed_streams() {
    let base = vec![4.0, 4.2, 3.9, 4.1, 4.0, 4.3, 3.8, 4.1];
    let cand_clean = vec![3.9, 4.1, 4.0, 4.0, 3.9, 4.2, 3.9, 4.0];
    let cand_slow = vec![38.0, 41.0, 39.5, 42.0, 40.2, 39.0, 41.5, 40.0];

    let (llr_clean, dec_clean) = evaluate_wald_sprt(&base, &cand_clean, 0.99, 5.0);
    assert_eq!(dec_clean, "accept_clean");
    assert!(llr_clean < -4.5);

    let (llr_slow, dec_slow) = evaluate_wald_sprt(&base, &cand_slow, 0.99, 5.0);
    assert_eq!(dec_slow, "reject_regression");
    assert!(llr_slow > 4.5);
}

async fn spawn_delay_http_server(delay_ms: u64) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let io = TokioIo::new(stream);
                let svc = service_fn(move |_req: Request<hyper::body::Incoming>| async move {
                    if delay_ms > 0 {
                        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                    }
                    Ok::<_, Infallible>(
                        Response::builder()
                            .status(StatusCode::OK)
                            .header("content-type", "application/json")
                            .body(Full::new(Bytes::from_static(br#"{"ok":true}"#)))
                            .unwrap(),
                    )
                });
                let _ = http1::Builder::new().serve_connection(io, svc).await;
            });
        }
    });
    addr
}

#[tokio::test]
async fn paired_abba_runner_detects_real_http_slowdown_with_sprt_early_stop() {
    let fast_addr = spawn_delay_http_server(1).await;
    let slow_addr = spawn_delay_http_server(28).await;

    let targets = vec![HttpBenchmarkTarget::new("GET", "/api/items")];
    let (base_m, cand_m, stats) = measure_paired_abba_http_workloads(
        &format!("http://{fast_addr}"),
        &format!("http://{slow_addr}"),
        &targets,
        1,
        10,
        16,
        2,
        0.99,
        None,
        None,
        None,
        None,
    )
    .await
    .unwrap();

    assert!(base_m.workload.total_requests >= 4);
    assert_eq!(
        base_m.workload.total_requests,
        cand_m.workload.total_requests
    );
    assert_eq!(stats.sprt_decision, "reject_regression");
    assert!(
        stats.early_stopped,
        "expected SPRT early stop before 10 rounds"
    );
    assert!(stats.hodges_lehmann_p50_shift_ms > 15.0);
    assert!(stats.p95_ci_low_ms > 10.0);
    assert!(stats.cliffs_delta > 0.8);
}
