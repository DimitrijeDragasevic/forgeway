//! Automatic Diff-Exploring, Sandboxed Benchmark-Agent, and Ephemeral Dual-Fork A/B
//! Performance Measurement Engine (`forgeway profile auto` / `POST /api/v1/profiles/auto-measure`
//! / MCP `profile_auto_measure`).
//!
//! Combines four complementary workload-discovery and profiling layers so pull requests and
//! local working-tree changes are measured with maximum coverage:
//! 1. **Git Diff & Symbol Extractor** — parses tracked diffs and untracked new files between
//!    `baseline_ref` and `candidate_ref`, extracting modified functions, types, routes, and SQL.
//! 2. **Static Multi-Framework Route, Build & TIA Test Scanner** — discovers HTTP endpoints and
//!    request payloads across Rust (`axum`, `actix`, `hyper`), TypeScript/JS (`express`,
//!    `fastify`, `nextjs`, Node `http`), Python (`fastapi`, `flask`, `http.server`), Go
//!    (`net/http`, `gin`, `chi`, `echo`), and `.forgeway/replays/*.json`, alongside transitive
//!    impacted test targets via `fw_rollout::select_impacted_tests`.
//! 3. **Sandboxed Multi-Turn BYOK LLM Benchmark Agent** — when an LLM endpoint is configured,
//!    explores the isolated candidate CoW fork with PII masking and prompt-injection quarantine,
//!    authors targeted HTTP payloads and benchmark test files under `tests/`, and verifies them
//!    inside Forgeway's network-denied OS sandbox (`Seatbelt` / `bubblewrap`).
//! 4. **Ephemeral Dual-Fork A/B Profiler** — materializes isolated `baseline` and `candidate`
//!    CoW forks without touching the user's working tree, profiles build speed & compiler RSS,
//!    auto-boots both HTTP servers on ephemeral loopback ports for live PID-sampled benchmarking,
//!    benchmarks code/test targets A/B, signs an Ed25519 DSSE receipt, and persists the resulting
//!    `ReplayCorpus` and `FeatureComparisonProfile`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use fw_forge_mcp::StateStore;
use fw_fork::{ForkCreateOptions, ForkManager, ShadowMasker};
use fw_gate::{
    evaluate_gate_with_primary_proof, lint_migrations_dir, sign_receipt, verify_receipt,
    ReceiptSigner,
};
use fw_protocol::{
    now_utc_rfc3339, AgentSandboxBackend, AutoMeasureAgentSummary, AutoMeasureDiscoveryReport,
    AutoMeasureRequest, AutoMeasureResponse, BuildTimingReport, CiStepReport,
    DiscoveredChangedFile, DiscoveredHttpRoute, DiscoveredTestOrBenchTarget, EndpointLatencyStats,
    ExportProfileTestsRequest, ExportProfileTestsResponse, ExternalCheckSignal, ForgewayConfig,
    ForkSpec, HttpMessage, ProofBundleInput, RecordedExchange, ReplayCorpus, RiskLevel,
    StorageBackendKind, StorageBackendPreference, WorkloadProfile,
};
use fw_replay::{diff_database_post_state_async, load_corpus, save_corpus};
use fw_rollout::select_impacted_tests;
use fw_telemetry::{
    annotate_ab_endpoint_diffs, build_constrained_command, build_emulated_target_spec,
    build_feature_comparison_profile, compute_latency_percentiles, compute_statistical_comparison,
    detect_host_hardware_profile, enrich_profile_failure_reasons, generate_service_observability,
    ingest_workload_telemetry, measure_paired_abba_http_workloads, parse_emulated_target_preset,
    parse_latest_v8_cpuprofile_in_dir, reconcile_verdict_with_statistical_confidence,
    refresh_statistical_sql_counts, sample_process_rss_mb, AlarmEngine, EndpointResponseSample,
    HttpBenchmarkTarget, PgWireProxyHandle, TelemetryGatewayServer, TelemetryStore,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::executor::{
    measure_command_in_sandbox_blocking, run_command_in_sandbox, spawn_loopback_server_in_sandbox,
};
use crate::gateway::{
    AgentToolSpec, ChatTurnMessage, ChatTurnRequest, ModelGateway, ModelProvider, ModelToolCall,
    ModelTurnDecision,
};
use crate::node_probe::{is_node_runtime_command, prepare_node_probe_for_fork};
use crate::quarantine::{is_instruction_or_policy_path, quarantine_untrusted_data};
use crate::sandbox::{default_host_sandbox_backend, scrub_environment_for_agent};
use crate::tools::AgentToolGuard;
use crate::AgentError;

static AUTO_FORK_SEQ: AtomicU64 = AtomicU64::new(1);

const MAX_SCAN_SOURCE_FILES: usize = 500;
const MAX_SCAN_FILE_BYTES: u64 = 512 * 1024;
const MAX_BENCH_TEST_TARGETS: usize = 8;
const DEFAULT_BENCH_ROUNDS: usize = 5;
const DEFAULT_WARMUP_ROUNDS: usize = 1;
const DEFAULT_CONCURRENCY: usize = 4;
const DEFAULT_MAX_AGENT_TURNS: usize = 6;
const SERVER_READY_TIMEOUT: Duration = Duration::from_secs(15);

/// Runtime dependencies passed into [`run_auto_measure_pipeline`].
pub struct AutoMeasureContext<'a> {
    pub root_dir: &'a Path,
    pub state_dir: &'a Path,
    pub config: &'a ForgewayConfig,
    pub signer: &'a ReceiptSigner,
    pub state_store: &'a StateStore,
    pub telemetry_store: &'a Arc<TelemetryStore>,
    pub alarm_engine: Option<&'a AlarmEngine>,
}

#[derive(Debug, Clone)]
struct ResolvedRefs {
    is_git_repo: bool,
    baseline_ref: String,
    candidate_ref: String,
    feature_name: String,
}

#[derive(Debug, Clone, Default)]
struct DetectedServicePlan {
    build_cmd: Option<String>,
    artifact_rel_path: Option<PathBuf>,
    start_cmd: Option<String>,
    health_path: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct AgentSubmittedHttpRequest {
    method: String,
    path: String,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    #[serde(default)]
    body_utf8: Option<String>,
    #[serde(default)]
    rationale: Option<String>,
    #[serde(default)]
    measures: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct AgentSubmittedTestCommand {
    name: String,
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    source_file: Option<String>,
    command: Vec<String>,
    #[serde(default)]
    rationale: Option<String>,
    #[serde(default)]
    measures: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct AgentSubmittedPlan {
    #[serde(default)]
    http_requests: Vec<AgentSubmittedHttpRequest>,
    #[serde(default)]
    test_commands: Vec<AgentSubmittedTestCommand>,
    #[serde(default)]
    build_cmd: Option<String>,
    #[serde(default)]
    start_cmd: Option<String>,
    #[serde(default)]
    rationale: String,
}

#[derive(Debug, Default)]
struct AgentSynthesisOutcome {
    summary: AutoMeasureAgentSummary,
    extra_routes: Vec<DiscoveredHttpRoute>,
    extra_tests: Vec<DiscoveredTestOrBenchTarget>,
    authored_files: Vec<(String, Vec<u8>)>,
    refined_build_cmd: Option<String>,
    refined_start_cmd: Option<String>,
}

/// RAII process-group supervisor ensuring spawned ephemeral HTTP servers and their
/// per-execution sandbox private temp directories are always terminated, reaped, and cleaned up.
pub struct SpawnedServerGuard {
    child: Child,
    pub port: u16,
    private_tmp: Option<PathBuf>,
    pub cpuprof_dir: Option<PathBuf>,
}

impl SpawnedServerGuard {
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    pub fn stop(&mut self) {
        #[cfg(unix)]
        {
            let pid = self.child.id() as i32;
            if pid > 0 {
                // SAFETY: `kill(-pid, SIGTERM)` targets the child's dedicated process group.
                unsafe {
                    let _ = libc::kill(-pid, libc::SIGTERM);
                }
            }
        }
        // Allow enough time for runtime probes (V8 `.cpuprofile` + final OTLP batch) to flush cleanly.
        let wait_ms = if self.cpuprof_dir.is_some() {
            2200
        } else {
            800
        };
        let deadline = Instant::now() + Duration::from_millis(wait_ms);
        let mut exited = false;
        while Instant::now() < deadline {
            if let Ok(Some(_)) = self.child.try_wait() {
                exited = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        if !exited {
            #[cfg(unix)]
            {
                let pid = self.child.id() as i32;
                if pid > 0 {
                    // SAFETY: Escalate to SIGKILL on the dedicated process group if still alive.
                    unsafe {
                        let _ = libc::kill(-pid, libc::SIGKILL);
                    }
                }
            }
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        if let Some(ptmp) = self.private_tmp.take() {
            let _ = fs::remove_dir_all(ptmp);
        }
    }
}

impl Drop for SpawnedServerGuard {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Executes the complete end-to-end automatic diff-exploring, benchmark-synthesizing,
/// dual-fork A/B performance profiler and persists the signed `FeatureComparisonProfile`.
pub async fn run_auto_measure_pipeline(
    ctx: &AutoMeasureContext<'_>,
    req: &AutoMeasureRequest,
) -> Result<AutoMeasureResponse, AgentError> {
    if !ctx.root_dir.exists() || !ctx.root_dir.is_dir() {
        return Err(AgentError::InvalidWorktree {
            path: ctx.root_dir.display().to_string(),
            reason: "repository root does not exist or is not a directory".to_string(),
        });
    }

    if let Some(target_spec) = req
        .emulate_target
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        parse_emulated_target_preset(target_spec)
            .map_err(|e| AgentError::InvalidSandboxCommand(e.to_string()))?;
    }

    if let Some(export_raw) = req
        .export_tests_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        resolve_export_dir(ctx.root_dir, export_raw)?;
    }

    if let Some(raw_build) = req
        .build_cmd
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        parse_and_validate_auto_command(raw_build, AutoCommandKind::Build, None)?;
    }
    if let Some(raw_start) = req
        .start_cmd
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let preview = raw_start.replace("{port}", "8080");
        parse_and_validate_auto_command(&preview, AutoCommandKind::StartServer, None)?;
    }

    let rounds = req.rounds.unwrap_or(DEFAULT_BENCH_ROUNDS).clamp(1, 100);
    let warmup_rounds = req.warmup_rounds.unwrap_or(DEFAULT_WARMUP_ROUNDS).min(20);
    let concurrency = req.concurrency.unwrap_or(DEFAULT_CONCURRENCY).clamp(1, 64);

    let refs = resolve_measurement_refs(ctx.root_dir, ctx.config, req)?;
    let app_name = req
        .app_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| ctx.config.project.name.clone());

    // 1. Materialize isolated ephemeral CoW forks outside `root_dir` so `git status` and
    // working-tree files are never dirtied.
    let temp_scratch = tempfile::Builder::new()
        .prefix("forgeway-autofork-")
        .tempdir()?;
    let fork_mgr =
        ForkManager::new(temp_scratch.path().join("fork-meta"))?.with_allow_unsealed(true);
    let forks_target_root = temp_scratch.path().join("forks");
    fs::create_dir_all(&forks_target_root)?;

    let seq = AUTO_FORK_SEQ.fetch_add(1, Ordering::Relaxed);
    let base_fork_id = format!("am-base-{}-{seq}", std::process::id());
    let cand_fork_id = format!("am-cand-{}-{seq}", std::process::id());

    let fork_started = Instant::now();
    let base_handle = fork_mgr.create_fork_with_options(
        &ForkSpec {
            fork_id: base_fork_id,
            source_dir: ctx.root_dir.to_string_lossy().into_owned(),
            target_root: forks_target_root.to_string_lossy().into_owned(),
            backend: StorageBackendPreference::Auto,
            mask_pii: false,
            mask_salt: String::new(),
            virtual_time_offset_sec: 0,
            db_port: None,
            egress_stub_endpoint: None,
        },
        ForkCreateOptions {
            allow_unsealed: true,
            allow_copy_fallback: true,
        },
    )?;
    let cand_handle = fork_mgr.create_fork_with_options(
        &ForkSpec {
            fork_id: cand_fork_id,
            source_dir: ctx.root_dir.to_string_lossy().into_owned(),
            target_root: forks_target_root.to_string_lossy().into_owned(),
            backend: StorageBackendPreference::Auto,
            mask_pii: false,
            mask_salt: String::new(),
            virtual_time_offset_sec: 0,
            db_port: None,
            egress_stub_endpoint: None,
        },
        ForkCreateOptions {
            allow_unsealed: true,
            allow_copy_fallback: true,
        },
    )?;
    let fork_latency_ms = Some((fork_started.elapsed().as_millis() as u64).max(1));

    let base_dir = PathBuf::from(&base_handle.fork_dir);
    let cand_dir = PathBuf::from(&cand_handle.fork_dir);

    // Ensure non-CoW filesystems (e.g. tmpfs hardlink fallback) decouple source files before
    // git checkouts or builds execute inside the forks.
    if base_handle.backend_used == StorageBackendKind::HardlinkCopy {
        decouple_hardlinks_in_worktree(&base_dir)?;
    }
    if cand_handle.backend_used == StorageBackendKind::HardlinkCopy {
        decouple_hardlinks_in_worktree(&cand_dir)?;
    }

    if refs.is_git_repo {
        materialize_git_ref_in_fork(&base_dir, &refs.baseline_ref)?;
        materialize_git_ref_in_fork(&cand_dir, &refs.candidate_ref)?;
    }

    // 2. Deterministic Diff, Route, Build/Start & TIA Test Discovery across the materialized forks.
    let mut coverage_notes = Vec::new();
    let (changed_files, raw_diff_text) =
        compute_changed_files_and_diff(ctx.root_dir, &base_dir, &cand_dir, &refs);
    coverage_notes.push(format!(
        "Analyzed {} changed file(s) across {} -> {}.",
        changed_files.len(),
        refs.baseline_ref,
        refs.candidate_ref
    ));

    let mut discovered_routes =
        discover_workspace_http_routes(&cand_dir, ctx.state_dir, &changed_files, req);
    let mut service_plan = detect_service_build_and_start(&cand_dir, ctx.config, req);
    let mut test_targets =
        discover_test_and_bench_targets(&cand_dir, &changed_files, &service_plan);

    // 3. Optional Sandboxed Multi-Turn BYOK LLM Benchmark-Authoring Agent Pass.
    let agent_outcome = run_optional_benchmark_agent(
        ctx.root_dir,
        &cand_dir,
        ctx.config,
        &refs,
        &changed_files,
        &raw_diff_text,
        &discovered_routes,
        &test_targets,
        &service_plan,
        req,
    )
    .await;

    let mut pending_authored_files: Vec<(String, Vec<u8>)> = Vec::new();
    let agent_summary = match agent_outcome {
        Ok(outcome) => {
            if let Some(b_cmd) = outcome.refined_build_cmd {
                if service_plan.build_cmd.is_none() {
                    match parse_and_validate_auto_command(
                        &b_cmd,
                        AutoCommandKind::Build,
                        Some(&cand_dir),
                    ) {
                        Ok(_) => service_plan.build_cmd = Some(b_cmd),
                        Err(err) => coverage_notes.push(format!(
                            "Rejected unsafe LLM-proposed build_cmd `{b_cmd}`: {err}"
                        )),
                    }
                }
            }
            if let Some(s_cmd) = outcome.refined_start_cmd {
                if service_plan.start_cmd.is_none() {
                    let preview = s_cmd.replace("{port}", "8080");
                    match parse_and_validate_auto_command(
                        &preview,
                        AutoCommandKind::StartServer,
                        Some(&cand_dir),
                    ) {
                        Ok(_) => service_plan.start_cmd = Some(s_cmd),
                        Err(err) => coverage_notes.push(format!(
                            "Rejected unsafe LLM-proposed start_cmd `{s_cmd}`: {err}"
                        )),
                    }
                }
            }
            for route in outcome.extra_routes {
                let exists = discovered_routes
                    .iter()
                    .any(|r| r.method.eq_ignore_ascii_case(&route.method) && r.path == route.path);
                if !exists {
                    discovered_routes.push(route);
                }
            }
            for target in outcome.extra_tests {
                match validate_auto_command_argv(
                    &target.command,
                    AutoCommandKind::Test,
                    Some(&cand_dir),
                ) {
                    Ok(()) => {
                        if !test_targets.iter().any(|t| t.name == target.name) {
                            test_targets.push(target);
                        }
                    }
                    Err(err) => {
                        coverage_notes.push(format!(
                            "Rejected unsafe LLM-proposed test command `{}`: {err}",
                            target.command.join(" ")
                        ));
                    }
                }
            }
            // Mirror agent-authored test files into `base_dir` so A/B tests run identically
            // against both forks (and copy to `--export-tests` if requested).
            for (rel_path, content) in &outcome.authored_files {
                let base_test_dest = base_dir.join(rel_path);
                if let Some(parent) = base_test_dest.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                let _ = write_fork_file_cow_safe(&base_test_dest, content);
            }
            if let Some(export_raw) = req
                .export_tests_dir
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let export_dir = resolve_export_dir(ctx.root_dir, export_raw)?;
                fs::create_dir_all(&export_dir)?;
                for (rel_path, content) in &outcome.authored_files {
                    let out_file = export_dir.join(rel_path);
                    if let Some(parent) = out_file.parent() {
                        fs::create_dir_all(parent)?;
                    }
                    fs::write(&out_file, content)?;
                }
            }
            pending_authored_files = outcome.authored_files;
            if outcome.summary.invoked {
                coverage_notes.push(format!(
                    "Sandboxed LLM agent ({}) synthesized {} endpoint(s) and {} test(s) over {} turn(s).",
                    outcome
                        .summary
                        .model
                        .as_deref()
                        .unwrap_or("configured-model"),
                    outcome.summary.synthesized_endpoints,
                    outcome.summary.synthesized_tests,
                    outcome.summary.turns_used
                ));
            }
            outcome.summary
        }
        Err(err) => {
            coverage_notes.push(format!(
                "LLM benchmark synthesis skipped/degraded cleanly to deterministic static+TIA explorer: {err}"
            ));
            AutoMeasureAgentSummary {
                invoked: false,
                provider: req.llm_provider.clone(),
                model: req.llm_model.clone(),
                turns_used: 0,
                synthesized_endpoints: 0,
                synthesized_tests: 0,
                rationale: format!("Fallback to static+TIA explorer ({err})"),
                synthesized_files: Vec::new(),
            }
        }
    };

    // Sort routes so diff-touched & agent-synthesized endpoints come first.
    discovered_routes.sort_by(|a, b| {
        b.touched_by_diff
            .cmp(&a.touched_by_diff)
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| a.method.cmp(&b.method))
    });

    // 4. Dual-Fork Build Speed & Compiler RSS Profiling.
    let baseline_build = run_optional_build_profile(
        "baseline",
        service_plan.build_cmd.as_deref(),
        service_plan.artifact_rel_path.as_deref(),
        &base_dir,
    );
    let candidate_build = run_optional_build_profile(
        "candidate",
        service_plan.build_cmd.as_deref(),
        service_plan.artifact_rel_path.as_deref(),
        &cand_dir,
    );

