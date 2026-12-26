//! `forgeway profile` CLI subcommands (`hardware`, `auto`, `compare`, `list`, `aggregate`,
//! `export-tests`, `probe-aws-edge`, `sandbox-run`) for hardware-aware build/workload profiling,
//! target-machine sandbox emulation, traffic-tier machine-capacity sizing recommendations,
//! synthesized test export, and Ed25519 DSSE-signed A/B feature comparison receipts.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, ExitCode};

use anyhow::{bail, Context, Result};
use clap::{Args, Subcommand};
use fw_cli::ForgewayEngine;
use fw_gate::{evaluate_gate_with_primary_proof, sign_receipt, verify_receipt};
use fw_protocol::{
    AutoMeasureRequest, AutoMeasureResponse, BuildTimingReport, CiStepReport,
    ExportProfileTestsRequest, ExternalCheckSignal, HostHardwareProfile, ProofBundleInput,
    RiskLevel, WorkloadProfile,
};
use fw_replay::load_corpus;
use fw_telemetry::{
    annotate_ab_endpoint_diffs, build_constrained_command, build_emulated_target_spec,
    build_feature_comparison_profile, compute_feature_portfolio_aggregate,
    detect_host_hardware_profile, generate_service_observability, ingest_workload_telemetry,
    measure_command_profile, measure_http_workload_with_warmup,
    measure_http_workload_with_warmup_and_pid, parse_emulated_target_preset, sample_process_rss_mb,
    save_live_aws_edge_file, EndpointResponseSample, HttpBenchmarkTarget,
};

#[derive(Debug, Subcommand)]
pub enum ProfileCommands {
    /// Detect and display live host CPU, RAM, disk, load average, and normalized compute power index.
    Hardware,

    /// Automatically explore repository git diffs, discover HTTP routes & impacted tests (with optional sandboxed LLM benchmark synthesis), and run isolated dual-fork A/B profiling.
    #[command(visible_alias = "auto-measure")]
    Auto(Box<ProfileAutoArgs>),

    /// Run a real baseline-vs-candidate A/B hardware-calibrated performance, build, and capacity sizing profile.
    Compare(Box<ProfileCompareArgs>),

    /// List persisted A/B feature comparison profiles from `.forgeway/telemetry.db`.
    List {
        #[arg(long, default_value_t = 100)]
        limit: usize,
    },

    /// Compute a 100%-precision, invariant-verified portfolio aggregation across recorded feature profiles.
    Aggregate {
        #[arg(long, default_value_t = 100)]
        limit: usize,
        #[arg(long)]
        app: Option<String>,
        #[arg(long)]
        out: Option<PathBuf>,
    },

    /// Probe a live AWS CloudFront / Lambda production URL and persist verified edge telemetry for the console.
    ProbeAwsEdge {
        #[arg(long)]
        url: Option<String>,
        #[arg(long = "endpoint")]
        endpoints: Vec<String>,
        #[arg(long, default_value_t = 6)]
        rounds: usize,
        #[arg(long, default_value_t = 2)]
        concurrency: usize,
    },

    /// Export archived sandbox-verified tests and replay corpus from a completed profile into a repository-relative directory.
    ExportTests {
        /// Profile ID to export archived tests from (e.g. `prof-...`).
        #[arg(long)]
        profile_id: String,
        /// Repository-relative output directory (defaults to `tests/forgeway`).
        #[arg(long)]
        target_dir: Option<String>,
    },

    /// Execute or benchmark a command inside a resource-constrained target sandbox.
    SandboxRun(SandboxRunArgs),
}

#[derive(Debug, Args)]
pub struct SandboxRunArgs {
    /// Target resource preset (`aws-fargate-nano`, `serverless-fn-512`, `aws-t4g-nano`, `aws-t4g-micro`, `aws-t4g-small`, or `<vcpus>:<ram_mb>`).
    #[arg(long, default_value = "aws-fargate-nano")]
    pub target: String,

    /// Optional Lima VM name for enforcing Linux cgroup v2 CPUQuota + MemoryMax from macOS.
    #[arg(long)]
    pub lima_vm: Option<String>,

    /// Emit the resolved constrained execution plan without executing the command.
    #[arg(long)]
    pub dry_run: bool,

    /// Command and arguments to execute inside the constrained target sandbox (pass after `--`).
    #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true, num_args = 1..)]
    pub command: Vec<String>,
}

#[derive(Debug, Args)]
pub struct ProfileAutoArgs {
    /// Application or service name (defaults to `project.name` in `forgeway.toml`).
    #[arg(long)]
    pub app: Option<String>,

    /// Feature or PR name (auto-derived from current branch / commit / diff when omitted).
    #[arg(long)]
    pub feature: Option<String>,

    /// Baseline git ref / branch / commit (auto-detected as `main` or `HEAD~1` when omitted).
    #[arg(long, alias = "baseline")]
    pub baseline_ref: Option<String>,

    /// Candidate git ref / branch / commit, or `WORKTREE` (auto-detected when omitted).
    #[arg(long, alias = "candidate")]
    pub candidate_ref: Option<String>,

    /// Number of unmeasured warmup passes prior to timed rounds.
    #[arg(long, default_value_t = 1)]
    pub warmup_rounds: usize,

    /// Number of timed benchmark rounds per discovered endpoint or target.
    #[arg(long, default_value_t = 5)]
    pub rounds: usize,

