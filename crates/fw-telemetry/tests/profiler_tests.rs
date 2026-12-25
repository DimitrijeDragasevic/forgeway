//! Unit, integration, SQLite persistence, replay timeline, and `proptest` property tests for
//! Forgeway's hardware-aware profiler, build benchmarker, HTTP workload benchmarker,
//! traffic-tier machine-sizing engine, and replay data-flow session builders.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::time::Duration;

use bytes::Bytes;
use fw_protocol::{
    AutoMeasureAgentSummary, AutoMeasureDiscoveryReport, BuildTimingReport, CiStepReport,
    DiscoveredTestOrBenchTarget, EndpointLatencyStats, HostHardwareProfile, HttpMessage,
    OutboundCall, RecordedExchange, ReplayCorpus, WorkloadProfile,
};
use fw_telemetry::{
    annotate_ab_endpoint_diffs, build_constrained_command, build_emulated_target_spec,
    build_feature_comparison_profile, build_otel_replay_sessions,
    compute_feature_comparison_and_recommendations, compute_host_power_index,
    compute_latency_percentiles, corpus_to_replay_session, detect_host_hardware_profile,
    enrich_profile_failure_reasons, ingest_workload_telemetry, measure_command_profile,
    measure_http_workload, measure_http_workload_with_warmup_and_pid, parse_emulated_target_preset,
    render_feature_profile_markdown, sample_process_rss_mb, HttpBenchmarkTarget, SpanRecord,
    TelemetryStore,
};
use http::{Request, Response, StatusCode};
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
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
    assert!(!profile.delta.summary.contains("USD"));
    assert!(!profile.delta.summary.contains('$'));
    assert!(!profile
        .delta
        .summary
        .to_ascii_lowercase()
        .contains("vercel"));

    assert_eq!(profile.recommendations.len(), 4);
    assert_eq!(profile.recommendations[0].tier_name, "Dev / Preview");
    assert_eq!(profile.recommendations[1].tier_name, "Staging");
    assert_eq!(profile.recommendations[2].tier_name, "Production 1x");
    assert_eq!(profile.recommendations[3].tier_name, "Peak 5x");

    for rec in &profile.recommendations {
        assert!(!rec.rationale.contains("USD"));
        assert!(!rec.rationale.contains('$'));
        assert!(!rec.rationale.to_ascii_lowercase().contains("vercel"));
    }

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
fn right_sized_machine_model_isolates_ci_build_rss_from_runtime_server_sizing() {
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
        peak_rss_mb: 1_640.0, // Large CI build RSS must NOT inflate runtime server sizing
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
        cpu_profile: None,
    };

    let (delta, recs) = compute_feature_comparison_and_recommendations(
        &hw,
        Some(&build),
        Some(&build),
        &wl,
        &wl,
        &[],
        Some(10),
    );

    assert!(!delta.summary.contains("USD"));
    assert!(!delta.summary.contains('$'));
    assert!(!delta.summary.to_ascii_lowercase().contains("vercel"));

    assert_eq!(recs.len(), 4);
    let dev = &recs[0];
    let staging = &recs[1];
    let prod = &recs[2];
    let peak = &recs[3];

    assert_eq!(dev.compute_instance, "lambda-arm64-512m");
    assert_eq!(dev.database_instance, "pg-nano-ebs");
    assert_eq!(dev.replicas, 1);

    assert_eq!(staging.compute_instance, "t4g.nano-spot");
    assert_eq!(staging.database_instance, "pg-micro-ebs");

    assert_eq!(prod.compute_instance, "t4g.micro-spot");
    assert_eq!(prod.database_instance, "db.t4g.micro-ri");
    assert!(prod.replicas >= 2);

    assert_eq!(peak.compute_instance, "t4g.small-spot");
    assert_eq!(peak.database_instance, "db.t4g.small-ri");
    assert!(peak.replicas >= 3);

    for pair in recs.windows(2) {
        assert!(pair[1].target_rpm > pair[0].target_rpm);
        assert!(
            pair[1].compute_vcpus * pair[1].replicas >= pair[0].compute_vcpus * pair[0].replicas
        );
    }
    for rec in &recs {
        assert!(!rec.rationale.contains("USD"));
        assert!(!rec.rationale.contains('$'));
        assert!(!rec.rationale.to_ascii_lowercase().contains("vercel"));
    }

    // High runtime RSS (3,000 MiB) must scale compute SKU RAM upward (>= 4 GiB).
    let mut heavy_ram_wl = wl.clone();
    heavy_ram_wl.peak_rss_mb = 3_000.0;
    let (_heavy_delta, heavy_recs) = compute_feature_comparison_and_recommendations(
        &hw,
        Some(&build),
        Some(&build),
        &wl,
        &heavy_ram_wl,
        &[],
        None,
    );
    for rec in &heavy_recs {
        assert!(
            rec.compute_ram_gib >= 4.0,
            "3,000 MiB runtime RSS must select >= 4 GiB SKU, got {} ({} GiB)",
            rec.compute_instance,
            rec.compute_ram_gib
        );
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
        cpu_profile: None,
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
        prop_assert!(!delta.summary.contains("USD") && !delta.summary.contains('$'));
        prop_assert!(!delta.summary.to_ascii_lowercase().contains("vercel"));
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
            prop_assert!(rec.headroom_pct.is_finite() && rec.headroom_pct >= 0.0);
            prop_assert!(!rec.rationale.contains("USD") && !rec.rationale.contains('$'));
            prop_assert!(!rec.rationale.to_ascii_lowercase().contains("vercel"));
        }

        // Strict monotonicity across ascending traffic tiers
        for pair in recs.windows(2) {
            let prev = &pair[0];
            let next = &pair[1];
            prop_assert!(next.target_rpm > prev.target_rpm);
            prop_assert!(next.compute_vcpus * next.replicas >= prev.compute_vcpus * prev.replicas);
        }
    }
}