    let mut ci_steps: Vec<CiStepReport> = Vec::new();
    if let Some(ref b_rep) = candidate_build {
        ci_steps.push(CiStepReport {
            name: "candidate-build".to_string(),
            status: if b_rep.succeeded {
                "passed".to_string()
            } else {
                "failed".to_string()
            },
            duration_ms: b_rep.duration_ms,
            detail: Some(format!(
                "{} (RSS {:.1} MB)",
                b_rep.command, b_rep.peak_rss_mb
            )),
        });
    }

    // 5. Dual-Fork Impacted & Generated Code/Test/Microbenchmark A/B Profiling.
    measure_test_targets_ab(
        &base_dir,
        &cand_dir,
        &mut test_targets,
        req.emulate_target.as_deref(),
        &mut ci_steps,
    );
    if !test_targets.is_empty() {
        coverage_notes.push(format!(
            "Measured {} test/benchmark verification target(s) across baseline and candidate forks.",
            test_targets.len()
        ));
    }

    // 6. Dual-Fork Live HTTP Server Auto-Boot & Concurrent Workload Benchmarking.
    let http_targets = build_http_benchmark_targets(&discovered_routes);
    let mut baseline_wl = empty_workload("baseline", "");
    let mut candidate_wl = empty_workload("candidate", "");
    let mut cand_samples: BTreeMap<(String, String), EndpointResponseSample> = BTreeMap::new();
    let mut live_http_measured = false;

    let mut baseline_live_trace_captured = false;
    let mut candidate_live_trace_captured = false;
    let mut captured_genai_delta: Option<fw_protocol::GenAiDelta> = None;
    let mut captured_stats_report: Option<fw_protocol::StatisticalComparisonReport> = None;

    if let Some(ref start_template) = service_plan.start_cmd {
        if !http_targets.is_empty() {
            let health_probe = service_plan
                .health_path
                .clone()
                .or_else(|| {
                    discovered_routes
                        .iter()
                        .find(|r| r.method == "GET")
                        .map(|r| r.path.clone())
                })
                .unwrap_or_else(|| "/".to_string());

            // Spin up an ephemeral loopback OTLP receiver so spawned baseline/candidate services
            // export real distributed service-to-service, SQL, egress, and feature-stage spans.
            let otlp_gateway =
                Arc::new(TelemetryGatewayServer::new(Arc::clone(ctx.telemetry_store)))
                    .start_http_server(SocketAddr::from(([127, 0, 0, 1], 0)))
                    .await
                    .ok();
            let otlp_endpoint = otlp_gateway.as_ref().map(|g| g.base_url());

            // If `.env` in either fork configures a local loopback PostgreSQL `DATABASE_URL`,
            // interpose transparent `PgWireProxyHandle` listeners so Plane 2/1 SQL query counts
            // and W3C-correlated `db.statement` spans are captured with zero app changes.
            let base_pg_proxy = maybe_start_fork_pg_proxy(
                &base_dir,
                &app_name,
                "baseline",
                Arc::clone(ctx.telemetry_store),
            )
            .await;
            let cand_pg_proxy = maybe_start_fork_pg_proxy(
                &cand_dir,
                &app_name,
                "candidate",
                Arc::clone(ctx.telemetry_store),
            )
            .await;

            let base_srv = spawn_ephemeral_fork_server(
                &base_dir,
                start_template,
                &health_probe,
                otlp_endpoint.as_deref(),
                base_pg_proxy.as_ref().map(|(_, u)| u.as_str()),
                &app_name,
                "baseline",
            )
            .await;
            let cand_srv = spawn_ephemeral_fork_server(
                &cand_dir,
                start_template,
                &health_probe,
                otlp_endpoint.as_deref(),
                cand_pg_proxy.as_ref().map(|(_, u)| u.as_str()),
                &app_name,
                "candidate",
            )
            .await;

            match (base_srv, cand_srv) {
                (Ok(mut b_guard), Ok(mut c_guard)) => {
                    let base_tctx = base_pg_proxy.as_ref().map(|(h, _)| h.trace_context());
                    let cand_tctx = cand_pg_proxy.as_ref().map(|(h, _)| h.trace_context());
                    let sprt_max = if req.rounds.is_some() {
                        rounds
                    } else {
                        ctx.config.verify.sprt_max_rounds.max(rounds)
                    };
                    let paired_res = measure_paired_abba_http_workloads(
                        &b_guard.base_url(),
                        &c_guard.base_url(),
                        &http_targets,
                        warmup_rounds,
                        rounds,
                        sprt_max,
                        concurrency,
                        ctx.config.verify.sprt_confidence,
                        Some(b_guard.pid()),
                        Some(c_guard.pid()),
                        base_tctx.as_deref(),
                        cand_tctx.as_deref(),
                    )
                    .await;

                    let b_prof_dir = b_guard.cpuprof_dir.clone();
                    let c_prof_dir = c_guard.cpuprof_dir.clone();
                    b_guard.stop();
                    c_guard.stop();
                    // Allow final OTLP batches flushed on SIGTERM to land in TelemetryStore.
                    if otlp_gateway.is_some() {
                        tokio::time::sleep(Duration::from_millis(120)).await;
                    }

                    let base_proxy_queries = base_pg_proxy
                        .as_ref()
                        .map(|(h, _)| h.query_count())
                        .unwrap_or(0);
                    let cand_proxy_queries = cand_pg_proxy
                        .as_ref()
                        .map(|(h, _)| h.query_count())
                        .unwrap_or(0);

                    if let Ok((bm, cm, mut stats_rep)) = paired_res {
                        baseline_wl = bm.workload;
                        candidate_wl = cm.workload;
                        if base_proxy_queries > 0 {
                            baseline_wl.sql_queries_total = base_proxy_queries;
                            baseline_live_trace_captured = true;
                        }
                        if cand_proxy_queries > 0 {
                            candidate_wl.sql_queries_total = cand_proxy_queries;
                            candidate_live_trace_captured = true;
                        }
                        if baseline_wl.peak_rss_mb <= 0.0 {
                            if let Some(rss) = sample_process_rss_mb(b_guard.pid()) {
                                baseline_wl.peak_rss_mb = rss;
                            }
                        }
                        if candidate_wl.peak_rss_mb <= 0.0 {
                            if let Some(rss) = sample_process_rss_mb(c_guard.pid()) {
                                candidate_wl.peak_rss_mb = rss;
                            }
                        }
                        // Parse low-overhead V8 CPU sampling profiles if generated.
                        if let Some(ref pdir) = b_prof_dir {
                            if let Ok(Some(cpu)) =
                                parse_latest_v8_cpuprofile_in_dir(pdir, Some(&base_dir))
                            {
                                baseline_wl.cpu_profile = Some(cpu);
                            }
                        }
                        if let Some(ref pdir) = c_prof_dir {
                            if let Ok(Some(cpu)) =
                                parse_latest_v8_cpuprofile_in_dir(pdir, Some(&cand_dir))
                            {
                                candidate_wl.cpu_profile = Some(cpu);
                            }
                        }

                        // Count real captured SQL spans & check whether real OTLP traces landed for these probe trace_ids.
                        if let Ok(all_spans) = ctx.telemetry_store.all_spans_with_epoch() {
                            let base_tids: BTreeSet<&str> = bm
                                .recorded_spans
                                .iter()
                                .map(|s| s.trace_id.as_str())
                                .collect();
                            let cand_tids: BTreeSet<&str> = cm
                                .recorded_spans
                                .iter()
                                .map(|s| s.trace_id.as_str())
                                .collect();
                            let mut base_sql = 0u64;
                            let mut cand_sql = 0u64;
                            let mut base_spans_for_genai = Vec::new();
                            let mut cand_spans_for_genai = Vec::new();
                            for (sp, epoch) in &all_spans {
                                let is_sql = sp.attributes.contains_key("db.statement")
                                    || sp.attributes.contains_key("db.system");
                                if base_tids.contains(sp.trace_id.as_str()) {
                                    baseline_live_trace_captured = true;
                                    if is_sql {
                                        base_sql += 1;
                                    }
                                    base_spans_for_genai.push((sp.clone(), *epoch));
                                } else if cand_tids.contains(sp.trace_id.as_str()) {
                                    candidate_live_trace_captured = true;
                                    if is_sql {
                                        cand_sql += 1;
                                    }
                                    cand_spans_for_genai.push((sp.clone(), *epoch));
                                }
                            }
                            if base_sql > baseline_wl.sql_queries_total {
                                baseline_wl.sql_queries_total = base_sql;
                            }
                            if cand_sql > candidate_wl.sql_queries_total {
                                candidate_wl.sql_queries_total = cand_sql;
                            }
                            let base_genai = fw_telemetry::summarize_genai_spans(
                                &base_spans_for_genai,
                                baseline_wl.total_requests,
                            );
                            let cand_genai = fw_telemetry::summarize_genai_spans(
                                &cand_spans_for_genai,
                                candidate_wl.total_requests,
                            );
                            if base_genai.is_some() || cand_genai.is_some() {
                                captured_genai_delta = Some(fw_telemetry::compute_genai_delta(
                                    base_genai.unwrap_or_default(),
                                    cand_genai.unwrap_or_default(),
                                ));
                            }
                        }

                        refresh_statistical_sql_counts(
                            &mut stats_rep,
                            baseline_wl.sql_queries_total,
                            candidate_wl.sql_queries_total,
                            ctx.config.replay.max_added_queries_per_req,
                        );
                        captured_stats_report = Some(stats_rep);

                        let base_samples = bm.samples;
                        cand_samples = cm.samples;
                        annotate_ab_endpoint_diffs(
                            &mut baseline_wl,
                            &mut candidate_wl,
                            &base_samples,
                            &cand_samples,
                        );
                        live_http_measured = true;
                        coverage_notes.push(format!(
                            "Auto-booted baseline (:{}) and candidate (:{}) servers and measured {} HTTP endpoint(s) via paired A-B-B-A SPRT{}.",
                            b_guard.port,
                            c_guard.port,
                            http_targets.len(),
                            if candidate_wl.cpu_profile.is_some() {
                                " with OTLP trace + V8 CPU sampling"
                            } else if candidate_live_trace_captured {
                                " with live OTLP/SQL distributed tracing"
                            } else {
                                ""
                            }
                        ));
                    }
                }
                (b_err, c_err) => {
                    if let Err(e) = b_err {
                        coverage_notes.push(format!("Baseline HTTP boot note: {e}"));
                    }
                    if let Err(e) = c_err {
                        coverage_notes.push(format!("Candidate HTTP boot note: {e}"));
                    }
                }
            }

            if let Some((proxy, _)) = base_pg_proxy {
                proxy.shutdown().await;
            }
            if let Some((proxy, _)) = cand_pg_proxy {
                proxy.shutdown().await;
            }
            if let Some(gw) = otlp_gateway {
                gw.shutdown().await;
            }
        }
    }

    // When the repository is a non-HTTP library, CLI, or batch codebase (or HTTP servers were not
    // applicable), project multi-round code/test benchmark measurements directly into the workload
    // profile so p50/p95/p99 latency, RSS deltas, verdicts, and machine-sizing tiers remain 100% real.
    if !live_http_measured && !test_targets.is_empty() {
        let code_stats = synthesize_code_bench_workloads(
            &base_dir,
            &cand_dir,
            &test_targets,
            req.emulate_target.as_deref(),
            rounds.min(5),
            ctx.config.verify.sprt_confidence,
            &mut baseline_wl,
            &mut candidate_wl,
        );
        if captured_stats_report.is_none() {
            captured_stats_report = code_stats;
        }
        coverage_notes.push(
            "Populated workload latency & RSS profiles from multi-round A/B code/test target benchmarks."
                .to_string(),
        );
    }

    // 6b. Automatic Dual-Fork Post-State SQLite Database Equivalence Check (when SQLite DB exists in forks).
    let post_state_cand_snap = ctx.state_dir.join("post-state-candidate.sqlite");
    let _ = fs::remove_file(&post_state_cand_snap);
    let _ = fs::remove_file(ctx.state_dir.join("post-state-candidate.sqlite-wal"));
    let _ = fs::remove_file(ctx.state_dir.join("post-state-candidate.sqlite-shm"));
    let mut captured_db_diff: Option<fw_protocol::DbPostStateDiffReport> = None;
    if let Some((b_sqlite, c_sqlite)) = discover_matching_fork_sqlite_db(&base_dir, &cand_dir) {
        let _ = fs::copy(&c_sqlite, &post_state_cand_snap);
        let c_wal = PathBuf::from(format!("{}-wal", c_sqlite.display()));
        if c_wal.is_file() {
            let _ = fs::copy(
                &c_wal,
                ctx.state_dir.join("post-state-candidate.sqlite-wal"),
            );
        }
        if ctx.config.verify.post_state_db_diff {
            if let Ok(diff_rep) = diff_database_post_state_async(
                &b_sqlite.display().to_string(),
                None,
                &c_sqlite.display().to_string(),
            )
            .await
            {
                ci_steps.push(CiStepReport {
                    name: "fork-db-post-state-diff".to_string(),
                    status: if diff_rep.passed {
                        "passed".to_string()
                    } else {
                        "failed".to_string()
                    },
                    duration_ms: 0,
                    detail: Some(diff_rep.summary.clone()),
                });
                captured_db_diff = Some(diff_rep);
            }
        }
    }

    // 7. Assemble Profile, Persist Generated ReplayCorpus, Sign Ed25519 DSSE Receipt, & Ingest Telemetry.
    let hw = detect_host_hardware_profile();
    let mut profile = build_feature_comparison_profile(
        app_name.clone(),
        refs.feature_name.clone(),
        refs.baseline_ref.clone(),
        refs.candidate_ref.clone(),
        fork_latency_ms,
        hw,
        baseline_build,
        candidate_build,
        baseline_wl,
        candidate_wl,
        ci_steps,
        None,
        false,
    );

    if let Some(target_spec) = req
        .emulate_target
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Ok(emulated) =
            build_emulated_target_spec(target_spec, None, profile.candidate_workload.peak_rss_mb)
        {
            profile.emulated_target = Some(emulated);
        }
    }

    let generated_corpus_path = persist_generated_replay_corpus(
        ctx.root_dir,
        ctx.state_dir,
        &profile.profile_id,
        &discovered_routes,
        &cand_samples,
        req.export_tests_dir.as_deref(),
    )?;

    if !pending_authored_files.is_empty() {
        archive_synthesized_profile_tests(
            ctx.state_dir,
            &profile.profile_id,
            &pending_authored_files,
        )?;
    }

    let exported_tests_rel = req
        .export_tests_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let mode = if agent_summary.invoked {
        "full_hybrid_agent".to_string()
    } else {
        "static_and_tia".to_string()
    };

    let discovery = AutoMeasureDiscoveryReport {
        mode,
        baseline_ref: refs.baseline_ref.clone(),
        candidate_ref: refs.candidate_ref.clone(),
        changed_files,
        discovered_routes,
        measured_test_targets: test_targets,
        detected_build_cmd: service_plan.build_cmd,
        detected_start_cmd: service_plan.start_cmd,
        generated_corpus_path,
        exported_tests_dir: exported_tests_rel,
        agent: agent_summary,
        coverage_notes,
    };

    profile.discovery = Some(discovery.clone());
    profile.statistical_comparison = captured_stats_report;
    reconcile_verdict_with_statistical_confidence(&mut profile);
    if let Some(db_diff) = captured_db_diff {
        if !db_diff.passed {
            profile.delta.failure_reasons.push(db_diff.summary.clone());
            profile.delta.verdict = "blocked_regression".to_string();
        }
        profile.db_post_state_diff = Some(db_diff);
    }
    if let Some(ref gd) = captured_genai_delta {
        let genai_failures = fw_telemetry::evaluate_genai_budgets(gd, &ctx.config.genai);
        if !genai_failures.is_empty() {
            profile.delta.failure_reasons.extend(genai_failures);
            profile.delta.verdict = "blocked_regression".to_string();
        }
        profile.genai = Some(gd.clone());
    }
    enrich_profile_failure_reasons(&mut profile);

    let (risk, checks_passed) = match profile.delta.verdict.as_str() {
        "blocked_regression" => (RiskLevel::High, false),
        "review_perf" => (RiskLevel::Medium, true),
        _ => (RiskLevel::Low, true),
    };

    let decision_reasons = if profile.delta.failure_reasons.is_empty() {
        vec![profile.delta.summary.clone()]
    } else {
        profile.delta.failure_reasons.clone()
    };

    let proof_bundle = ProofBundleInput {
        repo: app_name,
        pr_number: None,
        base_commit: refs.baseline_ref,
        candidate_commit: refs.candidate_ref,
        change_category: Some("auto-measure".to_string()),
        environment: Some("profile-auto".to_string()),
        triggering_actor: "forgeway-auto-profiler".to_string(),
        approving_actor: None,
        tri_fork: None,
        browser: None,
        iac: None,
        sql_lint: None,
        external_signals: vec![ExternalCheckSignal {
            source: "auto-diff-profiler".to_string(),
            passed: checks_passed,
            raised_risk: Some(risk),
            summary: decision_reasons.join("; "),
        }],
    };
    let decision = evaluate_gate_with_primary_proof(
        ctx.config,
        &proof_bundle,
        checks_passed,
        risk,
        decision_reasons,
    );

    let receipt = sign_receipt(ctx.signer, &proof_bundle, decision)
        .map_err(|e| AgentError::Protocol(e.into()))?;
    let verified = verify_receipt(&receipt, &ctx.signer.public_key_hex())
        .map_err(|e| AgentError::Protocol(e.into()))?;
    ctx.state_store.save_receipt(&receipt)?;
    profile.receipt_id = Some(receipt.receipt_id);
    profile.receipt_verified = verified;

    ctx.telemetry_store
        .save_feature_profile(&profile)
        .map_err(|e| AgentError::Protocol(e.into()))?;

    let telemetry_service = profile.app_name.clone();
    if profile.baseline_workload.total_requests > 0 && !baseline_live_trace_captured {
        let _ = ingest_workload_telemetry(
            ctx.telemetry_store,
            &telemetry_service,
            &profile.baseline_workload,
        );
    }
    if profile.candidate_workload.total_requests > 0 && !candidate_live_trace_captured {
        let _ = ingest_workload_telemetry(
            ctx.telemetry_store,
            &telemetry_service,
            &profile.candidate_workload,
        );
    }
    if let Some(alarm_eng) = ctx.alarm_engine {
        if profile.baseline_workload.total_requests > 0
            || profile.candidate_workload.total_requests > 0
        {
            let obs = generate_service_observability(
                ctx.config,
                std::slice::from_ref(&telemetry_service),
                0.99,
                250.0,
            );
            let _ = alarm_eng.evaluate_service_rules(ctx.telemetry_store, &obs.alert_rules);
        }
    }

    // Tear down temporary forks cleanly before `temp_scratch` drops.
    let _ = fork_mgr.destroy_fork(&base_handle.fork_id);
    let _ = fork_mgr.destroy_fork(&cand_handle.fork_id);

    Ok(AutoMeasureResponse { profile, discovery })
}

// ---------------------------------------------------------------------------
// 1. Git Reference Resolution & Isolated Fork Materialization
// ---------------------------------------------------------------------------

