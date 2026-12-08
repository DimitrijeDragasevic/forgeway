//! Unit, integration, SQLite persistence, and `proptest` property tests for
//! Makefast's hardware-aware profiler, build benchmarker, HTTP workload benchmarker,
//! and AWS traffic-tier sizing & cost recommendation engine.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::time::Duration;

use bytes::Bytes;
use http::{Request, Response, StatusCode};
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use mf_protocol::{
    BuildTimingReport, CiStepReport, EndpointLatencyStats, HostHardwareProfile, WorkloadProfile,
};
use mf_telemetry::{
    annotate_ab_endpoint_diffs, build_constrained_command, build_emulated_target_spec,
    build_feature_comparison_profile, compute_feature_comparison_and_recommendations,
    compute_host_power_index, compute_latency_percentiles, detect_host_hardware_profile,
    measure_command_profile, measure_http_workload, measure_http_workload_with_warmup_and_pid,
    sample_process_rss_mb, HttpBenchmarkTarget, TelemetryStore,
};
use proptest::prelude::*;
use tokio::net::TcpListener;
use tokio::sync::oneshot;

async fn spawn_mock_http_service(
    candidate_mode: bool,
) -> (SocketAddr, oneshot::Sender<()>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().unwrap();
    let (stop_tx, mut stop_rx) = oneshot::channel::<()>();

    let task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut stop_rx => break,
                accepted = listener.accept() => {
                    let Ok((stream, _)) = accepted else { break };
                    tokio::spawn(async move {
                        let io = TokioIo::new(stream);
                        let svc = service_fn(move |req: Request<Incoming>| async move {
                            let path = req.uri().path().to_string();
                            if candidate_mode && path == "/api/checkout" {
                                tokio::time::sleep(Duration::from_millis(8)).await;
                            }
                            let (status, body) = match (candidate_mode, path.as_str()) {
                                (false, "/health") => (StatusCode::OK, r#"{"ok":true,"v":1}"#),
                                (true, "/health") => (StatusCode::OK, r#"{"ok":true,"v":1}"#),
                                (false, "/api/checkout") => {
                                    (StatusCode::OK, r#"{"total_cents":1000,"currency":"EUR"}"#)
                                }
                                (true, "/api/checkout") => (
                                    StatusCode::OK,
                                    r#"{"total_cents":900,"currency":"EUR","promo_discount":100}"#,
                                ),
                                (false, "/api/broken") => (StatusCode::OK, r#"{"status":"ok"}"#),
                                (true, "/api/broken") => {
                                    (StatusCode::INTERNAL_SERVER_ERROR, r#"{"error":"boom"}"#)
                                }
                                _ => (StatusCode::NOT_FOUND, r#"{"error":"not_found"}"#),
                            };
                            Ok::<_, Infallible>(
                                Response::builder()
                                    .status(status)
                                    .header("content-type", "application/json")
                                    .body(Full::new(Bytes::from(body)))
                                    .unwrap(),
                            )
                        });
                        let _ = http1::Builder::new().serve_connection(io, svc).await;
                    });
                }
            }
        }
    });

    (addr, stop_tx, task)
}

#[tokio::test]
async fn live_http_workload_ab_comparison_detects_diffs_regression_and_persists_in_sqlite() {
    let (base_addr, base_stop, base_task) = spawn_mock_http_service(false).await;
    let (cand_addr, cand_stop, cand_task) = spawn_mock_http_service(true).await;

    let targets = vec![
        HttpBenchmarkTarget::get("/health"),
        HttpBenchmarkTarget::get("/api/checkout"),
        HttpBenchmarkTarget::get("/api/broken"),
    ];

    let mut base_measured =
        measure_http_workload("baseline", &format!("http://{base_addr}"), &targets, 4, 2)
            .await
            .expect("measure baseline");
    let mut cand_measured =
        measure_http_workload("candidate", &format!("http://{cand_addr}"), &targets, 4, 2)
            .await
            .expect("measure candidate");

    assert_eq!(base_measured.workload.total_requests, 12);
    assert_eq!(base_measured.workload.total_errors, 0);
    assert_eq!(cand_measured.workload.total_requests, 12);
    assert_eq!(cand_measured.workload.total_errors, 4);

    for ep in base_measured
        .workload
        .endpoints
        .iter()
        .chain(cand_measured.workload.endpoints.iter())
    {
        assert!(ep.min_ms <= ep.p50_ms);
        assert!(ep.p50_ms <= ep.p90_ms);
        assert!(ep.p90_ms <= ep.p95_ms);
        assert!(ep.p95_ms <= ep.p99_ms);
        assert!(ep.p99_ms <= ep.max_ms);
    }

    annotate_ab_endpoint_diffs(
        &mut base_measured.workload,
        &mut cand_measured.workload,
        &base_measured.samples,
        &cand_measured.samples,
    );

    let checkout_ep = cand_measured
        .workload
        .endpoints
        .iter()
        .find(|e| e.path == "/api/checkout")
        .expect("checkout endpoint");
    assert!(checkout_ep.body_changed);
    let diff = checkout_ep
        .json_diff_summary
        .as_deref()
        .expect("json diff summary");
    assert!(diff.contains("promo_discount"), "got diff: {diff}");
    assert!(diff.contains("total_cents"), "got diff: {diff}");

    let broken_ep = cand_measured
        .workload
        .endpoints
        .iter()
        .find(|e| e.path == "/api/broken")
        .expect("broken endpoint");
    assert_eq!(broken_ep.baseline_status, Some(200));
    assert_eq!(broken_ep.candidate_status, Some(500));

    let hw = detect_host_hardware_profile();
    let dir = tempfile::tempdir().unwrap();
    let base_build = measure_command_profile(
        "baseline",
        &["true".to_string()],
        dir.path(),
        &BTreeMap::new(),
    )
    .unwrap();
    let cand_build = measure_command_profile(
        "candidate",
        &["true".to_string()],
        dir.path(),
        &BTreeMap::new(),
    )
    .unwrap();

    let profile = build_feature_comparison_profile(
        "checkout-app",
        "promo-v2",
        "main",
        "feat/promo-v2",
        Some(14),
        hw,
        Some(base_build),
        Some(cand_build),
        base_measured.workload,
        cand_measured.workload,
        vec![CiStepReport {
            name: "unit-tests".to_string(),
            status: "passed".to_string(),
            duration_ms: 420,
            detail: None,
        }],
        Some("rcpt-test-001".to_string()),
        true,
    );

    assert_eq!(profile.delta.verdict, "blocked_regression");
    assert!(profile.delta.endpoints_regressed >= 1);
    assert_eq!(profile.recommendations.len(), 4);
    assert_eq!(profile.recommendations[0].tier_name, "Dev / Preview");
    assert_eq!(profile.recommendations[1].tier_name, "Staging");
    assert_eq!(profile.recommendations[2].tier_name, "Production 1x");
    assert_eq!(profile.recommendations[3].tier_name, "Peak 5x");

    // Persist and reload from TelemetryStore SQLite WAL
    let store = TelemetryStore::open_in_memory().expect("open telemetry store");
    store.save_feature_profile(&profile).expect("save profile");
    let listed = store.list_feature_profiles(10).expect("list profiles");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0], profile);

    let fetched = store
        .get_feature_profile(&profile.profile_id)
        .expect("get profile")
        .expect("profile exists");
    assert_eq!(fetched, profile);

    let _ = base_stop.send(());
    let _ = cand_stop.send(());
    let _ = base_task.await;
    let _ = cand_task.await;
}

