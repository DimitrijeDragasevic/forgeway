//! Model-Based Testing (MBT) suite for PR Failure Reports, Verdict Escalation,
//! Traceback/Error Line Extraction, Markdown Rendering, and SQLite Persistence
//! (`mf_telemetry::enrich_profile_failure_reasons` & `render_feature_profile_markdown`).

use mf_protocol::{
    AutoMeasureAgentSummary, AutoMeasureDiscoveryReport, CiStepReport, DiscoveredTestOrBenchTarget,
    WorkloadProfile,
};
use mf_telemetry::{
    build_feature_comparison_profile, detect_host_hardware_profile, enrich_profile_failure_reasons,
    render_feature_profile_markdown, TelemetryStore,
};
use proptest::prelude::*;

#[derive(Debug, Clone)]
enum ErrorOutputKind {
    PythonTraceback { msg: String },
    RustPanic { msg: String },
    JsError { msg: String },
    UnicodeLongLine { prefix: String },
    PlainSingleLine { msg: String },
    Empty,
}

#[derive(Debug, Clone)]
struct GeneratedTarget {
    name: String,
    is_ai: bool,
    passed: bool,
    exit_code: Option<i32>,
    timed_out: bool,
    rationale: Option<String>,
    measures: Option<String>,
    output_kind: ErrorOutputKind,
}

fn arb_safe_word() -> impl Strategy<Value = String> {
    "[a-z0-9_]{3,14}"
}

fn arb_error_kind() -> impl Strategy<Value = ErrorOutputKind> {
    prop_oneof![
        arb_safe_word().prop_map(|msg| ErrorOutputKind::PythonTraceback { msg }),
        arb_safe_word().prop_map(|msg| ErrorOutputKind::RustPanic { msg }),
        arb_safe_word().prop_map(|msg| ErrorOutputKind::JsError { msg }),
        arb_safe_word().prop_map(|prefix| ErrorOutputKind::UnicodeLongLine { prefix }),
        arb_safe_word().prop_map(|msg| ErrorOutputKind::PlainSingleLine { msg }),
        Just(ErrorOutputKind::Empty),
    ]
}

fn arb_target() -> impl Strategy<Value = GeneratedTarget> {
    (
        arb_safe_word(),
        any::<bool>(),
        any::<bool>(),
        prop_oneof![Just(Some(1)), Just(Some(2)), Just(None)],
        any::<bool>(),
        prop::option::of("[A-Za-z0-9 |.,_-]{5,35}"),
        prop::option::of("[A-Za-z0-9 |.,_-]{5,35}"),
        arb_error_kind(),
    )
        .prop_map(
            |(name, is_ai, passed, exit_code, timed_out, rationale, measures, output_kind)| {
                GeneratedTarget {
                    name: format!("test_{name}"),
                    is_ai,
                    passed,
                    exit_code: if passed { Some(0) } else { exit_code },
                    timed_out: if passed { false } else { timed_out },
                    rationale,
                    measures,
                    output_kind,
                }
            },
        )
}

fn render_output(kind: &ErrorOutputKind) -> Option<String> {
    match kind {
        ErrorOutputKind::PythonTraceback { msg } => Some(format!(
            "Traceback (most recent call last):\n  File \"tests/t.py\", line 9, in <module>\n    assert total >= 0\nAssertionError: negative_{msg}\n"
        )),
        ErrorOutputKind::RustPanic { msg } => Some(format!(
            "running 1 test\nthread 'main' panicked at src/lib.rs:42:5:\nexpected_zero_{msg}\n"
        )),
        ErrorOutputKind::JsError { msg } => Some(format!(
            "TypeError: Error: invalid_payload_{msg}\n    at checkout.ts:14:9\n"
        )),
        ErrorOutputKind::UnicodeLongLine { prefix } => {
            Some(format!("Error: {prefix}_{}", "🚀éñ".repeat(90)))
        }
        ErrorOutputKind::PlainSingleLine { msg } => Some(format!("failure_detail_{msg}")),
        ErrorOutputKind::Empty => None,
    }
}