    /// Maximum concurrent in-flight HTTP benchmark requests.
    #[arg(long, default_value_t = 4)]
    pub concurrency: usize,

    /// Target cloud resource envelope (`aws-fargate-nano`, `serverless-fn-512`, `aws-t4g-micro`, `aws-t4g-small`, or `<vcpus>:<ram_mb>`).
    #[arg(long)]
    pub emulate_target: Option<String>,

    /// Optional directory to export generated `ReplayCorpus` JSON and agent-authored benchmark test files.
    #[arg(long)]
    pub export_tests: Option<String>,

    /// Optional override for build command executed in both CoW forks.
    #[arg(long)]
    pub build_cmd: Option<String>,

    /// Optional override for server start command (`{port}` or `$PORT` injected automatically).
    #[arg(long)]
    pub start_cmd: Option<String>,

    /// Optional HTTP health readiness probe path (e.g. `/health`).
    #[arg(long)]
    pub health_path: Option<String>,

    /// Additional HTTP endpoint `METHOD:PATH` to include alongside discovered routes (repeatable).
    #[arg(long = "endpoint")]
    pub endpoints: Vec<String>,

    /// Optional BYOK / local LLM gateway endpoint for sandboxed benchmark synthesis.
    #[arg(long, env = "FORGEWAY_LLM_ENDPOINT")]
    pub llm_endpoint: Option<String>,

    /// LLM provider (`openai`, `anthropic`, `bedrock`, `vertex`).
    #[arg(long, env = "FORGEWAY_LLM_PROVIDER")]
    pub llm_provider: Option<String>,

    /// LLM model identifier (defaults to `gpt-4o`).
    #[arg(long, env = "FORGEWAY_LLM_MODEL")]
    pub llm_model: Option<String>,

    /// BYOK API key for the LLM endpoint.
    #[arg(long, env = "FORGEWAY_LLM_API_KEY")]
    pub llm_api_key: Option<String>,

    /// Maximum tool-calling turns for the sandboxed benchmark synthesis agent (`1..=12`).
    #[arg(long, default_value_t = 6)]
    pub max_agent_turns: usize,