fn run_git_stdout(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn git_ref_exists(dir: &Path, git_ref: &str) -> bool {
    if git_ref.eq_ignore_ascii_case("WORKTREE") {
        return true;
    }
    let trimmed = git_ref.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return false;
    }
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &format!("{trimmed}^{{commit}}"),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn has_worktree_changes(dir: &Path) -> bool {
    let Some(raw) = run_git_stdout(dir, &["status", "--porcelain", "--untracked-files=normal"])
    else {
        return false;
    };
    raw.lines().any(|line| {
        let path_part = line.get(3..).unwrap_or("").trim();
        !path_part.is_empty() && !path_part.starts_with(".forgeway/") && path_part != ".forgeway"
    })
}

fn slugify_label(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !out.is_empty() && !prev_dash {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= 36 {
            break;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "auto-diff".to_string()
    } else {
        out
    }
}

fn resolve_measurement_refs(
    root_dir: &Path,
    config: &ForgewayConfig,
    req: &AutoMeasureRequest,
) -> Result<ResolvedRefs, AgentError> {
    let is_git_repo = run_git_stdout(root_dir, &["rev-parse", "--is-inside-work-tree"])
        .map(|v| v == "true")
        .unwrap_or(false)
        && git_ref_exists(root_dir, "HEAD");

    let explicit_base = req
        .baseline_ref
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let explicit_cand = req
        .candidate_ref
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let explicit_feat = req
        .feature_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if !is_git_repo {
        return Ok(ResolvedRefs {
            is_git_repo: false,
            baseline_ref: explicit_base.unwrap_or("workspace-base").to_string(),
            candidate_ref: explicit_cand.unwrap_or("WORKTREE").to_string(),
            feature_name: explicit_feat
                .map(ToString::to_string)
                .unwrap_or_else(|| "workspace-profile".to_string()),
        });
    }

    let dirty = has_worktree_changes(root_dir);
    let candidate_ref = match explicit_cand {
        Some(c) => {
            if !git_ref_exists(root_dir, c) {
                return Err(AgentError::InvalidWorktree {
                    path: root_dir.display().to_string(),
                    reason: format!("candidate git ref `{c}` does not resolve to a commit"),
                });
            }
            c.to_string()
        }
        None => {
            if dirty {
                "WORKTREE".to_string()
            } else {
                "HEAD".to_string()
            }
        }
    };

    let head_sha = run_git_stdout(root_dir, &["rev-parse", "HEAD"]).unwrap_or_default();
    let cfg_default = config.project.default_branch.trim();
    let default_branch = [cfg_default, "main", "master"]
        .into_iter()
        .find(|b| !b.is_empty() && git_ref_exists(root_dir, b))
        .unwrap_or("HEAD");
    let default_sha = run_git_stdout(root_dir, &["rev-parse", default_branch]).unwrap_or_default();

    let baseline_ref = match explicit_base {
        Some(b) => {
            if !git_ref_exists(root_dir, b) {
                return Err(AgentError::InvalidWorktree {
                    path: root_dir.display().to_string(),
                    reason: format!("baseline git ref `{b}` does not resolve to a commit"),
                });
            }
            b.to_string()
        }
        None => {
            if !default_sha.is_empty() && default_sha != head_sha {
                default_branch.to_string()
            } else if candidate_ref == "WORKTREE" {
                "HEAD".to_string()
            } else if git_ref_exists(root_dir, "HEAD~1") {
                "HEAD~1".to_string()
            } else {
                "HEAD".to_string()
            }
        }
    };

    let feature_name = if let Some(f) = explicit_feat {
        f.to_string()
    } else if let Some(branch) =
        run_git_stdout(root_dir, &["symbolic-ref", "--short", "-q", "HEAD"])
            .filter(|b| !b.is_empty() && !matches!(b.as_str(), "main" | "master" | "trunk"))
    {
        slugify_label(branch.rsplit('/').next().unwrap_or(&branch))
    } else if candidate_ref == "WORKTREE" {
        "worktree-changes".to_string()
    } else if let Some(subj) =
        run_git_stdout(root_dir, &["log", "-1", "--format=%s", &candidate_ref])
            .filter(|s| !s.is_empty())
    {
        slugify_label(&subj)
    } else {
        "auto-diff".to_string()
    };

    Ok(ResolvedRefs {
        is_git_repo: true,
        baseline_ref,
        candidate_ref,
        feature_name,
    })
}

pub fn decouple_hardlinks_in_worktree(dir: &Path) -> Result<(), AgentError> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name == ".git" || name == "target" || name == "node_modules" || name == ".forgeway" {
            continue;
        }
        if meta.is_dir() {
            decouple_hardlinks_in_worktree(&path)?;
        } else if meta.is_file() && meta.len() <= 8 * 1024 * 1024 {
            if let Ok(bytes) = fs::read(&path) {
                let _ = write_fork_file_cow_safe(&path, &bytes);
            }
        }
    }
    Ok(())
}

pub fn materialize_git_ref_in_fork(fork_dir: &Path, git_ref: &str) -> Result<(), AgentError> {
    if git_ref.eq_ignore_ascii_case("WORKTREE") {
        return Ok(());
    }
    let trimmed = git_ref.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(AgentError::InvalidWorktree {
            path: fork_dir.display().to_string(),
            reason: format!("invalid git reference `{git_ref}`"),
        });
    }

    // Collect files existing in `git_ref` so any tracked or untracked source files introduced
    // after `git_ref` are removed cleanly while preserving warm build caches (`target`, `node_modules`).
    let tree_out = Command::new("git")
        .arg("-C")
        .arg(fork_dir)
        .args(["ls-tree", "-r", "--name-only", "--end-of-options", trimmed])
        .stdin(Stdio::null())
        .output()?;
    if !tree_out.status.success() {
        return Err(AgentError::InvalidWorktree {
            path: fork_dir.display().to_string(),
            reason: format!(
                "git ls-tree failed for `{git_ref}`: {}",
                String::from_utf8_lossy(&tree_out.stderr).trim()
            ),
        });
    }
    let valid_files: BTreeSet<String> = String::from_utf8_lossy(&tree_out.stdout)
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect();

    // Remove untracked non-cache files and tracked files absent from `git_ref`.
    if let Some(status_raw) = run_git_stdout(
        fork_dir,
        &["status", "--porcelain", "--untracked-files=all"],
    ) {
        for line in status_raw.lines() {
            let rel = line.get(3..).unwrap_or("").trim();
            if rel.is_empty() || is_preserved_cache_path(rel) {
                continue;
            }
            if !valid_files.contains(rel) {
                let target = fork_dir.join(rel);
                if target.is_dir() {
                    let _ = fs::remove_dir_all(&target);
                } else {
                    let _ = fs::remove_file(&target);
                }
            }
        }
    }

    if let Some(head_files) = run_git_stdout(fork_dir, &["ls-files"]) {
        for rel in head_files.lines().map(str::trim).filter(|s| !s.is_empty()) {
            if !valid_files.contains(rel) && !is_preserved_cache_path(rel) {
                let _ = fs::remove_file(fork_dir.join(rel));
            }
        }
    }

    let checkout_out = Command::new("git")
        .arg("-C")
        .arg(fork_dir)
        .args(["checkout", "--force", git_ref, "--", "."])
        .stdin(Stdio::null())
        .output()?;
    if !checkout_out.status.success() {
        // Empty trees or single-file repos may fail `-- .`; fall back to full branchless checkout.
        let fallback = Command::new("git")
            .arg("-C")
            .arg(fork_dir)
            .args(["checkout", "--force", "--detach", git_ref])
            .stdin(Stdio::null())
            .output()?;
        if !fallback.status.success() {
            return Err(AgentError::InvalidWorktree {
                path: fork_dir.display().to_string(),
                reason: format!(
                    "git checkout `{git_ref}` failed: {}",
                    String::from_utf8_lossy(&fallback.stderr).trim()
                ),
            });
        }
    }

    Ok(())
}

fn is_preserved_cache_path(rel: &str) -> bool {
    let first = rel.split('/').next().unwrap_or("");
    matches!(
        first,
        ".git" | "target" | "node_modules" | ".venv" | "venv" | ".forgeway"
    )
}

// ---------------------------------------------------------------------------
// 2. Unified Diff & Changed-Symbol Analysis
// ---------------------------------------------------------------------------

fn compute_changed_files_and_diff(
    root_dir: &Path,
    _base_dir: &Path,
    cand_dir: &Path,
    refs: &ResolvedRefs,
) -> (Vec<DiscoveredChangedFile>, String) {
    if !refs.is_git_repo {
        return (Vec::new(), String::new());
    }

    let diff_args: Vec<&str> = if refs.candidate_ref.eq_ignore_ascii_case("WORKTREE") {
        vec!["diff", "--no-color", "--unified=3", &refs.baseline_ref]
    } else {
        vec![
            "diff",
            "--no-color",
            "--unified=3",
            &refs.baseline_ref,
            &refs.candidate_ref,
        ]
    };

    let mut raw_diff = Command::new("git")
        .arg("-C")
        .arg(root_dir)
        .args(&diff_args)
        .stdin(Stdio::null())
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();

    let mut files_map: BTreeMap<String, DiscoveredChangedFile> = parse_unified_git_diff(&raw_diff);

    // Include brand-new untracked working-tree files when measuring `WORKTREE`.
    if refs.candidate_ref.eq_ignore_ascii_case("WORKTREE") {
        if let Some(untracked) =
            run_git_stdout(root_dir, &["ls-files", "--others", "--exclude-standard"])
        {
            for rel in untracked.lines().map(str::trim).filter(|s| !s.is_empty()) {
                if is_preserved_cache_path(rel) || files_map.contains_key(rel) {
                    continue;
                }
                let full = cand_dir.join(rel);
                if let Ok(content) = fs::read_to_string(&full) {
                    let lines_count = content.lines().count();
                    let syms = extract_symbols_from_lines(content.lines());
                    if raw_diff.len() < 64 * 1024 {
                        raw_diff.push_str(&format!("\n--- /dev/null\n+++ b/{rel}\n"));
                        for l in content.lines().take(120) {
                            raw_diff.push('+');
                            raw_diff.push_str(l);
                            raw_diff.push('\n');
                        }
                    }
                    files_map.insert(
                        rel.to_string(),
                        DiscoveredChangedFile {
                            path: rel.to_string(),
                            status: "added".to_string(),
                            added_lines: lines_count,
                            deleted_lines: 0,
                            changed_symbols: syms,
                        },
                    );
                }
            }
        }
    }

    (files_map.into_values().collect(), raw_diff)
}

/// Parses a standard unified `git diff` into per-file line counts and modified symbols.
pub fn parse_unified_git_diff(diff_text: &str) -> BTreeMap<String, DiscoveredChangedFile> {
    let mut out: BTreeMap<String, DiscoveredChangedFile> = BTreeMap::new();
    let mut current_path: Option<String> = None;
    let mut symbol_lines: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for line in diff_text.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            let parts: Vec<&str> = rest.split_whitespace().collect();
            if let Some(b_part) = parts.get(1) {
                let clean = b_part.strip_prefix("b/").unwrap_or(b_part).trim();
                if !clean.is_empty() && !is_preserved_cache_path(clean) {
                    current_path = Some(clean.to_string());
                    out.entry(clean.to_string())
                        .or_insert_with(|| DiscoveredChangedFile {
                            path: clean.to_string(),
                            status: "modified".to_string(),
                            added_lines: 0,
                            deleted_lines: 0,
                            changed_symbols: Vec::new(),
                        });
                } else {
                    current_path = None;
                }
            }
            continue;
        }

        let Some(ref path) = current_path else {
            continue;
        };

        if line.starts_with("new file mode") {
            if let Some(entry) = out.get_mut(path) {
                entry.status = "added".to_string();
            }
        } else if line.starts_with("deleted file mode") {
            if let Some(entry) = out.get_mut(path) {
                entry.status = "deleted".to_string();
            }
        } else if line.starts_with("rename from ") || line.starts_with("rename to ") {
            if let Some(entry) = out.get_mut(path) {
                entry.status = "renamed".to_string();
            }
        } else if let Some(after_hunk) = line.strip_prefix("@@") {
            if let Some((_, ctx)) = after_hunk.split_once("@@") {
                let trimmed = ctx.trim();
                if !trimmed.is_empty() {
                    symbol_lines
                        .entry(path.clone())
                        .or_default()
                        .push(trimmed.to_string());
                }
            }
        } else if let Some(added) = line.strip_prefix('+') {
            if !line.starts_with("+++") {
                if let Some(entry) = out.get_mut(path) {
                    entry.added_lines += 1;
                }
                symbol_lines
                    .entry(path.clone())
                    .or_default()
                    .push(added.to_string());
            }
        } else if let Some(removed) = line.strip_prefix('-') {
            if !line.starts_with("---") {
                if let Some(entry) = out.get_mut(path) {
                    entry.deleted_lines += 1;
                }
                symbol_lines
                    .entry(path.clone())
                    .or_default()
                    .push(removed.to_string());
            }
        }
    }

    for (path, lines) in symbol_lines {
        if let Some(entry) = out.get_mut(&path) {
            entry.changed_symbols = extract_symbols_from_lines(lines.iter().map(String::as_str));
        }
    }

    out
}

fn extract_symbols_from_lines<'a>(lines: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let re_fn = Regex::new(
        r"(?:pub\s+)?(?:async\s+)?(?:fn|def|function|func)\s+(?:\([^)]*\)\s*)?([A-Za-z_][A-Za-z0-9_]*)",
    )
    .expect("valid fn regex");
    let re_type = Regex::new(
        r"(?:pub\s+)?(?:struct|enum|trait|class|interface|type)\s+([A-Za-z_][A-Za-z0-9_]*)",
    )
    .expect("valid type regex");
    let re_sql = Regex::new(
        r"(?i)(?:CREATE|ALTER|DROP)\s+(?:TABLE|INDEX|VIEW)\s+(?:IF\s+(?:NOT\s+)?EXISTS\s+)?([A-Za-z0-9_.\x22]+)",
    )
    .expect("valid sql regex");

    let mut seen = BTreeSet::new();
    let mut out = Vec::new();

    for raw in lines {
        for cap in re_fn.captures_iter(raw) {
            let sym = cap[1].trim();
            if sym.len() >= 2 && seen.insert(sym.to_string()) {
                out.push(sym.to_string());
            }
        }
        for cap in re_type.captures_iter(raw) {
            let sym = cap[1].trim();
            if sym.len() >= 2 && seen.insert(sym.to_string()) {
                out.push(sym.to_string());
            }
        }
        for cap in re_sql.captures_iter(raw) {
            let sym = cap[1].trim_matches('"');
            if sym.len() >= 2 && seen.insert(sym.to_string()) {
                out.push(sym.to_string());
            }
        }
        if out.len() >= 16 {
            break;
        }
    }
    out
}

// ---------------------------------------------------------------------------
// 3. Multi-Framework HTTP Route, Build/Start & TIA Test Discovery
// ---------------------------------------------------------------------------

fn collect_scannable_files(root: &Path) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    walk_scannable_dir(root, root, &mut out);
    out
}

fn walk_scannable_dir(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    if out.len() >= MAX_SCAN_SOURCE_FILES {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut sorted: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    sorted.sort();

    let mut subdirs = Vec::new();
    for path in sorted {
        if out.len() >= MAX_SCAN_SOURCE_FILES {
            return;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if meta.is_dir() {
            if matches!(
                name,
                ".git"
                    | "target"
                    | "node_modules"
                    | "dist"
                    | "build"
                    | ".next"
                    | ".venv"
                    | "venv"
                    | "__pycache__"
                    | ".forgeway"
                    | "vendor"
            ) {
                continue;
            }
            subdirs.push(path);
        } else if meta.is_file() && meta.len() <= MAX_SCAN_FILE_BYTES {
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if matches!(
                ext.as_str(),
                "rs" | "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "py" | "go" | "sql"
            ) {
                if let Ok(rel) = path.strip_prefix(root) {
                    out.push((rel.to_string_lossy().replace('\\', "/"), path));
                }
            }
        }
    }

    for sub in subdirs {
        walk_scannable_dir(root, &sub, out);
    }
}

fn concretize_route_path(raw_path: &str) -> String {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return "/".to_string();
    }
    let with_slash = if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        format!("/{trimmed}")
    };

    let segments: Vec<String> = with_slash
        .split('/')
        .map(|seg| {
            if seg.starts_with(':')
                || (seg.starts_with('{') && seg.ends_with('}'))
                || (seg.starts_with('<') && seg.ends_with('>'))
                || (seg.starts_with('[') && seg.ends_with(']'))
            {
                let lower = seg.to_ascii_lowercase();
                if lower.contains("name") || lower.contains("slug") {
                    "sample".to_string()
                } else {
                    "1".to_string()
                }
            } else {
                seg.to_string()
            }
        })
        .collect();

    let joined = segments.join("/");
    if joined.is_empty() {
        "/".to_string()
    } else {
        joined
    }
}

fn default_json_body_for_method(method: &str) -> Option<(String, BTreeMap<String, String>)> {
    if matches!(method, "POST" | "PUT" | "PATCH") {
        let mut headers = BTreeMap::new();
        headers.insert("content-type".to_string(), "application/json".to_string());
        Some((
            r#"{"id":"1","name":"sample","quantity":1}"#.to_string(),
            headers,
        ))
    } else {
        None
    }
}