#[test]
fn measure_command_profile_captures_nonzero_exit_code() {
    let dir = tempfile::tempdir().unwrap();
    let rep = measure_command_profile(
        "failing-cmd",
        &["sh".to_string(), "-c".to_string(), "exit 7".to_string()],
        dir.path(),
        &BTreeMap::new(),
    )
    .expect("run failing command");
    assert!(!rep.succeeded);
    assert_eq!(rep.exit_code, 7);
}

#[test]
fn right_sized_aws_model_isolates_ci_build_rss_and_beats_vercel_on_all_tiers() {
    // Realistic Next.js app: `next build` peaks at 1,640 MiB, while the runtime Node server
    // consumes only 197 MiB RSS and sustains 487 RPS on an Apple M4 Max workstation.
    let hw = HostHardwareProfile {
        hostname: "m4-max.local".to_string(),
        os: "macos".to_string(),
        arch: "aarch64".to_string(),
        cpu_model: "Apple M4 Max".to_string(),
        physical_cores: 16,
        logical_cores: 16,
        total_ram_gib: 64.0,
        available_ram_gib: 40.0,
        disk_total_gib: 1000.0,
        disk_free_gib: 500.0,
        load_avg_1m: 1.2,
        load_avg_5m: 1.1,
        load_avg_15m: 1.0,
        compute_power_index: compute_host_power_index("aarch64", "Apple M4 Max", 16, 16, 64.0),
        machine_tier: "workstation".to_string(),
    };

    let build = BuildTimingReport {
        label: "candidate".to_string(),
        command: "npm run build".to_string(),
        duration_ms: 18_500,
        peak_rss_mb: 1_640.0, // Huge CI build RSS must NOT inflate production server sizing!
        cpu_user_ms: 35_000,
        cpu_sys_ms: 3_200,
        exit_code: 0,
        succeeded: true,
        artifact_size_bytes: None,
    };

    let wl = WorkloadProfile {
        label: "candidate".to_string(),
        origin: "http://127.0.0.1:3000".to_string(),
        total_requests: 2000,
        total_errors: 0,
        error_rate: 0.0,
        p50_ms: 4.2,
        p95_ms: 9.8,
        p99_ms: 14.6,
        max_ms: 24.0,
        throughput_rps: 487.0,
        peak_rss_mb: 197.0,
        estimated_cpu_cores_used: 1.0,
        sql_queries_total: 2000,
        endpoints: vec![EndpointLatencyStats {
            method: "GET".to_string(),
            path: "/".to_string(),
            requests: 2000,
            errors: 0,
            status_codes: BTreeMap::from([(200, 2000)]),
            min_ms: 1.8,
            p50_ms: 4.2,
            p90_ms: 8.1,
            p95_ms: 9.8,
            p99_ms: 14.6,
            max_ms: 24.0,
            rps: 487.0,
            avg_bytes: 4096,
            baseline_status: Some(200),
            candidate_status: Some(200),
            body_changed: false,
            json_diff_summary: None,
        }],
        aws_edge_metrics: None,
    };

    let (_delta, recs) = compute_feature_comparison_and_recommendations(
        &hw,
        Some(&build),
        Some(&build),
        &wl,
        &wl,
        &[],
        Some(10),
    );

    assert_eq!(recs.len(), 4);
    let dev = &recs[0];
    let staging = &recs[1];
    let prod = &recs[2];
    let peak = &recs[3];

    assert_eq!(dev.compute_instance, "lambda-arm64-512m");
    assert_eq!(dev.database_instance, "pg-nano-ebs");
    assert!(
        (2.0..=4.5).contains(&dev.monthly_total_usd),
        "Dev / Preview should be ~$2.50-$4/mo on AWS, got ${:.2}",
        dev.monthly_total_usd
    );

    assert_eq!(staging.compute_instance, "t4g.nano-spot");
    assert_eq!(staging.database_instance, "pg-micro-ebs");
    assert!(
        (5.5..=9.0).contains(&staging.monthly_total_usd),
        "Staging should be ~$6-$8/mo on AWS, got ${:.2}",
        staging.monthly_total_usd
    );

    assert_eq!(prod.compute_instance, "t4g.micro-spot");
    assert_eq!(prod.database_instance, "db.t4g.micro-ri");
    assert!(
        (14.0..=19.99).contains(&prod.monthly_total_usd),
        "Production 1x should beat even a single $20 Vercel Pro seat (~$15-$19/mo on AWS), got ${:.2}",
        prod.monthly_total_usd
    );
    assert!(
        prod.aws_savings_vs_vercel_pct >= 60.0,
        "Production 1x should save >=60% vs real Vercel Pro + Neon, got {:.1}% (AWS ${:.2} vs Vercel ${:.2})",
        prod.aws_savings_vs_vercel_pct,
        prod.monthly_total_usd,
        prod.vercel_equivalent_monthly_usd
    );

    assert_eq!(peak.compute_instance, "t4g.small-spot");
    assert_eq!(peak.database_instance, "db.t4g.small-ri");
    assert!(
        (34.0..=48.0).contains(&peak.monthly_total_usd),
        "Peak 5x should be ~$36-$45/mo on AWS, got ${:.2}",
        peak.monthly_total_usd
    );
    assert!(
        peak.aws_savings_vs_vercel_pct >= 65.0,
        "Peak 5x should save >=65% vs real Vercel Pro + Neon Scale, got {:.1}% (AWS ${:.2} vs Vercel ${:.2})",
        peak.aws_savings_vs_vercel_pct,
        peak.monthly_total_usd,
        peak.vercel_equivalent_monthly_usd
    );

    for rec in &recs {
        assert!(rec.monthly_total_usd < rec.vercel_equivalent_monthly_usd);
        assert!(rec.aws_savings_vs_vercel_usd > 0.0);
        assert!(rec.aws_savings_vs_vercel_pct > 0.0);
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 128,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn prop_percentiles_are_ordered_finite_and_non_negative(
        values in prop::collection::vec(prop_oneof![
            0.0f64..100_000.0f64,
            Just(f64::NAN),
            Just(f64::INFINITY),
            Just(f64::NEG_INFINITY),
            -100.0f64..0.0f64,
        ], 0..200)
    ) {
        let (min, p50, p90, p95, p99, max) = compute_latency_percentiles(&values);
        for v in [min, p50, p90, p95, p99, max] {
            prop_assert!(v.is_finite(), "percentile must be finite, got {v}");
            prop_assert!(v >= 0.0, "percentile must be non-negative, got {v}");
        }
        prop_assert!(min <= p50);
        prop_assert!(p50 <= p90);
        prop_assert!(p90 <= p95);
        prop_assert!(p95 <= p99);
        prop_assert!(p99 <= max);
    }

    #[test]
    fn prop_recommendations_monotonic_and_zero_nan_or_inf_across_arbitrary_inputs(
        phys_cores in 1u32..64u32,
        extra_threads in 0u32..64u32,
        ram_gib in 0.5f64..512.0f64,
        base_build_ms in 100u64..1_200_000u64,
        cand_build_ms in 100u64..1_200_000u64,
        base_p50 in 0.0f64..5000.0f64,
        base_p99 in 0.0f64..15000.0f64,
        cand_p50 in 0.0f64..5000.0f64,
        cand_p99 in 0.0f64..15000.0f64,
        base_rps in 0.0f64..50000.0f64,
        cand_rps in 0.0f64..50000.0f64,
        base_rss_mb in 0.0f64..32768.0f64,
        cand_rss_mb in 0.0f64..32768.0f64,
        base_sql in 0u64..10000u64,
        cand_sql in 0u64..10000u64,
        base_err in 0.0f64..1.0f64,
        cand_err in 0.0f64..1.0f64,
    ) {
        let logi_cores = phys_cores + extra_threads;
        let power = compute_host_power_index("aarch64", "Apple M3 Pro", phys_cores, logi_cores, ram_gib);
        prop_assert!(power.is_finite() && power > 0.0);

        let hw = HostHardwareProfile {
            hostname: "prop-host".to_string(),
            os: "macos".to_string(),
            arch: "aarch64".to_string(),
            cpu_model: "Apple M3 Pro".to_string(),
            physical_cores: phys_cores,
            logical_cores: logi_cores,
            total_ram_gib: ram_gib,
            available_ram_gib: ram_gib * 0.5,
            disk_total_gib: 500.0,
            disk_free_gib: 250.0,
            load_avg_1m: 1.0,
            load_avg_5m: 1.0,
            load_avg_15m: 1.0,
            compute_power_index: power,
            machine_tier: "workstation".to_string(),
        };

        let base_build = BuildTimingReport {
            label: "baseline".to_string(),
            command: "cargo build".to_string(),
            duration_ms: base_build_ms,
            peak_rss_mb: base_rss_mb,
            cpu_user_ms: base_build_ms / 2,
            cpu_sys_ms: base_build_ms / 10,
            exit_code: 0,
            succeeded: true,
            artifact_size_bytes: None,
        };
        let cand_build = BuildTimingReport {
            label: "candidate".to_string(),
            command: "cargo build".to_string(),
            duration_ms: cand_build_ms,
            peak_rss_mb: cand_rss_mb,
            cpu_user_ms: cand_build_ms / 2,
            cpu_sys_ms: cand_build_ms / 10,
            exit_code: 0,
            succeeded: true,
            artifact_size_bytes: None,
        };

        let mk_wl = |label: &str, p50: f64, p99: f64, rps: f64, rss: f64, sql: u64, err: f64| {
            let hi = p99.max(p50);
            WorkloadProfile {
                label: label.to_string(),
                origin: "http://127.0.0.1:4000".to_string(),
                total_requests: 100,
                total_errors: (err * 100.0) as u64,
                error_rate: err,
                p50_ms: p50,
                p95_ms: (p50 + hi) / 2.0,
                p99_ms: hi,
                max_ms: hi,
                throughput_rps: rps,
                peak_rss_mb: rss,
                estimated_cpu_cores_used: 1.5,
                sql_queries_total: sql,
                endpoints: vec![EndpointLatencyStats {
                    method: "GET".to_string(),
                    path: "/".to_string(),
                    requests: 100,
                    errors: (err * 100.0) as u64,
                    status_codes: BTreeMap::from([(200, 100)]),
                    min_ms: p50 * 0.5,
                    p50_ms: p50,
                    p90_ms: (p50 + hi) * 0.5,
                    p95_ms: (p50 + hi) * 0.5,
                    p99_ms: hi,
                    max_ms: hi,
                    rps,
                    avg_bytes: 2048,
                    baseline_status: Some(200),
                    candidate_status: Some(200),
                    body_changed: false,
                    json_diff_summary: None,
                }],
                aws_edge_metrics: None,
            }
        };

        let base_wl = mk_wl("baseline", base_p50, base_p99, base_rps, base_rss_mb, base_sql, base_err);
        let cand_wl = mk_wl("candidate", cand_p50, cand_p99, cand_rps, cand_rss_mb, cand_sql, cand_err);

        let (delta, recs) = compute_feature_comparison_and_recommendations(
            &hw,
            Some(&base_build),
            Some(&cand_build),
            &base_wl,
            &cand_wl,
            &[],
            Some(12),
        );

        prop_assert_eq!(recs.len(), 4);
        prop_assert!(delta.p50_delta_ms.is_finite());
        prop_assert!(delta.p95_delta_ms.is_finite());
        prop_assert!(delta.p99_delta_ms.is_finite());
        prop_assert!(delta.p99_delta_pct.is_finite());
        prop_assert!(delta.rps_delta_pct.is_finite());
        prop_assert!(delta.error_rate_delta.is_finite());
        prop_assert!(delta.build_duration_delta_pct.is_finite());
        prop_assert!(delta.peak_rss_delta_mb.is_finite());
        prop_assert!(delta.prod_monthly_cost_delta_usd.is_finite());
        prop_assert!(matches!(
            delta.verdict.as_str(),
            "ship_ready" | "review_perf" | "blocked_regression"
        ));

        for rec in &recs {
            prop_assert!(rec.compute_vcpus >= 1);
            prop_assert!(rec.replicas >= 1);
            prop_assert!(rec.compute_ram_gib.is_finite() && rec.compute_ram_gib > 0.0);
            prop_assert!(rec.projected_ci_build_secs.is_finite() && rec.projected_ci_build_secs >= 0.0);
            prop_assert!(rec.projected_p99_ms.is_finite() && rec.projected_p99_ms >= 0.0);
            prop_assert!(rec.monthly_compute_usd.is_finite() && rec.monthly_compute_usd >= 0.0);
            prop_assert!(rec.monthly_database_usd.is_finite() && rec.monthly_database_usd >= 0.0);
            prop_assert!(rec.monthly_ci_usd.is_finite() && rec.monthly_ci_usd >= 0.0);
            prop_assert!(rec.monthly_storage_egress_usd.is_finite() && rec.monthly_storage_egress_usd >= 0.0);
            prop_assert!(rec.monthly_total_usd.is_finite() && rec.monthly_total_usd >= 0.0);
            prop_assert!(rec.baseline_monthly_total_usd.is_finite() && rec.baseline_monthly_total_usd >= 0.0);
            prop_assert!(rec.monthly_delta_usd.is_finite());
            prop_assert!(rec.vercel_equivalent_monthly_usd.is_finite() && rec.vercel_equivalent_monthly_usd >= 0.0);
            let expected_savings =
                ((rec.vercel_equivalent_monthly_usd - rec.monthly_total_usd) * 100.0).round() / 100.0;
            prop_assert!(
                rec.aws_savings_vs_vercel_usd.is_finite()
                    && (rec.aws_savings_vs_vercel_usd - expected_savings).abs() <= 0.01
            );
            prop_assert!(rec.aws_savings_vs_vercel_pct.is_finite() && rec.aws_savings_vs_vercel_pct < 100.0);
            prop_assert!(rec.headroom_pct.is_finite() && rec.headroom_pct >= 0.0);
        }

        // Strict monotonicity across ascending traffic tiers
        for pair in recs.windows(2) {
            let prev = &pair[0];
            let next = &pair[1];
            prop_assert!(next.target_rpm > prev.target_rpm);
            prop_assert!(next.compute_vcpus * next.replicas >= prev.compute_vcpus * prev.replicas);
            prop_assert!(next.monthly_compute_usd >= prev.monthly_compute_usd);
            prop_assert!(next.monthly_database_usd >= prev.monthly_database_usd);
            prop_assert!(next.monthly_ci_usd >= prev.monthly_ci_usd);
            prop_assert!(next.monthly_storage_egress_usd >= prev.monthly_storage_egress_usd);
            prop_assert!(next.monthly_total_usd >= prev.monthly_total_usd);
            prop_assert!(next.vercel_equivalent_monthly_usd >= prev.vercel_equivalent_monthly_usd);
        }
    }
}

#[test]
fn r7_percentiles_and_20_feature_portfolio_aggregate_satisfy_all_12_invariants() {
    use mf_telemetry::{compute_distribution_stats, compute_feature_portfolio_aggregate};

    // Exact R-7 median on even sample count [10, 20, 30, 40] -> 25.0
    let (min, p50, p90, p95, p99, max) = compute_latency_percentiles(&[40.0, 10.0, 30.0, 20.0]);
    assert_eq!(min, 10.0);
    assert_eq!(p50, 25.0);
    assert_eq!(max, 40.0);
    assert!(p50 <= p90 && p90 <= p95 && p95 <= p99 && p99 <= max);

    // Exact population std_dev on [-2, 0, 2] -> mean=0, var=8/3, std_dev=1.633
    let dist = compute_distribution_stats(&[-2.0, 0.0, 2.0], 3);
    assert_eq!(dist.count, 3);
    assert_eq!(dist.min, -2.0);
    assert_eq!(dist.p50, 0.0);
    assert_eq!(dist.mean, 0.0);
    assert_eq!(dist.max, 2.0);
    assert!((dist.std_dev - 1.633).abs() < 0.002);

    let hw = detect_host_hardware_profile();
    let mut profiles = Vec::new();
    for i in 1..=20usize {
        let base_p99 = 20.0;
        let cand_p99 = if i <= 14 {
            16.0 + (i as f64) * 0.2
        } else if i <= 17 {
            28.0 + (i as f64) * 0.5
        } else {
            65.0 + (i as f64) * 2.0
        };
        let base_wl = WorkloadProfile {
            label: "baseline".to_string(),
            origin: "http://127.0.0.1:4101".to_string(),
            total_requests: 120,
            total_errors: 0,
            error_rate: 0.0,
            p50_ms: 8.0,
            p95_ms: 16.0,
            p99_ms: base_p99,
            max_ms: 24.0,
            throughput_rps: 220.0,
            peak_rss_mb: 185.0,
            estimated_cpu_cores_used: 0.4,
            sql_queries_total: 240,
            endpoints: vec![],
            aws_edge_metrics: None,
        };
        let cand_wl = WorkloadProfile {
            label: "candidate".to_string(),
            origin: "http://127.0.0.1:4102".to_string(),
            total_requests: 120,
            total_errors: if i == 19 { 20 } else { 0 },
            error_rate: if i == 19 { 0.1667 } else { 0.0 },
            p50_ms: cand_p99 * 0.4,
            p95_ms: cand_p99 * 0.85,
            p99_ms: cand_p99,
            max_ms: cand_p99 * 1.15,
            throughput_rps: 220.0 * (base_p99 / cand_p99),
            peak_rss_mb: 185.0 + if i == 17 { 85.0 } else { (i as f64) * 0.8 },
            estimated_cpu_cores_used: 0.45,
            sql_queries_total: 240,
            endpoints: vec![],
            aws_edge_metrics: None,
        };
        let p = build_feature_comparison_profile(
            "Reassistant.ai",
            format!("F{i:02}: Feature {i}"),
            "main",
            format!("feat/f{i:02}"),
            Some(500 + (i as u64) * 5),
            hw.clone(),
            None,
            None,
            base_wl,
            cand_wl,
            vec![],
            Some(format!("rcpt-{i:02}")),
            true,
        );
        profiles.push(p);
    }

    let agg = compute_feature_portfolio_aggregate(&profiles).expect("aggregate built");
    assert_eq!(agg.total_features, 20);
    assert_eq!(agg.verified_receipts_count, 20);
    assert_eq!(agg.total_requests_measured, 20 * 240);
    assert_eq!(agg.ship_ready_count, 14);
    assert_eq!(agg.review_perf_count, 3);
    assert_eq!(agg.blocked_regression_count, 3);
    assert_eq!(agg.ship_ready_pct, 70.0);
    assert_eq!(agg.review_perf_pct, 15.0);
    assert_eq!(agg.blocked_regression_pct, 15.0);
    assert_eq!(agg.tiers.len(), 4);
    assert!(
        agg.precision_verified,
        "all 12 mathematical invariants must pass"
    );
    assert_eq!(agg.invariants_checked, 12);
}

#[test]
fn vercel_cost_model_is_unrigged_and_allows_negative_savings_when_vercel_is_cheaper() {
    let hw = HostHardwareProfile {
        hostname: "m4-max.local".to_string(),
        os: "macos".to_string(),
        arch: "aarch64".to_string(),
        cpu_model: "Apple M4 Max".to_string(),
        physical_cores: 16,
        logical_cores: 16,
        total_ram_gib: 64.0,
        available_ram_gib: 40.0,
        disk_total_gib: 1000.0,
        disk_free_gib: 500.0,
        load_avg_1m: 1.0,
        load_avg_5m: 1.0,
        load_avg_15m: 1.0,
        compute_power_index: compute_host_power_index("aarch64", "Apple M4 Max", 16, 16, 64.0),
        machine_tier: "workstation".to_string(),
    };

    // Case 1: Heavy build duration on Dev / Preview pushes AWS CI runner cost above Vercel
    // Pro's $20/mo seat (which includes Dev/Staging build minutes). Vercel MUST remain $20.00
    // with zero artificial `+25% + $5` markup floor, yielding honest negative AWS savings.
    let heavy_build = BuildTimingReport {
        label: "candidate".to_string(),
        command: "cargo build --release".to_string(),
        duration_ms: 1_200_000, // 20-minute build on a high-power workstation
        peak_rss_mb: 1_024.0,
        cpu_user_ms: 8_000_000,
        cpu_sys_ms: 400_000,
        exit_code: 0,
        succeeded: true,
        artifact_size_bytes: None,
    };

    let light_wl = WorkloadProfile {
        label: "candidate".to_string(),
        origin: "http://127.0.0.1:3000".to_string(),
        total_requests: 500,
        total_errors: 0,
        error_rate: 0.0,
        p50_ms: 4.0,
        p95_ms: 8.0,
        p99_ms: 12.0,
        max_ms: 20.0,
        throughput_rps: 500.0,
        peak_rss_mb: 160.0,
        estimated_cpu_cores_used: 0.5,
        sql_queries_total: 500,
        endpoints: vec![],
        aws_edge_metrics: None,
    };

    let (_delta, heavy_recs) = compute_feature_comparison_and_recommendations(
        &hw,
        Some(&heavy_build),
        Some(&heavy_build),
        &light_wl,
        &light_wl,
        &[],
        None,
    );
    let dev = &heavy_recs[0];
    assert_eq!(dev.tier_name, "Dev / Preview");
    assert!(
        (dev.vercel_equivalent_monthly_usd - 20.0).abs() < 0.01,
        "Dev / Preview Vercel cost must equal exact published $20.00 seat (no artificial floor), got ${:.2}",
        dev.vercel_equivalent_monthly_usd
    );
    assert!(
        dev.monthly_total_usd > dev.vercel_equivalent_monthly_usd,
        "Expected heavy CI AWS cost (${:.2}) to exceed Vercel Pro seat (${:.2})",
        dev.monthly_total_usd,
        dev.vercel_equivalent_monthly_usd
    );
    assert!(
        dev.aws_savings_vs_vercel_usd < 0.0,
        "Expected negative savings when Vercel is cheaper, got ${:.2}",
        dev.aws_savings_vs_vercel_usd
    );
    assert!(
        dev.aws_savings_vs_vercel_pct < 0.0,
        "Expected negative savings pct when Vercel is cheaper, got {:.2}%",
        dev.aws_savings_vs_vercel_pct
    );
    assert!(
        dev.rationale.contains("more than Vercel"),
        "Rationale should honestly state AWS costs more than Vercel, got: {}",
        dev.rationale
    );

    // Case 2: Minimal workload matches exact published Vercel Pro + Neon baseline ($20 Dev, $39 Staging).
    let tiny_build = BuildTimingReport {
        label: "candidate".to_string(),
        command: "true".to_string(),
        duration_ms: 1_000,
        peak_rss_mb: 32.0,
        cpu_user_ms: 100,
        cpu_sys_ms: 10,
        exit_code: 0,
        succeeded: true,
        artifact_size_bytes: None,
    };
    let (_delta2, tiny_recs) = compute_feature_comparison_and_recommendations(
        &hw,
        Some(&tiny_build),
        Some(&tiny_build),
        &light_wl,
        &light_wl,
        &[],
        None,
    );
    assert!((tiny_recs[0].vercel_equivalent_monthly_usd - 20.0).abs() < 0.01);
    assert!((tiny_recs[1].vercel_equivalent_monthly_usd - 39.0).abs() < 0.01);
}

#[test]
fn sandbox_enforcement_flags_only_true_for_kernel_cgroup_v2_modes() {
    let linux = build_emulated_target_spec("aws-fargate-nano", Some("linux-cgroup-v2"), 128.0)
        .expect("linux cgroup spec");
    assert!(linux.enforced, "linux-cgroup-v2 must report enforced=true");

    let lima = build_emulated_target_spec("aws-t4g-micro", Some("lima-vm-cgroup-v2"), 256.0)
        .expect("lima cgroup spec");
    assert!(lima.enforced, "lima-vm-cgroup-v2 must report enforced=true");

    let env_hints = build_emulated_target_spec(
        "aws-fargate-nano",
        Some("process-heap-and-thread-cap"),
        128.0,
    )
    .expect("process-heap-and-thread-cap spec");
    assert!(
        !env_hints.enforced,
        "process-heap-and-thread-cap env hints are advisory and must report enforced=false"
    );

    let unconstrained =
        build_emulated_target_spec("aws-fargate-nano", Some("host-unconstrained"), 128.0)
            .expect("host-unconstrained spec");
    assert!(!unconstrained.enforced);

    let cmd = vec!["node".to_string(), "server.js".to_string()];
    let lima_plan = build_constrained_command("aws-fargate-nano", &cmd, Some("makefast-vm"))
        .expect("lima plan");
    assert_eq!(lima_plan.enforcement_mode, "lima-vm-cgroup-v2");
    assert!(lima_plan.enforced);

    let host_plan = build_constrained_command("aws-fargate-nano", &cmd, None).expect("host plan");
    let expected_enforced = matches!(
        host_plan.enforcement_mode.as_str(),
        "linux-cgroup-v2" | "lima-vm-cgroup-v2"
    );
    assert_eq!(
        host_plan.enforced, expected_enforced,
        "host plan mode `{}` had mismatched enforced={}",
        host_plan.enforcement_mode, host_plan.enforced
    );
}

#[tokio::test]
async fn sample_process_rss_mb_and_pid_workload_capture_live_process_metrics() {
    let pid = std::process::id();
    let rss_mb = sample_process_rss_mb(pid).expect("sample_process_rss_mb(self) must return Some");
    assert!(
        rss_mb > 0.0 && rss_mb.is_finite(),
        "expected finite positive RSS MB, got {rss_mb}"
    );

    let (addr, stop_tx, task) = spawn_mock_http_service(false).await;
    let targets = vec![HttpBenchmarkTarget::get("/health")];

    let with_pid = measure_http_workload_with_warmup_and_pid(
        "pid-sampled",
        &format!("http://{addr}"),
        &targets,
        0,
        4,
        2,
        Some(pid),
    )
    .await
    .expect("measure with pid");
    assert!(
        with_pid.workload.peak_rss_mb > 0.0 && with_pid.workload.peak_rss_mb.is_finite(),
        "expected live sampled RSS > 0, got {}",
        with_pid.workload.peak_rss_mb
    );
    assert!(
        with_pid.workload.estimated_cpu_cores_used >= 0.0
            && with_pid.workload.estimated_cpu_cores_used.is_finite(),
        "expected finite non-negative CPU cores, got {}",
        with_pid.workload.estimated_cpu_cores_used
    );

    let without_pid = measure_http_workload_with_warmup_and_pid(
        "no-pid",
        &format!("http://{addr}"),
        &targets,
        0,
        4,
        2,
        None,
    )
    .await
    .expect("measure without pid");
    assert_eq!(without_pid.workload.peak_rss_mb, 0.0);
    assert!(
        without_pid.workload.estimated_cpu_cores_used >= 0.0
            && without_pid.workload.estimated_cpu_cores_used <= 2.0,
        "Little's-Law bound must be capped by concurrency (2.0), got {}",
        without_pid.workload.estimated_cpu_cores_used
    );

    let _ = stop_tx.send(());
    let _ = task.await;
}