    /// Optional output file path for writing the serialized `AutoMeasureResponse` JSON.
    #[arg(long)]
    pub out: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct ProfileCompareArgs {
    /// Application or service name (defaults to `project.name` in `forgeway.toml`).
    #[arg(long)]
    pub app: Option<String>,

    /// Feature or PR name being evaluated (e.g. `promo-checkout-v2`).
    #[arg(long, default_value = "candidate")]
    pub feature: String,

    /// Baseline git ref / tag / commit label.
    #[arg(long, default_value = "main")]
    pub baseline_ref: String,

    /// Candidate git ref / branch / commit label.
    #[arg(long, default_value = "HEAD")]
    pub candidate_ref: String,

    /// Live HTTP base URL for the baseline service instance (e.g. `http://127.0.0.1:4101`).
    #[arg(long)]
    pub baseline_url: Option<String>,

    /// Live HTTP base URL for the candidate service instance (e.g. `http://127.0.0.1:4102`).
    #[arg(long)]
    pub candidate_url: Option<String>,

    /// HTTP endpoint specification `METHOD:PATH` (repeatable, e.g. `--endpoint GET:/health`).
    #[arg(long = "endpoint")]
    pub endpoints: Vec<String>,

    /// Optional `ReplayCorpus` JSON file supplying HTTP endpoints to benchmark.
    #[arg(long)]
    pub corpus: Option<PathBuf>,

    /// Number of unmeasured JIT/connection-pool warmup rounds executed prior to timed rounds.
    #[arg(long, default_value_t = 0)]
    pub warmup_rounds: usize,

    /// Number of benchmark rounds per endpoint.
    #[arg(long, default_value_t = 5)]
    pub rounds: usize,

    /// Maximum concurrent in-flight HTTP benchmark requests.
    #[arg(long, default_value_t = 4)]
    pub concurrency: usize,

    /// Shell command executed to measure baseline build speed & peak RSS.
    #[arg(long)]
    pub baseline_build_cmd: Option<String>,

    /// Shell command executed to measure candidate build speed & peak RSS.
    #[arg(long)]
    pub candidate_build_cmd: Option<String>,

    /// Explicit baseline build duration in milliseconds (when build ran externally).
    #[arg(long)]
    pub baseline_build_ms: Option<u64>,

    /// Explicit candidate build duration in milliseconds (when build ran externally).
    #[arg(long)]
    pub candidate_build_ms: Option<u64>,

    /// Explicit baseline build/compiler peak RSS in MB (distinct from service runtime `--baseline-rss-mb`).
    #[arg(long)]
    pub baseline_build_rss_mb: Option<f64>,

    /// Explicit candidate build/compiler peak RSS in MB (distinct from service runtime `--candidate-rss-mb`).
    #[arg(long)]
    pub candidate_build_rss_mb: Option<f64>,

    /// Optional baseline build artifact file path whose real byte size is recorded on `baseline_build`.
    #[arg(long)]
    pub baseline_artifact: Option<PathBuf>,

    /// Optional candidate build artifact file path whose real byte size is recorded on `candidate_build`.
    #[arg(long)]
    pub candidate_artifact: Option<PathBuf>,

    /// Descriptive label recorded on external build timing reports (defaults to `"recorded build timing"`).
    #[arg(long)]
    pub build_label: Option<String>,

    /// Explicit baseline service peak RSS in MB.
    #[arg(long)]
    pub baseline_rss_mb: Option<f64>,

    /// Explicit candidate service peak RSS in MB.
    #[arg(long)]
    pub candidate_rss_mb: Option<f64>,

    /// Live OS PID of the baseline server process for automatic RSS and CPU-time sampling.
    #[arg(long)]
    pub baseline_pid: Option<u32>,

    /// Live OS PID of the candidate server process for automatic RSS and CPU-time sampling.
    #[arg(long)]
    pub candidate_pid: Option<u32>,

    /// Measured Copy-on-Write fork creation latency in milliseconds.
    #[arg(long)]
    pub fork_ms: Option<u64>,

    /// CI verification step report formatted as `NAME:STATUS:MS` (repeatable).
    #[arg(long = "ci-step")]
    pub ci_steps: Vec<String>,

    /// Target resource envelope emulated during benchmarking (`aws-fargate-nano`, `serverless-fn-512`, `aws-t4g-nano`, `aws-t4g-micro`, `aws-t4g-small`, or `<vcpus>:<ram_mb>`).
    #[arg(long)]
    pub emulate_target: Option<String>,

    /// Enforcement mechanism used for target emulation (`linux-cgroup-v2`, `lima-vm-cgroup-v2`, `process-heap-and-thread-cap`, `host-unconstrained`).
    #[arg(long)]
    pub emulation_mode: Option<String>,

    /// Optional output file path for writing the serialized `FeatureComparisonProfile` JSON.
    #[arg(long)]
    pub out: Option<PathBuf>,
}

pub async fn run_profile_command(
    engine: &ForgewayEngine,
    action: ProfileCommands,
    json_mode: bool,
) -> Result<ExitCode> {
    match action {
        ProfileCommands::Hardware => {
            let hw = detect_host_hardware_profile();
            if json_mode {
                println!("{}", serde_json::to_string_pretty(&hw)?);
            } else {
                print_hardware_table(&hw);
            }
            Ok(ExitCode::SUCCESS)
        }
        ProfileCommands::List { limit } => {
            let profiles = engine.telemetry_store().list_feature_profiles(limit)?;
            if json_mode {
                println!("{}", serde_json::to_string_pretty(&profiles)?);
            } else if profiles.is_empty() {
                println!("No feature comparison profiles recorded yet.");
            } else {
                println!(
                    "{:<20} {:<18} {:<18} {:<18} {:>9} {:>11} {:<18}",
                    "PROFILE ID", "APP", "FEATURE", "VERDICT", "P99 d%", "RSS dMB", "RECEIPT"
                );
                for p in &profiles {
                    println!(
                        "{:<20} {:<18} {:<18} {:<18} {:>+8.1}% {:>+10.1} {:<18}",
                        p.profile_id,
                        truncate(&p.app_name, 17),
                        truncate(&p.feature_name, 17),
                        p.delta.verdict,
                        p.delta.p99_delta_pct,
                        p.delta.peak_rss_delta_mb,
                        p.receipt_id.as_deref().unwrap_or("-"),
                    );
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        ProfileCommands::Aggregate { limit, app, out } => {
            let mut profiles = engine.telemetry_store().list_feature_profiles(limit)?;
            if let Some(ref filter_app) = app {
                let want = filter_app.trim();
                profiles.retain(|p| p.app_name.eq_ignore_ascii_case(want));
            }
            let Some(agg) = compute_feature_portfolio_aggregate(&profiles) else {
                if json_mode {
                    println!("null");
                } else {
                    println!("No feature comparison profiles available to aggregate.");
                }
                return Ok(ExitCode::SUCCESS);
            };
            if let Some(ref out_path) = out {
                if let Some(parent) = out_path.parent() {
                    if !parent.as_os_str().is_empty() {
                        fs::create_dir_all(parent)?;
                    }
                }
                fs::write(out_path, serde_json::to_string_pretty(&agg)?)?;
            }
            if json_mode {
                println!("{}", serde_json::to_string_pretty(&agg)?);
            } else {
                println!(
                    "Forgeway Portfolio Aggregate — {} ({} features, {}/{} receipts verified, precision_verified={} [{}/{} invariants])",
                    agg.app_name,
                    agg.total_features,
                    agg.verified_receipts_count,
                    agg.total_features,
                    agg.precision_verified,
                    agg.invariants_checked,
                    agg.invariants_checked,
                );
                println!(
                    "  Verdicts  : ship_ready={} ({:.2}%), review_perf={} ({:.2}%), blocked_regression={} ({:.2}%)",
                    agg.ship_ready_count,
                    agg.ship_ready_pct,
                    agg.review_perf_count,
                    agg.review_perf_pct,
                    agg.blocked_regression_count,
                    agg.blocked_regression_pct,
                );
                println!(
                    "  Traffic   : {} total requests measured, {} errors ({:.2}%)",
                    agg.total_requests_measured,
                    agg.total_errors_observed,
                    agg.aggregate_error_rate_pct,
                );
                println!(
                    "  p99 Delta : mean {:+.3}ms, p50 {:+.3}ms, p95 {:+.3}ms, min {:+.3}ms, max {:+.3}ms (sd {:.3}ms)",
                    agg.p99_delta_ms.mean,
                    agg.p99_delta_ms.p50,
                    agg.p99_delta_ms.p95,
                    agg.p99_delta_ms.min,
                    agg.p99_delta_ms.max,
                    agg.p99_delta_ms.std_dev,
                );
            }
            Ok(ExitCode::SUCCESS)
        }
        ProfileCommands::ProbeAwsEdge {
            url,
            endpoints,
            rounds,
            concurrency,
        } => {
            let live_url = url
                .or_else(|| engine.config().aws.live_url.clone())
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "missing --url and no [aws].live_url configured in forgeway.toml"
                    )
                })?;
            let mut targets = Vec::new();
            for raw in &endpoints {
                targets.push(parse_endpoint_arg(raw)?);
            }
            if targets.is_empty() {
                targets.push(HttpBenchmarkTarget::get("/api/health?deep=1"));
                targets.push(HttpBenchmarkTarget::get("/api/geography"));
                targets.push(HttpBenchmarkTarget::get("/"));
            }
            let measured = measure_http_workload_with_warmup(
                "aws-live-edge",
                &live_url,
                &targets,
                0,
                rounds,
                concurrency,
            )
            .await
            .with_context(|| format!("failed probing live AWS edge URL `{live_url}`"))?;
            if let Some(ref edge) = measured.workload.aws_edge_metrics {
                let path = engine
                    .root_dir()
                    .join(".forgeway")
                    .join("aws-edge-live.json");
                save_live_aws_edge_file(&path, edge)?;
            }
            if json_mode {
                println!("{}", serde_json::to_string_pretty(&measured.workload)?);
            } else {
                println!(
                    "Live AWS Edge Probe ({live_url}): {} requests, p50={:.2}ms p95={:.2}ms p99={:.2}ms err={:.2}%",
                    measured.workload.total_requests,
                    measured.workload.p50_ms,
                    measured.workload.p95_ms,
                    measured.workload.p99_ms,
                    measured.workload.error_rate * 100.0,
                );
            }
            Ok(ExitCode::SUCCESS)
        }
        ProfileCommands::Auto(args) => run_auto(engine, *args, json_mode).await,
        ProfileCommands::Compare(args) => run_compare(engine, *args, json_mode).await,
        ProfileCommands::ExportTests {
            profile_id,
            target_dir,
        } => {
            let resp = engine.export_profile_tests(&ExportProfileTestsRequest {
                profile_id,
                target_dir,
            })?;
            if json_mode {
                println!("{}", serde_json::to_string_pretty(&resp)?);
            } else {
                let mut items = resp.exported_files.clone();
                if let Some(ref corpus) = resp.exported_corpus_path {
                    items.push(corpus.clone());
                }
                println!(
                    "Exported {} artifact(s) for profile `{}` to `{}`{}",
                    items.len(),
                    resp.profile_id,
                    resp.target_dir,
                    if items.is_empty() {
                        String::new()
                    } else {
                        format!(": {}", items.join(", "))
                    }
                );
            }
            Ok(ExitCode::SUCCESS)
        }
        ProfileCommands::SandboxRun(args) => run_sandbox(engine, args, json_mode),
    }
}

async fn run_auto(
    engine: &ForgewayEngine,
    args: ProfileAutoArgs,
    json_mode: bool,
) -> Result<ExitCode> {
    let req = AutoMeasureRequest {
        app_name: args.app,
        feature_name: args.feature,
        baseline_ref: args.baseline_ref,
        candidate_ref: args.candidate_ref,
        rounds: Some(args.rounds),
        warmup_rounds: Some(args.warmup_rounds),
        concurrency: Some(args.concurrency),
        emulate_target: args.emulate_target,
        export_tests_dir: args.export_tests,
        build_cmd: args.build_cmd,
        start_cmd: args.start_cmd,
        health_path: args.health_path,
        extra_endpoints: args.endpoints,
        llm_endpoint: args.llm_endpoint,
        llm_provider: args.llm_provider,
        llm_model: args.llm_model,
        llm_api_key: args.llm_api_key,
        max_agent_turns: Some(args.max_agent_turns),
    };

    let resp: AutoMeasureResponse = engine
        .auto_measure(&req)
        .await
        .context("failed executing automatic diff-exploring A/B measurement")?;

    if let Some(ref out_path) = args.out {
        if let Some(parent) = out_path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        fs::write(out_path, serde_json::to_string_pretty(&resp)?)?;
    }

    if json_mode {
        println!("{}", serde_json::to_string_pretty(&resp)?);
    } else {
        print_auto_discovery_summary(&resp);
        let empty = BTreeMap::new();
        print_comparison_summary(&resp.profile, &empty, &empty);
    }

    Ok(ExitCode::SUCCESS)
}

fn print_auto_discovery_summary(resp: &AutoMeasureResponse) {
    let d = &resp.discovery;
    println!(
        "Forgeway Auto-Measure Discovery [{}] ({} -> {})",
        d.mode, d.baseline_ref, d.candidate_ref
    );
    println!(
        "  Changed Files     : {} ({})",
        d.changed_files.len(),
        if d.changed_files.is_empty() {
            "clean / workspace snapshot".to_string()
        } else {
            d.changed_files
                .iter()
                .take(5)
                .map(|f| format!("{} (+{}/-{})", f.path, f.added_lines, f.deleted_lines))
                .collect::<Vec<_>>()
                .join(", ")
        }
    );
    println!(
        "  HTTP Routes       : {} discovered ({} diff-touched)",
        d.discovered_routes.len(),
        d.discovered_routes
            .iter()
            .filter(|r| r.touched_by_diff)
            .count()
    );
    println!(
        "  Test/Bench Targets: {} measured",
        d.measured_test_targets.len()
    );
    if d.agent.invoked {
        println!(
            "  AI Tests          : {} ({}) — {} turn(s), +{} route(s), +{} test(s)",
            d.agent.model.as_deref().unwrap_or("llm"),
            d.agent.provider.as_deref().unwrap_or("byok"),
            d.agent.turns_used,
            d.agent.synthesized_endpoints,
            d.agent.synthesized_tests,
        );
        for t in d
            .measured_test_targets
            .iter()
            .filter(|t| t.origin == "agent_generated")
        {
            let status = if t.passed { "PASS" } else { "FAIL" };
            println!("    - [{}] {} ({})", status, t.name, t.source_file);
            if let Some(why) = t.rationale.as_deref() {
                println!("      Why     : {why}");
            }
            if let Some(measures) = t.measures.as_deref() {
                println!("      Measured: {measures}");
            }
            if !t.passed {
                if let Some(err) = t.failure_output.as_deref() {
                    let first = err.lines().next().unwrap_or(err).trim();
                    println!("      Failure : {first}");
                }
            }
        }
    }
    if !resp.profile.delta.failure_reasons.is_empty() {
        println!("  Why PR Failed:");
        for reason in &resp.profile.delta.failure_reasons {
            println!("    - {reason}");
        }
    }
    if let Some(ref corpus) = d.generated_corpus_path {
        println!("  Generated Corpus  : {corpus}");
    }
    println!();
}

fn run_sandbox(engine: &ForgewayEngine, args: SandboxRunArgs, json_mode: bool) -> Result<ExitCode> {
    let plan = build_constrained_command(&args.target, &args.command, args.lima_vm.as_deref())?;

    if args.dry_run {
        if json_mode {
            println!("{}", serde_json::to_string_pretty(&plan)?);
        } else {
            println!(
                "Target Sandbox Plan: {} ({:.2} vCPU / {} MiB, mode={}, enforced={})",
                plan.preset_name,
                plan.target_vcpus,
                plan.target_ram_mb,
                plan.enforcement_mode,
                plan.enforced
            );
            println!("  Command : {} {}", plan.program, plan.args.join(" "));
            for (k, v) in &plan.env {
                println!("  Env     : {k}={v}");
            }
        }
        return Ok(ExitCode::SUCCESS);
    }

    let mut full_argv = Vec::with_capacity(1 + plan.args.len());
    full_argv.push(plan.program.clone());
    full_argv.extend(plan.args.iter().cloned());

    if json_mode {
        let timing =
            measure_command_profile("sandbox-run", &full_argv, engine.root_dir(), &plan.env)?;
        let emulated_target = build_emulated_target_spec(
            &args.target,
            Some(&plan.enforcement_mode),
            timing.peak_rss_mb,
        )?;
        let payload = serde_json::json!({
            "plan": plan,
            "emulated_target": emulated_target,
            "timing": timing,
        });
        println!("{}", serde_json::to_string_pretty(&payload)?);
        return Ok(if timing.succeeded {
            ExitCode::SUCCESS
        } else {
            ExitCode::from(timing.exit_code.clamp(1, 255) as u8)
        });
    }

    eprintln!(
        "[forgeway sandbox-run] target={} ({:.2} vCPU / {} MiB) mode={} enforced={}",
        plan.preset_name,
        plan.target_vcpus,
        plan.target_ram_mb,
        plan.enforcement_mode,
        plan.enforced
    );
    let mut cmd = Command::new(&plan.program);
    cmd.args(&plan.args).current_dir(engine.root_dir());
    for (k, v) in &plan.env {
        cmd.env(k, v);
    }
    let status = cmd
        .status()
        .with_context(|| format!("failed spawning sandbox command `{}`", plan.program))?;
    Ok(if status.success() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(status.code().unwrap_or(1).clamp(1, 255) as u8)
    })
}