/// Scans workspace source files, `.forgeway/replays/*.json` corpora, and explicit `--endpoint`
/// overrides to discover HTTP routes and mark those touched by the diff.
pub fn discover_workspace_http_routes(
    cand_dir: &Path,
    state_dir: &Path,
    changed_files: &[DiscoveredChangedFile],
    req: &AutoMeasureRequest,
) -> Vec<DiscoveredHttpRoute> {
    let changed_paths: BTreeSet<&str> = changed_files.iter().map(|f| f.path.as_str()).collect();
    let changed_symbols: BTreeSet<&str> = changed_files
        .iter()
        .flat_map(|f| f.changed_symbols.iter().map(String::as_str))
        .collect();

    let mut routes: Vec<DiscoveredHttpRoute> = Vec::new();
    let mut seen: BTreeSet<(String, String)> = BTreeSet::new();

    let mut push_route = |route: DiscoveredHttpRoute| {
        let key = (route.method.to_ascii_uppercase(), route.path.clone());
        if seen.insert(key) {
            routes.push(route);
        }
    };

    // 0. Explicit extra endpoints supplied on `AutoMeasureRequest`.
    for raw in &req.extra_endpoints {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let is_http_method = |m: &str| {
            matches!(
                m.trim().to_ascii_uppercase().as_str(),
                "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD" | "OPTIONS"
            )
        };
        let (method, path) = match trimmed.split_once(char::is_whitespace) {
            Some((m, p)) if is_http_method(m) && !p.trim().is_empty() => (
                m.trim().to_ascii_uppercase(),
                concretize_route_path(p.trim()),
            ),
            _ => match trimmed.split_once(':') {
                Some((m, p)) if is_http_method(m) && !p.trim().is_empty() => (
                    m.trim().to_ascii_uppercase(),
                    concretize_route_path(p.trim()),
                ),
                _ => ("GET".to_string(), concretize_route_path(trimmed)),
            },
        };
        let (body, headers) = match default_json_body_for_method(&method) {
            Some((b, h)) => (Some(b), h),
            None => (None, BTreeMap::new()),
        };
        push_route(DiscoveredHttpRoute {
            method,
            path,
            source_file: "request-override".to_string(),
            line: 1,
            framework: "explicit".to_string(),
            touched_by_diff: true,
            sample_body_utf8: body,
            headers,
            rationale: None,
            measures: None,
        });
    }

    // Regex extractors across Rust, TS/JS, Python, and Go web frameworks.
    let re_axum = Regex::new(r#"\.route\(\s*"(/[^"]*)"\s*,\s*(get|post|put|delete|patch)\b"#)
        .expect("valid axum regex");
    let re_actix = Regex::new(r#"#\[(get|post|put|delete|patch)\(\s*"(/[^"]*)"\s*\)\]"#)
        .expect("valid actix regex");
    let re_hyper_tuple = Regex::new(r#"Method::(GET|POST|PUT|DELETE|PATCH)\s*,\s*"(/[^"]*)""#)
        .expect("valid hyper tuple regex");
    let re_js_py_decorator = Regex::new(
        r#"(?:@|\b)(?:app|router|server|fastify|api|bp|r|mux|e)\s*\.\s*(get|post|put|delete|patch|GET|POST|PUT|DELETE|PATCH|HandleFunc)\s*\(\s*['"](/[^'"]*)['"]"#,
    )
    .expect("valid router method regex");
    let re_flask = Regex::new(
        r#"@(?:app|bp|blueprint)\.route\(\s*['"](/[^'"]*)['"](?:[^)]*methods\s*=\s*\[([^\]]+)\])?"#,
    )
    .expect("valid flask regex");
    let re_path_eq = Regex::new(
        r#"(?:self\.path|req\.url|url\.pathname|req\.uri\(\)\.path\(\)|path)\s*(?:==|===|\.starts_with\(|startswith\()\s*['"](/[A-Za-z0-9_./:-]*)['"]"#,
    )
    .expect("valid path comparison regex");
    let re_nextjs_export =
        Regex::new(r#"export\s+(?:async\s+)?function\s+(GET|POST|PUT|DELETE|PATCH)\b"#)
            .expect("valid nextjs route handler regex");

    let mut files = collect_scannable_files(cand_dir);
    // Scan diff-touched files first so their routes claim priority in `seen`.
    files.sort_by(|a, b| {
        changed_paths
            .contains(b.0.as_str())
            .cmp(&changed_paths.contains(a.0.as_str()))
            .then_with(|| a.0.cmp(&b.0))
    });

    for (rel_path, full_path) in &files {
        // Skip test files during server route extraction so mocked test URLs don't pollute live routes.
        let lower_rel = rel_path.to_ascii_lowercase();
        if lower_rel.starts_with("tests/")
            || lower_rel.contains("/tests/")
            || lower_rel.contains("/__tests__/")
            || lower_rel.ends_with("_test.go")
            || lower_rel.ends_with("_test.py")
            || lower_rel.ends_with(".test.ts")
            || lower_rel.ends_with(".test.tsx")
            || lower_rel.ends_with(".spec.ts")
        {
            continue;
        }

        let Ok(content) = fs::read_to_string(full_path) else {
            continue;
        };

        let file_touched = changed_paths.contains(rel_path.as_str())
            || changed_symbols
                .iter()
                .any(|sym| sym.len() >= 3 && content.contains(sym));

        // Next.js App Router: `app/**/route.{ts,tsx,js,jsx}`
        if (lower_rel.starts_with("app/") || lower_rel.contains("/app/"))
            && (lower_rel.ends_with("/route.ts")
                || lower_rel.ends_with("/route.tsx")
                || lower_rel.ends_with("/route.js")
                || lower_rel.ends_with("/route.jsx"))
        {
            let route_dir = rel_path
                .split_once("app/")
                .map(|(_, rest)| rest)
                .unwrap_or(rel_path.as_str());
            let clean_dir = route_dir
                .rsplit_once("/route.")
                .map(|(prefix, _)| format!("/{prefix}"))
                .unwrap_or_else(|| "/".to_string());
            let concrete = concretize_route_path(&clean_dir);
            for (idx, line) in content.lines().enumerate() {
                for cap in re_nextjs_export.captures_iter(line) {
                    let method = cap[1].to_ascii_uppercase();
                    let (body, headers) = match default_json_body_for_method(&method) {
                        Some((b, h)) => (Some(b), h),
                        None => (None, BTreeMap::new()),
                    };
                    push_route(DiscoveredHttpRoute {
                        method,
                        path: concrete.clone(),
                        source_file: rel_path.clone(),
                        line: idx + 1,
                        framework: "nextjs".to_string(),
                        touched_by_diff: file_touched,
                        sample_body_utf8: body,
                        headers,
                        rationale: None,
                        measures: None,
                    });
                }
            }
        }

        // Track active HTTP method context for stdlib handlers (`do_GET`, `do_POST`, etc.)
        let mut current_py_http_method = "GET";

        for (idx, line) in content.lines().enumerate() {
            let line_no = idx + 1;
            let trimmed = line.trim();
            if trimmed.starts_with("def do_POST") {
                current_py_http_method = "POST";
            } else if trimmed.starts_with("def do_PUT") {
                current_py_http_method = "PUT";
            } else if trimmed.starts_with("def do_DELETE") {
                current_py_http_method = "DELETE";
            } else if trimmed.starts_with("def do_GET") {
                current_py_http_method = "GET";
            }

            for cap in re_axum.captures_iter(line) {
                let method = cap[2].to_ascii_uppercase();
                let path = concretize_route_path(&cap[1]);
                let (body, headers) = match default_json_body_for_method(&method) {
                    Some((b, h)) => (Some(b), h),
                    None => (None, BTreeMap::new()),
                };
                push_route(DiscoveredHttpRoute {
                    method,
                    path,
                    source_file: rel_path.clone(),
                    line: line_no,
                    framework: "axum".to_string(),
                    touched_by_diff: file_touched,
                    sample_body_utf8: body,
                    headers,
                    rationale: None,
                    measures: None,
                });
            }

            for cap in re_actix.captures_iter(line) {
                let method = cap[1].to_ascii_uppercase();
                let path = concretize_route_path(&cap[2]);
                let (body, headers) = match default_json_body_for_method(&method) {
                    Some((b, h)) => (Some(b), h),
                    None => (None, BTreeMap::new()),
                };
                push_route(DiscoveredHttpRoute {
                    method,
                    path,
                    source_file: rel_path.clone(),
                    line: line_no,
                    framework: "actix".to_string(),
                    touched_by_diff: file_touched,
                    sample_body_utf8: body,
                    headers,
                    rationale: None,
                    measures: None,
                });
            }

            for cap in re_hyper_tuple.captures_iter(line) {
                let method = cap[1].to_ascii_uppercase();
                let path = concretize_route_path(&cap[2]);
                let (body, headers) = match default_json_body_for_method(&method) {
                    Some((b, h)) => (Some(b), h),
                    None => (None, BTreeMap::new()),
                };
                push_route(DiscoveredHttpRoute {
                    method,
                    path,
                    source_file: rel_path.clone(),
                    line: line_no,
                    framework: "hyper".to_string(),
                    touched_by_diff: file_touched,
                    sample_body_utf8: body,
                    headers,
                    rationale: None,
                    measures: None,
                });
            }

            for cap in re_js_py_decorator.captures_iter(line) {
                let raw_m = &cap[1];
                let method = if raw_m == "HandleFunc" {
                    "GET".to_string()
                } else {
                    raw_m.to_ascii_uppercase()
                };
                let path = concretize_route_path(&cap[2]);
                let fw = if lower_rel.ends_with(".py") {
                    "fastapi"
                } else if lower_rel.ends_with(".go") {
                    "go-http"
                } else {
                    "express"
                };
                let (body, headers) = match default_json_body_for_method(&method) {
                    Some((b, h)) => (Some(b), h),
                    None => (None, BTreeMap::new()),
                };
                push_route(DiscoveredHttpRoute {
                    method,
                    path,
                    source_file: rel_path.clone(),
                    line: line_no,
                    framework: fw.to_string(),
                    touched_by_diff: file_touched,
                    sample_body_utf8: body,
                    headers,
                    rationale: None,
                    measures: None,
                });
            }

            for cap in re_flask.captures_iter(line) {
                let path = concretize_route_path(&cap[1]);
                let method = cap
                    .get(2)
                    .and_then(|m| {
                        let s = m.as_str().to_ascii_uppercase();
                        ["POST", "PUT", "PATCH", "DELETE", "GET"]
                            .into_iter()
                            .find(|cand| s.contains(cand))
                    })
                    .unwrap_or("GET")
                    .to_string();
                let (body, headers) = match default_json_body_for_method(&method) {
                    Some((b, h)) => (Some(b), h),
                    None => (None, BTreeMap::new()),
                };
                push_route(DiscoveredHttpRoute {
                    method,
                    path,
                    source_file: rel_path.clone(),
                    line: line_no,
                    framework: "flask".to_string(),
                    touched_by_diff: file_touched,
                    sample_body_utf8: body,
                    headers,
                    rationale: None,
                    measures: None,
                });
            }

            for cap in re_path_eq.captures_iter(line) {
                let path = concretize_route_path(&cap[1]);
                let method = if lower_rel.ends_with(".py") {
                    current_py_http_method.to_string()
                } else {
                    "GET".to_string()
                };
                let (body, headers) = match default_json_body_for_method(&method) {
                    Some((b, h)) => (Some(b), h),
                    None => (None, BTreeMap::new()),
                };
                push_route(DiscoveredHttpRoute {
                    method,
                    path,
                    source_file: rel_path.clone(),
                    line: line_no,
                    framework: if lower_rel.ends_with(".py") {
                        "python-http".to_string()
                    } else if lower_rel.ends_with(".rs") {
                        "rust-http".to_string()
                    } else {
                        "node-http".to_string()
                    },
                    touched_by_diff: file_touched,
                    sample_body_utf8: body,
                    headers,
                    rationale: None,
                    measures: None,
                });
            }
        }
    }

    // Merge recorded exchanges from `.forgeway/replays/*.json` corpora so previously recorded
    // production/staging endpoints and bodies are always preserved alongside newly discovered routes.
    for replays_dir in [
        state_dir.join("replays"),
        cand_dir.join(".forgeway").join("replays"),
    ] {
        let Ok(entries) = fs::read_dir(&replays_dir) else {
            continue;
        };
        let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        for p in paths {
            if p.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            // Skip previously auto-synthesized corpora when re-measuring so stale deleted routes don't linger.
            if p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("auto-prof-"))
            {
                continue;
            }
            if let Ok(corpus) = load_corpus(&p) {
                for ex in corpus.exchanges {
                    let method = ex
                        .inbound_request
                        .method
                        .unwrap_or_else(|| "GET".to_string())
                        .to_ascii_uppercase();
                    let path = ex.inbound_request.path.unwrap_or_else(|| "/".to_string());
                    let body = if ex.inbound_request.body_utf8.is_empty() {
                        None
                    } else {
                        Some(ex.inbound_request.body_utf8)
                    };
                    push_route(DiscoveredHttpRoute {
                        method,
                        path,
                        source_file: format!(
                            ".forgeway/replays/{}",
                            p.file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or("corpus.json")
                        ),
                        line: 1,
                        framework: "replay-corpus".to_string(),
                        touched_by_diff: false,
                        sample_body_utf8: body,
                        headers: ex.inbound_request.headers,
                        rationale: None,
                        measures: None,
                    });
                }
            }
        }
    }

    routes
}

fn detect_service_build_and_start(
    cand_dir: &Path,
    _config: &ForgewayConfig,
    req: &AutoMeasureRequest,
) -> DetectedServicePlan {
    let mut plan = DetectedServicePlan {
        build_cmd: req
            .build_cmd
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string),
        artifact_rel_path: None,
        start_cmd: req
            .start_cmd
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string),
        health_path: req
            .health_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string),
    };

    // 1. Node / TypeScript (`package.json`)
    let pkg_json = cand_dir.join("package.json");
    if pkg_json.is_file() {
        if let Ok(raw) = fs::read_to_string(&pkg_json) {
            if let Ok(val) = serde_json::from_str::<Value>(&raw) {
                let scripts = val.get("scripts").and_then(Value::as_object);
                if plan.build_cmd.is_none() && scripts.is_some_and(|s| s.contains_key("build")) {
                    plan.build_cmd = Some("npm run build".to_string());
                }
                if plan.start_cmd.is_none() && scripts.is_some_and(|s| s.contains_key("start")) {
                    plan.start_cmd = Some("PORT={port} npm start".to_string());
                }
            }
        }
    }

    // Standalone Node scripts (`server.js`, `app.js`, `index.js`)
    if plan.start_cmd.is_none() {
        for script in ["server.js", "app.js", "src/server.js", "index.js"] {
            let p = cand_dir.join(script);
            if p.is_file() {
                if let Ok(txt) = fs::read_to_string(&p) {
                    if txt.contains("createServer") || txt.contains(".listen(") {
                        plan.start_cmd = Some(format!("PORT={{port}} node {script}"));
                        break;
                    }
                }
            }
        }
    }

    // 2. Python (`server.py`, `app.py`, `main.py`)
    if plan.start_cmd.is_none() {
        for py_entry in [
            "server.py",
            "app.py",
            "main.py",
            "src/server.py",
            "src/main.py",
        ] {
            let p = cand_dir.join(py_entry);
            if p.is_file() {
                if let Ok(txt) = fs::read_to_string(&p) {
                    let mod_name = py_entry.trim_end_matches(".py").replace('/', ".");
                    if txt.contains("FastAPI(") {
                        plan.start_cmd = Some(format!(
                            "python3 -m uvicorn {mod_name}:app --host 127.0.0.1 --port {{port}}"
                        ));
                        break;
                    } else if txt.contains("Flask(") && !txt.contains("app.run(") {
                        plan.start_cmd = Some(format!(
                            "python3 -m flask --app {py_entry} run --host 127.0.0.1 --port {{port}}"
                        ));
                        break;
                    } else if txt.contains("HTTPServer")
                        || txt.contains("ThreadingHTTPServer")
                        || txt.contains("BaseHTTPRequestHandler")
                        || txt.contains("app.run(")
                    {
                        if txt.contains("sys.argv[1]") && !txt.contains("os.environ") {
                            plan.start_cmd = Some(format!("python3 {py_entry} {{port}}"));
                        } else {
                            plan.start_cmd = Some(format!("PORT={{port}} python3 {py_entry}"));
                        }
                        break;
                    }
                }
            }
        }
    }

    // 3. Go (`go.mod` / `main.go`)
    if cand_dir.join("go.mod").is_file() || cand_dir.join("main.go").is_file() {
        if plan.build_cmd.is_none() {
            plan.build_cmd = Some("go build -o .forgeway-go-bin .".to_string());
            plan.artifact_rel_path = Some(PathBuf::from(".forgeway-go-bin"));
        }
        if plan.start_cmd.is_none() && cand_dir.join("main.go").is_file() {
            if let Ok(txt) = fs::read_to_string(cand_dir.join("main.go")) {
                if txt.contains("ListenAndServe") || txt.contains(".Run(") {
                    plan.start_cmd = Some("PORT={port} ./.forgeway-go-bin".to_string());
                }
            }
        }
    }

    // 4. Rust (`Cargo.toml`)
    let cargo_toml = cand_dir.join("Cargo.toml");
    if cargo_toml.is_file() {
        if let Ok(raw) = fs::read_to_string(&cargo_toml) {
            let is_workspace_only = raw.contains("[workspace]") && !raw.contains("[package]");
            let bin_name = extract_cargo_package_name(&raw);
            if plan.build_cmd.is_none() && !is_workspace_only {
                plan.build_cmd = Some("cargo build --quiet".to_string());
                if let Some(ref bname) = bin_name {
                    plan.artifact_rel_path = Some(PathBuf::from("target/debug").join(bname));
                }
            }
            if plan.start_cmd.is_none()
                && !is_workspace_only
                && cand_dir.join("src/main.rs").is_file()
            {
                if let Ok(main_rs) = fs::read_to_string(cand_dir.join("src/main.rs")) {
                    if (main_rs.contains("TcpListener::bind")
                        || main_rs.contains("axum::serve")
                        || main_rs.contains("HttpServer::new"))
                        && main_rs.contains("PORT")
                    {
                        if let Some(bname) = bin_name {
                            plan.start_cmd = Some(format!("PORT={{port}} ./target/debug/{bname}"));
                        }
                    }
                }
            }
        }
    }

    plan
}

fn extract_cargo_package_name(cargo_toml: &str) -> Option<String> {
    let mut in_pkg = false;
    for line in cargo_toml.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_pkg = trimmed == "[package]";
            continue;
        }
        if in_pkg {
            if let Some((k, v)) = trimmed.split_once('=') {
                if k.trim() == "name" {
                    let clean = v.trim().trim_matches('"').trim_matches('\'').trim();
                    if !clean.is_empty() {
                        return Some(clean.to_string());
                    }
                }
            }
        }
    }
    None
}

fn discover_test_and_bench_targets(
    cand_dir: &Path,
    changed_files: &[DiscoveredChangedFile],
    _service_plan: &DetectedServicePlan,
) -> Vec<DiscoveredTestOrBenchTarget> {
    let mut targets: Vec<DiscoveredTestOrBenchTarget> = Vec::new();
    let mut seen_names: BTreeSet<String> = BTreeSet::new();

    let changed_paths: Vec<String> = changed_files
        .iter()
        .filter(|f| f.status != "deleted")
        .map(|f| f.path.clone())
        .collect();

    // 1. Transitive Cross-Language Test Impact Analysis (`fw-rollout::select_impacted_tests`)
    if !changed_paths.is_empty() {
        if let Ok(impacted) = select_impacted_tests(cand_dir, &changed_paths) {
            for rel_test in impacted {
                if targets.len() >= MAX_BENCH_TEST_TARGETS {
                    break;
                }
                if let Some(target) =
                    build_test_target_for_file(cand_dir, &rel_test, "tia_impacted")
                {
                    if seen_names.insert(target.name.clone()) {
                        targets.push(target);
                    }
                }
            }
        }
    }

    // 2. Symbol-matched unit tests inside changed source files (e.g. inline Rust `#[cfg(test)]` modules).
    for cf in changed_files {
        if targets.len() >= MAX_BENCH_TEST_TARGETS || cf.status == "deleted" {
            continue;
        }
        let full = cand_dir.join(&cf.path);
        if cf.path.ends_with(".rs") && full.is_file() {
            if let Ok(txt) = fs::read_to_string(&full) {
                if txt.contains("#[test]") || txt.contains("#[tokio::test]") {
                    let pkg_flag = find_enclosing_cargo_package(cand_dir, &full);
                    let mut cmd = vec![
                        "cargo".to_string(),
                        "test".to_string(),
                        "--quiet".to_string(),
                    ];
                    let label = if let Some(pkg) = pkg_flag {
                        cmd.push("-p".to_string());
                        cmd.push(pkg.clone());
                        format!("cargo-test-{pkg}")
                    } else {
                        "cargo-test-lib".to_string()
                    };
                    if seen_names.insert(label.clone()) {
                        targets.push(DiscoveredTestOrBenchTarget {
                            name: label,
                            language: "rust".to_string(),
                            source_file: cf.path.clone(),
                            command: cmd,
                            origin: "diff_symbol_match".to_string(),
                            baseline_duration_ms: None,
                            candidate_duration_ms: None,
                            baseline_peak_rss_mb: None,
                            candidate_peak_rss_mb: None,
                            delta_ms: None,
                            passed: true,
                            rationale: None,
                            measures: None,
                            source_code: None,
                            exit_code: None,
                            failure_output: None,
                            timed_out: false,
                        });
                    }
                }
            }
        }
    }

    // 3. Fallback workspace-level test discovery when diff touched no specific TIA file yet.
    if targets.is_empty() {
        let files = collect_scannable_files(cand_dir);
        for (rel, _) in &files {
            if targets.len() >= 4 {
                break;
            }
            if is_standalone_test_file(rel) {
                if let Some(target) = build_test_target_for_file(cand_dir, rel, "workspace_test") {
                    if seen_names.insert(target.name.clone()) {
                        targets.push(target);
                    }
                }
            }
        }
    }

    // 4. SQL migration zero-downtime lock hazard lint if `migrations/*.sql` exists.
    let mig_dir = cand_dir.join("migrations");
    if mig_dir.is_dir()
        && has_sql_files(&mig_dir)
        && seen_names.insert("sql-migration-lint".to_string())
    {
        targets.push(DiscoveredTestOrBenchTarget {
            name: "sql-migration-lint".to_string(),
            language: "sql".to_string(),
            source_file: "migrations".to_string(),
            command: vec![
                "forgeway".to_string(),
                "sql-lint".to_string(),
                "migrations".to_string(),
            ],
            origin: "sql_migration_lint".to_string(),
            baseline_duration_ms: None,
            candidate_duration_ms: None,
            baseline_peak_rss_mb: None,
            candidate_peak_rss_mb: None,
            delta_ms: None,
            passed: true,
            rationale: None,
            measures: Some("Zero-downtime PostgreSQL migration lock hazards".to_string()),
            source_code: None,
            exit_code: None,
            failure_output: None,
            timed_out: false,
        });
    }

    targets
}