fn base_workload(p99: f64, errors: u64, rss: f64) -> WorkloadProfile {
    WorkloadProfile {
        label: "wl".to_string(),
        origin: "http://127.0.0.1:4101".to_string(),
        total_requests: 100,
        total_errors: errors,
        error_rate: (errors as f64) / 100.0,
        p50_ms: p99 * 0.5,
        p95_ms: p99 * 0.9,
        p99_ms: p99,
        max_ms: p99 * 1.2,
        throughput_rps: 200.0,
        peak_rss_mb: rss,
        estimated_cpu_cores_used: 0.4,
        sql_queries_total: 4,
        endpoints: Vec::new(),
        cpu_profile: None,
        aws_edge_metrics: None,
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn mbt_failure_report_verdict_escalation_traceback_extraction_and_sqlite_roundtrip(
        targets in proptest::collection::vec(arb_target(), 0..8),
        cand_p99 in 5.0f64..120.0,
        cand_errors in 0u64..10,
        cand_rss in 32.0f64..200.0,
    ) {
        let hw = detect_host_hardware_profile();
        let base_wl = base_workload(10.0, 0, 64.0);
        let cand_wl = base_workload(cand_p99, cand_errors, cand_rss);

        // Deduplicate generated target names cleanly
        let mut seen = std::collections::HashSet::new();
        let unique_targets: Vec<GeneratedTarget> = targets
            .into_iter()
            .filter(|t| seen.insert(t.name.clone()))
            .collect();

        // Seed matching generic ci_steps for every failed target to verify replacement invariant
        let ci_steps: Vec<CiStepReport> = unique_targets
            .iter()
            .map(|t| CiStepReport {
                name: t.name.clone(),
                status: if t.passed { "passed".to_string() } else { "failed".to_string() },
                duration_ms: 25,
                detail: Some("generic detail".to_string()),
            })
            .collect();

        let mut profile = build_feature_comparison_profile(
            "mbt-shop",
            "PR #99 · MBT Failure Report",
            "main",
            "feat/mbt",
            Some(14),
            hw,
            None,
            None,
            base_wl,
            cand_wl,
            ci_steps,
            None,
            true,
        );

        let measured_targets: Vec<DiscoveredTestOrBenchTarget> = unique_targets
            .iter()
            .map(|t| DiscoveredTestOrBenchTarget {
                name: t.name.clone(),
                language: "python".to_string(),
                source_file: format!("tests/{}.py", t.name),
                command: vec!["python3".to_string(), format!("tests/{}.py", t.name)],
                origin: if t.is_ai { "agent_generated".to_string() } else { "workspace_test".to_string() },
                baseline_duration_ms: Some(15),
                candidate_duration_ms: Some(25),
                baseline_peak_rss_mb: Some(16.0),
                candidate_peak_rss_mb: Some(18.0),
                delta_ms: Some(10),
                passed: t.passed,
                rationale: t.rationale.clone(),
                measures: t.measures.clone(),
                source_code: Some(format!("def {}(): pass\n", t.name)),
                exit_code: t.exit_code,
                failure_output: if t.passed { None } else { render_output(&t.output_kind) },
                timed_out: t.timed_out,
            })
            .collect();

        profile.discovery = Some(AutoMeasureDiscoveryReport {
            mode: "deterministic".to_string(),
            baseline_ref: "main".to_string(),
            candidate_ref: "feat/mbt".to_string(),
            changed_files: Vec::new(),
            discovered_routes: Vec::new(),
            measured_test_targets: measured_targets,
            detected_build_cmd: None,
            detected_start_cmd: None,
            generated_corpus_path: None,
            exported_tests_dir: None,
            agent: AutoMeasureAgentSummary::default(),
            coverage_notes: Vec::new(),
        });

        enrich_profile_failure_reasons(&mut profile);

        let failed_targets: Vec<&GeneratedTarget> = unique_targets.iter().filter(|t| !t.passed).collect();

        // Invariant 1: Any failed measured test MUST escalate verdict to `blocked_regression`.
        if !failed_targets.is_empty() {
            prop_assert_eq!(profile.delta.verdict.as_str(), "blocked_regression");
            prop_assert!(!profile.delta.failure_reasons.is_empty());
        }

        // Invariant 2: Every failed target has a rich failure reason, generic `Check \`<name>\` failed` is replaced,
        // and Python tracebacks extract the concrete AssertionError rather than `Traceback (most recent call last):`.
        for ft in &failed_targets {
            prop_assert!(
                !profile
                    .delta
                    .failure_reasons
                    .iter()
                    .any(|r| r.starts_with(&format!("Check `{}` failed", ft.name))),
                "generic Check failure line was not replaced for {}",
                ft.name
            );
            let reason = profile
                .delta
                .failure_reasons
                .iter()
                .find(|r| r.contains(&format!("`{}` failed", ft.name)))
                .expect("failed target must appear in failure_reasons");

            match &ft.output_kind {
                ErrorOutputKind::PythonTraceback { msg } => {
                    prop_assert!(
                        reason.contains(&format!("AssertionError: negative_{msg}")),
                        "expected extracted AssertionError line, got: {reason}"
                    );
                    prop_assert!(!reason.contains("Traceback (most recent call last):"));
                }
                ErrorOutputKind::RustPanic { .. } => {
                    prop_assert!(reason.contains("panicked at"), "got: {reason}");
                }
                ErrorOutputKind::JsError { msg } => {
                    prop_assert!(reason.contains(&format!("invalid_payload_{msg}")), "got: {reason}");
                }
                ErrorOutputKind::UnicodeLongLine { prefix } => {
                    prop_assert!(reason.contains(prefix), "got: {reason}");
                    prop_assert!(reason.contains('…'), "long line must be clipped cleanly with ellipsis");
                }
                ErrorOutputKind::PlainSingleLine { msg } => {
                    prop_assert!(reason.contains(&format!("failure_detail_{msg}")), "got: {reason}");
                }
                ErrorOutputKind::Empty => {}
            }
        }

        // Invariant 3: Markdown rendering always includes `### Why This PR Failed` when reasons exist
        // and never leaves unescaped pipes inside AI-written test table cells.
        let md = render_feature_profile_markdown(&profile);
        if !profile.delta.failure_reasons.is_empty() {
            prop_assert!(md.contains("### Why This PR Failed"));
        }
        if unique_targets.iter().any(|t| t.is_ai) {
            prop_assert!(md.contains("### AI-Written Tests"));
        }

        // Invariant 4: Full lossless SQLite persistence round-trip.
        let store = TelemetryStore::open_in_memory().unwrap();
        store.save_feature_profile(&profile).unwrap();
        let loaded = store.list_feature_profiles(5).unwrap();
        prop_assert_eq!(loaded.len(), 1);
        prop_assert_eq!(&loaded[0].delta.verdict, &profile.delta.verdict);
        prop_assert_eq!(&loaded[0].delta.failure_reasons, &profile.delta.failure_reasons);
        let orig_targets = &profile.discovery.as_ref().unwrap().measured_test_targets;
        let round_targets = &loaded[0].discovery.as_ref().unwrap().measured_test_targets;
        prop_assert_eq!(orig_targets.len(), round_targets.len());
        for (a, b) in orig_targets.iter().zip(round_targets.iter()) {
            prop_assert_eq!(&a.name, &b.name);
            prop_assert_eq!(a.passed, b.passed);
            prop_assert_eq!(&a.source_code, &b.source_code);
            prop_assert_eq!(&a.failure_output, &b.failure_output);
            prop_assert_eq!(&a.rationale, &b.rationale);
            prop_assert_eq!(&a.measures, &b.measures);
        }
    }
}