async fn run_compare(
    engine: &ForgewayEngine,
    args: ProfileCompareArgs,
    json_mode: bool,
) -> Result<ExitCode> {
    if let Some(ref target_spec) = args.emulate_target {
        parse_emulated_target_preset(target_spec)?;
    }

    let hw = detect_host_hardware_profile();
    let app_name = args
        .app
        .unwrap_or_else(|| engine.config().project.name.clone());

    let baseline_build = resolve_build_report(
        "baseline",
        args.baseline_build_cmd.as_deref(),
        args.baseline_build_ms,
        args.baseline_build_rss_mb,
        args.baseline_artifact.as_deref(),
        args.build_label.as_deref(),
        engine.root_dir(),
    )?;
    let candidate_build = resolve_build_report(
        "candidate",
        args.candidate_build_cmd.as_deref(),
        args.candidate_build_ms,
        args.candidate_build_rss_mb,
        args.candidate_artifact.as_deref(),
        args.build_label.as_deref(),
        engine.root_dir(),
    )?;

    let mut targets = Vec::new();
    for raw_ep in &args.endpoints {
        targets.push(parse_endpoint_arg(raw_ep)?);
    }
    if let Some(ref corpus_path) = args.corpus {
        let corpus = load_corpus(corpus_path)
            .with_context(|| format!("failed to load replay corpus {}", corpus_path.display()))?;
        for ex in &corpus.exchanges {
            let method = ex
                .inbound_request
                .method
                .clone()
                .unwrap_or_else(|| "GET".to_string());
            let path = ex
                .inbound_request
                .path
                .clone()
                .unwrap_or_else(|| "/".to_string());
            let mut t = HttpBenchmarkTarget::new(method, path);
            t.headers = ex.inbound_request.headers.clone();
            if !ex.inbound_request.body_utf8.is_empty() {
                t.body_utf8 = Some(ex.inbound_request.body_utf8.clone());
            }
            targets.push(t);
        }
    }
    if targets.is_empty() && (args.baseline_url.is_some() || args.candidate_url.is_some()) {
        targets.push(HttpBenchmarkTarget::get("/"));
    }

    let (mut baseline_wl, baseline_samples) = if let Some(ref url) = args.baseline_url {
        let m = measure_http_workload_with_warmup_and_pid(
            "baseline",
            url,
            &targets,
            args.warmup_rounds,
            args.rounds,
            args.concurrency,
            args.baseline_pid,
        )
        .await
        .with_context(|| format!("failed benchmarking baseline URL `{url}`"))?;
        (m.workload, m.samples)
    } else {
        let mut wl = empty_workload("baseline", "");
        if let Some(pid) = args.baseline_pid {
            if let Some(rss_mb) = sample_process_rss_mb(pid) {
                wl.peak_rss_mb = rss_mb;
            }
        }
        (wl, BTreeMap::new())
    };

    let (mut candidate_wl, candidate_samples) = if let Some(ref url) = args.candidate_url {
        let m = measure_http_workload_with_warmup_and_pid(
            "candidate",
            url,
            &targets,
            args.warmup_rounds,
            args.rounds,
            args.concurrency,
            args.candidate_pid,
        )
        .await
        .with_context(|| format!("failed benchmarking candidate URL `{url}`"))?;
        (m.workload, m.samples)
    } else {
        let mut wl = empty_workload("candidate", "");
        if let Some(pid) = args.candidate_pid {
            if let Some(rss_mb) = sample_process_rss_mb(pid) {
                wl.peak_rss_mb = rss_mb;
            }
        }
        (wl, BTreeMap::new())
    };

    apply_rss_override(&mut baseline_wl, args.baseline_rss_mb);
    apply_rss_override(&mut candidate_wl, args.candidate_rss_mb);

    annotate_ab_endpoint_diffs(
        &mut baseline_wl,
        &mut candidate_wl,
        &baseline_samples,
        &candidate_samples,
    );

    let mut ci_steps = Vec::new();
    for raw_step in &args.ci_steps {
        ci_steps.push(parse_ci_step_arg(raw_step)?);
    }

    // Assemble profile first to obtain computed verdict & delta, then sign Ed25519 DSSE receipt.
    let mut profile = build_feature_comparison_profile(
        app_name.clone(),
        args.feature.clone(),
        args.baseline_ref.clone(),
        args.candidate_ref.clone(),
        args.fork_ms,
        hw,
        baseline_build,
        candidate_build,
        baseline_wl,
        candidate_wl,
        ci_steps,
        None,
        false,
    );

    if let Some(ref target_spec) = args.emulate_target {
        let emulated = build_emulated_target_spec(
            target_spec,
            args.emulation_mode.as_deref(),
            profile.candidate_workload.peak_rss_mb,
        )?;
        profile.emulated_target = Some(emulated);
    }

    let (risk, checks_passed) = match profile.delta.verdict.as_str() {
        "blocked_regression" => (RiskLevel::High, false),
        "review_perf" => (RiskLevel::Medium, true),
        _ => (RiskLevel::Low, true),
    };

    let proof_bundle = ProofBundleInput {
        repo: app_name,
        pr_number: None,
        base_commit: args.baseline_ref,
        candidate_commit: args.candidate_ref,
        change_category: Some("feature-profile".to_string()),
        environment: Some("profile".to_string()),
        triggering_actor: "forgeway-profiler".to_string(),
        approving_actor: None,
        tri_fork: None,
        browser: None,
        iac: None,
        sql_lint: None,
        external_signals: vec![ExternalCheckSignal {
            source: "hardware-profiler".to_string(),
            passed: checks_passed,
            raised_risk: Some(risk),
            summary: profile.delta.summary.clone(),
        }],
    };
    let decision = evaluate_gate_with_primary_proof(
        engine.config(),
        &proof_bundle,
        checks_passed,
        risk,
        vec![profile.delta.summary.clone()],
    );

    let receipt = sign_receipt(engine.signer(), &proof_bundle, decision)?;
    let verified = verify_receipt(&receipt, &engine.public_key_hex())?;
    engine.store().save_receipt(&receipt)?;
    profile.receipt_id = Some(receipt.receipt_id.clone());
    profile.receipt_verified = verified;

    engine.telemetry_store().save_feature_profile(&profile)?;

    // Feed live OTLP spans + Prometheus RED/AWS metrics into TelemetryStore and evaluate
    // SLO alarm rules so PromQL, Perses dashboards, and Alarms immediately reflect the run.
    let telemetry_service = profile.app_name.clone();
    if profile.baseline_workload.total_requests > 0 {
        let _ = ingest_workload_telemetry(
            engine.telemetry_store(),
            &telemetry_service,
            &profile.baseline_workload,
        );
    }
    if profile.candidate_workload.total_requests > 0 {
        let _ = ingest_workload_telemetry(
            engine.telemetry_store(),
            &telemetry_service,
            &profile.candidate_workload,
        );
    }
    if profile.baseline_workload.total_requests > 0 || profile.candidate_workload.total_requests > 0
    {
        let obs = generate_service_observability(
            engine.config(),
            std::slice::from_ref(&telemetry_service),
            0.99,
            250.0,
        );
        let _ = engine
            .alarm_engine()
            .evaluate_service_rules(engine.telemetry_store(), &obs.alert_rules);
    }

    if let Some(ref out_path) = args.out {
        if let Some(parent) = out_path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        fs::write(out_path, serde_json::to_string_pretty(&profile)?)?;
    }

    if json_mode {
        println!("{}", serde_json::to_string_pretty(&profile)?);
    } else {
        print_comparison_summary(&profile, &baseline_samples, &candidate_samples);
    }

    Ok(ExitCode::SUCCESS)
}