fn is_standalone_test_file(rel: &str) -> bool {
    let lower = rel.to_ascii_lowercase();
    let fname = lower.rsplit('/').next().unwrap_or(&lower);
    lower.starts_with("tests/")
        || lower.contains("/tests/")
        || lower.contains("/__tests__/")
        || fname.starts_with("test_")
        || fname.ends_with("_test.py")
        || fname.ends_with("_test.go")
        || fname.ends_with("_test.rs")
        || fname.ends_with(".test.ts")
        || fname.ends_with(".test.tsx")
        || fname.ends_with(".test.js")
        || fname.ends_with(".test.mjs")
        || fname.ends_with(".test.cjs")
        || fname.ends_with(".spec.ts")
}

fn build_test_target_for_file(
    cand_dir: &Path,
    rel_path: &str,
    origin: &str,
) -> Option<DiscoveredTestOrBenchTarget> {
    let full = cand_dir.join(rel_path);
    if !full.is_file() {
        return None;
    }
    let stem = Path::new(rel_path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("test");

    if rel_path.ends_with(".rs") {
        let mut cmd = vec![
            "cargo".to_string(),
            "test".to_string(),
            "--quiet".to_string(),
        ];
        if let Some(pkg) = find_enclosing_cargo_package(cand_dir, &full) {
            cmd.push("-p".to_string());
            cmd.push(pkg);
        }
        if rel_path.starts_with("tests/") || rel_path.contains("/tests/") {
            cmd.push("--test".to_string());
            cmd.push(stem.to_string());
        }
        Some(DiscoveredTestOrBenchTarget {
            name: format!("rust:{stem}"),
            language: "rust".to_string(),
            source_file: rel_path.to_string(),
            command: cmd,
            origin: origin.to_string(),
            baseline_duration_ms: None,
            candidate_duration_ms: None,
            baseline_peak_rss_mb: None,
            candidate_peak_rss_mb: None,
            delta_ms: None,
            passed: true,
            rationale: None,
            measures: None,
            source_code: None,
            exit_code: None,
            failure_output: None,
            timed_out: false,
        })
    } else if rel_path.ends_with(".py") {
        let has_pytest = Command::new("python3")
            .args(["-c", "import pytest"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        let cmd = if has_pytest {
            vec![
                "python3".to_string(),
                "-m".to_string(),
                "pytest".to_string(),
                "-q".to_string(),
                rel_path.to_string(),
            ]
        } else {
            vec![
                "python3".to_string(),
                "-m".to_string(),
                "unittest".to_string(),
                rel_path.to_string(),
            ]
        };
        Some(DiscoveredTestOrBenchTarget {
            name: format!("py:{stem}"),
            language: "python".to_string(),
            source_file: rel_path.to_string(),
            command: cmd,
            origin: origin.to_string(),
            baseline_duration_ms: None,
            candidate_duration_ms: None,
            baseline_peak_rss_mb: None,
            candidate_peak_rss_mb: None,
            delta_ms: None,
            passed: true,
            rationale: None,
            measures: None,
            source_code: None,
            exit_code: None,
            failure_output: None,
            timed_out: false,
        })
    } else if rel_path.ends_with(".go") {
        let parent = Path::new(rel_path)
            .parent()
            .and_then(|p| p.to_str())
            .filter(|s| !s.is_empty())
            .map(|d| format!("./{d}"))
            .unwrap_or_else(|| "./.".to_string());
        Some(DiscoveredTestOrBenchTarget {
            name: format!("go:{stem}"),
            language: "go".to_string(),
            source_file: rel_path.to_string(),
            command: vec!["go".to_string(), "test".to_string(), parent],
            origin: origin.to_string(),
            baseline_duration_ms: None,
            candidate_duration_ms: None,
            baseline_peak_rss_mb: None,
            candidate_peak_rss_mb: None,
            delta_ms: None,
            passed: true,
            rationale: None,
            measures: None,
            source_code: None,
            exit_code: None,
            failure_output: None,
            timed_out: false,
        })
    } else if rel_path.ends_with(".ts")
        || rel_path.ends_with(".tsx")
        || rel_path.ends_with(".js")
        || rel_path.ends_with(".jsx")
        || rel_path.ends_with(".mjs")
        || rel_path.ends_with(".cjs")
    {
        let pkg_raw = fs::read_to_string(cand_dir.join("package.json")).unwrap_or_default();
        let cmd = if pkg_raw.contains("vitest") {
            vec![
                "npx".to_string(),
                "--no-install".to_string(),
                "vitest".to_string(),
                "run".to_string(),
                rel_path.to_string(),
            ]
        } else if (rel_path.ends_with(".js")
            || rel_path.ends_with(".mjs")
            || rel_path.ends_with(".cjs"))
            && !pkg_raw.contains("jest")
        {
            vec![
                "node".to_string(),
                "--test".to_string(),
                rel_path.to_string(),
            ]
        } else {
            vec!["npm".to_string(), "test".to_string()]
        };
        Some(DiscoveredTestOrBenchTarget {
            name: format!("ts:{stem}"),
            language: "typescript".to_string(),
            source_file: rel_path.to_string(),
            command: cmd,
            origin: origin.to_string(),
            baseline_duration_ms: None,
            candidate_duration_ms: None,
            baseline_peak_rss_mb: None,
            candidate_peak_rss_mb: None,
            delta_ms: None,
            passed: true,
            rationale: None,
            measures: None,
            source_code: None,
            exit_code: None,
            failure_output: None,
            timed_out: false,
        })
    } else {
        None
    }
}

fn find_enclosing_cargo_package(root: &Path, file_path: &Path) -> Option<String> {
    let mut cur = file_path.parent();
    while let Some(dir) = cur {
        let manifest = dir.join("Cargo.toml");
        if manifest.is_file() {
            if let Ok(raw) = fs::read_to_string(&manifest) {
                if let Some(pkg) = extract_cargo_package_name(&raw) {
                    return Some(pkg);
                }
            }
        }
        if dir == root {
            break;
        }
        cur = dir.parent();
    }
    None
}

fn has_sql_files(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_file()
            && p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("sql"))
        {
            return true;
        }
    }
    false
}

// ---------------------------------------------------------------------------
// 4. Sandboxed Multi-Turn BYOK LLM Benchmark-Authoring Agent
// ---------------------------------------------------------------------------

fn parse_model_provider(raw: &str) -> ModelProvider {
    match raw.trim().to_ascii_lowercase().as_str() {
        "anthropic" | "claude" => ModelProvider::Anthropic,
        "gemini" | "google" | "google_gemini" | "aistudio" => ModelProvider::Gemini,
        "bedrock" | "aws_bedrock" => ModelProvider::Bedrock,
        "vertex" | "gcp_vertex" | "google_vertex" => ModelProvider::Vertex,
        _ => ModelProvider::OpenAi,
    }
}

fn default_endpoint_for_provider(provider: &str) -> Option<&'static str> {
    match provider.trim().to_ascii_lowercase().as_str() {
        "openai" => Some("https://api.openai.com"),
        "anthropic" | "claude" => Some("https://api.anthropic.com"),
        "gemini" | "google" | "google_gemini" => Some("https://generativelanguage.googleapis.com"),
        _ => None,
    }
}

fn default_model_for_provider(provider: &str) -> &'static str {
    match provider.trim().to_ascii_lowercase().as_str() {
        "anthropic" | "claude" => "claude-sonnet-4-20250514",
        "gemini" | "google" | "google_gemini" => "gemini-2.5-flash",
        _ => "gpt-4o",
    }
}

fn resolve_llm_settings(
    _root_dir: &Path,
    req: &AutoMeasureRequest,
) -> Option<(String, ModelProvider, String, String)> {
    let explicit_endpoint = req
        .llm_endpoint
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| {
            std::env::var("FORGEWAY_LLM_ENDPOINT")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        });

    let explicit_key = req
        .llm_api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| {
            std::env::var("FORGEWAY_LLM_API_KEY")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        });

    let provider_str = req
        .llm_provider
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| {
            std::env::var("FORGEWAY_LLM_PROVIDER")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "openai".to_string());

    let provider = parse_model_provider(&provider_str);

    // Activate LLM synthesis only when explicitly configured via request or FORGEWAY_LLM_* env.
    let endpoint = explicit_endpoint.or_else(|| {
        if explicit_key.is_some() {
            default_endpoint_for_provider(&provider_str).map(str::to_string)
        } else {
            None
        }
    })?;

    let model = req
        .llm_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| {
            std::env::var("FORGEWAY_LLM_MODEL")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or_else(|| default_model_for_provider(&provider_str).to_string());

    let api_key = explicit_key.unwrap_or_else(|| "local-byok-key".to_string());

    Some((endpoint, provider, model, api_key))
}

fn benchmark_agent_tool_specs() -> Vec<AgentToolSpec> {
    vec![
        AgentToolSpec {
            name: "list_files".to_string(),
            description: "Lists repository files inside the isolated candidate CoW fork."
                .to_string(),
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "prefix": { "type": "string", "description": "Optional directory prefix." }
                },
                "additionalProperties": false
            }),
        },
        AgentToolSpec {
            name: "read_file".to_string(),
            description: "Reads a UTF-8 source/schema/test file inside the CoW fork (PII-masked)."
                .to_string(),
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Relative path to inspect." }
                },
                "required": ["path"],
                "additionalProperties": false
            }),
        },
        AgentToolSpec {
            name: "write_benchmark_test".to_string(),
            description: "Writes a benchmark or regression test file (strictly restricted to test paths like `tests/...` or `*_test.*`; never modifies application source code)."
                .to_string(),
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Relative test file path (e.g. `tests/perf_diff_test.py` or `tests/perf_diff.rs`)." },
                    "content": { "type": "string", "description": "Full UTF-8 test file contents." }
                },
                "required": ["path", "content"],
                "additionalProperties": false
            }),
        },
        AgentToolSpec {
            name: "run_sandbox_test".to_string(),
            description: "Runs an allowlisted test command (`cargo`, `pytest`, `vitest`, `go`, `npm`, etc.) inside Forgeway's network-denied OS sandbox to verify the benchmark test compiles and passes."
                .to_string(),
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "command": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Allowlisted test binary and arguments."
                    }
                },
                "required": ["command"],
                "additionalProperties": false
            }),
        },
        AgentToolSpec {
            name: "submit_measurement_plan".to_string(),
            description: "Submits synthesized HTTP benchmark requests and verified test commands targeting the changed code paths."
                .to_string(),
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "http_requests": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "method": { "type": "string" },
                                "path": { "type": "string" },
                                "headers": { "type": "object" },
                                "body_utf8": { "type": "string" },
                                "rationale": { "type": "string", "description": "Why this HTTP probe is needed for this change." },
                                "measures": { "type": "string", "description": "What behavior, status, or latency metric this probe measures." }
                            },
                            "required": ["method", "path"]
                        }
                    },
                    "test_commands": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "name": { "type": "string" },
                                "language": { "type": "string" },
                                "source_file": { "type": "string" },
                                "command": {
                                    "type": "array",
                                    "items": { "type": "string" }
                                },
                                "rationale": { "type": "string", "description": "Why you wrote this test and what bug or regression in the diff it guards." },
                                "measures": { "type": "string", "description": "What exact behavior, invariant, latency, or resource metric this test measures." }
                            },
                            "required": ["name", "command", "rationale", "measures"]
                        }
                    },
                    "build_cmd": { "type": "string" },
                    "start_cmd": { "type": "string" },
                    "rationale": { "type": "string" }
                },
                "required": ["rationale"]
            }),
        },
    ]
}

fn is_permitted_agent_test_path(rel_path: &str) -> bool {
    let trimmed = rel_path.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('/')
        || trimmed.contains('\\')
        || trimmed.contains('\0')
    {
        return false;
    }
    let segments: Vec<&str> = trimmed.split('/').collect();
    if segments.is_empty()
        || segments
            .iter()
            .any(|seg| seg.is_empty() || *seg == "." || *seg == ".." || seg.starts_with('.'))
    {
        return false;
    }
    if is_instruction_or_policy_path(trimmed) {
        return false;
    }

    let lower = trimmed.to_ascii_lowercase();
    let fname = lower.rsplit('/').next().unwrap_or(&lower);
    let has_test_code_ext = [
        ".py", ".rs", ".go", ".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs",
    ]
    .iter()
    .any(|ext| fname.ends_with(ext));
    if !has_test_code_ext {
        return false;
    }

    lower.starts_with("tests/")
        || lower.contains("/tests/")
        || lower.starts_with("__tests__/")
        || lower.contains("/__tests__/")
        || lower.starts_with("benches/")
        || lower.contains("/benches/")
        || fname.starts_with("test_")
        || fname.ends_with("_test.py")
        || fname.ends_with("_test.go")
        || fname.ends_with("_test.rs")
        || fname.ends_with(".test.ts")
        || fname.ends_with(".test.tsx")
        || fname.ends_with(".test.js")
        || fname.ends_with(".test.mjs")
        || fname.ends_with(".spec.ts")
}

#[allow(clippy::too_many_arguments)]
async fn run_optional_benchmark_agent(
    root_dir: &Path,
    cand_dir: &Path,
    config: &ForgewayConfig,
    refs: &ResolvedRefs,
    changed_files: &[DiscoveredChangedFile],
    raw_diff_text: &str,
    static_routes: &[DiscoveredHttpRoute],
    static_tests: &[DiscoveredTestOrBenchTarget],
    service_plan: &DetectedServicePlan,
    req: &AutoMeasureRequest,
) -> Result<AgentSynthesisOutcome, AgentError> {
    let Some((endpoint, provider, model, api_key)) = resolve_llm_settings(root_dir, req) else {
        return Ok(AgentSynthesisOutcome {
            summary: AutoMeasureAgentSummary {
                invoked: false,
                provider: None,
                model: None,
                turns_used: 0,
                synthesized_endpoints: 0,
                synthesized_tests: 0,
                rationale:
                    "No AI key configured; ran static diff, route, and impacted test discovery."
                        .to_string(),
                synthesized_files: Vec::new(),
            },
            ..Default::default()
        });
    };

    let gateway = ModelGateway::new(&endpoint, &api_key)?;
    let masker = ShadowMasker::new(&format!("auto-measure-{}", refs.feature_name));
    let guard = AgentToolGuard::new(config.project.default_branch.clone());
    let sandbox_backend: AgentSandboxBackend = default_host_sandbox_backend();
    let max_turns = req
        .max_agent_turns
        .unwrap_or(DEFAULT_MAX_AGENT_TURNS)
        .clamp(1, 12);

    let truncated_diff = if raw_diff_text.len() > 32 * 1024 {
        &raw_diff_text[..32 * 1024]
    } else {
        raw_diff_text
    };
    let (masked_diff, _, _) = masker.mask_str(truncated_diff);
    let quarantined_diff = quarantine_untrusted_data("git_diff", &masked_diff);

    let static_summary = json!({
        "baseline_ref": refs.baseline_ref,
        "candidate_ref": refs.candidate_ref,
        "changed_files": changed_files,
        "static_discovered_routes": static_routes,
        "static_discovered_tests": static_tests,
        "detected_build_cmd": service_plan.build_cmd,
        "detected_start_cmd": service_plan.start_cmd,
    });

    let trusted_system = "\
You are Forgeway's AI Test & Benchmark Engineer.\n\
Inspect the code paths changed in the git diff, write focused regression/performance tests for the changed behavior, verify them inside the sandbox, and submit your measurement plan.\n\
RULES:\n\
1. NEVER modify production application files; `write_benchmark_test` may ONLY write test files under `tests/`, `__tests__/`, `benches/`, or `*_test.*` / `*.test.*`.\n\
2. Verify any test you write using `run_sandbox_test` (`cargo`, `python3 -m unittest`/`pytest`, `node --test`, `npx vitest`, `go test`, `npm test`).\n\
3. Call `submit_measurement_plan` with every test in `test_commands` and/or HTTP probe in `http_requests`, ALWAYS providing a clear `rationale` (why you wrote it) and `measures` (what exact behavior or metric it measures)."
        .to_string();

    let mut messages = vec![ChatTurnMessage::User(format!(
        "Static explorer findings:\n{}\n\nExplore the changed handlers/functions if needed, optionally author & verify a targeted benchmark test, and invoke `submit_measurement_plan`.",
        serde_json::to_string_pretty(&static_summary).unwrap_or_default()
    ))];
    let tools = benchmark_agent_tool_specs();

    let mut authored_files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut submitted_plan: Option<AgentSubmittedPlan> = None;
    let mut turns_used = 0usize;

    for _ in 0..max_turns {
        turns_used += 1;
        let turn_out = gateway
            .chat_turn_with_tools(&ChatTurnRequest {
                provider,
                model: model.clone(),
                trusted_system: trusted_system.clone(),
                quarantined_inputs: vec![quarantined_diff.clone()],
                messages: messages.clone(),
                tools: tools.clone(),
                max_tokens: 2048,
            })
            .await?;

        match turn_out.decision {
            ModelTurnDecision::FinalAnswer(text) => {
                // Attempt to parse JSON plan if the model emitted JSON directly instead of tool call.
                let stripped = text
                    .trim()
                    .trim_start_matches("```json")
                    .trim_start_matches("```")
                    .trim_end_matches("```")
                    .trim();
                if let Ok(parsed) = serde_json::from_str::<AgentSubmittedPlan>(stripped) {
                    submitted_plan = Some(parsed);
                } else {
                    submitted_plan = Some(AgentSubmittedPlan {
                        rationale: text.trim().to_string(),
                        ..Default::default()
                    });
                }
                break;
            }
            ModelTurnDecision::ToolCalls(calls) => {
                messages.push(ChatTurnMessage::AssistantToolCalls(calls.clone()));
                for call in &calls {
                    let (tool_msg, maybe_plan) = dispatch_benchmark_agent_tool(
                        call,
                        cand_dir,
                        &guard,
                        &masker,
                        sandbox_backend,
                        &mut authored_files,
                    )
                    .await;
                    messages.push(tool_msg);
                    if let Some(plan) = maybe_plan {
                        submitted_plan = Some(plan);
                    }
                }
                if submitted_plan.is_some() {
                    break;
                }
            }
        }
    }

    let plan = submitted_plan.unwrap_or_default();
    let mut extra_routes = Vec::new();
    for hr in plan.http_requests {
        let method = if hr.method.trim().is_empty() {
            "GET".to_string()
        } else {
            hr.method.trim().to_ascii_uppercase()
        };
        let path = concretize_route_path(&hr.path);
        extra_routes.push(DiscoveredHttpRoute {
            method,
            path,
            source_file: "agent-synthesized".to_string(),
            line: 1,
            framework: "agent-synthesized".to_string(),
            touched_by_diff: true,
            sample_body_utf8: hr.body_utf8.filter(|b| !b.is_empty()),
            headers: hr.headers,
            rationale: hr
                .rationale
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            measures: hr
                .measures
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
        });
    }

    let mut extra_tests = Vec::new();
    let mut referenced_authored: BTreeSet<String> = BTreeSet::new();
    for tc in plan.test_commands {
        if tc.command.is_empty() || tc.name.trim().is_empty() {
            continue;
        }
        let source_file = tc
            .source_file
            .unwrap_or_else(|| "agent-generated".to_string());
        let inline_code = authored_files
            .get(&source_file)
            .and_then(|bytes| String::from_utf8(bytes.clone()).ok())
            .or_else(|| {
                let p = cand_dir.join(&source_file);
                if p.is_file() {
                    fs::read_to_string(&p)
                        .ok()
                        .map(|s| s.chars().take(24_000).collect())
                } else {
                    None
                }
            });
        if authored_files.contains_key(&source_file) {
            referenced_authored.insert(source_file.clone());
        }
        extra_tests.push(DiscoveredTestOrBenchTarget {
            name: tc.name.trim().to_string(),
            language: tc.language.unwrap_or_else(|| "auto".to_string()),
            source_file,
            command: tc.command,
            origin: "agent_generated".to_string(),
            baseline_duration_ms: None,
            candidate_duration_ms: None,
            baseline_peak_rss_mb: None,
            candidate_peak_rss_mb: None,
            delta_ms: None,
            passed: true,
            rationale: tc
                .rationale
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    let top = plan.rationale.trim();
                    if top.is_empty() {
                        None
                    } else {
                        Some(top.to_string())
                    }
                }),
            measures: tc
                .measures
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            source_code: inline_code,
            exit_code: None,
            failure_output: None,
            timed_out: false,
        });
    }

    // Ensure every test file written via `write_benchmark_test` is executed & surfaced even if
    // the model omitted it from `submit_measurement_plan.test_commands`.
    for (rel_path, bytes) in &authored_files {
        if referenced_authored.contains(rel_path) {
            continue;
        }
        if let Some(mut inferred) =
            build_test_target_for_file(cand_dir, rel_path, "agent_generated")
        {
            inferred.source_code = String::from_utf8(bytes.clone()).ok();
            if !plan.rationale.trim().is_empty() {
                inferred.rationale = Some(plan.rationale.trim().to_string());
            }
            inferred.measures = Some("Pass/fail, execution duration, and peak memory".to_string());
            extra_tests.push(inferred);
        }
    }

    let synth_ep_count = extra_routes.len();
    let synth_test_count = extra_tests.len().max(authored_files.len());
    let rationale = if plan.rationale.trim().is_empty() {
        format!(
            "Explored candidate CoW fork over {turns_used} turn(s) and synthesized {synth_ep_count} endpoint(s) and {synth_test_count} test target(s)."
        )
    } else {
        plan.rationale.trim().to_string()
    };

    let synthesized_file_names: Vec<String> = authored_files.keys().cloned().collect();
    Ok(AgentSynthesisOutcome {
        summary: AutoMeasureAgentSummary {
            invoked: true,
            provider: Some(provider.gen_ai_system().to_string()),
            model: Some(model),
            turns_used,
            synthesized_endpoints: synth_ep_count,
            synthesized_tests: synth_test_count,
            rationale,
            synthesized_files: synthesized_file_names,
        },
        extra_routes,
        extra_tests,
        authored_files: authored_files.into_iter().collect(),
        refined_build_cmd: plan.build_cmd.filter(|s| !s.trim().is_empty()),
        refined_start_cmd: plan.start_cmd.filter(|s| !s.trim().is_empty()),
    })
}