#[test]
fn r7_percentiles_and_20_feature_portfolio_aggregate_satisfy_all_12_invariants() {
    use fw_telemetry::{compute_distribution_stats, compute_feature_portfolio_aggregate};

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
            cpu_profile: None,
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
            cpu_profile: None,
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
    for pair in agg.tiers.windows(2) {
        assert!(pair[1].target_rpm > pair[0].target_rpm);
        assert!(pair[1].mean_total_vcpus >= pair[0].mean_total_vcpus);
    }
    assert!(
        agg.precision_verified,
        "all 12 mathematical invariants must pass"
    );
    assert_eq!(agg.invariants_checked, 12);
}

#[test]
fn sandbox_enforcement_flags_and_presets_support_serverless_and_aws_targets() {
    assert_eq!(
        parse_emulated_target_preset("serverless-fn-512").unwrap(),
        ("serverless-fn-512".to_string(), 0.5, 512)
    );
    assert_eq!(
        parse_emulated_target_preset("vercel-fn-512").unwrap(),
        ("vercel-fn-512".to_string(), 0.5, 512)
    );
    assert_eq!(
        parse_emulated_target_preset("aws-fargate-nano").unwrap(),
        ("aws-fargate-nano".to_string(), 0.5, 512)
    );
    assert_eq!(
        parse_emulated_target_preset("aws-t4g-small").unwrap(),
        ("aws-t4g-small".to_string(), 2.0, 2048)
    );

    let linux = build_emulated_target_spec("serverless-fn-512", Some("linux-cgroup-v2"), 128.0)
        .expect("linux cgroup spec");
    assert_eq!(linux.preset_name, "serverless-fn-512");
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
    let lima_plan = build_constrained_command("serverless-fn-512", &cmd, Some("forgeway-vm"))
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

#[test]
fn corpus_to_replay_session_handles_real_timestamps_sql_egress_and_preview_truncation() {
    // 1. Stateless corpus without SQL or db_label omits `database` node
    let stateless_corpus = ReplayCorpus {
        corpus_id: "stateless-1".to_string(),
        created_at_utc: "2026-06-01T12:00:00.000Z".to_string(),
        pii_scrubbed: false,
        exchanges: vec![RecordedExchange {
            exchange_id: "ex-a".to_string(),
            recorded_at_utc: "not-a-timestamp".to_string(),
            inbound_request: HttpMessage {
                method: Some("GET".to_string()),
                path: Some("/healthz".to_string()),
                status: None,
                headers: BTreeMap::new(),
                body_utf8: String::new(),
            },
            recorded_response: HttpMessage {
                method: None,
                path: None,
                status: Some(200),
                headers: BTreeMap::new(),
                body_utf8: "{\"healthy\":true}".to_string(),
            },
            outbound_calls: vec![],
            sql_query_count: None,
        }],
    };
    let stateless_session =
        corpus_to_replay_session(&stateless_corpus, "edge-gateway", None, None, None);
    let stateless_node_ids: Vec<&str> = stateless_session
        .nodes
        .iter()
        .map(|n| n.node_id.as_str())
        .collect();
    assert_eq!(stateless_node_ids, vec!["client", "service"]);
    assert_eq!(stateless_session.hops.len(), 2);
    assert_eq!(stateless_session.hops[0].method, "GET");
    assert_eq!(stateless_session.hops[1].method, "RESP");

    // 2. Full multi-exchange corpus with staggered RFC3339 timestamps, SQL, and multiple egress hosts
    let big_body = format!("{{\"items\":\"{}\"}}", "a".repeat(500));
    let full_corpus = ReplayCorpus {
        corpus_id: "checkout-flow".to_string(),
        created_at_utc: "2026-06-01T12:00:00.000Z".to_string(),
        pii_scrubbed: true,
        exchanges: vec![
            RecordedExchange {
                exchange_id: "ex-1".to_string(),
                recorded_at_utc: "2026-06-01T12:00:00.000Z".to_string(),
                inbound_request: HttpMessage {
                    method: Some("POST".to_string()),
                    path: Some("/api/pay".to_string()),
                    status: None,
                    headers: BTreeMap::new(),
                    body_utf8: big_body.clone(),
                },
                recorded_response: HttpMessage {
                    method: None,
                    path: None,
                    status: Some(201),
                    headers: BTreeMap::new(),
                    body_utf8: big_body.clone(),
                },
                outbound_calls: vec![
                    OutboundCall {
                        target_origin: "https://api.stripe.com".to_string(),
                        method: "POST".to_string(),
                        path_and_query: "/v1/charges".to_string(),
                        request_body_sha256: "deadbeef".to_string(),
                        status: 200,
                        response_headers: BTreeMap::new(),
                        response_body_utf8: big_body.clone(),
                    },
                    OutboundCall {
                        target_origin: "https://api.resend.com".to_string(),
                        method: "POST".to_string(),
                        path_and_query: "/emails".to_string(),
                        request_body_sha256: "cafebabe".to_string(),
                        status: 202,
                        response_headers: BTreeMap::new(),
                        response_body_utf8: "{\"id\":\"em_1\"}".to_string(),
                    },
                ],
                sql_query_count: Some(4),
            },
            RecordedExchange {
                exchange_id: "ex-2".to_string(),
                recorded_at_utc: "2026-06-01T12:00:00.150Z".to_string(), // +150ms real offset
                inbound_request: HttpMessage {
                    method: Some("GET".to_string()),
                    path: Some("/api/receipt/1".to_string()),
                    status: None,
                    headers: BTreeMap::new(),
                    body_utf8: String::new(),
                },
                recorded_response: HttpMessage {
                    method: None,
                    path: None,
                    status: Some(200),
                    headers: BTreeMap::new(),
                    body_utf8: "{\"paid\":true}".to_string(),
                },
                outbound_calls: vec![OutboundCall {
                    target_origin: "https://api.stripe.com/".to_string(), // Deduplicates with egress:api.stripe.com
                    method: "GET".to_string(),
                    path_and_query: "/v1/charges/ch_1".to_string(),
                    request_body_sha256: String::new(),
                    status: 200,
                    response_headers: BTreeMap::new(),
                    response_body_utf8: "{\"captured\":true}".to_string(),
                }],
                sql_query_count: Some(1),
            },
        ],
    };

    let session = corpus_to_replay_session(
        &full_corpus,
        "payments-api",
        Some("Aurora PG Branch"),
        Some("run-77".to_string()),
        Some("fork-cow-1".to_string()),
    );

    assert_eq!(session.source, "replay_corpus");
    assert!(session.pii_scrubbed);
    assert_eq!(session.linked_run_id.as_deref(), Some("run-77"));
    assert_eq!(session.linked_fork_id.as_deref(), Some("fork-cow-1"));

    let node_ids: Vec<&str> = session.nodes.iter().map(|n| n.node_id.as_str()).collect();
    assert_eq!(
        node_ids,
        vec![
            "client",
            "service",
            "database",
            "egress:api.stripe.com",
            "egress:api.resend.com",
        ]
    );
    let db_node = session
        .nodes
        .iter()
        .find(|n| n.node_id == "database")
        .unwrap();
    assert_eq!(db_node.label, "Aurora PG Branch");

    // ex-1: HTTP + SQL + 2 EGRESS + RESP = 5 hops; ex-2: HTTP + SQL + 1 EGRESS + RESP = 4 hops => 9 hops
    assert_eq!(session.hops.len(), 9);
    // Second exchange starts at real +150.0ms offset
    assert!((session.hops[5].offset_ms - 150.0).abs() < 1e-6);

    for (i, hop) in session.hops.iter().enumerate() {
        assert_eq!(hop.seq, i + 1);
        assert!(hop.offset_ms >= 0.0 && hop.offset_ms <= session.total_duration_ms);
        assert!(hop.duration_ms > 0.0);
        assert!(node_ids.contains(&hop.from_node.as_str()));
        assert!(node_ids.contains(&hop.to_node.as_str()));
        if let Some(ref req_p) = hop.request_preview {
            assert!(req_p.chars().count() <= 240);
        }
        if let Some(ref resp_p) = hop.response_preview {
            assert!(resp_p.chars().count() <= 240);
        }
    }
    for pair in session.hops.windows(2) {
        assert!(pair[1].offset_ms > pair[0].offset_ms);
    }
}

#[tokio::test]
async fn build_otel_replay_sessions_groups_distributed_traces_and_workload_benchmark_bursts() {
    let store = TelemetryStore::open_in_memory().expect("open store");
    assert!(build_otel_replay_sessions(&store, 10)
        .expect("empty sessions")
        .is_empty());

    // 1. Live HTTP workload benchmark ingested via `ingest_workload_telemetry` (60 requests -> chunked <= 40 spans/session)
    let (addr, stop_tx, server_task) = spawn_mock_http_service(false).await;
    let targets = vec![
        HttpBenchmarkTarget::get("/health"),
        HttpBenchmarkTarget::get("/api/checkout"),
    ];
    let measured = measure_http_workload("bench", &format!("http://{addr}"), &targets, 30, 4)
        .await
        .expect("measure http workload");
    let written =
        ingest_workload_telemetry(&store, "checkout-svc", &measured.workload).expect("ingest");
    assert!(written > 0);

    let probe_sessions = build_otel_replay_sessions(&store, 10).expect("build probe sessions");
    assert!(
        probe_sessions.len() >= 2,
        "60 spans should split into 2 sessions of <= 40 spans, got {}",
        probe_sessions.len()
    );
    for sess in &probe_sessions {
        assert_eq!(sess.source, "workload_probe");
        assert!(sess.hops.len() <= 40 && !sess.hops.is_empty());
        let node_ids: Vec<&str> = sess.nodes.iter().map(|n| n.node_id.as_str()).collect();
        assert!(node_ids.contains(&"client"));
        assert!(node_ids.contains(&"service:checkout-svc"));
        for pair in sess.hops.windows(2) {
            assert!(pair[1].offset_ms > pair[0].offset_ms);
        }
    }

    // 2. Single-span distinct-trace_id probes for the same service coalesce into a burst session,
    //    plus a multi-service distributed OTLP trace sharing one `trace_id`.
    let store2 = TelemetryStore::open_in_memory().expect("open store2");
    let mut single_spans = Vec::new();
    for idx in 0..12usize {
        single_spans.push(SpanRecord {
            trace_id: format!("single-trace-{idx:04}"),
            span_id: format!("span-{idx:04}"),
            service_name: "catalog-api".to_string(),
            operation_name: "GET /api/items".to_string(),
            http_route: Some("/api/items".to_string()),
            status_code: 200,
            duration_ms: 4.5 + (idx as f64) * 0.2,
            is_error: false,
            attributes: BTreeMap::new(),
            recorded_at_utc: format!("2026-06-01T14:00:00.{:03}Z", idx * 20),
        });
    }
    store2
        .insert_spans(&single_spans)
        .expect("insert single spans");

    let dist_spans = vec![
        SpanRecord {
            trace_id: "dist-trace-abc123".to_string(),
            span_id: "root-span-1".to_string(),
            service_name: "api-gateway".to_string(),
            operation_name: "POST /orders".to_string(),
            http_route: Some("/orders".to_string()),
            status_code: 201,
            duration_ms: 32.4,
            is_error: false,
            attributes: BTreeMap::new(),
            recorded_at_utc: "2026-06-01T14:05:00.000Z".to_string(),
        },
        SpanRecord {
            trace_id: "dist-trace-abc123".to_string(),
            span_id: "child-span-2".to_string(),
            service_name: "orders-db-writer".to_string(),
            operation_name: "INSERT orders".to_string(),
            http_route: None,
            status_code: 200,
            duration_ms: 8.7,
            is_error: false,
            attributes: BTreeMap::from([
                ("parent_span_id".to_string(), "root-span-1".to_string()),
                ("db.system".to_string(), "postgresql".to_string()),
                (
                    "db.statement".to_string(),
                    "INSERT INTO orders (id) VALUES ($1)".to_string(),
                ),
            ]),
            recorded_at_utc: "2026-06-01T14:05:00.010Z".to_string(),
        },
    ];
    store2.insert_spans(&dist_spans).expect("insert dist spans");

    let sessions2 = build_otel_replay_sessions(&store2, 5).expect("build sessions2");
    assert_eq!(sessions2.len(), 2);

    // Most recent session first: distributed trace at 14:05
    let dist_sess = &sessions2[0];
    assert_eq!(dist_sess.source, "otel_trace");
    assert_eq!(dist_sess.hops.len(), 2);
    let dist_nodes: Vec<&str> = dist_sess.nodes.iter().map(|n| n.node_id.as_str()).collect();
    assert_eq!(
        dist_nodes,
        vec!["client", "service:api-gateway", "service:orders-db-writer"]
    );
    assert_eq!(dist_sess.hops[0].from_node, "client");
    assert_eq!(dist_sess.hops[0].to_node, "service:api-gateway");
    assert_eq!(dist_sess.hops[0].duration_ms, 32.4);
    assert_eq!(dist_sess.hops[1].from_node, "service:api-gateway");
    assert_eq!(dist_sess.hops[1].to_node, "service:orders-db-writer");
    assert_eq!(dist_sess.hops[1].offset_ms, 10.0);
    assert_eq!(dist_sess.hops[1].protocol, "SQL");

    // Second session: coalesced 12-span burst for `catalog-api`
    let burst_sess = &sessions2[1];
    assert_eq!(burst_sess.source, "workload_probe");
    assert_eq!(burst_sess.hops.len(), 12);
    assert_eq!(burst_sess.hops[0].offset_ms, 0.0);
    assert_eq!(burst_sess.hops[1].offset_ms, 20.0);

    // Respects `max_sessions` limit
    let capped = build_otel_replay_sessions(&store2, 1).expect("capped");
    assert_eq!(capped.len(), 1);
    assert_eq!(capped[0].session_id, dist_sess.session_id);

    let _ = stop_tx.send(());
    let _ = server_task.await;
}

#[test]
fn enrich_profile_failure_reasons_and_markdown_include_failed_ai_tests() {
    let hw = detect_host_hardware_profile();
    let baseline = WorkloadProfile {
        label: "main".to_string(),
        origin: "http://127.0.0.1:4101".to_string(),
        total_requests: 10,
        total_errors: 0,
        error_rate: 0.0,
        p50_ms: 5.0,
        p95_ms: 9.0,
        p99_ms: 12.0,
        max_ms: 15.0,
        throughput_rps: 100.0,
        peak_rss_mb: 64.0,
        estimated_cpu_cores_used: 0.2,
        sql_queries_total: 2,
        endpoints: Vec::new(),
        cpu_profile: None,
        aws_edge_metrics: None,
    };
    let candidate = WorkloadProfile {
        label: "feat/discount".to_string(),
        origin: "http://127.0.0.1:4102".to_string(),
        ..baseline.clone()
    };
    let mut profile = build_feature_comparison_profile(
        "shop",
        "PR #88 · Discount Clamp",
        "main",
        "feat/discount",
        None,
        hw,
        None,
        None,
        baseline,
        candidate,
        Vec::new(),
        None,
        true,
    );
    profile.discovery = Some(AutoMeasureDiscoveryReport {
        mode: "agent_auto".to_string(),
        baseline_ref: "main".to_string(),
        candidate_ref: "feat/discount".to_string(),
        changed_files: Vec::new(),
        discovered_routes: Vec::new(),
        measured_test_targets: vec![DiscoveredTestOrBenchTarget {
            name: "test_discount_bounds".to_string(),
            language: "python".to_string(),
            source_file: ".forgeway/agent_tests/test_discount_bounds.py".to_string(),
            command: vec![
                "python3".to_string(),
                ".forgeway/agent_tests/test_discount_bounds.py".to_string(),
            ],
            origin: "agent_generated".to_string(),
            baseline_duration_ms: Some(12),
            candidate_duration_ms: Some(18),
            baseline_peak_rss_mb: Some(16.0),
            candidate_peak_rss_mb: Some(18.5),
            delta_ms: Some(6),
            passed: false,
            rationale: Some("Verify 100%+ promo codes clamp total at zero.".to_string()),
            measures: Some("Clamping correctness and latency delta.".to_string()),
            source_code: Some("assert apply_discount(100, 150) == 0\n".to_string()),
            exit_code: Some(1),
            failure_output: Some("AssertionError: got -50 expected 0".to_string()),
            timed_out: false,
        }],
        detected_build_cmd: None,
        detected_start_cmd: None,
        generated_corpus_path: None,
        exported_tests_dir: None,
        agent: AutoMeasureAgentSummary {
            invoked: true,
            provider: Some("openai".to_string()),
            model: Some("gpt-4o".to_string()),
            turns_used: 2,
            synthesized_endpoints: 0,
            synthesized_tests: 1,
            rationale: "Targeted discount calculation.".to_string(),
            synthesized_files: vec![".forgeway/agent_tests/test_discount_bounds.py".to_string()],
        },
        coverage_notes: Vec::new(),
    });

    enrich_profile_failure_reasons(&mut profile);

    assert_eq!(profile.delta.verdict, "blocked_regression");
    assert!(
        profile
            .delta
            .failure_reasons
            .iter()
            .any(|r| r.contains("test_discount_bounds")
                && r.contains("Verify 100%+ promo codes clamp total at zero.")
                && r.contains("Clamping correctness and latency delta.")
                && r.contains("AssertionError: got -50 expected 0")),
        "failure_reasons must explain failed AI test: {:?}",
        profile.delta.failure_reasons
    );

    let md = render_feature_profile_markdown(&profile);
    assert!(md.contains("## Why This PR Failed"));
    assert!(md.contains("## AI-Written Tests"));
    assert!(md.contains("test_discount_bounds"));
    assert!(md.contains("Verify 100%+ promo codes clamp total at zero."));
}