fn measure_artifact_size_bytes(
    artifact_path: Option<&std::path::Path>,
    working_dir: &std::path::Path,
) -> Option<u64> {
    let raw = artifact_path?;
    let resolved = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        let under_root = working_dir.join(raw);
        if under_root.exists() {
            under_root
        } else {
            raw.to_path_buf()
        }
    };
    fs::metadata(&resolved)
        .or_else(|_| fs::metadata(raw))
        .ok()
        .map(|m| m.len())
}

fn resolve_build_report(
    label: &str,
    cmd_str: Option<&str>,
    explicit_ms: Option<u64>,
    explicit_build_rss_mb: Option<f64>,
    artifact_path: Option<&std::path::Path>,
    build_label: Option<&str>,
    working_dir: &std::path::Path,
) -> Result<Option<BuildTimingReport>> {
    if let Some(cmd) = cmd_str {
        let trimmed = cmd.trim();
        if trimmed.is_empty() {
            bail!("--{label}-build-cmd must not be empty");
        }
        #[cfg(unix)]
        let argv = vec!["sh".to_string(), "-c".to_string(), trimmed.to_string()];
        #[cfg(not(unix))]
        let argv = vec!["cmd".to_string(), "/C".to_string(), trimmed.to_string()];

        let mut report = measure_command_profile(label, &argv, working_dir, &BTreeMap::new())?;
        if let Some(ms) = explicit_ms {
            report.duration_ms = ms;
        }
        if let Some(rss) = explicit_build_rss_mb.filter(|v| v.is_finite() && *v >= 0.0) {
            report.peak_rss_mb = rss;
        }
        if let Some(bytes) = measure_artifact_size_bytes(artifact_path, working_dir) {
            report.artifact_size_bytes = Some(bytes);
        }
        Ok(Some(report))
    } else {
        let artifact_size_bytes = measure_artifact_size_bytes(artifact_path, working_dir);
        let clean_build_rss = explicit_build_rss_mb.filter(|v| v.is_finite() && *v >= 0.0);
        if explicit_ms.is_some() || clean_build_rss.is_some() || artifact_size_bytes.is_some() {
            let cmd_label = build_label
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("recorded build timing")
                .to_string();
            Ok(Some(BuildTimingReport {
                label: label.to_string(),
                command: cmd_label,
                duration_ms: explicit_ms.unwrap_or(0),
                peak_rss_mb: clean_build_rss.unwrap_or(0.0),
                cpu_user_ms: 0,
                cpu_sys_ms: 0,
                exit_code: 0,
                succeeded: true,
                artifact_size_bytes,
            }))
        } else {
            Ok(None)
        }
    }
}