async fn dispatch_benchmark_agent_tool(
    call: &ModelToolCall,
    cand_dir: &Path,
    guard: &AgentToolGuard,
    masker: &ShadowMasker,
    sandbox_backend: AgentSandboxBackend,
    authored_files: &mut BTreeMap<String, Vec<u8>>,
) -> (ChatTurnMessage, Option<AgentSubmittedPlan>) {
    match call.tool_name.as_str() {
        "list_files" => {
            let prefix = call
                .arguments
                .get("prefix")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .trim_matches('/');
            let files: Vec<String> = collect_scannable_files(cand_dir)
                .into_iter()
                .map(|(rel, _)| rel)
                .filter(|rel| prefix.is_empty() || rel.starts_with(prefix))
                .take(200)
                .collect();
            (
                ChatTurnMessage::ToolResult {
                    call_id: call.call_id.clone(),
                    tool_name: call.tool_name.clone(),
                    content_json: serde_json::to_string(&json!({ "files": files }))
                        .unwrap_or_default(),
                    is_error: false,
                },
                None,
            )
        }
        "read_file" => {
            let raw_path = call
                .arguments
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            match guard.validate_edit_path(cand_dir, raw_path) {
                Ok(target) => match fs::read_to_string(&target) {
                    Ok(raw) => {
                        let capped = if raw.len() > 64 * 1024 {
                            &raw[..64 * 1024]
                        } else {
                            &raw
                        };
                        let (masked, _, _) = masker.mask_str(capped);
                        (
                            ChatTurnMessage::ToolResult {
                                call_id: call.call_id.clone(),
                                tool_name: call.tool_name.clone(),
                                content_json: serde_json::to_string(&json!({
                                    "path": raw_path,
                                    "content": masked,
                                }))
                                .unwrap_or_default(),
                                is_error: false,
                            },
                            None,
                        )
                    }
                    Err(e) => (
                        ChatTurnMessage::ToolResult {
                            call_id: call.call_id.clone(),
                            tool_name: call.tool_name.clone(),
                            content_json: serde_json::to_string(&json!({ "error": e.to_string() }))
                                .unwrap_or_default(),
                            is_error: true,
                        },
                        None,
                    ),
                },
                Err(e) => (
                    ChatTurnMessage::ToolResult {
                        call_id: call.call_id.clone(),
                        tool_name: call.tool_name.clone(),
                        content_json: serde_json::to_string(&json!({ "error": e.to_string() }))
                            .unwrap_or_default(),
                        is_error: true,
                    },
                    None,
                ),
            }
        }
        "write_benchmark_test" => {
            let rel_path = call
                .arguments
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let content = call
                .arguments
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or("");
            if !is_permitted_agent_test_path(rel_path) {
                return (
                    ChatTurnMessage::ToolResult {
                        call_id: call.call_id.clone(),
                        tool_name: call.tool_name.clone(),
                        content_json: serde_json::to_string(&json!({
                            "error": "write_benchmark_test path must reside under tests/, __tests__/, benches/, or match *_test.* / *.test.*"
                        }))
                        .unwrap_or_default(),
                        is_error: true,
                    },
                    None,
                );
            }
            match guard.validate_edit_path(cand_dir, rel_path) {
                Ok(target) => {
                    if let Some(parent) = target.parent() {
                        let _ = fs::create_dir_all(parent);
                    }
                    match write_fork_file_cow_safe(&target, content.as_bytes()) {
                        Ok(()) => {
                            let clean_rel = target
                                .strip_prefix(cand_dir)
                                .unwrap_or(&target)
                                .to_string_lossy()
                                .replace('\\', "/");
                            authored_files.insert(clean_rel.clone(), content.as_bytes().to_vec());
                            (
                                ChatTurnMessage::ToolResult {
                                    call_id: call.call_id.clone(),
                                    tool_name: call.tool_name.clone(),
                                    content_json: serde_json::to_string(&json!({
                                        "status": "written",
                                        "path": clean_rel,
                                        "bytes": content.len(),
                                    }))
                                    .unwrap_or_default(),
                                    is_error: false,
                                },
                                None,
                            )
                        }
                        Err(e) => (
                            ChatTurnMessage::ToolResult {
                                call_id: call.call_id.clone(),
                                tool_name: call.tool_name.clone(),
                                content_json: serde_json::to_string(
                                    &json!({ "error": e.to_string() }),
                                )
                                .unwrap_or_default(),
                                is_error: true,
                            },
                            None,
                        ),
                    }
                }
                Err(e) => (
                    ChatTurnMessage::ToolResult {
                        call_id: call.call_id.clone(),
                        tool_name: call.tool_name.clone(),
                        content_json: serde_json::to_string(&json!({ "error": e.to_string() }))
                            .unwrap_or_default(),
                        is_error: true,
                    },
                    None,
                ),
            }
        }
        "run_sandbox_test" => {
            let cmd: Vec<String> = call
                .arguments
                .get("command")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(ToString::to_string)
                        .collect()
                })
                .unwrap_or_default();
            if let Err(e) = validate_auto_command_argv(&cmd, AutoCommandKind::Test, Some(cand_dir))
                .or_else(|_| guard.validate_verification_command(&cmd))
            {
                return (
                    ChatTurnMessage::ToolResult {
                        call_id: call.call_id.clone(),
                        tool_name: call.tool_name.clone(),
                        content_json: serde_json::to_string(&json!({ "error": e.to_string() }))
                            .unwrap_or_default(),
                        is_error: true,
                    },
                    None,
                );
            }
            let toolchain_env = collect_host_toolchain_env();
            match run_command_in_sandbox(
                sandbox_backend,
                cand_dir,
                &cmd,
                &toolchain_env,
                Duration::from_secs(30),
            )
            .await
            {
                Ok(res) => {
                    let ok = res.succeeded();
                    let (out_m, _, _) = masker.mask_str(&res.stdout_utf8);
                    let (err_m, _, _) = masker.mask_str(&res.stderr_utf8);
                    (
                        ChatTurnMessage::ToolResult {
                            call_id: call.call_id.clone(),
                            tool_name: call.tool_name.clone(),
                            content_json: serde_json::to_string(&json!({
                                "succeeded": ok,
                                "exit_code": res.exit_code,
                                "duration_ms": res.duration_ms,
                                "stdout": out_m,
                                "stderr": err_m,
                            }))
                            .unwrap_or_default(),
                            is_error: !ok,
                        },
                        None,
                    )
                }
                Err(e) => (
                    ChatTurnMessage::ToolResult {
                        call_id: call.call_id.clone(),
                        tool_name: call.tool_name.clone(),
                        content_json: serde_json::to_string(&json!({ "error": e.to_string() }))
                            .unwrap_or_default(),
                        is_error: true,
                    },
                    None,
                ),
            }
        }
        "submit_measurement_plan" => {
            match serde_json::from_value::<AgentSubmittedPlan>(call.arguments.clone()) {
                Ok(plan) => (
                    ChatTurnMessage::ToolResult {
                        call_id: call.call_id.clone(),
                        tool_name: call.tool_name.clone(),
                        content_json: serde_json::to_string(&json!({ "status": "accepted" }))
                            .unwrap_or_default(),
                        is_error: false,
                    },
                    Some(plan),
                ),
                Err(e) => (
                    ChatTurnMessage::ToolResult {
                        call_id: call.call_id.clone(),
                        tool_name: call.tool_name.clone(),
                        content_json: serde_json::to_string(&json!({ "error": e.to_string() }))
                            .unwrap_or_default(),
                        is_error: true,
                    },
                    None,
                ),
            }
        }
        other => (
            ChatTurnMessage::ToolResult {
                call_id: call.call_id.clone(),
                tool_name: call.tool_name.clone(),
                content_json: serde_json::to_string(&json!({
                    "error": format!("unknown benchmark tool `{other}`")
                }))
                .unwrap_or_default(),
                is_error: true,
            },
            None,
        ),
    }
}

// ---------------------------------------------------------------------------
// 5. Sandboxed Dual-Fork A/B Build, Test Target, and Live HTTP Server Profiling
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoCommandKind {
    Build,
    Test,
    StartServer,
}

fn collect_host_toolchain_env() -> BTreeMap<String, String> {
    let mut base = scrub_environment_for_agent(std::env::vars());
    if let Ok(real_home) = std::env::var("HOME") {
        let trimmed = real_home.trim().trim_end_matches('/');
        if !trimmed.is_empty() {
            if !base.contains_key("CARGO_HOME") {
                let cargo_dir = format!("{trimmed}/.cargo");
                if Path::new(&cargo_dir).is_dir() {
                    base.insert("CARGO_HOME".to_string(), cargo_dir);
                }
            }
            if !base.contains_key("RUSTUP_HOME") {
                let rustup_dir = format!("{trimmed}/.rustup");
                if Path::new(&rustup_dir).is_dir() {
                    base.insert("RUSTUP_HOME".to_string(), rustup_dir);
                }
            }
        }
    }
    base
}

pub fn tokenize_no_shell_command(raw: &str) -> Result<Vec<String>, AgentError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AgentError::InvalidSandboxCommand(
            "command string must not be empty".to_string(),
        ));
    }
    if trimmed.chars().any(|c| {
        matches!(
            c,
            ';' | '|' | '&' | '`' | '$' | '>' | '<' | '\n' | '\r' | '\0'
        )
    }) {
        return Err(AgentError::ForbiddenWriteBoundary(format!(
            "shell metacharacters and variable expansions are forbidden in sandboxed command `{raw}`"
        )));
    }

    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;

    for ch in trimmed.chars() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            } else {
                current.push(ch);
            }
        } else if ch == '\'' || ch == '"' {
            quote = Some(ch);
        } else if ch.is_ascii_whitespace() {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
        } else {
            current.push(ch);
        }
    }
    if quote.is_some() {
        return Err(AgentError::InvalidSandboxCommand(format!(
            "unterminated quote in command `{raw}`"
        )));
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    if tokens.is_empty() {
        return Err(AgentError::InvalidSandboxCommand(
            "command contained zero arguments".to_string(),
        ));
    }
    Ok(tokens)
}

pub fn parse_and_validate_auto_command(
    raw: &str,
    kind: AutoCommandKind,
    fork_dir: Option<&Path>,
) -> Result<(Vec<String>, BTreeMap<String, String>), AgentError> {
    let tokens = tokenize_no_shell_command(raw)?;
    let mut env_overrides = BTreeMap::new();
    let mut idx = 0usize;

    while idx < tokens.len() {
        let tok = &tokens[idx];
        if let Some((k, v)) = tok.split_once('=') {
            let k_upper = k.trim().to_ascii_uppercase();
            if matches!(
                k_upper.as_str(),
                "PORT" | "HOST" | "NODE_ENV" | "RUST_LOG" | "PYTHONPATH"
            ) {
                env_overrides.insert(k_upper, v.to_string());
                idx += 1;
                continue;
            } else {
                return Err(AgentError::ForbiddenWriteBoundary(format!(
                    "disallowed inline environment assignment `{k}` in `{raw}`"
                )));
            }
        }
        break;
    }

    let argv = tokens[idx..].to_vec();
    validate_auto_command_argv(&argv, kind, fork_dir)?;
    Ok((argv, env_overrides))
}