fn apply_rss_override(wl: &mut WorkloadProfile, explicit_rss: Option<f64>) {
    if let Some(rss) = explicit_rss.filter(|v| v.is_finite() && *v >= 0.0) {
        wl.peak_rss_mb = (rss * 100.0).round() / 100.0;
    }
}

fn empty_workload(label: &str, origin: &str) -> WorkloadProfile {
    WorkloadProfile {
        label: label.to_string(),
        origin: origin.to_string(),
        total_requests: 0,
        total_errors: 0,
        error_rate: 0.0,
        p50_ms: 0.0,
        p95_ms: 0.0,
        p99_ms: 0.0,
        max_ms: 0.0,
        throughput_rps: 0.0,
        peak_rss_mb: 0.0,
        estimated_cpu_cores_used: 0.0,
        sql_queries_total: 0,
        endpoints: Vec::new(),
        aws_edge_metrics: None,
        cpu_profile: None,
    }
}

pub fn parse_endpoint_arg(raw: &str) -> Result<HttpBenchmarkTarget> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("--endpoint must not be empty");
    }
    if let Some((method, path)) = trimmed.split_once(':') {
        let m = method.trim();
        let p = path.trim();
        if m.is_empty() || p.is_empty() {
            bail!("invalid --endpoint `{raw}`: expected METHOD:PATH (e.g. GET:/health)");
        }
        Ok(HttpBenchmarkTarget::new(m, p))
    } else if trimmed.starts_with('/') {
        Ok(HttpBenchmarkTarget::get(trimmed))
    } else {
        bail!("invalid --endpoint `{raw}`: expected METHOD:PATH (e.g. GET:/health) or /path")
    }
}

pub fn parse_ci_step_arg(raw: &str) -> Result<CiStepReport> {
    let parts: Vec<&str> = raw.splitn(4, ':').collect();
    if parts.len() < 3 {
        bail!("invalid --ci-step `{raw}`: expected NAME:STATUS:MS[:DETAIL]");
    }
    let name = parts[0].trim();
    let status = parts[1].trim().to_ascii_lowercase();
    let duration_ms: u64 = parts[2]
        .trim()
        .parse()
        .with_context(|| format!("invalid duration_ms in --ci-step `{raw}`"))?;
    if name.is_empty() {
        bail!("--ci-step name must not be empty");
    }
    if !matches!(status.as_str(), "passed" | "failed" | "skipped") {
        bail!("invalid --ci-step status `{status}` (expected passed, failed, or skipped)");
    }
    let detail = parts
        .get(3)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    Ok(CiStepReport {
        name: name.to_string(),
        status,
        duration_ms,
        detail,
    })
}

fn print_hardware_table(hw: &HostHardwareProfile) {
    println!("Forgeway Host Hardware Profile");
    println!("  Hostname          : {}", hw.hostname);
    println!("  OS / Arch         : {} / {}", hw.os, hw.arch);
    println!("  CPU Model         : {}", hw.cpu_model);
    println!(
        "  Cores             : {} physical / {} logical",
        hw.physical_cores, hw.logical_cores
    );
    println!(
        "  RAM               : {:.2} GiB total ({:.2} GiB available)",
        hw.total_ram_gib, hw.available_ram_gib
    );
    println!(
        "  Disk              : {:.2} GiB total ({:.2} GiB free)",
        hw.disk_total_gib, hw.disk_free_gib
    );
    println!(
        "  Load Average      : {:.2} (1m), {:.2} (5m), {:.2} (15m)",
        hw.load_avg_1m, hw.load_avg_5m, hw.load_avg_15m
    );
    println!(
        "  Compute Index     : {:.3}x (vs AWS m7g.xlarge 4-vCPU baseline = 1.000x)",
        hw.compute_power_index
    );
    println!("  Machine Tier      : {}", hw.machine_tier);
}