pub fn validate_auto_command_argv(
    argv: &[String],
    kind: AutoCommandKind,
    fork_dir: Option<&Path>,
) -> Result<(), AgentError> {
    if argv.is_empty() || argv[0].trim().is_empty() {
        return Err(AgentError::InvalidSandboxCommand(
            "command argv must contain an executable".to_string(),
        ));
    }
    if argv
        .iter()
        .any(|a| a.contains('\0') || a.contains('\n') || a.contains('\r'))
    {
        return Err(AgentError::InvalidSandboxCommand(
            "command argv must not contain NUL or newline characters".to_string(),
        ));
    }

    let raw_exe = argv[0].trim();
    if raw_exe.contains("..") || raw_exe.contains('\\') {
        return Err(AgentError::ForbiddenWriteBoundary(format!(
            "traversal executable `{raw_exe}` is forbidden"
        )));
    }

    // Relative binary inside the fork (e.g. `./.forgeway-go-bin`, `./target/debug/app`) is permitted
    // strictly for `StartServer` when verified inside `fork_dir` without symlink escapes.
    if raw_exe.starts_with("./") {
        if kind != AutoCommandKind::StartServer {
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "relative executable `{raw_exe}` is only permitted for compiled fork server binaries"
            )));
        }
        let rel = raw_exe.trim_start_matches("./");
        if rel.is_empty()
            || rel.contains("..")
            || (rel.starts_with('.') && rel != ".forgeway-go-bin")
        {
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "disallowed relative server binary `{raw_exe}`"
            )));
        }
        if let Some(fdir) = fork_dir {
            let full = fdir.join(rel);
            if let Ok(meta) = fs::symlink_metadata(&full) {
                if meta.file_type().is_symlink() {
                    return Err(AgentError::ForbiddenWriteBoundary(format!(
                        "symlinked server binary `{raw_exe}` is forbidden"
                    )));
                }
            }
        }
        return Ok(());
    }

    if raw_exe.contains('/') && !raw_exe.starts_with('/') {
        return Err(AgentError::ForbiddenWriteBoundary(format!(
            "unanchored relative executable `{raw_exe}` is forbidden"
        )));
    }

    let exe_base = raw_exe
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();

    // Hard-block shells, wrappers, network exfiltration, git, and cloud CLIs across all modes.
    if matches!(
        exe_base.as_str(),
        "sh" | "bash"
            | "zsh"
            | "dash"
            | "fish"
            | "csh"
            | "tcsh"
            | "ksh"
            | "ash"
            | "curl"
            | "wget"
            | "nc"
            | "ncat"
            | "netcat"
            | "socat"
            | "ssh"
            | "scp"
            | "sftp"
            | "aws"
            | "gcloud"
            | "gsutil"
            | "az"
            | "kubectl"
            | "helm"
            | "docker"
            | "podman"
            | "tofu"
            | "terraform"
            | "git"
            | "env"
            | "sudo"
            | "su"
            | "doas"
            | "xargs"
            | "find"
            | "perl"
            | "ruby"
            | "awk"
            | "gawk"
            | "rm"
            | "mv"
            | "cp"
            | "chmod"
            | "chown"
    ) {
        return Err(AgentError::ForbiddenWriteBoundary(format!(
            "executable `{raw_exe}` is hard-blocked in auto-measure commands"
        )));
    }

    // Controlled Python & Node interpreter handling (forbids inline eval `-c` / `-e` / `-p`).
    if matches!(exe_base.as_str(), "python" | "python3") {
        if argv
            .iter()
            .skip(1)
            .any(|a| matches!(a.as_str(), "-c" | "--command" | "-i"))
        {
            return Err(AgentError::ForbiddenWriteBoundary(
                "inline Python `-c` evaluation is forbidden in auto-measure commands".to_string(),
            ));
        }
        return match kind {
            AutoCommandKind::Test => {
                let args = &argv[1..];
                if args.len() >= 2
                    && args[0] == "-m"
                    && matches!(args[1].as_str(), "unittest" | "pytest")
                {
                    Ok(())
                } else if let Some(first_script) = args.iter().find(|a| !a.starts_with('-')) {
                    if !first_script.contains("..") && is_permitted_agent_test_path(first_script) {
                        Ok(())
                    } else {
                        Err(AgentError::ForbiddenWriteBoundary(format!(
                            "python test target `{first_script}` must use `-m unittest`/`-m pytest` or reside under tests/"
                        )))
                    }
                } else {
                    Err(AgentError::ForbiddenWriteBoundary(
                        "python test command must specify `-m unittest`, `-m pytest`, or a tests/ file"
                            .to_string(),
                    ))
                }
            }
            AutoCommandKind::StartServer => {
                let args = &argv[1..];
                if args.len() >= 2
                    && args[0] == "-m"
                    && matches!(
                        args[1].as_str(),
                        "uvicorn" | "flask" | "gunicorn" | "http.server"
                    )
                {
                    Ok(())
                } else if let Some(script) = args.first() {
                    if !script.starts_with('-')
                        && !script.starts_with('/')
                        && !script.contains("..")
                        && script.ends_with(".py")
                    {
                        Ok(())
                    } else {
                        Err(AgentError::ForbiddenWriteBoundary(format!(
                            "disallowed python server entrypoint `{script}`"
                        )))
                    }
                } else {
                    Err(AgentError::ForbiddenWriteBoundary(
                        "python start_cmd missing server module or script".to_string(),
                    ))
                }
            }
            AutoCommandKind::Build => Err(AgentError::ForbiddenWriteBoundary(
                "python interpreter is not permitted as a raw build_cmd".to_string(),
            )),
        };
    }

    if exe_base == "node" {
        if argv.iter().skip(1).any(|a| {
            matches!(
                a.as_str(),
                "-e" | "--eval" | "-p" | "--print" | "-i" | "--interactive"
            )
        }) {
            return Err(AgentError::ForbiddenWriteBoundary(
                "inline Node `-e`/`-p` evaluation is forbidden in auto-measure commands"
                    .to_string(),
            ));
        }
        return match kind {
            AutoCommandKind::Test => {
                if argv.iter().skip(1).any(|a| a == "--test") {
                    Ok(())
                } else {
                    Err(AgentError::ForbiddenWriteBoundary(
                        "node test command must pass `--test`".to_string(),
                    ))
                }
            }
            AutoCommandKind::StartServer => {
                if let Some(script) = argv.get(1) {
                    if !script.starts_with('-')
                        && !script.starts_with('/')
                        && !script.contains("..")
                        && (script.ends_with(".js")
                            || script.ends_with(".mjs")
                            || script.ends_with(".cjs"))
                    {
                        Ok(())
                    } else {
                        Err(AgentError::ForbiddenWriteBoundary(format!(
                            "disallowed node server script `{script}`"
                        )))
                    }
                } else {
                    Err(AgentError::ForbiddenWriteBoundary(
                        "node start_cmd missing script path".to_string(),
                    ))
                }
            }
            AutoCommandKind::Build => Err(AgentError::ForbiddenWriteBoundary(
                "node interpreter is not permitted as a raw build_cmd".to_string(),
            )),
        };
    }

    if matches!(exe_base.as_str(), "uvicorn" | "gunicorn") && kind == AutoCommandKind::StartServer {
        return Ok(());
    }

    if matches!(exe_base.as_str(), "npm" | "pnpm" | "yarn" | "bun") {
        let sub = argv
            .get(1)
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        let allowed = match kind {
            AutoCommandKind::Build => {
                sub == "build"
                    || (sub == "run"
                        && matches!(
                            argv.get(2).map(|s| s.as_str()),
                            Some("build" | "compile" | "typecheck")
                        ))
            }
            AutoCommandKind::Test => {
                matches!(sub.as_str(), "test" | "t" | "check" | "lint" | "typecheck")
                    || (sub == "run"
                        && matches!(
                            argv.get(2).map(|s| s.as_str()),
                            Some("test" | "lint" | "typecheck" | "bench")
                        ))
            }
            AutoCommandKind::StartServer => {
                sub == "start"
                    || (sub == "run"
                        && matches!(argv.get(2).map(|s| s.as_str()), Some("start" | "serve")))
            }
        };
        if !allowed {
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "`{exe_base}` subcommand in `{}` is not permitted for {kind:?}",
                argv.join(" ")
            )));
        }
        return Ok(());
    }

    if exe_base == "npx" && kind == AutoCommandKind::Test {
        if matches!(
            argv.get(1).map(|s| s.as_str()),
            Some("vitest" | "jest" | "mocha" | "tsc")
        ) {
            return Ok(());
        }
        return Err(AgentError::ForbiddenWriteBoundary(
            "`npx` is restricted to `vitest`, `jest`, `mocha`, or `tsc`".to_string(),
        ));
    }

    // Standard verification & compiler toolchains (`cargo`, `go`, `pytest`, `vitest`, etc.)
    let guard = AgentToolGuard::new("main");
    guard.validate_verification_command(argv)
}

fn run_optional_build_profile(
    label: &str,
    build_cmd: Option<&str>,
    artifact_rel: Option<&Path>,
    work_dir: &Path,
) -> Option<BuildTimingReport> {
    let cmd = build_cmd?.trim();
    if cmd.is_empty() {
        return None;
    }
    let (argv, extra_env) =
        parse_and_validate_auto_command(cmd, AutoCommandKind::Build, Some(work_dir)).ok()?;
    let mut env = collect_host_toolchain_env();
    for (k, v) in extra_env {
        env.insert(k, v);
    }

    let mut report = measure_command_in_sandbox_blocking(
        label,
        default_host_sandbox_backend(),
        work_dir,
        &argv,
        &env,
        Duration::from_secs(120),
    )
    .ok()?
    .report;
    report.command = cmd.to_string();
    if let Some(rel) = artifact_rel {
        let full = work_dir.join(rel);
        if let Ok(meta) = fs::metadata(&full) {
            report.artifact_size_bytes = Some(meta.len());
        }
    }
    Some(report)
}

struct TargetRunCapture {
    report: BuildTimingReport,
    timed_out: bool,
    output_excerpt: Option<String>,
}

fn summarize_masked_output(stdout: &str, stderr: &str) -> Option<String> {
    let combined = match (stderr.trim().is_empty(), stdout.trim().is_empty()) {
        (false, false) => format!("{}\n{}", stderr.trim(), stdout.trim()),
        (false, true) => stderr.trim().to_string(),
        (true, false) => stdout.trim().to_string(),
        (true, true) => return None,
    };
    let masker = ShadowMasker::new("target-output");
    let (masked, _, _) = masker.mask_str(&combined);
    let truncated: String = masked.chars().take(1800).collect();
    Some(truncated)
}

fn measure_single_target_in_fork(
    fork_dir: &Path,
    target: &DiscoveredTestOrBenchTarget,
    emulate_target: Option<&str>,
) -> Option<TargetRunCapture> {
    if target.origin == "sql_migration_lint" {
        let started = Instant::now();
        let mig_dir = fork_dir.join(&target.source_file);
        if !mig_dir.is_dir() {
            return None;
        }
        let lint_res = lint_migrations_dir(&mig_dir);
        let (ok, output_excerpt) = match lint_res {
            Ok(rep) if rep.findings.is_empty() => (true, None),
            Ok(rep) => {
                let summary = rep
                    .findings
                    .iter()
                    .take(5)
                    .map(|f| format!("[{}] {}: {}", f.rule_id, f.file, f.message))
                    .collect::<Vec<_>>()
                    .join("\n");
                (false, Some(summary))
            }
            Err(err) => (false, Some(err.to_string())),
        };
        let ms = started.elapsed().as_millis() as u64;
        return Some(TargetRunCapture {
            report: BuildTimingReport {
                label: target.name.clone(),
                command: target.command.join(" "),
                duration_ms: ms,
                peak_rss_mb: 0.0,
                cpu_user_ms: 0,
                cpu_sys_ms: 0,
                exit_code: if ok { 0 } else { 1 },
                succeeded: ok,
                artifact_size_bytes: None,
            },
            timed_out: false,
            output_excerpt,
        });
    }

    if target.command.is_empty() {
        return None;
    }
    validate_auto_command_argv(&target.command, AutoCommandKind::Test, Some(fork_dir)).ok()?;

    let mut env = collect_host_toolchain_env();
    let exe_base = Path::new(&target.command[0])
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if matches!(exe_base.as_str(), "python" | "python3" | "pytest")
        || target.language.eq_ignore_ascii_case("python")
    {
        // Inside Linux bubblewrap sandboxes, `fork_dir` is bind-mounted at `/workspace`.
        let runtime_pythonpath = if cfg!(target_os = "linux") {
            "/workspace".to_string()
        } else {
            fork_dir.display().to_string()
        };
        env.entry("PYTHONPATH".to_string())
            .or_insert(runtime_pythonpath);
    }
    if let Some(preset) = emulate_target.map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(plan) = build_constrained_command(preset, &target.command, None) {
            for (k, v) in plan.env {
                env.insert(k, v);
            }
        }
    }

    measure_command_in_sandbox_blocking(
        &target.name,
        default_host_sandbox_backend(),
        fork_dir,
        &target.command,
        &env,
        Duration::from_secs(60),
    )
    .ok()
    .map(|m| {
        let output_excerpt = summarize_masked_output(&m.stdout_utf8, &m.stderr_utf8);
        TargetRunCapture {
            report: m.report,
            timed_out: m.timed_out,
            output_excerpt,
        }
    })
}

fn measure_test_targets_ab(
    base_dir: &Path,
    cand_dir: &Path,
    targets: &mut [DiscoveredTestOrBenchTarget],
    emulate_target: Option<&str>,
    ci_steps: &mut Vec<CiStepReport>,
) {
    for target in targets.iter_mut() {
        let base_exists = target.origin == "sql_migration_lint"
            || target.source_file == "agent-generated"
            || base_dir.join(&target.source_file).exists();

        let base_cap = if base_exists {
            measure_single_target_in_fork(base_dir, target, emulate_target)
        } else {
            None
        };
        let cand_cap = measure_single_target_in_fork(cand_dir, target, emulate_target);

        if let Some(ref b) = base_cap {
            if b.report.succeeded {
                target.baseline_duration_ms = Some(b.report.duration_ms);
                target.baseline_peak_rss_mb = Some(b.report.peak_rss_mb);
            }
        }
        if let Some(ref c) = cand_cap {
            target.candidate_duration_ms = Some(c.report.duration_ms);
            target.candidate_peak_rss_mb = Some(c.report.peak_rss_mb);
            target.passed = c.report.succeeded;
            target.exit_code = Some(c.report.exit_code);
            target.timed_out = c.timed_out;
            if !c.report.succeeded {
                target.failure_output = c.output_excerpt.clone();
            }
        } else {
            target.passed = false;
            target.failure_output = Some("Test command could not execute in sandbox".to_string());
        }

        if let (Some(b_ms), Some(c_ms)) =
            (target.baseline_duration_ms, target.candidate_duration_ms)
        {
            target.delta_ms = Some((c_ms as i64) - (b_ms as i64));
        }

        let mut detail_parts =
            vec![
                match (target.baseline_duration_ms, target.candidate_duration_ms) {
                    (Some(b), Some(c)) => format!("{b}ms -> {c}ms"),
                    (None, Some(c)) => format!("{c}ms"),
                    _ => target.origin.clone(),
                },
            ];
        if target.origin == "agent_generated" {
            detail_parts.push("AI test".to_string());
        }
        if !target.passed {
            if let Some(code) = target.exit_code {
                detail_parts.push(format!("exit {code}"));
            }
            if let Some(why) = target.rationale.as_deref() {
                detail_parts.push(why.to_string());
            }
        }

        ci_steps.push(CiStepReport {
            name: target.name.clone(),
            status: if target.passed {
                "passed".to_string()
            } else {
                "failed".to_string()
            },
            duration_ms: target.candidate_duration_ms.unwrap_or(0),
            detail: Some(detail_parts.join(" · ")),
        });
    }
}

fn build_http_benchmark_targets(routes: &[DiscoveredHttpRoute]) -> Vec<HttpBenchmarkTarget> {
    routes
        .iter()
        .take(32)
        .map(|r| {
            let mut t = HttpBenchmarkTarget::new(&r.method, &r.path);
            t.headers = r.headers.clone();
            t.body_utf8 = r.sample_body_utf8.clone();
            t
        })
        .collect()
}

fn allocate_ephemeral_port() -> Result<u16, AgentError> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    drop(listener);
    Ok(port)
}

pub async fn maybe_start_fork_pg_proxy(
    fork_dir: &Path,
    service_name: &str,
    workload_label: &str,
    telemetry_store: Arc<TelemetryStore>,
) -> Option<(PgWireProxyHandle, String)> {
    let dotenv_path = fork_dir.join(".env");
    let raw = fs::read_to_string(&dotenv_path).ok()?;
    let mut db_url: Option<String> = None;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') || trimmed.is_empty() {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            if k.trim() == "DATABASE_URL" {
                let unquoted = v.trim().trim_matches('"').trim_matches('\'');
                if unquoted.starts_with("postgres://") || unquoted.starts_with("postgresql://") {
                    db_url = Some(unquoted.to_string());
                    break;
                }
            }
        }
    }
    let dsn = db_url?;
    let (scheme, rest) = dsn.split_once("://")?;
    let (authority, path_part) = match rest.split_once('/') {
        Some((a, p)) => (a, format!("/{p}")),
        None => (rest, String::new()),
    };
    let (userinfo_prefix, host_port) = match authority.rsplit_once('@') {
        Some((u, hp)) => (format!("{u}@"), hp),
        None => (String::new(), authority),
    };
    let (host, port_str) = host_port.rsplit_once(':')?;
    if !matches!(host, "127.0.0.1" | "localhost") {
        return None;
    }
    let port: u16 = port_str.parse().ok()?;
    let upstream = SocketAddr::from(([127, 0, 0, 1], port));
    let proxy = PgWireProxyHandle::start(
        upstream,
        service_name.to_string(),
        Some(workload_label.to_string()),
        telemetry_store,
        None,
    )
    .await
    .ok()?;
    let rewritten = format!(
        "{scheme}://{userinfo_prefix}127.0.0.1:{}{path_part}",
        proxy.port()
    );
    Some((proxy, rewritten))
}