fn print_comparison_summary(
    profile: &fw_protocol::FeatureComparisonProfile,
    _base_samples: &BTreeMap<(String, String), EndpointResponseSample>,
    _cand_samples: &BTreeMap<(String, String), EndpointResponseSample>,
) {
    println!(
        "Feature Profile `{}` ({} — {} vs {})",
        profile.profile_id, profile.app_name, profile.baseline_ref, profile.candidate_ref
    );
    println!(
        "  Feature           : {} | Verdict: {}",
        profile.feature_name, profile.delta.verdict
    );
    println!(
        "  Host              : {} ({}c/{}t, {:.1} GiB, index {:.2}x, {})",
        profile.hardware.cpu_model,
        profile.hardware.physical_cores,
        profile.hardware.logical_cores,
        profile.hardware.total_ram_gib,
        profile.hardware.compute_power_index,
        profile.hardware.machine_tier,
    );
    if let Some(ref em) = profile.emulated_target {
        println!(
            "  Emulated Target   : {} ({:.2} vCPU / {} MiB, mode={}, enforced={}, mem {:.1}%, {})",
            em.preset_name,
            em.target_vcpus,
            em.target_ram_mb,
            em.enforcement_mode,
            em.enforced,
            em.memory_utilization_pct,
            if em.oom_safe { "OOM Safe" } else { "Near OOM" },
        );
    }
    println!(
        "  Workload Delta    : p50 {:+.2}ms | p95 {:+.2}ms | p99 {:+.2}ms ({:+.1}%) | RPS {:+.1}% | RSS {:+.1}MB",
        profile.delta.p50_delta_ms,
        profile.delta.p95_delta_ms,
        profile.delta.p99_delta_ms,
        profile.delta.p99_delta_pct,
        profile.delta.rps_delta_pct,
        profile.delta.peak_rss_delta_mb,
    );
    println!(
        "  DSSE Receipt      : {} (verified={})",
        profile.receipt_id.as_deref().unwrap_or("-"),
        profile.receipt_verified
    );
    println!();
    println!(
        "  {:<15} {:>8} {:<17} {:>14} {:<14} {:<14} {:>10} {:>10}",
        "TIER", "RPM", "COMPUTE", "CAPACITY", "DATABASE", "CI RUNNER", "PROJ P99", "HEADROOM"
    );
    for rec in &profile.recommendations {
        println!(
            "  {:<15} {:>8} {:<17} {:>14} {:<14} {:<14} {:>8.1}ms {:>9.0}%",
            rec.tier_name,
            rec.target_rpm,
            format!("{}x {}", rec.replicas, rec.compute_instance),
            format!(
                "{}vCPU/{:.1}GiB",
                rec.compute_vcpus * rec.replicas,
                rec.compute_ram_gib * (rec.replicas as f64)
            ),
            rec.database_instance,
            rec.ci_runner_class,
            rec.projected_p99_ms,
            rec.headroom_pct,
        );
    }
}

fn truncate(s: &str, max_len: usize) -> String {
    if s.chars().count() <= max_len {
        s.to_string()
    } else {
        s.chars().take(max_len).collect()
    }
}