fn discover_matching_fork_sqlite_db(
    base_dir: &Path,
    cand_dir: &Path,
) -> Option<(PathBuf, PathBuf)> {
    fn find_sqlite_rel(root: &Path, cur: &Path, depth: usize) -> Option<PathBuf> {
        if depth > 2 {
            return None;
        }
        let entries = fs::read_dir(cur).ok()?;
        let mut sorted: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        sorted.sort();
        for path in sorted {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if matches!(
                name,
                ".git" | ".forgeway" | "target" | "node_modules" | ".venv" | "venv"
            ) {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_file() {
                let ext = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if matches!(ext.as_str(), "sqlite" | "sqlite3" | "db") {
                    if let Ok(rel) = path.strip_prefix(root) {
                        return Some(rel.to_path_buf());
                    }
                }
            } else if meta.is_dir() {
                if let Some(found) = find_sqlite_rel(root, &path, depth + 1) {
                    return Some(found);
                }
            }
        }
        None
    }
    let rel = find_sqlite_rel(cand_dir, cand_dir, 0)?;
    let b_full = base_dir.join(&rel);
    let c_full = cand_dir.join(&rel);
    if b_full.is_file() && c_full.is_file() {
        Some((b_full, c_full))
    } else {
        None
    }
}

pub async fn spawn_ephemeral_fork_server(
    fork_dir: &Path,
    start_template: &str,
    health_path: &str,
    otlp_endpoint: Option<&str>,
    pg_proxy_database_url: Option<&str>,
    service_name: &str,
    workload_label: &str,
) -> Result<SpawnedServerGuard, AgentError> {
    let port = allocate_ephemeral_port()?;
    let port_str = port.to_string();
    let rendered_cmd = start_template.replace("{port}", &port_str);

    let (argv, extra_env) = parse_and_validate_auto_command(
        &rendered_cmd,
        AutoCommandKind::StartServer,
        Some(fork_dir),
    )?;
    let mut env = collect_host_toolchain_env();
    for (k, v) in extra_env {
        env.insert(k, v);
    }
    env.insert("PORT".to_string(), port_str);
    env.insert("HOST".to_string(), "127.0.0.1".to_string());
    if let Some(pg_url) = pg_proxy_database_url {
        env.insert("DATABASE_URL".to_string(), pg_url.to_string());
    }

    let mut cpuprof_dir = None;
    if let Some(ep) = otlp_endpoint {
        if is_node_runtime_command(&argv, fork_dir) {
            if let Ok(dir) =
                prepare_node_probe_for_fork(fork_dir, ep, service_name, workload_label, &mut env)
            {
                cpuprof_dir = Some(dir);
            }
        } else {
            env.insert("OTEL_EXPORTER_OTLP_ENDPOINT".to_string(), ep.to_string());
            env.insert(
                "OTEL_EXPORTER_OTLP_PROTOCOL".to_string(),
                "http/protobuf".to_string(),
            );
            env.insert("OTEL_SERVICE_NAME".to_string(), service_name.to_string());
            env.insert(
                "OTEL_RESOURCE_ATTRIBUTES".to_string(),
                format!("workload.label={workload_label}"),
            );
            env.insert("OTEL_BSP_SCHEDULE_DELAY".to_string(), "100".to_string());
        }
    }

    let (child, private_tmp) = spawn_loopback_server_in_sandbox(
        default_host_sandbox_backend(),
        fork_dir,
        &argv,
        &env,
        port,
    )?;
    let mut guard = SpawnedServerGuard {
        child,
        port,
        private_tmp,
        cpuprof_dir,
    };

    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_millis(800))
        .build()
        .map_err(|e| AgentError::GatewayTransport(e.to_string()))?;

    let probe_path = if health_path.starts_with('/') {
        health_path.to_string()
    } else {
        format!("/{health_path}")
    };
    let probe_url = format!("http://127.0.0.1:{port}{probe_path}");
    let deadline = Instant::now() + SERVER_READY_TIMEOUT;

    while Instant::now() < deadline {
        if let Ok(Some(status)) = guard.child.try_wait() {
            return Err(AgentError::InvalidSandboxCommand(format!(
                "server `{rendered_cmd}` exited before becoming ready ({status})"
            )));
        }
        if let Ok(resp) = client.get(&probe_url).send().await {
            let _ = resp.status();
            return Ok(guard);
        }
        if std::net::TcpStream::connect_timeout(
            &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
            Duration::from_millis(120),
        )
        .is_ok()
        {
            return Ok(guard);
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }

    Err(AgentError::InvalidSandboxCommand(format!(
        "server `{rendered_cmd}` on port {port} timed out waiting for readiness"
    )))
}

#[allow(clippy::too_many_arguments)]
fn synthesize_code_bench_workloads(
    base_dir: &Path,
    cand_dir: &Path,
    targets: &[DiscoveredTestOrBenchTarget],
    emulate_target: Option<&str>,
    rounds: usize,
    confidence_level: f64,
    baseline_wl: &mut WorkloadProfile,
    candidate_wl: &mut WorkloadProfile,
) -> Option<fw_protocol::StatisticalComparisonReport> {
    let extra_rounds = rounds.saturating_sub(1).min(4);
    let mut base_all_samples: Vec<f64> = Vec::new();
    let mut cand_all_samples: Vec<f64> = Vec::new();
    let mut per_ep_base: BTreeMap<(String, String), Vec<f64>> = BTreeMap::new();
    let mut per_ep_cand: BTreeMap<(String, String), Vec<f64>> = BTreeMap::new();
    let mut base_peak_rss = 0.0f64;
    let mut cand_peak_rss = 0.0f64;
    let mut base_eps = Vec::new();
    let mut cand_eps = Vec::new();
    let mut cand_errors = 0u64;

    for target in targets {
        let route_path = format!("/bench/{}", slugify_label(&target.name));

        // Collect baseline samples across rounds when target exists on baseline.
        if let Some(first_b) = target.baseline_duration_ms {
            let mut b_samples = vec![first_b as f64];
            let mut b_rss = target.baseline_peak_rss_mb.unwrap_or(0.0);
            for _ in 0..extra_rounds {
                if let Some(rep) = measure_single_target_in_fork(base_dir, target, emulate_target) {
                    if rep.report.succeeded {
                        b_samples.push(rep.report.duration_ms as f64);
                        b_rss = b_rss.max(rep.report.peak_rss_mb);
                    }
                }
            }
            base_peak_rss = base_peak_rss.max(b_rss);
            let (min_ms, p50_ms, p90_ms, p95_ms, p99_ms, max_ms) =
                compute_latency_percentiles(&b_samples);
            let total_s: f64 = b_samples.iter().sum::<f64>() / 1000.0;
            let rps = if total_s > 0.0 {
                (b_samples.len() as f64) / total_s
            } else {
                100.0
            };
            let mut status_codes = BTreeMap::new();
            status_codes.insert(200, b_samples.len() as u64);
            base_all_samples.extend(&b_samples);
            per_ep_base.insert(("BENCH".to_string(), route_path.clone()), b_samples.clone());
            base_eps.push(EndpointLatencyStats {
                method: "BENCH".to_string(),
                path: route_path.clone(),
                requests: b_samples.len() as u64,
                errors: 0,
                status_codes,
                min_ms,
                p50_ms,
                p90_ms,
                p95_ms,
                p99_ms,
                max_ms,
                rps: (rps * 100.0).round() / 100.0,
                avg_bytes: 0,
                baseline_status: Some(200),
                candidate_status: Some(if target.passed { 200 } else { 500 }),
                body_changed: false,
                json_diff_summary: None,
            });
        }

        // Collect candidate samples across rounds.
        if let Some(first_c) = target.candidate_duration_ms {
            let mut c_samples = vec![first_c as f64];
            let mut c_rss = target.candidate_peak_rss_mb.unwrap_or(0.0);
            for _ in 0..extra_rounds {
                if let Some(rep) = measure_single_target_in_fork(cand_dir, target, emulate_target) {
                    c_samples.push(rep.report.duration_ms as f64);
                    c_rss = c_rss.max(rep.report.peak_rss_mb);
                }
            }
            cand_peak_rss = cand_peak_rss.max(c_rss);
            let (min_ms, p50_ms, p90_ms, p95_ms, p99_ms, max_ms) =
                compute_latency_percentiles(&c_samples);
            let total_s: f64 = c_samples.iter().sum::<f64>() / 1000.0;
            let rps = if total_s > 0.0 {
                (c_samples.len() as f64) / total_s
            } else {
                100.0
            };
            let err_cnt = if target.passed {
                0
            } else {
                c_samples.len() as u64
            };
            cand_errors += err_cnt;
            let status_code = if target.passed { 200 } else { 500 };
            let mut status_codes = BTreeMap::new();
            status_codes.insert(status_code, c_samples.len() as u64);
            cand_all_samples.extend(&c_samples);
            per_ep_cand.insert(("BENCH".to_string(), route_path.clone()), c_samples.clone());
            cand_eps.push(EndpointLatencyStats {
                method: "BENCH".to_string(),
                path: route_path,
                requests: c_samples.len() as u64,
                errors: err_cnt,
                status_codes,
                min_ms,
                p50_ms,
                p90_ms,
                p95_ms,
                p99_ms,
                max_ms,
                rps: (rps * 100.0).round() / 100.0,
                avg_bytes: 0,
                baseline_status: target.baseline_duration_ms.map(|_| 200),
                candidate_status: Some(status_code),
                body_changed: target.baseline_duration_ms.is_none(),
                json_diff_summary: if target.baseline_duration_ms.is_none() {
                    Some("new benchmark target".to_string())
                } else {
                    None
                },
            });
        }
    }

    if !base_all_samples.is_empty() {
        let (_, p50, _, p95, p99, max_ms) = compute_latency_percentiles(&base_all_samples);
        let sum_s = base_all_samples.iter().sum::<f64>() / 1000.0;
        baseline_wl.origin = "fork://baseline-bench".to_string();
        baseline_wl.total_requests = base_all_samples.len() as u64;
        baseline_wl.p50_ms = p50;
        baseline_wl.p95_ms = p95;
        baseline_wl.p99_ms = p99;
        baseline_wl.max_ms = max_ms;
        baseline_wl.throughput_rps = if sum_s > 0.0 {
            ((base_all_samples.len() as f64 / sum_s) * 100.0).round() / 100.0
        } else {
            0.0
        };
        baseline_wl.peak_rss_mb = base_peak_rss;
        baseline_wl.estimated_cpu_cores_used = 1.0;
        baseline_wl.endpoints = base_eps;
    }

    if !cand_all_samples.is_empty() {
        let (_, p50, _, p95, p99, max_ms) = compute_latency_percentiles(&cand_all_samples);
        let sum_s = cand_all_samples.iter().sum::<f64>() / 1000.0;
        let total_req = cand_all_samples.len() as u64;
        candidate_wl.origin = "fork://candidate-bench".to_string();
        candidate_wl.total_requests = total_req;
        candidate_wl.total_errors = cand_errors;
        candidate_wl.error_rate = if total_req > 0 {
            (cand_errors as f64) / (total_req as f64)
        } else {
            0.0
        };
        candidate_wl.p50_ms = p50;
        candidate_wl.p95_ms = p95;
        candidate_wl.p99_ms = p99;
        candidate_wl.max_ms = max_ms;
        candidate_wl.throughput_rps = if sum_s > 0.0 {
            ((total_req as f64 / sum_s) * 100.0).round() / 100.0
        } else {
            0.0
        };
        candidate_wl.peak_rss_mb = cand_peak_rss;
        candidate_wl.estimated_cpu_cores_used = 1.0;
        candidate_wl.endpoints = cand_eps;
    }

    if !base_all_samples.is_empty() && !cand_all_samples.is_empty() {
        Some(compute_statistical_comparison(
            "paired_code_bench",
            confidence_level,
            rounds.max(1),
            false,
            &base_all_samples,
            &cand_all_samples,
            &per_ep_base,
            &per_ep_cand,
            0,
            0,
            2,
        ))
    } else {
        None
    }
}

fn persist_generated_replay_corpus(
    root_dir: &Path,
    state_dir: &Path,
    profile_id: &str,
    routes: &[DiscoveredHttpRoute],
    cand_samples: &BTreeMap<(String, String), EndpointResponseSample>,
    export_tests_raw: Option<&str>,
) -> Result<Option<String>, AgentError> {
    if routes.is_empty() {
        return Ok(None);
    }

    let masker = ShadowMasker::new(&format!("corpus-{profile_id}"));
    let now = now_utc_rfc3339();
    let mut exchanges = Vec::with_capacity(routes.len());

    for (idx, route) in routes.iter().take(32).enumerate() {
        let key = (route.method.to_ascii_uppercase(), route.path.clone());
        let sample = cand_samples.get(&key);

        let req_body = route
            .sample_body_utf8
            .as_deref()
            .map(|b| masker.mask_str(b).0)
            .unwrap_or_default();
        let resp_body = sample
            .and_then(|s| s.body_utf8.as_deref())
            .map(|b| masker.mask_str(b).0)
            .unwrap_or_default();
        let resp_status = sample.and_then(|s| s.status).unwrap_or(200);

        let mut resp_headers = BTreeMap::new();
        if !resp_body.is_empty() {
            resp_headers.insert("content-type".to_string(), "application/json".to_string());
        }

        exchanges.push(RecordedExchange {
            exchange_id: format!("auto-ex-{:03}", idx + 1),
            recorded_at_utc: now.clone(),
            inbound_request: HttpMessage {
                method: Some(route.method.clone()),
                path: Some(route.path.clone()),
                status: None,
                headers: route.headers.clone(),
                body_utf8: req_body,
            },
            recorded_response: HttpMessage {
                method: None,
                path: None,
                status: Some(resp_status),
                headers: resp_headers,
                body_utf8: resp_body,
            },
            outbound_calls: Vec::new(),
            sql_query_count: None,
        });
    }

    let corpus = ReplayCorpus {
        corpus_id: format!("auto-{profile_id}"),
        created_at_utc: now,
        pii_scrubbed: true,
        exchanges,
    };

    let replays_dir = state_dir.join("replays");
    fs::create_dir_all(&replays_dir)?;
    let file_name = format!("auto-{profile_id}.json");
    let corpus_path = replays_dir.join(&file_name);
    save_corpus(&corpus_path, &corpus)
        .map_err(|e| AgentError::Protocol(fw_protocol::ProtocolError::Operation(e.to_string())))?;

    if let Some(export_raw) = export_tests_raw.map(str::trim).filter(|s| !s.is_empty()) {
        let export_dir = resolve_export_dir(root_dir, export_raw)?;
        fs::create_dir_all(&export_dir)?;
        save_corpus(&export_dir.join(&file_name), &corpus).map_err(|e| {
            AgentError::Protocol(fw_protocol::ProtocolError::Operation(e.to_string()))
        })?;
    }

    let rel_display = corpus_path
        .strip_prefix(root_dir)
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| format!(".forgeway/replays/{file_name}"));
    Ok(Some(rel_display))
}

pub fn archive_synthesized_profile_tests(
    state_dir: &Path,
    profile_id: &str,
    authored_files: &[(String, Vec<u8>)],
) -> Result<(), AgentError> {
    let clean_id = profile_id.trim();
    if clean_id.is_empty()
        || clean_id.contains('/')
        || clean_id.contains('\\')
        || clean_id.contains("..")
    {
        return Err(AgentError::ForbiddenWriteBoundary(format!(
            "invalid profile_id `{profile_id}` for synthesized test archive"
        )));
    }
    let archive_root = state_dir
        .join("profiles")
        .join(clean_id)
        .join("synthesized-tests");
    fs::create_dir_all(&archive_root)?;
    for (rel_path, content) in authored_files {
        if !is_permitted_agent_test_path(rel_path) || rel_path.contains("..") {
            continue;
        }
        let dest = archive_root.join(rel_path);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&dest, content)?;
    }
    Ok(())
}

/// Promotes archived sandbox-verified tests (`.forgeway/profiles/<profile_id>/synthesized-tests/`)
/// and/or the generated replay corpus (`.forgeway/replays/auto-<profile_id>.json`) into a
/// validated workspace-relative directory (`POST /api/v1/profiles/export-tests`).
pub fn export_synthesized_profile_tests(
    root_dir: &Path,
    state_dir: &Path,
    req: &ExportProfileTestsRequest,
) -> Result<ExportProfileTestsResponse, AgentError> {
    let profile_id = req.profile_id.trim();
    if profile_id.is_empty()
        || profile_id.contains('/')
        || profile_id.contains('\\')
        || profile_id.contains("..")
    {
        return Err(AgentError::ForbiddenWriteBoundary(format!(
            "invalid profile_id `{}`",
            req.profile_id
        )));
    }

    let target_raw = req
        .target_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("tests/forgeway");
    let export_dir = resolve_export_dir(root_dir, target_raw)?;
    fs::create_dir_all(&export_dir)?;

    let archive_root = state_dir
        .join("profiles")
        .join(profile_id)
        .join("synthesized-tests");
    let mut exported_files = Vec::new();
    if archive_root.is_dir() {
        copy_archived_tests_recursive(
            root_dir,
            &archive_root,
            &archive_root,
            &export_dir,
            &mut exported_files,
        )?;
    }
    exported_files.sort();

    let corpus_name = format!("auto-{profile_id}.json");
    let corpus_src = state_dir.join("replays").join(&corpus_name);
    let mut exported_corpus_path = None;
    if corpus_src.is_file() {
        let corpus_dst = export_dir.join(&corpus_name);
        fs::copy(&corpus_src, &corpus_dst)?;
        let rel = corpus_dst
            .strip_prefix(root_dir)
            .unwrap_or(&corpus_dst)
            .to_string_lossy()
            .replace('\\', "/");
        exported_corpus_path = Some(rel);
    }

    if exported_files.is_empty() && exported_corpus_path.is_none() {
        return Err(AgentError::Protocol(fw_protocol::ProtocolError::Operation(
            format!(
                "no synthesized tests or generated replay corpus found for profile `{profile_id}`"
            ),
        )));
    }

    let clean_target_rel = export_dir
        .strip_prefix(root_dir)
        .unwrap_or(&export_dir)
        .to_string_lossy()
        .replace('\\', "/");

    Ok(ExportProfileTestsResponse {
        profile_id: profile_id.to_string(),
        target_dir: clean_target_rel,
        exported_files,
        exported_corpus_path,
    })
}

fn copy_archived_tests_recursive(
    root_dir: &Path,
    archive_base: &Path,
    current_dir: &Path,
    export_dir: &Path,
    exported_out: &mut Vec<String>,
) -> Result<(), AgentError> {
    for entry in fs::read_dir(current_dir)? {
        let entry = entry?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            copy_archived_tests_recursive(root_dir, archive_base, &path, export_dir, exported_out)?;
        } else if meta.is_file() {
            let Ok(rel) = path.strip_prefix(archive_base) else {
                continue;
            };
            // If workspace-relative `export_dir` already contains a `tests` component and `rel`
            // starts with `tests/`, avoid redundant `tests/forgeway/tests/...` nesting.
            let export_rel = export_dir.strip_prefix(root_dir).unwrap_or(export_dir);
            let stripped_rel = if export_rel.components().any(|c| c.as_os_str() == "tests") {
                rel.strip_prefix("tests").unwrap_or(rel)
            } else {
                rel
            };
            let dst = export_dir.join(stripped_rel);
            if let Some(parent) = dst.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(&path, &dst)?;
            let display_rel = dst
                .strip_prefix(root_dir)
                .unwrap_or(&dst)
                .to_string_lossy()
                .replace('\\', "/");
            exported_out.push(display_rel);
        }
    }
    Ok(())
}

pub fn resolve_export_dir(root_dir: &Path, raw: &str) -> Result<PathBuf, AgentError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AgentError::ForbiddenWriteBoundary(
            "export_tests_dir must not be empty".to_string(),
        ));
    }
    if trimmed.contains('\0') || trimmed.contains('\\') {
        return Err(AgentError::ForbiddenWriteBoundary(format!(
            "export_tests_dir `{raw}` contains forbidden path characters"
        )));
    }

    let p = Path::new(trimmed);
    if p.is_absolute() {
        return Err(AgentError::ForbiddenWriteBoundary(format!(
            "export_tests_dir `{raw}` must be a workspace-relative path inside the repository"
        )));
    }

    // Check raw slash segments before `Path::components()`, because Rust's `Path::components()`
    // silently strips interior `/./` segments instead of yielding `Component::CurDir`.
    let stripped_leading = trimmed
        .strip_prefix("./")
        .unwrap_or(trimmed)
        .trim_end_matches('/');
    if stripped_leading.is_empty() || stripped_leading == "." {
        return Err(AgentError::ForbiddenWriteBoundary(
            "export_tests_dir must not point to the repository root itself".to_string(),
        ));
    }
    for raw_seg in stripped_leading.split('/') {
        if raw_seg == "." {
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "export_tests_dir `{raw}` contains interior `.` segment"
            )));
        }
        if raw_seg == ".." {
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "export_tests_dir `{raw}` must not escape workspace via `..`"
            )));
        }
    }

    let mut clean_parts: Vec<String> = Vec::new();
    for comp in p.components() {
        match comp {
            std::path::Component::Normal(os) => {
                let seg = os.to_str().ok_or_else(|| {
                    AgentError::ForbiddenWriteBoundary(format!(
                        "export_tests_dir `{raw}` is not valid UTF-8"
                    ))
                })?;
                if seg.is_empty() || seg == "." || seg == ".." {
                    return Err(AgentError::ForbiddenWriteBoundary(format!(
                        "export_tests_dir `{raw}` contains disallowed segment `{seg}`"
                    )));
                }
                clean_parts.push(seg.to_string());
            }
            std::path::Component::CurDir => {
                if clean_parts.is_empty() {
                    continue;
                }
                return Err(AgentError::ForbiddenWriteBoundary(format!(
                    "export_tests_dir `{raw}` contains interior `.` segment"
                )));
            }
            std::path::Component::ParentDir
            | std::path::Component::RootDir
            | std::path::Component::Prefix(_) => {
                return Err(AgentError::ForbiddenWriteBoundary(format!(
                    "export_tests_dir `{raw}` must not escape workspace via `..` or root prefix"
                )));
            }
        }
    }

    if clean_parts.is_empty() {
        return Err(AgentError::ForbiddenWriteBoundary(
            "export_tests_dir must not point to the repository root itself".to_string(),
        ));
    }

    let normalized_rel = clean_parts.join("/");
    let lower_rel = normalized_rel.to_ascii_lowercase();
    let first_lower = clean_parts[0].to_ascii_lowercase();

    if first_lower == ".git"
        || first_lower == ".github"
        || lower_rel == ".forgeway"
        || lower_rel.starts_with(".forgeway/signing")
        || lower_rel.starts_with(".forgeway/state")
        || lower_rel.starts_with(".forgeway/forks")
        || lower_rel.starts_with(".env")
        || is_instruction_or_policy_path(&normalized_rel)
    {
        return Err(AgentError::ForbiddenWriteBoundary(format!(
            "export_tests_dir `{raw}` targets a protected repository or credential path"
        )));
    }

    let mut cursor = root_dir.to_path_buf();
    for part in &clean_parts {
        cursor.push(part);
        match fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(AgentError::ForbiddenWriteBoundary(format!(
                        "export_tests_dir `{raw}` traverses symlink `{}`",
                        cursor.display()
                    )));
                }
                if !meta.file_type().is_dir() {
                    return Err(AgentError::ForbiddenWriteBoundary(format!(
                        "export_tests_dir `{raw}` collides with non-directory file `{}`",
                        cursor.display()
                    )));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(AgentError::Io(e)),
        }
    }

    Ok(cursor)
}

fn write_fork_file_cow_safe(target_path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = target_path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let seq = AUTO_FORK_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(
        ".fw-auto-tmp-{}-{}-{seq}",
        std::process::id(),
        target_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file")
    );
    let tmp_path = parent.join(tmp_name);
    {
        let mut f = fs::File::create(&tmp_path)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    if let Err(e) = fs::rename(&tmp_path, target_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }
    Ok(())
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
