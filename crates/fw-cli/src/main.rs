mod ci_cmd;
mod compare_cmd;
mod doctor_cmd;
mod fork_cmd;
mod profile_cmd;

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, IsTerminal};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Context;
use ci_cmd::{run_ci_command, CiCommands};
use clap::{Args, Parser, Subcommand, ValueEnum};
use compare_cmd::{run_compare_command, CompareArgs};
use fork_cmd::ForkCommands;
use fw_agent::{
    build_sandbox_command, default_host_sandbox_backend, quarantine_untrusted_data,
    run_command_in_sandbox, run_multiturn_autonomous_agent, HttpsGitHubForgeAdapter, ModelGateway,
    ModelProvider, MultiTurnAgentRequest, TrustedAgentPolicy,
};
use fw_browser::{
    build_deterministic_preload_js, build_headless_chromium_args, export_playwright_test_ts,
    prove_routes_with_live_browser, prove_session_determinism, RecordedBrowserSession,
};
use fw_cli::compare_engine::prove_live_db_migrations;
use fw_cli::iac_setup::{plan_comment_marker, render_plan_comment, resolve_plan_engine};
use fw_cli::init::{InitFlags, InquirePrompter, Prompter};
use fw_cli::ForgewayEngine;
use fw_cloud::{
    format_engine_timeout, generate_aws_aurora_iam_plan_for_engine, generate_cloud_plan_for_engine,
    generate_cloud_plan_with_aurora_addon_with_kms, locate_engine_binary, parse_engine_timeout,
    read_plan_json, render_node_autoscaling_manifest, resolve_module_dir, write_cloud_plan,
    AwsAuroraIamOptions, CloudUpOptions, IacEngineKind, IacWorkspaceDriver, NodeAutoscalingSpec,
    DEFAULT_ENGINE_TIMEOUT,
};
use fw_control::{
    AuditSurface, ControlPlaneConfig, ControlPlaneServer, OidcConfig, OidcJwksVerifier,
    PostgresControlStore, SignedActionAuditEntry,
};
use fw_drift::{
    audit_catalogue_entries, builtin_stack_catalogue, detect_drift_and_generate_imports,
    evaluate_policies, execute_wasi_check_module, execute_wasm_check, export_airgapped_oci_bundle,
    import_airgapped_oci_bundle, load_wasm_oci_layout, package_wasm_oci_layout,
    parse_cloud_inventory_json, AwsCredentials, AwsLiveDiscoveryClient, AzureLiveDiscoveryClient,
    GcpLiveDiscoveryClient, KubernetesDiscoveryClient, OciRegistryClient, PolicyRule,
    WasmExtensionManifest, DEFAULT_WASM_MAX_FUEL,
};
use fw_forge_mcp::{
    parse_slack_interaction_payload, verify_slack_signature, ForgewayPlatformExtensions,
    GitHubRestAdapter, McpServer, PrApprovalRecord,
};
use fw_gate::{
    evaluate_migration_governance, generate_ghost_command_plan, generate_pgroll_migration_plan,
    lint_migrations_dir, lint_sql_migrations, AiCouncilLlmConfig, AiCouncilProviderKind,
    SignedChangeLogEntry,
};
use fw_incident::{parse_alert_webhook, reproduce_and_prove_incident, IncidentReproRequest};
use fw_protocol::{
    now_utc_rfc3339, AgentSandboxBackend, AlertSource, ApprovalMode, CanaryDecisionKind,
    CloudProvider, DbLockProof, ExternalCheckSignal, ForgewayConfig, ForgewayOperations,
    GateAction, GoldenSnapshotEntry, IacConfig, IncidentReproStatus, ProofBundleInput,
    SignedAuditReceipt,
};
use fw_replay::{
    load_corpus, render_measured_proof_markdown, replay_corpus_repeatedly,
    run_trifork_proof_measured, save_corpus, start_recording_proxy,
};
use fw_rollout::{
    evaluate_canary_slo, execute_impacted_tests_and_record_flakes, select_impacted_tests,
    start_flagd_ofrep_server, start_slo_webhook_server, CanaryTelemetryWindow, FlagEvaluator,
    FlakyTestStore, ReleaseFeedbackStore, SpeculativeMergeQueue, TiaTestCommand,
};
use fw_runner::{
    detect_preferred_local_runtime, execute_workflow_job, parse_workflow_str,
    record_workflow_job_run, replay_recorded_workflow_job, IsolationRuntimeSpec, PinnedImageDigest,
    ReapiCacheConfig, ReapiCacheServer, RecordedWorkflowBundle, WorkflowRecordRequest,
};
use fw_telemetry::{
    evaluate_promql_instant, format_cli_alarm_banner, generate_service_observability,
    render_clickhouse_schema_sql, write_observability_bundle, AlarmEngine, AlarmStore,
    AwsEmulatorServer, ClickHouseClient, ClickHouseConfig, TelemetryGatewayServer,
};
use fw_ui::{
    render_snapshot_with_alarms_headless, run_tui_interactive_with_alarms,
    start_interactive_ui_server_with_options, InteractiveConsoleHandler, TuiTab, WebPushClient,
};
use fw_worker::{ClusterAgentWorker, WorkerConfig};
use indicatif::{ProgressBar, ProgressStyle};
use profile_cmd::{run_profile_command, ProfileCommands};

#[derive(Debug, Parser)]
#[command(
    name = "forgeway",
    version,
    about = "Test code changes on fast, isolated copies of your app and database"
)]
struct Cli {
    /// Repository root containing `forgeway.toml` and `.forgeway/` state.
    #[arg(long, global = true, default_value = ".")]
    root: PathBuf,

    /// Emit machine-readable JSON instead of human text summaries.
    #[arg(long, global = true)]
    json: bool,

    /// Disable interactive prompts and spinners for CI / headless automation.
    #[arg(long, global = true)]
    no_prompt: bool,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum ModeArg {
    Ask,
    Auto,
    Propose,
}

impl From<ModeArg> for ApprovalMode {
    fn from(val: ModeArg) -> Self {
        match val {
            ModeArg::Ask => ApprovalMode::Ask,
            ModeArg::Auto => ApprovalMode::Auto,
            ModeArg::Propose => ApprovalMode::Propose,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum EngineArg {
    #[value(name = "opentofu", alias = "tofu")]
    OpenTofu,
    Terraform,
}

impl From<EngineArg> for IacEngineKind {
    fn from(val: EngineArg) -> Self {
        match val {
            EngineArg::OpenTofu => IacEngineKind::OpenTofu,
            EngineArg::Terraform => IacEngineKind::Terraform,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CloudArg {
    Aws,
    Gcp,
    Azure,
}

impl From<CloudArg> for CloudProvider {
    fn from(val: CloudArg) -> Self {
        match val {
            CloudArg::Aws => CloudProvider::Aws,
            CloudArg::Gcp => CloudProvider::Gcp,
            CloudArg::Azure => CloudProvider::Azure,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum AlertSourceArg {
    Pagerduty,
    Datadog,
    Otel,
    Generic,
}

impl From<AlertSourceArg> for AlertSource {
    fn from(val: AlertSourceArg) -> Self {
        match val {
            AlertSourceArg::Pagerduty => AlertSource::PagerDuty,
            AlertSourceArg::Datadog => AlertSource::Datadog,
            AlertSourceArg::Otel => AlertSource::OpenTelemetry,
            AlertSourceArg::Generic => AlertSource::Generic,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum TabArg {
    Overview,
    Forks,
    Runs,
    Incidents,
    Receipts,
}

impl From<TabArg> for TuiTab {
    fn from(val: TabArg) -> Self {
        match val {
            TabArg::Overview => TuiTab::Overview,
            TabArg::Forks => TuiTab::Forks,
            TabArg::Runs => TuiTab::Runs,
            TabArg::Incidents => TuiTab::Incidents,
            TabArg::Receipts => TuiTab::Receipts,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum SandboxBackendArg {
    Seatbelt,
    Bubblewrap,
    Microvm,
}

impl From<SandboxBackendArg> for AgentSandboxBackend {
    fn from(val: SandboxBackendArg) -> Self {
        match val {
            SandboxBackendArg::Seatbelt => AgentSandboxBackend::MacosSeatbelt,
            SandboxBackendArg::Bubblewrap => AgentSandboxBackend::LinuxBubblewrap,
            SandboxBackendArg::Microvm => AgentSandboxBackend::MicroVm,
        }
    }
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Inspect this repository and create `forgeway.toml`.
    Init {
        /// Project name (default: the directory name).
        #[arg(long)]
        name: Option<String>,
        /// Branch pull requests merge into (default: origin's default branch, from
        /// `refs/remotes/origin/HEAD`; otherwise left unset).
        #[arg(long)]
        default_branch: Option<String>,
        /// Cloud the project runs in. Never inferred: without this flag or an answer at the
        /// prompt, the cloud is left unset.
        #[arg(long, value_enum)]
        cloud: Option<CloudArg>,
        /// Approval mode for changes Forgeway makes (default: ask).
        #[arg(long, value_enum)]
        mode: Option<ModeArg>,
        /// Infrastructure engine (default: what the repository points to, else OpenTofu).
        #[arg(long, value_enum)]
        engine: Option<EngineArg>,
        /// Root module to plan, relative to `--root` (default: the only root module found).
        #[arg(long)]
        iac_dir: Option<String>,
        /// A Dockerfile to record as a service, relative to `--root`. Repeatable.
        #[arg(long = "dockerfile", value_name = "PATH")]
        dockerfiles: Vec<String>,
        /// A compose file whose services and databases to record, relative to `--root`.
        /// Repeatable.
        #[arg(long = "compose-file", value_name = "PATH")]
        compose_files: Vec<String>,
        /// Overwrite an existing `forgeway.toml` (never one that is a symlink).
        #[arg(long)]
        force: bool,
        /// Also bootstrap `.github/workflows/forgeway.yml` wired with Dual-Fork `profile auto` and DSSE proof gating.
        #[arg(long)]
        ci: bool,
    },

    /// Compare branch vs. base on isolated sandboxes (tests, SQL/Postgres locks, speed, traces, PR report).
    #[command(visible_alias = "check")]
    Compare(Box<CompareArgs>),

    /// Create, list, or destroy isolated app and database sandboxes.
    Fork {
        #[command(subcommand)]
        action: ForkCommands,
    },

    /// Preview OpenTofu or Terraform infrastructure changes.
    #[command(hide = true)]
    Plan(Box<PlanArgs>),

    /// Check PostgreSQL migrations for locking hazards.
    SqlLint { path: PathBuf },

    /// Evaluate expand-contract migration governance and synthesize `pgroll` / `gh-ost` plans.
    #[command(hide = true)]
    MigrationGov(MigrationGovArgs),

    /// Compare base vs. change and check for regressions.
    Prove(Box<ProveArgs>),

    /// Verify a signed Ed25519 DSSE (`in-toto` v1) audit receipt.
    #[command(hide = true)]
    ReceiptVerify {
        receipt_path: PathBuf,
        #[arg(long)]
        pubkey: Option<String>,
    },

    /// Emit stock `chrome-headless-shell` deterministic flags or JS preload script.
    #[command(hide = true)]
    BrowserConfig(BrowserConfigArgs),

    /// Spawn a supervised headless Chrome/Chromium instance and run Twin-Fork pixel proof.
    #[command(hide = true)]
    BrowserProve {
        #[arg(long)]
        base: String,
        #[arg(long)]
        candidate: String,
        #[arg(long, value_delimiter = ',', default_value = "/")]
        routes: Vec<String>,
        #[arg(long, env = "FORGEWAY_BROWSER_BINARY")]
        binary: Option<String>,
        #[arg(long, default_value_t = 1_764_250_000_000)]
        epoch_ms: i64,
    },

    /// Export a `RecordedBrowserSession` JSON file into a runnable `@playwright/test` `.spec.ts` file.
    #[command(hide = true)]
    BrowserExportPlaywright(BrowserExportPlaywrightArgs),

    /// Replay a recorded browser user session N times against headless Chrome to prove determinism.
    #[command(hide = true)]
    BrowserReplaySession(BrowserReplaySessionArgs),

    /// Record HTTP traffic into a replay file.
    Record {
        #[arg(long)]
        upstream: String,
        #[arg(long, default_value = "127.0.0.1:8890")]
        bind: SocketAddr,
        #[arg(long)]
        corpus_out: PathBuf,
        #[arg(long, default_value = "recorded-corpus")]
        corpus_id: String,
        #[arg(long)]
        max_requests: Option<usize>,
    },

    /// Replay recorded HTTP traffic against a sandbox or URL.
    Replay {
        #[arg(long)]
        corpus: PathBuf,
        #[arg(long)]
        target: String,
        #[arg(long, default_value_t = 3)]
        runs: usize,
        #[arg(long)]
        fixed_clock: Option<String>,
    },

    /// Reproduce production alerts on pre-incident CoW snapshots and prove candidate fixes.
    #[command(hide = true)]
    Incident {
        #[command(subcommand)]
        action: Box<IncidentCommands>,
    },

    /// Start the HTTP/SSE Control Plane server (GitHub webhooks, OIDC JWT/JWKS auth, Postgres/SQLite job queue).
    #[command(hide = true)]
    Serve {
        #[arg(long, default_value = "127.0.0.1:8788")]
        bind: SocketAddr,
        #[arg(long, env = "FORGEWAY_WEBHOOK_SECRET")]
        webhook_secret: Option<String>,
        #[arg(long, env = "FORGEWAY_AGENT_TOKEN")]
        agent_token: Option<String>,
        #[arg(long)]
        insecure_no_auth: bool,
        #[arg(long, env = "DATABASE_URL")]
        database_url: Option<String>,
        #[arg(long)]
        postgres_ca_cert: Option<PathBuf>,
        #[arg(long)]
        postgres_insecure_notls: bool,
        #[arg(long)]
        oidc_issuer: Option<String>,
        #[arg(long)]
        oidc_audience: Option<String>,
        #[arg(long)]
        oidc_eddsa_pubkey: Option<String>,
        #[arg(long)]
        oidc_jwks_discovery: bool,
        #[arg(long)]
        oidc_ca_cert: Option<PathBuf>,
    },

    /// Run the outbound-only VPC Cluster Agent worker verifying Ed25519 job envelopes.
    #[command(hide = true)]
    Worker(Box<WorkerArgs>),

    /// Execute a GitHub Actions workflow locally with CoW step snapshots and SLSA v1.0 provenance.
    #[command(hide = true)]
    RunWorkflow(Box<RunWorkflowArgs>),

    /// Deterministically replay a recorded cloud/CI workflow bundle on any machine.
    #[command(hide = true)]
    ReplayWorkflow(ReplayWorkflowArgs),

    /// Start the Bazel Remote Execution API (REAPI v2) Content-Addressable Build Cache server.
    #[command(hide = true)]
    ReapiCache(ReapiCacheArgs),

    /// Build network-denied agent sandboxes and quarantine untrusted inputs (`GitInject` defense).
    #[command(hide = true)]
    Agent {
        #[command(subcommand)]
        action: Box<AgentCommands>,
    },

    /// Detect brownfield cloud drift and emit `0-diff` OpenTofu `import` + `resource` HCL.
    #[command(hide = true)]
    Drift(Box<DriftArgs>),

    /// Inspect and license-audit the digest-pinned Forgeway Stack Catalogue.
    #[command(hide = true)]
    Stack(StackArgs),

    /// Evaluate CEL-subset declarative policy rules against JSON documents or proof bundles.
    #[command(hide = true)]
    Policy(PolicyArgs),

    /// Execute or package fuel-metered pure-Rust WebAssembly 1.0 policy check extensions.
    #[command(hide = true)]
    WasmCheck {
        #[command(subcommand)]
        action: Box<WasmCommands>,
    },

    /// Canary SLO analysis, speculative bisecting Merge Queue, cross-language TIA, Flaky Quarantine, and `flagd` evaluation.
    #[command(hide = true)]
    Rollout {
        #[command(subcommand)]
        action: Box<RolloutCommands>,
    },

    /// Open the local web dashboard on localhost.
    Ui {
        #[arg(long, default_value = "127.0.0.1:8789")]
        bind: SocketAddr,
        #[arg(long, env = "FORGEWAY_UI_TOKEN")]
        token: Option<String>,
        #[arg(long)]
        insecure_no_auth: bool,
    },

    /// Launch the interactive `ratatui` Terminal UI (or render one frame with `--once`).
    #[command(hide = true)]
    Tui(TuiArgs),

    /// Generate cloud infrastructure manifests (AWS, GCP, Azure).
    #[command(hide = true)]
    Up(Box<UpArgs>),

    /// Render cross-cloud Kubernetes node autoscaling manifests (AWS Karpenter, GCP NAP, Azure Karpenter/NAP).
    #[command(hide = true)]
    Autoscale(AutoscaleArgs),

    /// Start the Verification Oracle MCP server for AI coding agents.
    Mcp {
        #[arg(long)]
        http: Option<SocketAddr>,
        #[arg(long, env = "FORGEWAY_MCP_TOKEN")]
        token: Option<String>,
        #[arg(long)]
        oauth_issuer: Option<String>,
        #[arg(long)]
        oauth_resource: Option<String>,
        #[arg(long)]
        oauth_audience: Option<String>,
        #[arg(long)]
        oauth_ca_cert: Option<PathBuf>,
        /// Also expose enterprise platform tools (alarms, drift, policy, canary, CI optimizer).
        #[arg(long)]
        platform_tools: bool,
        /// Also register app-only (`visibility: ["app"]`) interactive MCP App workbench tools.
        #[arg(long)]
        ui_apps: bool,
    },

    /// OTLP Telemetry Gateway, generated Perses dashboards/SLO rules, and ClickHouse DDL.
    #[command(hide = true)]
    Telemetry {
        #[command(subcommand)]
        action: Box<TelemetryCommands>,
    },

    /// Inspect, evaluate, acknowledge, or resolve active service alarms.
    #[command(hide = true)]
    Alarm {
        #[command(subcommand)]
        action: Box<AlarmCommands>,
    },

    /// Start the local AWS emulator (S3, SQS, DynamoDB, KMS, etc.).
    #[command(hide = true)]
    AwsEmulator {
        #[arg(long, default_value = "127.0.0.1:4566")]
        bind: SocketAddr,
        #[arg(long)]
        state_dir: Option<PathBuf>,
        /// Emulated AWS region (defaults to `forgeway.toml` `[aws].region`, `AWS_REGION`, or `us-east-1`).
        #[arg(long)]
        region: Option<String>,
    },

    /// Inspect or verify Ed25519-signed Forgeway Change Log entries.
    #[command(hide = true)]
    Changelog {
        #[command(subcommand)]
        action: Box<ChangelogCommands>,
    },

    /// Verify a Slack `v0` HMAC interactive callback and record PR human approval/rejection.
    #[command(hide = true)]
    SlackApprove(SlackApproveArgs),

    /// Inspect or verify tamper-evident Ed25519-signed operator, webhook, console, and MCP audit log entries.
    #[command(hide = true)]
    Audit {
        #[command(subcommand)]
        action: Box<AuditCommands>,
    },

    /// Measure branch latency, memory, routes, and machine sizing.
    Profile {
        #[command(subcommand)]
        action: ProfileCommands,
    },

    /// Bootstrap automated CI workflows (`ci init`) or empirically optimize CI pipeline critical paths (`ci optimize`).
    #[command(hide = true)]
    Ci {
        #[command(subcommand)]
        action: CiCommands,
    },

    /// Show active sandboxes and recent runs.
    Status,

    /// Check local OS, CoW filesystem, sandbox, database, and optional tool readiness.
    Doctor(doctor_cmd::DoctorArgs),

    /// Enterprise & platform operations (control plane, cloud IaC, drift, telemetry, alarms, CI, rollouts).
    Platform {
        #[command(subcommand)]
        action: Box<PlatformCommands>,
    },
}

#[derive(Debug, Args)]
struct PlanArgs {
    /// Root module to plan, relative to `--root` (default: `[iac].dir`). It must be
    /// inside the repository.
    #[arg(long)]
    dir: Option<String>,
    /// Engine to run (default: `[iac].engine`, else what the directory points to, else OpenTofu).
    #[arg(long, value_enum)]
    engine: Option<EngineArg>,
    /// Explicit path to the engine binary (overrides bare `[iac].binary` / PATH lookup).
    #[arg(long)]
    iac_binary: Option<PathBuf>,
    /// Variable file for the plan; repeat for more. Added after `[iac].var_files`, so its
    /// values win.
    #[arg(long = "var-file", value_name = "PATH")]
    var_files: Vec<PathBuf>,
    /// Backend setting for `init`, `key=value` or a file; repeat for more. Added after
    /// `[iac].backend_config`.
    #[arg(long = "backend-config", value_name = "KEY=VALUE|PATH")]
    backend_config: Vec<String>,
    /// Limit for each engine command, such as `45m` or `2h` (default: `[iac].timeout`,
    /// else 30m).
    #[arg(long)]
    timeout: Option<String>,
    /// Read a saved `show -json` plan instead of running the engine.
    #[arg(long)]
    from_json: Option<PathBuf>,
    /// Post or update the plan as a comment on this GitHub pull request. The token is read
    /// from the `GITHUB_TOKEN` environment variable.
    #[arg(long)]
    github_pr: Option<u64>,
    /// `owner/name` of the repository (default: `GITHUB_REPOSITORY`).
    #[arg(long)]
    github_repo: Option<String>,
    /// GitHub API base URL (default: `GITHUB_API_URL`, else https://api.github.com).
    #[arg(long)]
    github_api_url: Option<String>,
}

#[derive(Debug, Args)]
struct MigrationGovArgs {
    path: PathBuf,
    #[arg(long)]
    pgroll_out: Option<PathBuf>,
    #[arg(long)]
    ghost_table: Option<String>,
    #[arg(long)]
    ghost_alter: Option<String>,
}

#[derive(Debug, Args)]
struct BrowserConfigArgs {
    #[arg(long, default_value_t = 1280)]
    width: u32,
    #[arg(long, default_value_t = 720)]
    height: u32,
    #[arg(long, default_value_t = 9222)]
    port: u16,
    #[arg(long, default_value_t = 1_764_250_000_000)]
    epoch_ms: i64,
    #[arg(long)]
    preload_js: bool,
}

#[derive(Debug, Args)]
struct BrowserExportPlaywrightArgs {
    session_path: PathBuf,
    #[arg(long)]
    out: Option<PathBuf>,
}

#[derive(Debug, Args)]
struct BrowserReplaySessionArgs {
    session_path: PathBuf,
    #[arg(long)]
    origin: String,
    #[arg(long, default_value_t = 3)]
    runs: usize,
    #[arg(long, env = "FORGEWAY_BROWSER_BINARY")]
    binary: Option<String>,
}

#[derive(Debug, Args)]
struct ReplayWorkflowArgs {
    bundle_path: PathBuf,
    #[arg(long)]
    workspace: Option<PathBuf>,
    #[arg(long)]
    snapshot_root: Option<PathBuf>,
    #[arg(long)]
    resume_step: Option<usize>,
}

#[derive(Debug, Args)]
struct ReapiCacheArgs {
    #[arg(long, default_value = "127.0.0.1:8980")]
    bind: SocketAddr,
    #[arg(long)]
    storage_dir: Option<PathBuf>,
    #[arg(long)]
    read_only_untrusted: bool,
    #[arg(long, env = "FORGEWAY_REAPI_WRITE_TOKEN")]
    write_token: Option<String>,
}

#[derive(Debug, Args)]
struct StackArgs {
    #[arg(long)]
    audit: bool,
}

#[derive(Debug, Args)]
struct PolicyArgs {
    #[arg(long)]
    rules: PathBuf,
    #[arg(long)]
    input: PathBuf,
}

#[derive(Debug, Args)]
struct TuiArgs {
    #[arg(long)]
    once: bool,
    #[arg(long, value_enum, default_value_t = TabArg::Overview)]
    tab: TabArg,
    #[arg(long, default_value_t = 120)]
    width: u16,
    #[arg(long, default_value_t = 30)]
    height: u16,
}

#[derive(Debug, Args)]
struct AutoscaleArgs {
    #[arg(long, value_enum)]
    cloud: CloudArg,
    #[arg(long, default_value = "fork-pool")]
    pool_name: String,
    #[arg(long, default_value_t = 4)]
    min_vcpus: u32,
    #[arg(long, default_value_t = 64)]
    max_vcpus: u32,
    #[arg(long, value_delimiter = ',', default_value = "amd64,arm64")]
    arch: Vec<String>,
    #[arg(long)]
    no_spot: bool,
    #[arg(long)]
    no_nvme: bool,
    #[arg(long, default_value_t = 30)]
    consolidate_secs: u64,
    #[arg(long)]
    out: Option<PathBuf>,
}

#[derive(Debug, Args)]
struct SlackApproveArgs {
    payload_path: PathBuf,
    #[arg(long, env = "FORGEWAY_SLACK_SECRET")]
    secret: String,
    #[arg(long)]
    timestamp: String,
    #[arg(long)]
    signature: String,
    #[arg(long, default_value_t = 300)]
    max_skew_secs: i64,
}

#[derive(Debug, Subcommand)]
enum PlatformCommands {
    /// Preview OpenTofu or Terraform infrastructure changes (secret-redacted).
    Plan(Box<PlanArgs>),
    /// Generate cloud infrastructure manifests (AWS, GCP, Azure).
    Up(Box<UpArgs>),
    /// Render cross-cloud Kubernetes node autoscaling manifests (AWS Karpenter, GCP NAP, Azure Karpenter/NAP).
    Autoscale(AutoscaleArgs),
    /// Run the outbound-only VPC Cluster Agent worker verifying Ed25519 job envelopes.
    Worker(Box<WorkerArgs>),
    /// Execute a GitHub Actions workflow locally with CoW step snapshots and SLSA v1.0 provenance.
    RunWorkflow(Box<RunWorkflowArgs>),
    /// Deterministically replay a recorded cloud/CI workflow bundle on any machine.
    ReplayWorkflow(ReplayWorkflowArgs),
    /// Start the Bazel Remote Execution API (REAPI v2) Content-Addressable Build Cache server.
    ReapiCache(ReapiCacheArgs),
    /// Detect brownfield cloud drift and emit `0-diff` OpenTofu `import` + `resource` HCL.
    Drift(Box<DriftArgs>),
    /// Inspect and license-audit the digest-pinned Forgeway Stack Catalogue.
    Stack(StackArgs),
    /// Evaluate CEL-subset declarative policy rules against JSON documents or proof bundles.
    Policy(PolicyArgs),
    /// Evaluate expand-contract migration governance and synthesize `pgroll` / `gh-ost` plans.
    MigrationGov(MigrationGovArgs),
    /// Reproduce production alerts on pre-incident CoW snapshots and prove candidate fixes.
    Incident {
        #[command(subcommand)]
        action: Box<IncidentCommands>,
    },
    /// Build network-denied agent sandboxes and quarantine untrusted inputs (`GitInject` defense).
    Agent {
        #[command(subcommand)]
        action: Box<AgentCommands>,
    },
    /// Execute or package fuel-metered pure-Rust WebAssembly 1.0 policy check extensions.
    WasmCheck {
        #[command(subcommand)]
        action: Box<WasmCommands>,
    },
    /// Canary SLO analysis, Merge Queue, cross-language TIA, Flaky Quarantine, and `flagd`.
    Rollout {
        #[command(subcommand)]
        action: Box<RolloutCommands>,
    },
    /// OTLP Telemetry Gateway, Perses dashboards/SLO rules, and ClickHouse DDL.
    Telemetry {
        #[command(subcommand)]
        action: Box<TelemetryCommands>,
    },
    /// Inspect, evaluate, acknowledge, or resolve active service alarms.
    Alarm {
        #[command(subcommand)]
        action: Box<AlarmCommands>,
    },
    /// Inspect or verify Ed25519-signed Forgeway Change Log entries.
    Changelog {
        #[command(subcommand)]
        action: Box<ChangelogCommands>,
    },
    /// Verify a Slack `v0` HMAC interactive callback and record PR human approval/rejection.
    SlackApprove(SlackApproveArgs),
    /// Inspect or verify tamper-evident Ed25519-signed operator, webhook, console, and MCP audit logs.
    Audit {
        #[command(subcommand)]
        action: Box<AuditCommands>,
    },
    /// Bootstrap automated CI workflows (`ci init`) or optimize CI critical paths (`ci optimize`).
    Ci {
        #[command(subcommand)]
        action: Box<CiCommands>,
    },
    /// Start the local AWS emulator (S3, SQS, DynamoDB, KMS, etc.).
    AwsEmulator {
        #[arg(long, default_value = "127.0.0.1:4566")]
        bind: SocketAddr,
        #[arg(long)]
        state_dir: Option<PathBuf>,
        #[arg(long)]
        region: Option<String>,
    },
    /// Start the HTTP/SSE Control Plane server (GitHub webhooks, OIDC JWT/JWKS, job queue).
    Serve {
        #[arg(long, default_value = "127.0.0.1:8788")]
        bind: SocketAddr,
        #[arg(long, env = "FORGEWAY_WEBHOOK_SECRET")]
        webhook_secret: Option<String>,
        #[arg(long, env = "FORGEWAY_AGENT_TOKEN")]
        agent_token: Option<String>,
        #[arg(long)]
        insecure_no_auth: bool,
        #[arg(long, env = "DATABASE_URL")]
        database_url: Option<String>,
        #[arg(long)]
        postgres_ca_cert: Option<PathBuf>,
        #[arg(long)]
        postgres_insecure_notls: bool,
        #[arg(long)]
        oidc_issuer: Option<String>,
        #[arg(long)]
        oidc_audience: Option<String>,
        #[arg(long)]
        oidc_eddsa_pubkey: Option<String>,
        #[arg(long)]
        oidc_jwks_discovery: bool,
        #[arg(long)]
        oidc_ca_cert: Option<PathBuf>,
    },
    /// Launch the interactive `ratatui` Terminal UI (or render one frame with `--once`).
    Tui(TuiArgs),
    /// Verify a signed Ed25519 DSSE (`in-toto` v1) audit receipt.
    ReceiptVerify {
        receipt_path: PathBuf,
        #[arg(long)]
        pubkey: Option<String>,
    },
    /// Emit stock `chrome-headless-shell` deterministic flags or JS preload script.
    BrowserConfig(BrowserConfigArgs),
    /// Spawn a supervised headless Chrome instance and run Twin-Fork pixel proof.
    BrowserProve {
        #[arg(long)]
        base: String,
        #[arg(long)]
        candidate: String,
        #[arg(long, value_delimiter = ',', default_value = "/")]
        routes: Vec<String>,
        #[arg(long, env = "FORGEWAY_BROWSER_BINARY")]
        binary: Option<String>,
        #[arg(long, default_value_t = 1_764_250_000_000)]
        epoch_ms: i64,
    },
    /// Export a `RecordedBrowserSession` JSON file into a runnable `@playwright/test` `.spec.ts` file.
    BrowserExportPlaywright(BrowserExportPlaywrightArgs),
    /// Replay a recorded browser user session N times against headless Chrome to prove determinism.
    BrowserReplaySession(BrowserReplaySessionArgs),
}

fn unwrap_platform_command(cmd: Commands) -> Commands {
    match cmd {
        Commands::Platform { action } => match *action {
            PlatformCommands::Plan(args) => Commands::Plan(args),
            PlatformCommands::Up(args) => Commands::Up(args),
            PlatformCommands::Autoscale(args) => Commands::Autoscale(args),
            PlatformCommands::Worker(args) => Commands::Worker(args),
            PlatformCommands::RunWorkflow(args) => Commands::RunWorkflow(args),
            PlatformCommands::ReplayWorkflow(args) => Commands::ReplayWorkflow(args),
            PlatformCommands::ReapiCache(args) => Commands::ReapiCache(args),
            PlatformCommands::Drift(args) => Commands::Drift(args),
            PlatformCommands::Stack(args) => Commands::Stack(args),
            PlatformCommands::Policy(args) => Commands::Policy(args),
            PlatformCommands::MigrationGov(args) => Commands::MigrationGov(args),
            PlatformCommands::Incident { action } => Commands::Incident { action },
            PlatformCommands::Agent { action } => Commands::Agent { action },
            PlatformCommands::WasmCheck { action } => Commands::WasmCheck { action },
            PlatformCommands::Rollout { action } => Commands::Rollout { action },
            PlatformCommands::Telemetry { action } => Commands::Telemetry { action },
            PlatformCommands::Alarm { action } => Commands::Alarm { action },
            PlatformCommands::Changelog { action } => Commands::Changelog { action },
            PlatformCommands::SlackApprove(args) => Commands::SlackApprove(args),
            PlatformCommands::Audit { action } => Commands::Audit { action },
            PlatformCommands::Ci { action } => Commands::Ci { action: *action },
            PlatformCommands::AwsEmulator {
                bind,
                state_dir,
                region,
            } => Commands::AwsEmulator {
                bind,
                state_dir,
                region,
            },
            PlatformCommands::Serve {
                bind,
                webhook_secret,
                agent_token,
                insecure_no_auth,
                database_url,
                postgres_ca_cert,
                postgres_insecure_notls,
                oidc_issuer,
                oidc_audience,
                oidc_eddsa_pubkey,
                oidc_jwks_discovery,
                oidc_ca_cert,
            } => Commands::Serve {
                bind,
                webhook_secret,
                agent_token,
                insecure_no_auth,
                database_url,
                postgres_ca_cert,
                postgres_insecure_notls,
                oidc_issuer,
                oidc_audience,
                oidc_eddsa_pubkey,
                oidc_jwks_discovery,
                oidc_ca_cert,
            },
            PlatformCommands::Tui(args) => Commands::Tui(args),
            PlatformCommands::ReceiptVerify {
                receipt_path,
                pubkey,
            } => Commands::ReceiptVerify {
                receipt_path,
                pubkey,
            },
            PlatformCommands::BrowserConfig(args) => Commands::BrowserConfig(args),
            PlatformCommands::BrowserProve {
                base,
                candidate,
                routes,
                binary,
                epoch_ms,
            } => Commands::BrowserProve {
                base,
                candidate,
                routes,
                binary,
                epoch_ms,
            },
            PlatformCommands::BrowserExportPlaywright(args) => {
                Commands::BrowserExportPlaywright(args)
            }
            PlatformCommands::BrowserReplaySession(args) => Commands::BrowserReplaySession(args),
        },
        other => other,
    }
}

#[derive(Debug, Args)]
struct ProveArgs {
    #[arg(long)]
    bundle: Option<PathBuf>,
    #[arg(long)]
    corpus: Option<PathBuf>,
    #[arg(long)]
    base_a: Option<String>,
    #[arg(long)]
    base_b: Option<String>,
    #[arg(long)]
    candidate: Option<String>,
    #[arg(long)]
    plan: Option<PathBuf>,
    #[arg(long)]
    migrations: Option<PathBuf>,
    /// SQLite file path or `postgres://` / `postgresql://` DSN for live migration lock proof.
    #[arg(long)]
    live_db: Option<String>,
    #[arg(long, value_delimiter = ';')]
    workload_query: Vec<String>,
    #[arg(long)]
    measured_lock_ms: Option<u64>,
    #[arg(long, default_value = "local/repo")]
    repo: String,
    #[arg(long)]
    pr: Option<u64>,
    #[arg(long, default_value = "HEAD~1")]
    base_commit: String,
    #[arg(long, default_value = "HEAD")]
    candidate_commit: String,
    #[arg(long)]
    category: Option<String>,
    #[arg(long)]
    environment: Option<String>,
    #[arg(long, default_value = "developer")]
    actor: String,
    #[arg(long)]
    approver: Option<String>,
    #[arg(long)]
    diff_patch: Option<PathBuf>,
    #[arg(long)]
    ai_council_endpoint: Option<String>,
    #[arg(long, default_value = "openai")]
    ai_council_provider: String,
    #[arg(long, default_value = "gpt-4o")]
    ai_council_model: String,
    #[arg(long, env = "FORGEWAY_AI_COUNCIL_API_KEY")]
    ai_council_api_key: Option<String>,
    #[arg(long)]
    ai_council_ca_cert: Option<PathBuf>,
    /// Post or update the proof + AI review summary comment on this GitHub PR number.
    #[arg(long)]
    github_pr: Option<u64>,
    #[arg(long)]
    github_repo: Option<String>,
    #[arg(long)]
    github_api_url: Option<String>,
    /// When `[approval]` resolves to `auto` and all checks pass, merge `--github-pr` automatically.
    #[arg(long)]
    apply_merge: bool,
    #[arg(long)]
    comment_out: Option<PathBuf>,
    #[arg(long)]
    receipt_out: Option<PathBuf>,
}

#[derive(Debug, Subcommand)]
enum IncidentCommands {
    SnapshotRegister {
        snapshot_id: String,
        #[arg(long)]
        path: PathBuf,
        #[arg(long, default_value = "HEAD")]
        commit: String,
        #[arg(long)]
        created_at: Option<String>,
    },
    Reproduce {
        #[arg(long)]
        alert: PathBuf,
        #[arg(long)]
        corpus: PathBuf,
        #[arg(long)]
        broken: String,
        #[arg(long)]
        fix: Option<String>,
        #[arg(long)]
        fix_commit: Option<String>,
        #[arg(long, value_enum)]
        source: Option<AlertSourceArg>,
        #[arg(long, default_value = "local/repo")]
        repo: String,
        #[arg(long, default_value = "forgeway-default-salt")]
        salt: String,
        #[arg(long, default_value_t = 60)]
        margin_secs: i64,
    },
    List,
}

#[derive(Debug, Args)]
struct WorkerArgs {
    #[arg(long)]
    control_plane: String,
    #[arg(long, env = "FORGEWAY_WORKER_TOKEN")]
    token: String,
    #[arg(long)]
    pubkey: Option<String>,
    #[arg(long)]
    ca_cert: Option<PathBuf>,
    #[arg(long, default_value = "vpc-worker-1")]
    worker_id: String,
    #[arg(long)]
    once: bool,
    #[arg(long, default_value_t = 1000)]
    poll_ms: u64,
}

#[derive(Debug, Args)]
struct RunWorkflowArgs {
    workflow_path: PathBuf,
    #[arg(long)]
    job: String,
    #[arg(long)]
    workspace: Option<PathBuf>,
    #[arg(long)]
    snapshot_root: Option<PathBuf>,
    #[arg(long, default_value = "HEAD")]
    commit: String,
    #[arg(long)]
    resume_step: Option<usize>,
    #[arg(long)]
    provenance_out: Option<PathBuf>,
    #[arg(long)]
    record_bundle: Option<PathBuf>,
}

#[derive(Debug, Subcommand)]
enum AgentCommands {
    /// Emit an OS-level network-denied sandbox execution plan (`Seatbelt` / `bubblewrap` / `microvm`).
    SandboxPlan {
        #[arg(long, value_enum, default_value_t = SandboxBackendArg::Seatbelt)]
        backend: SandboxBackendArg,
        #[arg(long)]
        worktree: PathBuf,
        #[arg(required = true, num_args = 1..)]
        command: Vec<String>,
    },
    /// Execute a command inside the live OS-level network-denied sandbox (`Seatbelt` / `bubblewrap`).
    SandboxExec {
        #[arg(long, value_enum)]
        backend: Option<SandboxBackendArg>,
        #[arg(long)]
        worktree: PathBuf,
        #[arg(long, default_value_t = 30)]
        timeout_secs: u64,
        #[arg(required = true, num_args = 1..)]
        command: Vec<String>,
    },
    /// Quarantine untrusted PR/log/web input, stripping prompt-injection vectors and scrubbing PII/secrets.
    Quarantine {
        input_path: PathBuf,
        #[arg(long, default_value = "pr_diff")]
        source: String,
    },
    /// Run the multi-turn autonomous Fork-Fix-Prove-PR remediation loop inside an OS sandbox + git branch.
    RunAutonomous(Box<RunAutonomousArgs>),
}

#[derive(Debug, Args)]
struct RunAutonomousArgs {
    #[arg(long)]
    endpoint: String,
    #[arg(long, default_value = "openai")]
    provider: String,
    #[arg(long, default_value = "gpt-4o")]
    model: String,
    #[arg(long, env = "FORGEWAY_LLM_API_KEY")]
    api_key: Option<String>,
    #[arg(long)]
    ca_cert: Option<PathBuf>,
    #[arg(long)]
    task: String,
    #[arg(long, default_value = "")]
    incident_log: String,
    #[arg(long, default_value = "local/repo")]
    repo: String,
    #[arg(long, default_value = "abcdef1234567")]
    base_commit: String,
    #[arg(long, default_value_t = 6)]
    max_turns: usize,
    #[arg(long)]
    commit_git: bool,
    #[arg(long)]
    git_remote: Option<String>,
    #[arg(long)]
    github_api_url: Option<String>,
    #[arg(long, env = "GITHUB_TOKEN")]
    github_token: Option<String>,
}

#[derive(Debug, Args)]
struct DriftArgs {
    /// Cloud provider (defaults to `forgeway.toml` `[project].cloud`).
    #[arg(long, value_enum)]
    cloud: Option<CloudArg>,
    /// Offline inventory JSON path; if omitted, live read-only cloud discovery runs over HTTPS.
    #[arg(long)]
    inventory: Option<PathBuf>,
    #[arg(long)]
    live_endpoint: Option<String>,
    /// AWS region (defaults to `forgeway.toml` `[aws].region`, `AWS_REGION`, or `us-east-1`).
    #[arg(long)]
    aws_region: Option<String>,
    #[arg(long)]
    aws_access_key: Option<String>,
    #[arg(long)]
    aws_secret_key: Option<String>,
    #[arg(long)]
    gcp_project: Option<String>,
    #[arg(long, value_delimiter = ',')]
    azure_subscriptions: Vec<String>,
    #[arg(long)]
    k8s_namespace: Option<String>,
    #[arg(long)]
    bearer_token: Option<String>,
    #[arg(long)]
    ca_cert: Option<PathBuf>,
    #[arg(long)]
    tfstate: Option<PathBuf>,
    #[arg(long)]
    import_out: Option<PathBuf>,
    /// Exit with non-zero status code (2) when one or more drift findings are detected.
    #[arg(long)]
    fail_on_drift: bool,
}

#[derive(Debug, Subcommand)]
enum WasmCommands {
    /// Execute a hermetic `.wasm` or WASI Preview 1 (`--wasi`) policy check module via `wasmtime`.
    Exec {
        #[arg(long)]
        oci_dir: Option<PathBuf>,
        #[arg(long)]
        manifest: Option<PathBuf>,
        #[arg(long)]
        module: Option<PathBuf>,
        #[arg(long)]
        input: PathBuf,
        #[arg(long, default_value_t = DEFAULT_WASM_MAX_FUEL)]
        max_fuel: u64,
        #[arg(long)]
        wasi: bool,
    },
    /// Package a verified `.wasm` check extension into an OCI Image Layout v1.0 directory.
    PackageOci {
        #[arg(long)]
        manifest: PathBuf,
        #[arg(long)]
        module: PathBuf,
        #[arg(long)]
        out_dir: PathBuf,
    },
    /// Push a verified `.wasm` extension artifact to a live OCI Distribution v1.1 registry.
    PushOci {
        #[arg(long)]
        oci_ref: String,
        #[arg(long)]
        manifest: PathBuf,
        #[arg(long)]
        module: PathBuf,
        #[arg(long)]
        username: Option<String>,
        #[arg(long, env = "FORGEWAY_OCI_PASSWORD")]
        password: Option<String>,
        #[arg(long, env = "FORGEWAY_OCI_TOKEN")]
        token: Option<String>,
        #[arg(long)]
        ca_cert: Option<PathBuf>,
        #[arg(long)]
        insecure_http: bool,
    },
    /// Pull and verify a `.wasm` extension artifact from a live OCI Distribution v1.1 registry into an OCI layout directory.
    PullOci {
        #[arg(long)]
        oci_ref: String,
        #[arg(long)]
        out_dir: PathBuf,
        #[arg(long)]
        username: Option<String>,
        #[arg(long, env = "FORGEWAY_OCI_PASSWORD")]
        password: Option<String>,
        #[arg(long, env = "FORGEWAY_OCI_TOKEN")]
        token: Option<String>,
        #[arg(long)]
        ca_cert: Option<PathBuf>,
        #[arg(long)]
        insecure_http: bool,
    },
    /// Export a verified `.wasm` extension into an air-gapped `.tar.gz` OCI Image Layout bundle.
    ExportAirgap {
        #[arg(long)]
        manifest: PathBuf,
        #[arg(long)]
        module: PathBuf,
        #[arg(long)]
        archive: PathBuf,
    },
    /// Import and cryptographically verify an air-gapped `.tar.gz` OCI Image Layout bundle.
    ImportAirgap {
        #[arg(long)]
        archive: PathBuf,
        #[arg(long)]
        extract_dir: PathBuf,
    },
}

#[derive(Debug, Subcommand)]
enum RolloutCommands {
    /// Evaluate a canary SLO window (`Promote` / `Hold` / `Rollback`).
    CanaryEval { window_path: PathBuf },
    /// Serve the live `/api/v1/slo-query` endpoint for `Argo Rollouts` `provider.web` and `KEDA`.
    SloServe {
        #[arg(long, default_value = "127.0.0.1:8790")]
        bind: SocketAddr,
        #[arg(long)]
        windows_json: Option<PathBuf>,
    },
    /// Select impacted tests across Rust, TypeScript/JS, Go, and Python for changed files.
    Tia {
        #[arg(long, value_delimiter = ',')]
        changed: Vec<String>,
        #[arg(long)]
        exclude_quarantined: bool,
    },
    /// Execute test commands (`name=shell_cmd`) and auto-quarantine same-SHA flaky tests.
    TiaRun {
        #[arg(long)]
        commit: String,
        #[arg(long = "cmd")]
        commands: Vec<String>,
    },
    /// Record a canary rollback linked to its offending PR in the Release Feedback Store.
    FeedbackRecord {
        #[arg(long)]
        pr: u64,
        #[arg(long)]
        commit: String,
        #[arg(long)]
        service: String,
        #[arg(long)]
        reason: String,
        #[arg(long, value_delimiter = ',')]
        files: Vec<String>,
    },
    /// Manage the SQLite WAL Flaky-Test Quarantine Store.
    Flaky {
        #[command(subcommand)]
        action: FlakyCommands,
    },
    /// Enqueue or list items in the forge-agnostic Speculative Merge Queue.
    MergeQueue {
        #[command(subcommand)]
        action: MergeQueueCommands,
    },
    /// Evaluate `flagd` JSONLogic / `fractional` / `sem_ver` feature flags locally.
    FlagdEval {
        flags_path: PathBuf,
        #[arg(long)]
        flag: Option<String>,
        #[arg(long)]
        context: Option<String>,
    },
    /// Start the OpenFeature Remote Evaluation Protocol (OFREP) HTTP server (`/ofrep/v1/evaluate/flags`).
    FlagdServe {
        #[arg(long, default_value = "127.0.0.1:8016")]
        bind: SocketAddr,
        #[arg(long)]
        flags_path: PathBuf,
    },
}

#[derive(Debug, Subcommand)]
enum FlakyCommands {
    /// Record a test pass/fail observation on a commit (auto-quarantining same-SHA flakes).
    Observe {
        #[arg(long)]
        test_id: String,
        #[arg(long)]
        language: String,
        #[arg(long)]
        commit: String,
        #[arg(long)]
        passed: bool,
    },
    /// List all currently quarantined flaky tests.
    List,
    /// Release a test from quarantine after a deflake fix lands.
    Release { test_id: String },
}

#[derive(Debug, Subcommand)]
enum MergeQueueCommands {
    Enqueue {
        #[arg(long)]
        pr: u64,
        #[arg(long)]
        commit: String,
        #[arg(long)]
        author: String,
    },
    List,
    /// Evaluate queued PRs with speculative O(log N) bisection.
    Run {
        #[arg(long, value_delimiter = ',')]
        failing_prs: Vec<u64>,
    },
}

#[derive(Debug, Args)]
struct UpArgs {
    #[arg(long, value_enum)]
    cloud: CloudArg,
    #[arg(long, value_enum, default_value_t = EngineArg::OpenTofu)]
    engine: EngineArg,
    #[arg(long)]
    project: Option<String>,
    #[arg(long)]
    region: Option<String>,
    #[arg(long)]
    instance_type: Option<String>,
    #[arg(long)]
    k8s: bool,
    #[arg(long)]
    flux: bool,
    #[arg(long, default_value = "https://control.forgeway.internal")]
    control_plane_url: String,
    #[arg(long)]
    out: Option<PathBuf>,
    #[arg(long)]
    overwrite: bool,
    /// Commit generated IaC/GitOps files on a new branch and open a GitHub pull request.
    #[arg(long)]
    open_pr: bool,
    #[arg(long)]
    branch: Option<String>,
    #[arg(long)]
    base_branch: Option<String>,
    #[arg(long)]
    github_repo: Option<String>,
    #[arg(long)]
    github_api_url: Option<String>,
    /// Existing AWS Aurora cluster identifier to authorize for least-privilege Copy-on-Write fast cloning.
    #[arg(long)]
    aurora_cluster: Option<String>,
    /// Generate ONLY the minimal GitHub OIDC + Aurora Fast-Clone IAM module (no EC2 VPC fork pool).
    #[arg(long)]
    aurora_only: bool,
    /// Optional customer-managed KMS key ARN encrypting the source Aurora cluster.
    #[arg(long)]
    aurora_kms_key: Option<String>,
}

#[derive(Debug, Subcommand)]
enum TelemetryCommands {
    /// Start the HTTP/1.1 OTLP (JSON, Protobuf, gRPC) & PromQL Telemetry Gateway, optionally forwarding to ClickHouse.
    Gateway {
        #[arg(long, default_value = "127.0.0.1:4318")]
        bind: SocketAddr,
        #[arg(long)]
        clickhouse_url: Option<String>,
        #[arg(long, default_value = "forgeway")]
        clickhouse_db: String,
        #[arg(long)]
        clickhouse_user: Option<String>,
        #[arg(long, env = "FORGEWAY_CLICKHOUSE_PASSWORD")]
        clickhouse_password: Option<String>,
        #[arg(long)]
        clickhouse_ca_cert: Option<PathBuf>,
    },
    /// Generate zero-config Perses dashboards and SLO alert rules from `forgeway.toml` & live spans.
    Generate {
        #[arg(long, default_value_t = 0.99)]
        slo: f64,
        #[arg(long, default_value_t = 250.0)]
        p99_ms: f64,
        #[arg(long)]
        out: Option<PathBuf>,
        #[arg(long)]
        overwrite: bool,
    },
    /// Query SLO availability, latency percentiles, and metrics for a service.
    Query {
        #[arg(long)]
        service: String,
        #[arg(long, default_value_t = 500)]
        window: usize,
    },
    /// Evaluate a full PromQL query (`rate`, `histogram_quantile`, `sum by`, etc.) against local telemetry.
    Promql {
        query: String,
        #[arg(long)]
        time_ms: Option<i64>,
    },
    /// Print the production ClickHouse `MergeTree` schema DDL for unified OTel storage.
    ClickhouseDdl,
}

#[derive(Debug, Subcommand)]
enum AlarmCommands {
    /// List active (`Firing` / `Acknowledged`) or all persisted alarms.
    List {
        #[arg(long)]
        all: bool,
    },
    /// Evaluate generated SLO alert rules against the local telemetry store (and broadcast VAPID Web Push alerts).
    Eval {
        #[arg(long, default_value_t = 0.99)]
        slo: f64,
        #[arg(long, default_value_t = 250.0)]
        p99_ms: f64,
        #[arg(long, default_value = "mailto:oncall@forgeway.local")]
        push_subject: String,
        #[arg(long)]
        push_ca_cert: Option<PathBuf>,
        /// Allow loopback Web Push endpoints (`127.0.0.1` / `::1`) for local integration tests.
        #[cfg(feature = "test-utils")]
        #[arg(long, hide = true, env = "FORGEWAY_ALLOW_LOOPBACK_PUSH")]
        push_allow_loopback: bool,
    },
    /// Acknowledge a firing alarm by actor handle.
    Ack {
        alarm_id: String,
        #[arg(long)]
        by: String,
    },
    /// Resolve an open alarm manually.
    Resolve { alarm_id: String },
}

#[derive(Debug, Subcommand)]
enum ChangelogCommands {
    /// List recent signed Change Log entries.
    List {
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    /// Cryptographically verify a serialized `SignedChangeLogEntry` JSON file.
    Verify {
        entry_path: PathBuf,
        #[arg(long)]
        pubkey: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
enum AuditCommands {
    /// List recent Ed25519-signed action audit log entries across CLI, Console, Control Plane, MCP, and Slack.
    List {
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    /// Cryptographically verify a serialized `SignedActionAuditEntry` JSON file.
    Verify {
        entry_path: PathBuf,
        #[arg(long)]
        pubkey: Option<String>,
    },
}

#[tokio::main]
async fn main() -> ExitCode {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let cli = Cli::parse();
    match run(cli).await {
        Ok(code) => code,
        Err(err) => {
            eprintln!("error: {err:#}");
            ExitCode::from(1)
        }
    }
}

fn emit_active_alarm_warning_if_any(root: &Path) {
    let alarms_db = root.join(".forgeway").join("alarms.db");
    if !alarms_db.is_file() {
        return;
    }
    if let Ok(store) = AlarmStore::open(&alarms_db) {
        if let Ok(active) = store.list_active_alarms() {
            if let Some(banner) = format_cli_alarm_banner(&active) {
                eprintln!("{banner}");
            }
        }
    }
}

fn maybe_tty_spinner(enabled: bool, message: &str) -> Option<ProgressBar> {
    if !enabled || !io::stderr().is_terminal() {
        return None;
    }
    let pb = ProgressBar::new_spinner();
    if let Ok(style) = ProgressStyle::with_template("{spinner:.cyan} {msg}") {
        pb.set_style(style);
    }
    pb.set_message(message.to_string());
    pb.enable_steady_tick(Duration::from_millis(80));
    Some(pb)
}

async fn run(mut cli: Cli) -> anyhow::Result<ExitCode> {
    cli.command = unwrap_platform_command(cli.command);
    if !matches!(&cli.command, Commands::Alarm { action } if matches!(**action, AlarmCommands::Ack { .. } | AlarmCommands::Resolve { .. }))
    {
        emit_active_alarm_warning_if_any(&cli.root);
    }
    let interactive_tty =
        !cli.no_prompt && !cli.json && io::stdin().is_terminal() && io::stdout().is_terminal();

    match cli.command {
        Commands::Compare(args) => {
            let engine = ForgewayEngine::open_or_default(&cli.root)?;
            run_compare_command(&engine, *args, cli.json).await
        }

        Commands::Init {
            name,
            default_branch,
            cloud,
            mode,
            engine,
            iac_dir,
            dockerfiles,
            compose_files,
            force,
            ci,
        } => {
            let flags = InitFlags {
                name,
                default_branch,
                cloud: cloud.map(Into::into),
                engine: engine.map(Into::into),
                iac_dir,
                mode: mode.map(Into::into),
                dockerfiles,
                compose_files,
            };
            let mut prompter = InquirePrompter {
                root: cli.root.clone(),
            };
            let prompter: Option<&mut dyn Prompter> = if interactive_tty {
                Some(&mut prompter)
            } else {
                None
            };
            fw_cli::init::run(
                &cli.root,
                flags,
                force,
                prompter,
                cli.json,
                &mut io::stdout(),
            )?;
            if ci {
                let eng = ForgewayEngine::open_or_default(&cli.root)?;
                let ci_res = eng.ci_init(&fw_protocol::CiInitRequest {
                    provider: Some(fw_protocol::CiProviderKind::GithubActions),
                    workflow_path: None,
                    write: true,
                    overwrite: force,
                })?;
                if !cli.json {
                    println!("Bootstrapped CI workflow `{}`", ci_res.workflow_path);
                }
            }
            Ok(ExitCode::SUCCESS)
        }

        Commands::Fork { action } => {
            fork_cmd::handle_fork_command(&cli.root, cli.json, action).await
        }

        Commands::Plan(plan_args) => {
            let PlanArgs {
                dir,
                engine,
                iac_binary,
                var_files,
                backend_config,
                timeout,
                from_json,
                github_pr,
                github_repo,
                github_api_url,
            } = *plan_args;
            let config = match fw_cli::read_forgeway_toml_raw(&cli.root)? {
                Some((cfg_path, raw)) => {
                    IacConfig::check_keys(&raw)
                        .map_err(|e| anyhow::anyhow!("{}: {e}", cfg_path.display()))?;
                    Some(
                        ForgewayConfig::from_toml_str(&raw)
                            .map_err(|e| anyhow::anyhow!("{}: {e}", cfg_path.display()))?,
                    )
                }
                None => None,
            };
            let iac = config.as_ref().map(|c| &c.iac);
            let dir = dir
                .or_else(|| iac.map(|c| c.dir.clone()))
                .unwrap_or_else(|| ".".to_string());
            // Confined and normalised with a saved plan too, since it names the comment.
            let module = resolve_module_dir(&cli.root, Path::new(&dir))?;
            let dir = module.relative.clone();

            // Check everything the engine run needs before running anything.
            let engine_run = match &from_json {
                Some(_) => None,
                None => {
                    let timeout = match timeout.or_else(|| iac.and_then(|c| c.timeout.clone())) {
                        Some(raw) => parse_engine_timeout(&raw)?,
                        None => DEFAULT_ENGINE_TIMEOUT,
                    };
                    // Paths from forgeway.toml must stay confined inside the repository root
                    // (no absolute paths, `..`, or symlinks); explicit CLI flags remain
                    // relative to the current directory for operators.
                    let mut all_var_files: Vec<PathBuf> = Vec::new();
                    if let Some(c) = iac {
                        for f in &c.var_files {
                            all_var_files.push(fw_cli::confine_config_path_within_root(
                                &cli.root,
                                f,
                                "[iac].var_files",
                            )?);
                        }
                    }
                    all_var_files.extend(var_files);
                    if let Some(missing) = all_var_files.iter().find(|f| !f.is_file()) {
                        anyhow::bail!("variable file `{}` is not a file", missing.display());
                    }
                    // A value with `=` is a `key=value` setting, anything else a file, as
                    // the engine reads `-backend-config`; config files stay confined inside
                    // the repository root while CLI flags remain operator-controlled.
                    use fw_cloud::BackendConfig;
                    let mut all_backend_config: Vec<BackendConfig> = Vec::new();
                    if let Some(c) = iac {
                        for v in &c.backend_config {
                            if v.contains('=') {
                                all_backend_config.push(BackendConfig::Setting(v.clone()));
                            } else {
                                let confined = fw_cli::confine_config_path_within_root(
                                    &cli.root,
                                    v,
                                    "[iac].backend_config",
                                )?;
                                all_backend_config.push(BackendConfig::File(confined));
                            }
                        }
                    }
                    all_backend_config.extend(
                        backend_config
                            .iter()
                            .map(|v| BackendConfig::parse(v, Path::new(""))),
                    );
                    if let Some(BackendConfig::File(missing)) = all_backend_config
                        .iter()
                        .find(|c| matches!(c, BackendConfig::File(f) if !f.is_file()))
                    {
                        anyhow::bail!("backend config file `{}` is not a file", missing.display());
                    }
                    // Never execute arbitrary paths or scripts from `[iac].binary` in a
                    // repo-controlled `forgeway.toml`; only allow explicit `--iac-binary`
                    // on the CLI or a bare engine name (`tofu`/`terraform`) resolved via PATH.
                    let binary = match iac_binary {
                        Some(explicit) => Some(explicit),
                        None => match iac.and_then(|c| c.binary.as_deref()) {
                            Some(raw) => Some(resolve_safe_config_iac_binary(raw)?),
                            None => None,
                        },
                    };
                    Some((
                        module.path,
                        timeout,
                        all_var_files,
                        all_backend_config,
                        binary,
                    ))
                }
            };

            // Read and validate the GitHub settings before running the engine so a missing
            // or malformed setting fails fast before `init`/`plan` touch `.terraform/`.
            let github = match github_pr {
                Some(pr) => {
                    anyhow::ensure!(pr > 0, "--github-pr must be a positive pull request number");
                    let raw_repo = match github_repo {
                        Some(r) => Some(r),
                        None => std::env::var("GITHUB_REPOSITORY").ok(),
                    };
                    let repo = match raw_repo {
                        Some(r) if !r.trim().is_empty() => r,
                        _ => anyhow::bail!(
                            "--github-pr needs the repository: pass --github-repo owner/name or set GITHUB_REPOSITORY"
                        ),
                    };
                    validate_github_repo_slug(&repo)?;
                    let api = github_api_url
                        .or_else(|| std::env::var("GITHUB_API_URL").ok())
                        .filter(|u| !u.trim().is_empty())
                        .unwrap_or_else(|| "https://api.github.com".to_string());
                    let token = std::env::var("GITHUB_TOKEN")
                        .ok()
                        .filter(|t| !t.trim().is_empty())
                        .ok_or_else(|| {
                            anyhow::anyhow!("--github-pr needs a token in the GITHUB_TOKEN environment variable")
                        })?;
                    let adapter = GitHubRestAdapter::new(api, token, "forgeway-cli")?;
                    Some((adapter, repo, pr))
                }
                None => None,
            };

            let (summary, engine_label, raw_plan_json) = match from_json {
                Some(path) => {
                    let raw = fs::read_to_string(&path)?;
                    let summary = read_plan_json(&raw)?;
                    let label = match &summary.engine_version {
                        Some(v) => format!("Saved plan (engine {v})"),
                        None => "Saved plan".to_string(),
                    };
                    (summary, label, raw)
                }
                None => {
                    let (plan_dir, timeout, var_files, backend_config, binary) =
                        engine_run.expect("checked above when there is no saved plan");
                    let (chosen_engine, reason) =
                        resolve_plan_engine(engine.map(Into::into), config.as_ref(), &plan_dir)?;
                    if !cli.json {
                        eprintln!(
                            "Using {} ({}), time limit {} per command",
                            chosen_engine,
                            reason,
                            format_engine_timeout(timeout)
                        );
                    }
                    let mut driver =
                        IacWorkspaceDriver::locate(&plan_dir, chosen_engine, binary.as_deref())?
                            .with_timeout(timeout);
                    for file in var_files {
                        driver = driver.with_var_file(file)?;
                    }
                    for config in backend_config {
                        driver = driver.with_backend_config(config)?;
                    }
                    let (stop, stop_rx) = tokio::sync::watch::channel(false);
                    let driver = driver.with_stop(stop_rx);
                    let had_lock_file = driver.has_lock_file();
                    let spinner = maybe_tty_spinner(
                        !cli.no_prompt && !cli.json,
                        &format!("Running {} plan in {dir}...", chosen_engine.binary_name()),
                    );
                    let (out, signal) =
                        fw_cli::iac_setup::run_until_stop_signal(driver.plan_json(), stop).await;
                    if let Some(pb) = spinner {
                        pb.finish_and_clear();
                    }
                    if let Some(code) = signal {
                        use fw_cloud::{CloudError, StoppedPlanFile};
                        let what = match &out {
                            Err(CloudError::IacStopped { plan_file, .. }) => match plan_file {
                                StoppedPlanFile::NotMade => {
                                    "the engine was stopped before it made a plan file".to_string()
                                }
                                StoppedPlanFile::Deleted => {
                                    "the engine was stopped and the plan file deleted".to_string()
                                }
                                StoppedPlanFile::Left(dir) => format!(
                                    "the engine was stopped, but the plan file could not be \
                                     deleted: remove {}",
                                    dir.display()
                                ),
                            },
                            Ok(_) => {
                                "the engine had finished and the plan file is deleted".to_string()
                            }
                            Err(e) => format!("{e}"),
                        };
                        // The terminal may be gone (SIGHUP), so a failed write is ignored.
                        let _ = io::Write::write_fmt(
                            &mut io::stderr(),
                            format_args!("Interrupted: {what}\n"),
                        );
                        std::process::exit(code);
                    }
                    // Only `init` knows whether the module needs one: built-in providers
                    // need no lock file.
                    if !cli.json && !had_lock_file && driver.has_lock_file() {
                        eprintln!(
                            "{} init created .terraform.lock.hcl in {dir}; commit it so later \
                             runs use the same provider versions",
                            chosen_engine.binary_name()
                        );
                    }
                    let out = out?;
                    let summary = read_plan_json(&out.plan_json)?;
                    (
                        summary,
                        format!("{} {}", out.engine, out.engine_version),
                        out.plan_json,
                    )
                }
            };

            let blast_radius = fw_gate::score_plan_json(&raw_plan_json, None).ok();

            let print_json = |comment: Option<&(
                fw_forge_mcp::PullRequestInfo,
                fw_forge_mcp::CommentUpsertOutcome,
            )>|
             -> anyhow::Result<()> {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "dir": dir,
                        "engine": engine_label,
                        "plan": summary,
                        "blast_radius": blast_radius,
                        "comment": comment.map(|(pr, c)| serde_json::json!({
                            "pull_request": pr.number,
                            "comment_id": c.comment_id,
                            "created": c.created,
                            "html_url": c.html_url,
                        })),
                    }))?
                );
                io::Write::flush(&mut io::stdout())?;
                Ok(())
            };

            if !cli.json {
                println!("{engine_label} plan for {dir}\n");
                print!("{}", summary.render_text());
                if let Some(ref br) = blast_radius {
                    println!(
                        "Blast Radius: risk={:?} | destructive={} | iam/network={} | policy_passed={}",
                        br.risk_floor,
                        br.destructive_resources.len(),
                        br.iam_or_network_changes.len(),
                        br.passed_policy,
                    );
                }
                io::Write::flush(&mut io::stdout())?;
            }

            let comment = match github {
                Some((adapter, repo, pr_number)) => {
                    let post = async {
                        let pr = adapter.get_pull_request(&repo, pr_number).await?;
                        let body = render_plan_comment(&summary, &dir, &engine_label, &pr.head_sha);
                        let outcome = adapter
                            .upsert_marked_comment(
                                &repo,
                                pr_number,
                                &plan_comment_marker(&dir),
                                &body,
                            )
                            .await?;
                        Ok::<_, anyhow::Error>((pr, outcome))
                    }
                    .await;
                    match post {
                        Ok(done) => Some(done),
                        Err(err) => {
                            if cli.json {
                                let _ = print_json(None);
                            }
                            return Err(err);
                        }
                    }
                }
                None => None,
            };

            if cli.json {
                print_json(comment.as_ref())?;
            } else if let Some((pr, c)) = comment {
                let verb = if c.created { "Posted" } else { "Updated" };
                let link = c
                    .html_url
                    .unwrap_or_else(|| format!("comment {}", c.comment_id));
                println!("\n{verb} the plan on pull request #{}: {link}", pr.number);
            }
            Ok(ExitCode::SUCCESS)
        }

        Commands::SqlLint { path } => {
            let report = load_sql_lint(&path)?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!(
                    "SQL Migration Lint — files: {}, statements: {}, risk: {:?}, passed: {}",
                    report.files_checked,
                    report.statements_checked,
                    report.risk_floor,
                    report.passed
                );
                for f in &report.findings {
                    println!(
                        "  [{}] {:?} {}:{} — {}",
                        f.rule_id, f.severity, f.file, f.statement_index, f.message
                    );
                }
            }
            Ok(if report.passed {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(2)
            })
        }

        Commands::MigrationGov(MigrationGovArgs {
            path,
            pgroll_out,
            ghost_table,
            ghost_alter,
        }) => {
            let files = load_sql_files(&path)?;
            let gov = evaluate_migration_governance(&files);
            if let Some(out_path) = pgroll_out {
                if let Some((name, sql)) = files.first() {
                    let spec = generate_pgroll_migration_plan(name, sql)?;
                    fs::write(out_path, spec.to_json_pretty()?)?;
                }
            }
            let ghost_plan = match (ghost_table, ghost_alter) {
                (Some(tbl), Some(alt)) => Some(generate_ghost_command_plan(
                    "127.0.0.1",
                    "app",
                    &tbl,
                    &alt,
                    25,
                )),
                _ => None,
            };
            if cli.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "governance": gov,
                        "ghost_plan": ghost_plan,
                    }))?
                );
            } else {
                println!(
                    "Migration Governance — files: {}, violations: {}, requires_expand_contract: {}, passed: {}",
                    gov.files_checked,
                    gov.violations.len(),
                    gov.requires_expand_contract,
                    gov.passed
                );
                if let Some(gp) = ghost_plan {
                    println!("  gh-ost: {}", gp.command_line());
                }
            }
            Ok(if gov.passed {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(2)
            })
        }

        Commands::Prove(prove_args) => {
            let ProveArgs {
                bundle,
                corpus,
                base_a,
                base_b,
                candidate,
                plan,
                migrations,
                live_db,
                workload_query,
                measured_lock_ms,
                repo,
                pr,
                base_commit,
                candidate_commit,
                category,
                environment,
                actor,
                approver,
                diff_patch,
                ai_council_endpoint,
                ai_council_provider,
                ai_council_model,
                ai_council_api_key,
                ai_council_ca_cert,
                github_pr,
                github_repo,
                github_api_url,
                apply_merge,
                comment_out,
                receipt_out,
            } = *prove_args;
            let engine = ForgewayEngine::open_or_default(&cli.root)?;
            let mut input = if let Some(bundle_path) = bundle {
                let raw = fs::read_to_string(bundle_path)?;
                serde_json::from_str::<ProofBundleInput>(&raw)?
            } else {
                ProofBundleInput {
                    repo,
                    pr_number: pr,
                    base_commit,
                    candidate_commit,
                    change_category: category,
                    environment,
                    triggering_actor: actor,
                    approving_actor: approver,
                    tri_fork: None,
                    browser: None,
                    iac: None,
                    sql_lint: None,
                    external_signals: Vec::new(),
                }
            };

            if let Some(plan_path) = plan {
                let raw_plan = fs::read_to_string(plan_path)?;
                input.iac = Some(engine.plan_score(&raw_plan)?);
            }

            let mut mig_count = 0usize;
            let mut loaded_mig_files = Vec::new();
            if let Some(mig_path) = migrations {
                loaded_mig_files = load_sql_files(&mig_path)?;
                let sql_report = lint_sql_migrations(&loaded_mig_files);
                mig_count = sql_report.files_checked;
                input.sql_lint = Some(sql_report);
            }

            let mut live_db_failures: Vec<String> = Vec::new();
            let mut live_db_engine = "static".to_string();
            let live_lock_proof = if let Some(ref db_target) = live_db {
                let (eng, proof, failures) = prove_live_db_migrations(
                    db_target,
                    &loaded_mig_files,
                    &workload_query,
                    engine.config().fork.max_lock_ms,
                )
                .await?;
                live_db_engine = eng;
                live_db_failures = failures;
                Some(proof)
            } else {
                measured_lock_ms.map(|ms| {
                    let max_allowed = engine.config().fork.max_lock_ms;
                    DbLockProof {
                        migration_files_applied: mig_count,
                        max_access_exclusive_ms: ms,
                        max_allowed_lock_ms: max_allowed,
                        blocked_queries_observed: 0,
                        passed: ms <= max_allowed,
                    }
                })
            };

            let mut measured_md: Option<String> = None;
            if let Some(corpus_path) = corpus {
                let loaded_corpus = load_corpus(&corpus_path)?;
                let _ =
                    fw_cli::persist_replay_corpus_in_state_dir(engine.state_dir(), &loaded_corpus);
                let ba =
                    base_a.ok_or_else(|| anyhow::anyhow!("--base-a is required with --corpus"))?;
                let bb =
                    base_b.ok_or_else(|| anyhow::anyhow!("--base-b is required with --corpus"))?;
                let cand = candidate
                    .ok_or_else(|| anyhow::anyhow!("--candidate is required with --corpus"))?;
                let mut measured = run_trifork_proof_measured(
                    &loaded_corpus,
                    &ba,
                    &bb,
                    &cand,
                    &engine.config().replay,
                )
                .await?;
                if let Some(lock_proof) = live_lock_proof {
                    if !lock_proof.passed || !live_db_failures.is_empty() {
                        measured.report.passed = false;
                    }
                    measured.report.db_lock_proof = Some(lock_proof);
                }
                measured_md = Some(render_measured_proof_markdown(
                    &measured,
                    &input.repo,
                    input.pr_number.or(github_pr),
                ));
                input.tri_fork = Some(measured.report);
            } else if let Some(lock_proof) = live_lock_proof {
                let passed = lock_proof.passed && live_db_failures.is_empty();
                let summary = if passed {
                    format!(
                        "{live_db_engine} live migration proof passed (max_lock={}ms <= {}ms)",
                        lock_proof.max_access_exclusive_ms, lock_proof.max_allowed_lock_ms
                    )
                } else if !live_db_failures.is_empty() {
                    live_db_failures.join("; ")
                } else {
                    format!(
                        "{live_db_engine} live migration lock {}ms exceeded limit {}ms",
                        lock_proof.max_access_exclusive_ms, lock_proof.max_allowed_lock_ms
                    )
                };
                input.external_signals.push(ExternalCheckSignal {
                    source: format!("live-{live_db_engine}-lock-proof"),
                    passed,
                    raised_risk: if passed {
                        None
                    } else {
                        Some(fw_protocol::RiskLevel::High)
                    },
                    summary,
                });
            }

            let patch_str = match diff_patch {
                Some(p) => Some(fs::read_to_string(p)?),
                None => None,
            };
            let pr_num_for_github = github_pr.or(input.pr_number);
            let repo_for_github = github_repo.unwrap_or_else(|| input.repo.clone());
            let (decision, receipt, council_review, changelog_entry, mut comment_md) =
                if let Some(ep) = ai_council_endpoint {
                    let key = resolve_llm_api_key(
                        ai_council_api_key,
                        "FORGEWAY_AI_COUNCIL_API_KEY",
                        "--ai-council-api-key",
                        &ep,
                    )?;
                    let provider_kind = match ai_council_provider.to_ascii_lowercase().as_str() {
                        "anthropic" | "anthropic_messages" => AiCouncilProviderKind::Anthropic,
                        "bedrock" | "aws_bedrock" | "aws_bedrock_converse" => {
                            AiCouncilProviderKind::AwsBedrockConverse
                        }
                        "vertex" | "gcp_vertex" | "gcp_vertex_ai" => {
                            AiCouncilProviderKind::GcpVertexAi
                        }
                        _ => AiCouncilProviderKind::OpenAiCompatible,
                    };
                    let mut cfg = AiCouncilLlmConfig::new(ep, key, ai_council_model, provider_kind);
                    if let Some(ca) = ai_council_ca_cert {
                        cfg = cfg.with_root_cert_pem(fs::read(ca)?);
                    }
                    engine
                        .prove_evaluate_with_live_council(
                            input,
                            patch_str.as_deref(),
                            &cfg,
                            "Automated PR proof evaluation",
                            "Evaluated with live 3-role AI Review Council",
                        )
                        .await?
                } else {
                    engine.prove_evaluate_with_council(
                        input,
                        patch_str.as_deref(),
                        "Automated PR proof evaluation",
                        "Evaluated with 3-role AI Review Council and signed change log",
                    )?
                };

            if let Some(m_md) = measured_md {
                comment_md.push_str("\n\n");
                comment_md.push_str(&m_md);
            }

            if let Some(out_md) = comment_out {
                fs::write(out_md, &comment_md)?;
            }
            if let Some(out_rcpt) = receipt_out {
                fs::write(out_rcpt, serde_json::to_string_pretty(&receipt)?)?;
            }

            let mut merged_pr = false;
            if let Some(pr_num) = pr_num_for_github {
                if let Ok(token) = std::env::var("GITHUB_TOKEN") {
                    if !token.trim().is_empty() {
                        let api = github_api_url
                            .or_else(|| std::env::var("GITHUB_API_URL").ok())
                            .unwrap_or_else(|| "https://api.github.com".to_string());
                        let adapter = GitHubRestAdapter::new(&api, token, "forgeway/1.0")?;
                        adapter
                            .upsert_pr_proof_comment(&repo_for_github, pr_num, &comment_md)
                            .await?;
                        if apply_merge && decision.action == GateAction::AutoMergeAllowed {
                            merged_pr = adapter
                                .merge_pull_request_if_allowed(
                                    &repo_for_github,
                                    pr_num,
                                    "Forgeway automated merge (all checks passed)",
                                    &decision,
                                )
                                .await?;
                        }
                    }
                }
            }

            if cli.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "decision": decision,
                        "receipt": receipt,
                        "ai_council": council_review,
                        "changelog_entry": changelog_entry,
                        "merged_pr": merged_pr,
                        "comment_markdown": comment_md,
                    }))?
                );
            } else {
                println!("{comment_md}");
            }

            let exit = match decision.action {
                GateAction::BlockedFailedChecks | GateAction::BlockedSelfApproval => {
                    ExitCode::from(2)
                }
                GateAction::ShadowReportOnly
                | GateAction::ProposeOnly
                | GateAction::AwaitHumanApproval
                | GateAction::AutoMergeAllowed => ExitCode::SUCCESS,
            };
            Ok(exit)
        }

        Commands::ReceiptVerify {
            receipt_path,
            pubkey,
        } => {
            let engine = ForgewayEngine::open_or_default(&cli.root)?;
            let raw = fs::read_to_string(receipt_path)?;
            let receipt: SignedAuditReceipt = serde_json::from_str(&raw)?;
            let key_hex = pubkey.unwrap_or_else(|| engine.public_key_hex());
            let valid = engine.receipt_verify(&receipt, &key_hex)?;

            if cli.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "receipt_id": receipt.receipt_id,
                        "verified": valid,
                        "public_key_hex": key_hex,
                    }))?
                );
            } else if valid {
                println!(
                    "VERIFIED receipt `{}` (statement sha256: {})",
                    receipt.receipt_id, receipt.statement_sha256
                );
            } else {
                println!("INVALID receipt `{}`", receipt.receipt_id);
            }

            Ok(if valid {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(2)
            })
        }

        Commands::BrowserConfig(BrowserConfigArgs {
            width,
            height,
            port,
            epoch_ms,
            preload_js,
        }) => {
            let engine = ForgewayEngine::open_or_default(&cli.root)?;
            if preload_js {
                println!(
                    "{}",
                    build_deterministic_preload_js(engine.config().browser.seed, epoch_ms)
                );
            } else {
                let args = build_headless_chromium_args((width, height), port);
                if cli.json {
                    println!("{}", serde_json::to_string_pretty(&args)?);
                } else {
                    println!("{}", args.join(" "));
                }
            }
            Ok(ExitCode::SUCCESS)
        }

        Commands::BrowserProve {
            base,
            candidate,
            routes,
            binary,
            epoch_ms,
        } => {
            let engine = ForgewayEngine::open_or_default(&cli.root)?;
            let mut pol = engine.config().browser.clone();
            if !routes.is_empty() {
                pol.routes = routes;
            }
            pol.binary_path =
                fw_cli::resolve_safe_browser_binary(binary, pol.binary_path.as_deref(), &cli.root)?;
            let report =
                prove_routes_with_live_browser(&pol, &base, &candidate, BTreeMap::new(), epoch_ms)
                    .await?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!(
                    "Browser Proof — routes: {}, pixel_identical: {}, regressions: {}, flakes: {}, passed: {}",
                    report.routes_checked,
                    report.pixel_identical_routes,
                    report.true_regressions,
                    report.flakes_quarantined,
                    report.passed
                );
            }
            Ok(if report.passed {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(2)
            })
        }

        Commands::BrowserExportPlaywright(BrowserExportPlaywrightArgs { session_path, out }) => {
            let raw = fs::read_to_string(session_path)?;
            let session: RecordedBrowserSession = serde_json::from_str(&raw)?;
            let ts_code = export_playwright_test_ts(&session);
            if let Some(out_path) = out {
                fs::write(&out_path, &ts_code)?;
                if !cli.json {
                    println!("Wrote Playwright test to {}", out_path.display());
                }
            } else if !cli.json {
                print!("{ts_code}");
            }
            if cli.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "session_id": session.session_id,
                        "playwright_ts": ts_code,
                    }))?
                );
            }
            Ok(ExitCode::SUCCESS)
        }

        Commands::BrowserReplaySession(BrowserReplaySessionArgs {
            session_path,
            origin,
            runs,
            binary,
        }) => {
            let engine = ForgewayEngine::open_or_default(&cli.root)?;
            let raw = fs::read_to_string(session_path)?;
            let session: RecordedBrowserSession = serde_json::from_str(&raw)?;
            let mut pol = engine.config().browser.clone();
            pol.binary_path =
                fw_cli::resolve_safe_browser_binary(binary, pol.binary_path.as_deref(), &cli.root)?;
            let report = prove_session_determinism(&session, &origin, runs, &pol).await?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!(
                    "Browser Session Determinism `{}` — runs: {}, dom_identical: {}, png_identical: {}, passed: {}",
                    report.session_id,
                    report.runs,
                    report.all_dom_identical,
                    report.all_png_identical,
                    report.passed
                );
            }
            Ok(if report.passed {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(2)
            })
        }

        Commands::Record {
            upstream,
            bind,
            corpus_out,
            corpus_id,
            max_requests,
        } => {
            let handle = start_recording_proxy(bind, upstream.clone(), true).await?;
            eprintln!(
                "Forgeway recording proxy listening on http://{} -> {}",
                handle.local_addr(),
                upstream
            );
            if let Some(limit) = max_requests {
                loop {
                    if handle.snapshot_corpus(&corpus_id).exchanges.len() >= limit {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            } else {
                tokio::signal::ctrl_c().await?;
            }
            let corpus = handle.snapshot_corpus(&corpus_id);
            handle.shutdown();
            save_corpus(&corpus_out, &corpus)?;
            if cli.root.join(".forgeway").is_dir() {
                let _ = fw_cli::persist_replay_corpus_in_state_dir(
                    &cli.root.join(".forgeway"),
                    &corpus,
                );
            }
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&corpus)?);
            } else {
                println!(
                    "Recorded {} scrubbed HTTP exchange(s) to {}",
                    corpus.exchanges.len(),
                    corpus_out.display()
                );
            }
            Ok(ExitCode::SUCCESS)
        }

        Commands::Replay {
            corpus,
            target,
            runs,
            fixed_clock,
        } => {
            let loaded = load_corpus(&corpus)?;
            if cli.root.join(".forgeway").is_dir() {
                let _ = fw_cli::persist_replay_corpus_in_state_dir(
                    &cli.root.join(".forgeway"),
                    &loaded,
                );
            }
            let report =
                replay_corpus_repeatedly(&loaded, &target, runs, fixed_clock.as_deref()).await?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!(
                    "Replay `{}` against {} — {}/{} identical runs (p50={} ms, p95={} ms, all_identical={})",
                    loaded.corpus_id,
                    target,
                    report.identical_runs,
                    report.runs,
                    report.p50_ms,
                    report.p95_ms,
                    report.all_identical
                );
            }
            Ok(if report.all_identical {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(2)
            })
        }

        Commands::Incident { action } => {
            let engine = ForgewayEngine::open_or_default(&cli.root)?;
            match *action {
                IncidentCommands::SnapshotRegister {
                    snapshot_id,
                    path,
                    commit,
                    created_at,
                } => {
                    let entry = GoldenSnapshotEntry {
                        snapshot_id,
                        created_at_utc: created_at.unwrap_or_else(now_utc_rfc3339),
                        path: path.to_string_lossy().into_owned(),
                        commit_sha: commit,
                    };
                    engine.incident_store().register_snapshot(&entry)?;
                    if cli.json {
                        println!("{}", serde_json::to_string_pretty(&entry)?);
                    } else {
                        println!(
                            "Registered Golden Snapshot `{}` at {} ({})",
                            entry.snapshot_id, entry.path, entry.created_at_utc
                        );
                    }
                    Ok(ExitCode::SUCCESS)
                }
                IncidentCommands::Reproduce {
                    alert,
                    corpus,
                    broken,
                    fix,
                    fix_commit,
                    source,
                    repo,
                    salt,
                    margin_secs,
                } => {
                    let raw_alert = fs::read_to_string(alert)?;
                    let parsed_alert = parse_alert_webhook(source.map(Into::into), &raw_alert)?;
                    let loaded_corpus = load_corpus(&corpus)?;
                    let fork_target_root = engine.state_dir().join("forks");
                    fs::create_dir_all(&fork_target_root)?;

                    let req = IncidentReproRequest {
                        alert: parsed_alert,
                        corpus: loaded_corpus,
                        broken_origin: broken,
                        candidate_fix_origin: fix,
                        candidate_fix_commit: fix_commit,
                        repo,
                        fork_target_root,
                        mask_salt: salt,
                        safety_margin_secs: margin_secs,
                    };

                    let (report, receipt_opt) = reproduce_and_prove_incident(
                        engine.fork_manager(),
                        engine.incident_store(),
                        engine.signer(),
                        engine.config(),
                        req,
                    )
                    .await?;

                    if let Some(ref rcpt) = receipt_opt {
                        engine.store().save_receipt(rcpt)?;
                    }

                    if cli.json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&serde_json::json!({
                                "incident": report,
                                "receipt": receipt_opt,
                            }))?
                        );
                    } else {
                        println!(
                            "Incident `{}` status: {:?} (5xx: {} -> {:?})",
                            report.incident_id,
                            report.status,
                            report.before_5xx_count,
                            report.after_5xx_count
                        );
                        if let Some(ref body) = report.pr_body_markdown {
                            println!("\n{body}");
                        }
                    }

                    Ok(match report.status {
                        IncidentReproStatus::FixFailed => ExitCode::from(2),
                        _ => ExitCode::SUCCESS,
                    })
                }
                IncidentCommands::List => {
                    let list = engine.incident_store().list_incidents(50)?;
                    if cli.json {
                        println!("{}", serde_json::to_string_pretty(&list)?);
                    } else if list.is_empty() {
                        println!("No recorded incidents.");
                    } else {
                        for inc in list {
                            println!(
                                "{}  {:?}  {}  (5xx: {} -> {:?})",
                                inc.incident_id,
                                inc.status,
                                inc.alert.service,
                                inc.before_5xx_count,
                                inc.after_5xx_count
                            );
                        }
                    }
                    Ok(ExitCode::SUCCESS)
                }
            }
        }

        Commands::Serve {
            bind,
            webhook_secret,
            agent_token,
            insecure_no_auth,
            database_url,
            postgres_ca_cert,
            postgres_insecure_notls,
            oidc_issuer,
            oidc_audience,
            oidc_eddsa_pubkey,
            oidc_jwks_discovery,
            oidc_ca_cert,
        } => {
            let oidc_issuer = oidc_issuer
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let oidc_audience = oidc_audience
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            if oidc_issuer.is_some() != oidc_audience.is_some() {
                anyhow::bail!("--oidc-issuer and --oidc-audience must both be provided together");
            }
            let has_wh_secret = webhook_secret
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty());
            let has_ag_token = agent_token.as_deref().is_some_and(|s| !s.trim().is_empty());
            if !has_wh_secret || !has_ag_token {
                if !insecure_no_auth {
                    anyhow::bail!(
                        "`forgeway serve` requires both --webhook-secret and --agent-token unless --insecure-no-auth is set"
                    );
                }
                if !bind.ip().is_loopback() {
                    anyhow::bail!(
                        "`forgeway serve --insecure-no-auth` is only permitted on loopback bind addresses (127.0.0.1 or ::1); provide --webhook-secret and --agent-token to bind on `{bind}`"
                    );
                }
            }
            let engine = ForgewayEngine::open_or_default(&cli.root)?;
            let cp_cfg = ControlPlaneConfig {
                webhook_secret: webhook_secret.map(|s| s.into_bytes()),
                agent_bearer_token: agent_token,
            };
            let mut server = ControlPlaneServer::new(
                Arc::clone(engine.job_queue()),
                engine.store_arc(),
                Arc::new(engine.cluster_job_signer()),
                cp_cfg,
            )
            .with_insecure_no_auth(insecure_no_auth)
            .with_project_metadata(
                engine.config().project.name.clone(),
                engine.config().approval.mode,
            )
            .with_forgeway_config(engine.config().clone())
            .with_repo_root(engine.root_dir().to_path_buf())
            .with_audit_store(Arc::clone(engine.audit_store()), engine.signer().clone())
            .with_telemetry_store(Arc::clone(engine.telemetry_store()))
            .with_alarm_store(Arc::clone(engine.alarm_store()))
            .with_incident_store(Arc::clone(engine.incident_store()))
            .with_push_store(Arc::clone(engine.push_store()))
            .with_vapid_keys(engine.vapid_keys().clone());
            if let Some(pg_url) =
                database_url.or_else(|| std::env::var("FORGEWAY_DATABASE_URL").ok())
            {
                let pg_ca_pem = match postgres_ca_cert {
                    Some(ca_path) => Some(fs::read(ca_path)?),
                    None => None,
                };
                let pg_store = PostgresControlStore::connect(
                    &pg_url,
                    pg_ca_pem.as_deref(),
                    postgres_insecure_notls,
                )
                .await?;
                pg_store.ensure_schema().await?;
                server = server
                    .with_postgres_store(Arc::new(pg_store))
                    .with_postgres_audit_signer(engine.signer().clone());
            }
            if let (Some(issuer), Some(audience)) = (oidc_issuer, oidc_audience) {
                if oidc_jwks_discovery {
                    let mut verifier = OidcJwksVerifier::new(issuer, audience)?;
                    if let Some(ca_path) = oidc_ca_cert {
                        let pem = fs::read(ca_path)?;
                        verifier = verifier.with_root_certificate_pem(&pem)?;
                    }
                    server = server.with_jwks_verifier(Arc::new(verifier));
                } else {
                    let pubkey = oidc_eddsa_pubkey.unwrap_or_else(|| engine.public_key_hex());
                    server = server.with_oidc_config(OidcConfig::eddsa(issuer, audience, pubkey));
                }
            }
            let server = Arc::new(server);
            let handle = server.start_http_server(bind).await?;
            eprintln!(
                "Forgeway Control Plane listening on http://{}",
                handle.local_addr()
            );
            tokio::signal::ctrl_c().await?;
            handle.shutdown().await;
            Ok(ExitCode::SUCCESS)
        }

        Commands::Worker(w_args) => {
            let WorkerArgs {
                control_plane,
                token,
                pubkey,
                ca_cert,
                worker_id,
                once,
                poll_ms,
            } = *w_args;
            let engine = ForgewayEngine::open_or_default(&cli.root)?;
            let pinned_key = pubkey.unwrap_or_else(|| engine.public_key_hex());
            let w_cfg = WorkerConfig {
                worker_id,
                control_plane_origin: control_plane,
                agent_bearer_token: token,
                pinned_control_plane_pubkey_hex: pinned_key,
                work_root: engine.state_dir().join("worker"),
                forgeway_config: engine.config().clone(),
            };
            let worker = if let Some(ca_path) = ca_cert {
                let pem = fs::read(ca_path)?;
                ClusterAgentWorker::new(
                    w_cfg.with_root_certificate_pem(&pem),
                    engine.signer().clone(),
                    engine.store_arc(),
                )?
                .with_incident_store(Arc::clone(engine.incident_store()))
            } else {
                ClusterAgentWorker::new(w_cfg, engine.signer().clone(), engine.store_arc())?
                    .with_incident_store(Arc::clone(engine.incident_store()))
            };

            if once {
                let outcome = worker.poll_and_execute_once().await?;
                if cli.json {
                    println!("{}", serde_json::to_string_pretty(&outcome)?);
                } else if let Some(ref res) = outcome {
                    println!(
                        "Worker executed job `{}` — envelope_verified: {}, succeeded: {} ({})",
                        res.job_id, res.envelope_verified, res.succeeded, res.detail
                    );
                } else {
                    println!("No pending jobs in queue.");
                }
                let ok = outcome
                    .as_ref()
                    .is_none_or(|o| o.envelope_verified && o.succeeded);
                Ok(if ok {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::from(2)
                })
            } else {
                let (tx, rx) = tokio::sync::watch::channel(false);
                tokio::spawn(async move {
                    let _ = tokio::signal::ctrl_c().await;
                    let _ = tx.send(true);
                });
                let processed = worker
                    .run_daemon_loop(Duration::from_millis(poll_ms), rx)
                    .await?;
                if !cli.json {
                    println!("Worker exited cleanly after processing {processed} jobs.");
                }
                Ok(ExitCode::SUCCESS)
            }
        }

        Commands::RunWorkflow(rw) => {
            let RunWorkflowArgs {
                workflow_path,
                job,
                workspace,
                snapshot_root,
                commit,
                resume_step,
                provenance_out,
                record_bundle,
            } = *rw;
            let engine = ForgewayEngine::open_or_default(&cli.root)?;
            let raw_wf = fs::read_to_string(&workflow_path)?;
            let wf = parse_workflow_str(&raw_wf)?;
            let ws_dir = workspace.unwrap_or_else(|| cli.root.clone());
            let snap_dir = match snapshot_root {
                Some(explicit) => explicit,
                None => {
                    let ws_canon = fs::canonicalize(&ws_dir).unwrap_or_else(|_| ws_dir.clone());
                    let state_canon = fs::canonicalize(engine.state_dir())
                        .unwrap_or_else(|_| engine.state_dir().to_path_buf());
                    let default_state_snap = state_canon.join("workflow-snapshots");
                    if default_state_snap.starts_with(&ws_canon)
                        || state_canon.starts_with(&ws_canon)
                    {
                        let safe_job = sanitize_cloud_name(&job);
                        let ws_hash =
                            &fw_protocol::sha256_hex(ws_canon.to_string_lossy().as_bytes())[..12];
                        let base_parent = ws_canon
                            .parent()
                            .filter(|p| !p.as_os_str().is_empty())
                            .unwrap_or(Path::new("."));
                        let dir = base_parent
                            .join(format!(".forgeway-wf-snapshots-{ws_hash}"))
                            .join(safe_job);
                        if let Ok(meta) = fs::symlink_metadata(&dir) {
                            if meta.file_type().is_symlink() {
                                anyhow::bail!(
                                    "refusing to use symlinked workflow snapshot dir {}",
                                    dir.display()
                                );
                            }
                        }
                        fs::create_dir_all(&dir)?;
                        #[cfg(unix)]
                        {
                            use std::os::unix::fs::PermissionsExt;
                            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
                        }
                        dir
                    } else {
                        default_state_snap
                    }
                }
            };

            let report = if let Some(bundle_out) = record_bundle {
                if resume_step.is_some() {
                    return Err(anyhow::anyhow!(
                        "--resume-step cannot be combined with --record-bundle; record a full bundle first, then pass --resume-step to `replay-workflow` or `run-workflow`"
                    ));
                }
                let env_map: BTreeMap<String, String> = std::env::vars().collect();
                let runtime = IsolationRuntimeSpec::new(
                    detect_preferred_local_runtime(),
                    PinnedImageDigest::from_manifest_bytes(b"forgeway-runner-v1"),
                    2,
                    2048,
                    true,
                )?;
                let (rep, bundle) = record_workflow_job_run(
                    &WorkflowRecordRequest {
                        workflow_yaml: raw_wf,
                        job_id: job.clone(),
                        commit_sha: commit.clone(),
                        runtime,
                        inputs: BTreeMap::new(),
                        env: env_map,
                        secrets: BTreeMap::new(),
                        cache_entries: BTreeMap::new(),
                        workspace_dir: ws_dir,
                        snapshot_root: snap_dir,
                    },
                    Some(engine.signer()),
                )
                .await?;
                bundle.save_to_file(&bundle_out)?;
                rep
            } else {
                execute_workflow_job(
                    &wf,
                    &job,
                    &ws_dir,
                    &snap_dir,
                    &commit,
                    resume_step,
                    Some(engine.signer()),
                )
                .await?
            };

            if let (Some(out_path), Some(ref env)) = (provenance_out, &report.slsa_provenance_dsse)
            {
                fs::write(out_path, serde_json::to_string_pretty(env)?)?;
            }

            if cli.json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!(
                    "Workflow `{}` job `{}` — passed: {} ({} steps)",
                    report.workflow_name,
                    report.job_id,
                    report.passed,
                    report.steps.len()
                );
            }
            Ok(if report.passed {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(2)
            })
        }

        Commands::ReplayWorkflow(ReplayWorkflowArgs {
            bundle_path,
            workspace,
            snapshot_root,
            resume_step,
        }) => {
            let engine = ForgewayEngine::open_or_default(&cli.root)?;
            let bundle = RecordedWorkflowBundle::load_from_file(&bundle_path)?;
            let replay_ws =
                workspace.unwrap_or_else(|| engine.state_dir().join("workflow-replay-ws"));
            fs::create_dir_all(&replay_ws)?;
            let snap_dir =
                snapshot_root.unwrap_or_else(|| engine.state_dir().join("workflow-replay-snaps"));
            fs::create_dir_all(&snap_dir)?;
            let ver = replay_recorded_workflow_job(
                &bundle,
                &replay_ws,
                &snap_dir,
                resume_step,
                Some(engine.signer()),
            )
            .await?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&ver)?);
            } else {
                println!(
                    "Replayed workflow `{}` — deterministic_match: {}, steps_matched: {}, digest_matched: {}",
                    ver.recording_id,
                    ver.deterministic_match,
                    ver.step_outcomes_matched,
                    ver.workspace_digest_matched
                );
            }
            Ok(if ver.deterministic_match && ver.replay_report.passed {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(2)
            })
        }

        Commands::ReapiCache(ReapiCacheArgs {
            bind,
            storage_dir,
            read_only_untrusted,
            write_token,
        }) => {
            let engine = ForgewayEngine::open_or_default(&cli.root)?;
            let dir = storage_dir.unwrap_or_else(|| engine.state_dir().join("reapi-cache"));
            fs::create_dir_all(&dir)?;
            let mut cfg =
                ReapiCacheConfig::new(dir).with_read_only_for_untrusted(read_only_untrusted);
            if let Some(tok) = write_token {
                cfg = cfg.with_write_auth_token(tok);
            }
            let handle = ReapiCacheServer::new(cfg).start(bind).await?;
            eprintln!(
                "Forgeway Bazel REAPI v2 Cache server listening on {}",
                handle.base_url()
            );
            tokio::signal::ctrl_c().await?;
            handle.shutdown().await;
            Ok(ExitCode::SUCCESS)
        }

        Commands::Agent { action } => match *action {
            AgentCommands::SandboxPlan {
                backend,
                worktree,
                command,
            } => {
                let env_map: BTreeMap<String, String> = std::env::vars().collect();
                let plan = build_sandbox_command(backend.into(), &worktree, &command, &env_map)?;
                if cli.json {
                    println!("{}", serde_json::to_string_pretty(&plan)?);
                } else {
                    println!(
                        "Sandbox ({:?}, network_denied={}): {} {}",
                        plan.backend,
                        plan.network_denied,
                        plan.program,
                        plan.args.join(" ")
                    );
                }
                Ok(ExitCode::SUCCESS)
            }
            AgentCommands::SandboxExec {
                backend,
                worktree,
                timeout_secs,
                command,
            } => {
                let env_map: BTreeMap<String, String> = std::env::vars().collect();
                let resolved_backend = backend
                    .map(Into::into)
                    .unwrap_or_else(default_host_sandbox_backend);
                let result = run_command_in_sandbox(
                    resolved_backend,
                    &worktree,
                    &command,
                    &env_map,
                    Duration::from_secs(timeout_secs),
                )
                .await?;
                if cli.json {
                    println!("{}", serde_json::to_string_pretty(&result)?);
                } else {
                    if !result.stdout_utf8.is_empty() {
                        print!("{}", result.stdout_utf8);
                    }
                    if !result.stderr_utf8.is_empty() {
                        eprint!("{}", result.stderr_utf8);
                    }
                }
                Ok(if result.succeeded() {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::from(2)
                })
            }
            AgentCommands::Quarantine { input_path, source } => {
                let raw = fs::read_to_string(input_path)?;
                let quarantined = quarantine_untrusted_data(&source, &raw);
                if cli.json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "nonce": quarantined.nonce,
                            "injection_attempts_stripped": quarantined.injection_attempts_stripped,
                            "pii_redacted_count": quarantined.pii_redacted_count,
                            "tagged_block": quarantined.tagged_block,
                        }))?
                    );
                } else {
                    println!("{}", quarantined.tagged_block);
                }
                Ok(ExitCode::SUCCESS)
            }
            AgentCommands::RunAutonomous(run_args) => {
                let RunAutonomousArgs {
                    endpoint,
                    provider,
                    model,
                    api_key,
                    ca_cert,
                    task,
                    incident_log,
                    repo,
                    base_commit,
                    max_turns,
                    commit_git,
                    git_remote,
                    github_api_url,
                    github_token,
                } = *run_args;
                let engine = ForgewayEngine::open_or_default(&cli.root)?;
                let key =
                    resolve_llm_api_key(api_key, "FORGEWAY_LLM_API_KEY", "--api-key", &endpoint)?;
                let ca_bytes = match ca_cert {
                    Some(p) => Some(fs::read(p)?),
                    None => None,
                };
                let mut gw = ModelGateway::new(&endpoint, key)?;
                if let Some(ref pem) = ca_bytes {
                    gw = gw.with_root_certificate_pem(pem)?;
                }
                let prov = match provider.to_ascii_lowercase().as_str() {
                    "anthropic" => ModelProvider::Anthropic,
                    "bedrock" => ModelProvider::Bedrock,
                    "vertex" => ModelProvider::Vertex,
                    _ => ModelProvider::OpenAi,
                };
                let base_policy = TrustedAgentPolicy::from_explicit_config(
                    &base_commit,
                    engine.config().clone(),
                    "Fix the reported bug with minimal surface area and prove it in the sandbox.",
                )?;
                let forge_opt = match (github_api_url, github_token) {
                    (Some(url), Some(tok)) => {
                        let mut f = HttpsGitHubForgeAdapter::new(url, tok, "forgeway-agent/1.0")?;
                        if let Some(ref pem) = ca_bytes {
                            f = f.with_root_certificate_pem(pem)?;
                        }
                        Some(f)
                    }
                    _ => None,
                };
                let fork_state = engine.state_dir().join("agent-fork-meta");
                let canonical_root = cli.root.canonicalize()?;
                let root_hash =
                    &fw_protocol::sha256_hex(canonical_root.to_string_lossy().as_bytes())[..12];
                let fork_target = canonical_root
                    .parent()
                    .unwrap_or(Path::new("/tmp"))
                    .join(format!(".forgeway-agent-forks-{root_hash}"));
                if let Ok(meta) = fs::symlink_metadata(&fork_target) {
                    if meta.file_type().is_symlink() {
                        anyhow::bail!(
                            "refusing symlinked agent fork target {}",
                            fork_target.display()
                        );
                    }
                }
                fs::create_dir_all(&fork_state)?;
                fs::create_dir_all(&fork_target)?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    fs::set_permissions(&fork_target, fs::Permissions::from_mode(0o700))?;
                }
                let forge_ref = forge_opt
                    .as_ref()
                    .map(|f| f as &dyn fw_forge_mcp::ForgeAdapter);
                let outcome = run_multiturn_autonomous_agent(MultiTurnAgentRequest {
                    session_id: format!("cli-{}", now_utc_rfc3339()),
                    repo,
                    base_policy,
                    change_category: Some("bugfix".to_string()),
                    environment: Some("staging".to_string()),
                    source_repo_dir: cli.root.clone(),
                    fork_state_dir: fork_state,
                    fork_target_root: fork_target,
                    incident_source_kind: "otel_alarm".to_string(),
                    incident_logs_or_diff: incident_log,
                    user_task: task,
                    gateway: &gw,
                    provider: prov,
                    model,
                    max_tokens: 2048,
                    max_turns,
                    sandbox_backend: default_host_sandbox_backend(),
                    sandbox_env: std::env::vars().collect(),
                    sandbox_timeout: Duration::from_secs(30),
                    required_verification_command: None,
                    commit_in_git: commit_git,
                    git_author_name: "Forgeway Agent".to_string(),
                    git_author_email: "agent@forgeway.local".to_string(),
                    git_remote,
                    forge: forge_ref,
                })
                .await?;
                if cli.json {
                    println!("{}", serde_json::to_string_pretty(&outcome)?);
                } else {
                    println!(
                        "Autonomous remediation completed in {} turn(s) -> branch `{}` ({:?})",
                        outcome.turns_used, outcome.proposed_branch, outcome.disposition
                    );
                }
                Ok(ExitCode::SUCCESS)
            }
        },

        Commands::Drift(d_args) => {
            let DriftArgs {
                cloud,
                inventory,
                live_endpoint,
                aws_region,
                aws_access_key,
                aws_secret_key,
                gcp_project,
                azure_subscriptions,
                k8s_namespace,
                bearer_token,
                ca_cert,
                tfstate,
                import_out,
                fail_on_drift,
            } = *d_args;
            let loaded_cfg = fw_cli::read_forgeway_toml_raw(&cli.root)?
                .map(|(p, raw)| {
                    ForgewayConfig::from_toml_str(&raw)
                        .map_err(|e| anyhow::anyhow!("{}: {e}", p.display()))
                })
                .transpose()?;
            let resolved_cloud: CloudProvider = cloud
                .map(CloudProvider::from)
                .or_else(|| loaded_cfg.as_ref().and_then(|c| c.project.cloud))
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "cloud provider is required: pass --cloud <aws|gcp|azure> or set `[project].cloud` in forgeway.toml"
                    )
                })?;
            let resolved_aws_region = aws_region
                .filter(|s| !s.trim().is_empty())
                .or_else(|| {
                    loaded_cfg
                        .as_ref()
                        .and_then(|c| c.aws.region.clone())
                        .filter(|s| !s.trim().is_empty())
                })
                .or_else(|| {
                    std::env::var("AWS_REGION")
                        .ok()
                        .filter(|s| !s.trim().is_empty())
                })
                .or_else(|| {
                    std::env::var("AWS_DEFAULT_REGION")
                        .ok()
                        .filter(|s| !s.trim().is_empty())
                })
                .unwrap_or_else(|| "us-east-1".to_string());
            let ca_pem = match ca_cert {
                Some(ref p) => Some(fs::read(p)?),
                None => None,
            };
            let parsed_inv = if let Some(inv_path) = inventory {
                let raw_inv = fs::read_to_string(inv_path)?;
                parse_cloud_inventory_json(&raw_inv)?
            } else if let Some(ns) = k8s_namespace {
                let api_url = live_endpoint
                    .clone()
                    .or_else(|| std::env::var("KUBERNETES_SERVER_URL").ok())
                    .unwrap_or_else(|| "https://kubernetes.default.svc".to_string());
                let tok = bearer_token
                    .or_else(|| std::env::var("FORGEWAY_CLOUD_BEARER_TOKEN").ok())
                    .unwrap_or_default();
                let mut client = KubernetesDiscoveryClient::new(api_url, tok);
                if let Some(ref pem) = ca_pem {
                    client = client.with_root_certificate_pem(pem)?;
                }
                client.discover_namespace(&ns).await?
            } else {
                match resolved_cloud {
                    CloudProvider::Aws => {
                        let ak = aws_access_key
                            .or_else(|| std::env::var("AWS_ACCESS_KEY_ID").ok())
                            .ok_or_else(|| {
                                anyhow::anyhow!("AWS live discovery requires --aws-access-key or AWS_ACCESS_KEY_ID")
                            })?;
                        let sk = aws_secret_key
                            .or_else(|| std::env::var("AWS_SECRET_ACCESS_KEY").ok())
                            .ok_or_else(|| {
                                anyhow::anyhow!("AWS live discovery requires --aws-secret-key or AWS_SECRET_ACCESS_KEY")
                            })?;
                        let sess = std::env::var("AWS_SESSION_TOKEN").ok();
                        let mut client = AwsLiveDiscoveryClient::new(
                            AwsCredentials::new(ak, sk, sess),
                            resolved_aws_region,
                        );
                        if let Some(ref ep) = live_endpoint {
                            client = client.with_endpoints(ep.clone(), ep.clone());
                        }
                        if let Some(ref pem) = ca_pem {
                            client = client.with_root_certificate_pem(pem)?;
                        }
                        client.discover_all().await?
                    }
                    CloudProvider::Gcp => {
                        let proj = gcp_project
                            .or_else(|| std::env::var("GOOGLE_CLOUD_PROJECT").ok())
                            .ok_or_else(|| {
                                anyhow::anyhow!("GCP live discovery requires --gcp-project or GOOGLE_CLOUD_PROJECT")
                            })?;
                        let tok = bearer_token
                            .or_else(|| std::env::var("FORGEWAY_CLOUD_BEARER_TOKEN").ok())
                            .ok_or_else(|| {
                                anyhow::anyhow!("GCP live discovery requires --bearer-token or FORGEWAY_CLOUD_BEARER_TOKEN")
                            })?;
                        let mut client = GcpLiveDiscoveryClient::new(proj, tok);
                        if let Some(ref ep) = live_endpoint {
                            client = client.with_base_url(ep.clone());
                        }
                        if let Some(ref pem) = ca_pem {
                            client = client.with_root_certificate_pem(pem)?;
                        }
                        client.discover_cloud_assets().await?
                    }
                    CloudProvider::Azure => {
                        let subs = if azure_subscriptions.is_empty() {
                            std::env::var("AZURE_SUBSCRIPTION_ID")
                                .ok()
                                .map(|s| vec![s])
                                .unwrap_or_default()
                        } else {
                            azure_subscriptions
                        };
                        let tok = bearer_token
                            .or_else(|| std::env::var("FORGEWAY_CLOUD_BEARER_TOKEN").ok())
                            .ok_or_else(|| {
                                anyhow::anyhow!("Azure live discovery requires --bearer-token or FORGEWAY_CLOUD_BEARER_TOKEN")
                            })?;
                        let mut client = AzureLiveDiscoveryClient::new(subs, tok);
                        if let Some(ref ep) = live_endpoint {
                            client = client.with_base_url(ep.clone());
                        }
                        if let Some(ref pem) = ca_pem {
                            client = client.with_root_certificate_pem(pem)?;
                        }
                        client.discover_resources().await?
                    }
                }
            };
            let raw_state = match tfstate {
                Some(p) => Some(fs::read_to_string(p)?),
                None => None,
            };
            let report = detect_drift_and_generate_imports(
                resolved_cloud,
                &parsed_inv,
                raw_state.as_deref(),
            )?;

            if let Some(out_hcl) = import_out {
                fs::write(out_hcl, &report.generated_import_hcl)?;
            }

            if cli.json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!(
                    "Cloud Drift ({:?}) — scanned: {}, findings: {}, zero_diff_ready: {}",
                    report.provider,
                    report.scanned_resources,
                    report.findings.len(),
                    report.zero_diff_ready
                );
                if !report.generated_import_hcl.is_empty() {
                    println!("\n{}", report.generated_import_hcl);
                }
            }
            Ok(if fail_on_drift && !report.findings.is_empty() {
                ExitCode::from(2)
            } else {
                ExitCode::SUCCESS
            })
        }

        Commands::Stack(StackArgs { audit }) => {
            let entries = builtin_stack_catalogue();
            if audit {
                audit_catalogue_entries(&entries)?;
            }
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&entries)?);
            } else {
                println!(
                    "Forgeway Stack Catalogue ({} digest-pinned components):",
                    entries.len()
                );
                for c in &entries {
                    println!(
                        "  [{:<24}] {:<22} {:<10} ({})",
                        c.layer, c.name, c.version, c.spdx_license
                    );
                }
            }
            Ok(ExitCode::SUCCESS)
        }

        Commands::Policy(PolicyArgs { rules, input }) => {
            let raw_rules = fs::read_to_string(rules)?;
            let parsed_rules: Vec<PolicyRule> = serde_json::from_str(&raw_rules)?;
            let raw_doc = fs::read_to_string(input)?;
            let parsed_doc: serde_json::Value = serde_json::from_str(&raw_doc)?;
            let eval = evaluate_policies(&parsed_rules, &parsed_doc)?;

            if cli.json {
                println!("{}", serde_json::to_string_pretty(&eval)?);
            } else {
                println!(
                    "Policy Evaluation — checked: {}, passed: {}, max_severity: {:?}",
                    eval.rules_checked, eval.passed, eval.max_severity
                );
                for v in &eval.violations {
                    println!("  [{}] {:?} — {}", v.rule_id, v.severity, v.description);
                }
            }
            Ok(if eval.passed {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(2)
            })
        }

        Commands::WasmCheck { action } => match *action {
            WasmCommands::Exec {
                oci_dir,
                manifest,
                module,
                input,
                max_fuel,
                wasi,
            } => {
                let (ext_manifest, wasm_bytes) = if let Some(dir) = oci_dir {
                    load_wasm_oci_layout(&dir)?
                } else {
                    let m_path = manifest.ok_or_else(|| {
                        anyhow::anyhow!("provide either --oci-dir or --manifest + --module")
                    })?;
                    let w_path = module
                        .ok_or_else(|| anyhow::anyhow!("provide --module alongside --manifest"))?;
                    let ext: WasmExtensionManifest =
                        serde_json::from_str(&fs::read_to_string(m_path)?)?;
                    let bytes = fs::read(w_path)?;
                    (ext, bytes)
                };
                let json_bytes = fs::read(input)?;
                let outcome = if wasi {
                    execute_wasi_check_module(&ext_manifest, &wasm_bytes, &json_bytes, max_fuel)?
                } else {
                    execute_wasm_check(&ext_manifest, &wasm_bytes, &json_bytes, max_fuel)?
                };
                if cli.json {
                    println!("{}", serde_json::to_string_pretty(&outcome)?);
                } else {
                    println!(
                        "Wasm check `{}` — passed: {}, return_code: {}, fuel_consumed: {}",
                        outcome.extension_name,
                        outcome.passed,
                        outcome.return_code,
                        outcome.fuel_consumed
                    );
                }
                Ok(if outcome.passed {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::from(2)
                })
            }
            WasmCommands::PackageOci {
                manifest,
                module,
                out_dir,
            } => {
                let ext: WasmExtensionManifest =
                    serde_json::from_str(&fs::read_to_string(manifest)?)?;
                let wasm_bytes = fs::read(module)?;
                let meta = package_wasm_oci_layout(&out_dir, &ext, &wasm_bytes)?;
                if cli.json {
                    println!("{}", serde_json::to_string_pretty(&meta)?);
                } else {
                    println!(
                        "Packaged Wasm OCI layout at {} (manifest={})",
                        meta.root_dir.display(),
                        meta.manifest_digest
                    );
                }
                Ok(ExitCode::SUCCESS)
            }
            WasmCommands::PushOci {
                oci_ref,
                manifest,
                module,
                username,
                password,
                token,
                ca_cert,
                insecure_http,
            } => {
                let ext: WasmExtensionManifest =
                    serde_json::from_str(&fs::read_to_string(manifest)?)?;
                let wasm_bytes = fs::read(module)?;
                let mut client = OciRegistryClient::new().with_insecure_http(insecure_http);
                if let Some(ca) = ca_cert {
                    client = client.with_root_certificate_pem(&fs::read(ca)?)?;
                }
                if let (Some(u), Some(p)) = (username, password) {
                    client = client.with_credentials(u, p);
                } else if let Some(tok) = token {
                    client = client.with_bearer_token(tok);
                }
                let digest = client
                    .push_wasm_extension(&oci_ref, &ext, &wasm_bytes)
                    .await?;
                if cli.json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "oci_ref": oci_ref,
                            "manifest_digest": digest,
                        }))?
                    );
                } else {
                    println!("Pushed `{}` -> {}", oci_ref, digest);
                }
                Ok(ExitCode::SUCCESS)
            }
            WasmCommands::PullOci {
                oci_ref,
                out_dir,
                username,
                password,
                token,
                ca_cert,
                insecure_http,
            } => {
                let mut client = OciRegistryClient::new().with_insecure_http(insecure_http);
                if let Some(ca) = ca_cert {
                    client = client.with_root_certificate_pem(&fs::read(ca)?)?;
                }
                if let (Some(u), Some(p)) = (username, password) {
                    client = client.with_credentials(u, p);
                } else if let Some(tok) = token {
                    client = client.with_bearer_token(tok);
                }
                let (ext, wasm_bytes) = client.pull_wasm_extension(&oci_ref, None).await?;
                let meta = package_wasm_oci_layout(&out_dir, &ext, &wasm_bytes)?;
                if cli.json {
                    println!("{}", serde_json::to_string_pretty(&meta)?);
                } else {
                    println!(
                        "Pulled `{}` into {} (manifest={})",
                        oci_ref,
                        meta.root_dir.display(),
                        meta.manifest_digest
                    );
                }
                Ok(ExitCode::SUCCESS)
            }
            WasmCommands::ExportAirgap {
                manifest,
                module,
                archive,
            } => {
                let ext: WasmExtensionManifest =
                    serde_json::from_str(&fs::read_to_string(manifest)?)?;
                let wasm_bytes = fs::read(module)?;
                let staging = cli.root.join(".forgeway").join("airgap-staging");
                fs::create_dir_all(&staging)?;
                let meta = export_airgapped_oci_bundle(&staging, &archive, &ext, &wasm_bytes)?;
                if cli.json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "archive": archive,
                            "manifest_digest": meta.manifest_digest,
                            "wasm_layer_digest": meta.wasm_layer_digest,
                        }))?
                    );
                } else {
                    println!(
                        "Exported air-gapped OCI bundle {} ({})",
                        archive.display(),
                        meta.manifest_digest
                    );
                }
                Ok(ExitCode::SUCCESS)
            }
            WasmCommands::ImportAirgap {
                archive,
                extract_dir,
            } => {
                let (ext, wasm_bytes) = import_airgapped_oci_bundle(&archive, &extract_dir)?;
                if cli.json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "extension": ext.name,
                            "extract_dir": extract_dir,
                            "wasm_bytes": wasm_bytes.len(),
                        }))?
                    );
                } else {
                    println!(
                        "Imported air-gapped OCI bundle `{}` ({} bytes) into {}",
                        ext.name,
                        wasm_bytes.len(),
                        extract_dir.display()
                    );
                }
                Ok(ExitCode::SUCCESS)
            }
        },

        Commands::Rollout { action } => match *action {
            RolloutCommands::CanaryEval { window_path } => {
                let raw = fs::read_to_string(window_path)?;
                let window: CanaryTelemetryWindow = serde_json::from_str(&raw)?;
                let res = evaluate_canary_slo(&window);
                if cli.json {
                    println!("{}", serde_json::to_string_pretty(&res)?);
                } else {
                    println!(
                        "Canary `{}` ({}%) -> {:?}: {}",
                        res.service, res.step_weight_pct, res.decision, res.reason
                    );
                }
                Ok(match res.decision {
                    CanaryDecisionKind::Rollback => ExitCode::from(2),
                    _ => ExitCode::SUCCESS,
                })
            }
            RolloutCommands::SloServe { bind, windows_json } => {
                let map: BTreeMap<String, CanaryTelemetryWindow> = match windows_json {
                    Some(p) => serde_json::from_str(&fs::read_to_string(p)?)?,
                    None => BTreeMap::new(),
                };
                let handle = start_slo_webhook_server(bind, Arc::new(Mutex::new(map))).await?;
                eprintln!(
                    "Forgeway Rollout SLO webhook listening on http://{}/api/v1/slo-query",
                    handle.local_addr()
                );
                tokio::signal::ctrl_c().await?;
                handle.shutdown().await;
                Ok(ExitCode::SUCCESS)
            }
            RolloutCommands::Tia {
                changed,
                exclude_quarantined,
            } => {
                let impacted = select_impacted_tests(&cli.root, &changed)?;
                if exclude_quarantined {
                    let engine = ForgewayEngine::open_or_default(&cli.root)?;
                    let plan = engine
                        .flaky_store()
                        .filter_selected_tests_excluding_quarantined(&impacted)?;
                    if cli.json {
                        println!("{}", serde_json::to_string_pretty(&plan)?);
                    } else {
                        for t in &plan.must_gate_tests {
                            println!("{t}");
                        }
                        for q in &plan.quarantined_non_blocking_tests {
                            eprintln!("[quarantined-flake] {q}");
                        }
                    }
                } else if cli.json {
                    println!("{}", serde_json::to_string_pretty(&impacted)?);
                } else if impacted.is_empty() {
                    println!("No impacted test files.");
                } else {
                    for t in impacted {
                        println!("{t}");
                    }
                }
                Ok(ExitCode::SUCCESS)
            }
            RolloutCommands::TiaRun { commit, commands } => {
                let engine = ForgewayEngine::open_or_default(&cli.root)?;
                let mut parsed_cmds = Vec::new();
                for spec in commands {
                    let (name, shell_cmd) = spec.split_once('=').ok_or_else(|| {
                        anyhow::anyhow!("invalid --cmd `{spec}`: expected `<test_id>=<shell_cmd>`")
                    })?;
                    parsed_cmds.push(TiaTestCommand {
                        test_name: name.trim().to_string(),
                        language: "shell".to_string(),
                        program: "sh".to_string(),
                        args: vec!["-c".to_string(), shell_cmd.to_string()],
                    });
                }
                let report = execute_impacted_tests_and_record_flakes(
                    &cli.root,
                    &commit,
                    &parsed_cmds,
                    engine.flaky_store(),
                )?;
                if cli.json {
                    println!("{}", serde_json::to_string_pretty(&report)?);
                } else {
                    println!(
                        "TIA Run ({}) — executed: {}, passed: {}, quarantined_flakes: {}, blocking_failures: {}",
                        report.commit_sha,
                        report.executions.len(),
                        report.passed_count,
                        report.quarantined_tests.len(),
                        report.blocking_failures.len()
                    );
                }
                Ok(if report.blocking_failures.is_empty() {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::from(2)
                })
            }
            RolloutCommands::FeedbackRecord {
                pr,
                commit,
                service,
                reason,
                files,
            } => {
                let engine = ForgewayEngine::open_or_default(&cli.root)?;
                let fb =
                    ReleaseFeedbackStore::open(engine.state_dir().join("release-feedback.db"))?;
                let rollback_id = format!("rollback-{service}-pr{pr}");
                fb.record_canary_rollback_with_reason(pr, &commit, &rollback_id, &reason, &files)?;
                if cli.json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "rollback_id": rollback_id,
                            "pr_number": pr,
                            "commit": commit,
                            "service": service,
                            "reason": reason,
                            "files": files,
                        }))?
                    );
                } else {
                    println!(
                        "Recorded rollback feedback `{rollback_id}` linked to PR #{pr} ({service}): {reason}"
                    );
                }
                Ok(ExitCode::SUCCESS)
            }
            RolloutCommands::Flaky { action } => {
                let engine = ForgewayEngine::open_or_default(&cli.root)?;
                let store: &FlakyTestStore = engine.flaky_store();
                match action {
                    FlakyCommands::Observe {
                        test_id,
                        language,
                        commit,
                        passed,
                    } => {
                        let status =
                            store.record_test_observation(&test_id, &language, &commit, passed)?;
                        if cli.json {
                            println!(
                                "{}",
                                serde_json::to_string_pretty(&serde_json::json!({
                                    "test_id": test_id,
                                    "commit": commit,
                                    "passed": passed,
                                    "status": status,
                                }))?
                            );
                        } else {
                            println!(
                                "Recorded `{test_id}` ({commit}, passed={passed}) -> {status:?}"
                            );
                        }
                        Ok(ExitCode::SUCCESS)
                    }
                    FlakyCommands::List => {
                        let items = store.list_quarantined_tests()?;
                        if cli.json {
                            println!("{}", serde_json::to_string_pretty(&items)?);
                        } else if items.is_empty() {
                            println!("No quarantined flaky tests.");
                        } else {
                            for q in items {
                                println!(
                                    "{}  [{}]  trigger={}  (pass={}, fail={}) — {}",
                                    q.test_id,
                                    q.language,
                                    q.trigger_commit_sha,
                                    q.pass_count,
                                    q.fail_count,
                                    q.reason
                                );
                            }
                        }
                        Ok(ExitCode::SUCCESS)
                    }
                    FlakyCommands::Release { test_id } => {
                        let released = store.release_quarantine(&test_id)?;
                        if cli.json {
                            println!(
                                "{}",
                                serde_json::to_string_pretty(&serde_json::json!({
                                    "test_id": test_id,
                                    "released": released,
                                }))?
                            );
                        } else {
                            println!("Released `{test_id}` from quarantine: {released}");
                        }
                        Ok(ExitCode::SUCCESS)
                    }
                }
            }
            RolloutCommands::MergeQueue { action } => {
                let engine = ForgewayEngine::open_or_default(&cli.root)?;
                let mq = SpeculativeMergeQueue::open(engine.state_dir().join("merge-queue.db"))?;
                match action {
                    MergeQueueCommands::Enqueue { pr, commit, author } => {
                        let item = mq.enqueue(pr, &commit, &author)?;
                        if cli.json {
                            println!("{}", serde_json::to_string_pretty(&item)?);
                        } else {
                            println!(
                                "Enqueued PR #{} ({}) into Merge Queue.",
                                item.pr_number, item.commit_sha
                            );
                        }
                        Ok(ExitCode::SUCCESS)
                    }
                    MergeQueueCommands::List => {
                        let items = mq.list()?;
                        if cli.json {
                            println!("{}", serde_json::to_string_pretty(&items)?);
                        } else {
                            for it in items {
                                println!(
                                    "PR #{:<6} {:?}  {} ({})",
                                    it.pr_number, it.status, it.commit_sha, it.author
                                );
                            }
                        }
                        Ok(ExitCode::SUCCESS)
                    }
                    MergeQueueCommands::Run { failing_prs } => {
                        let fail_set: std::collections::HashSet<u64> =
                            failing_prs.into_iter().collect();
                        let report = mq.evaluate_batch_with_bisection_report(|batch| {
                            batch.iter().all(|item| !fail_set.contains(&item.pr_number))
                        })?;
                        if cli.json {
                            println!("{}", serde_json::to_string_pretty(&report)?);
                        } else {
                            println!(
                                "Merge Queue bisection — merged: {:?}, evicted: {:?}, evaluations: {}",
                                report.merged_prs, report.evicted_prs, report.evaluations_run
                            );
                        }
                        Ok(ExitCode::SUCCESS)
                    }
                }
            }
            RolloutCommands::FlagdEval {
                flags_path,
                flag,
                context,
            } => {
                let raw = fs::read_to_string(flags_path)?;
                let evaluator = FlagEvaluator::from_json_str(&raw)?;
                let ctx_val: serde_json::Value = match context {
                    Some(c) => serde_json::from_str(&c)?,
                    None => serde_json::json!({}),
                };
                if let Some(key) = flag {
                    let res = evaluator.evaluate_flag(&key, &ctx_val)?;
                    if cli.json {
                        println!("{}", serde_json::to_string_pretty(&res)?);
                    } else {
                        println!(
                            "Flag `{}` -> {} (variant={:?}, reason={:?})",
                            res.key, res.value, res.variant, res.reason
                        );
                    }
                } else {
                    let all = evaluator.evaluate_all(&ctx_val)?;
                    if cli.json {
                        println!("{}", serde_json::to_string_pretty(&all)?);
                    } else {
                        for r in all {
                            println!(
                                "Flag `{}` -> {} (variant={:?}, reason={:?})",
                                r.key, r.value, r.variant, r.reason
                            );
                        }
                    }
                }
                Ok(ExitCode::SUCCESS)
            }
            RolloutCommands::FlagdServe { bind, flags_path } => {
                let raw = fs::read_to_string(flags_path)?;
                let evaluator = FlagEvaluator::from_json_str(&raw)?;
                let handle = start_flagd_ofrep_server(bind, evaluator).await?;
                eprintln!(
                    "Forgeway flagd OFREP server listening on http://{}/ofrep/v1/evaluate/flags",
                    handle.local_addr()
                );
                tokio::signal::ctrl_c().await?;
                handle.shutdown().await;
                Ok(ExitCode::SUCCESS)
            }
        },

        Commands::Ui {
            bind,
            token,
            insecure_no_auth,
        } => {
            let has_token = token.as_deref().is_some_and(|s| !s.trim().is_empty());
            if !has_token {
                if !insecure_no_auth {
                    anyhow::bail!(
                        "`forgeway ui` requires a non-empty --token unless --insecure-no-auth is set"
                    );
                }
                if !bind.ip().is_loopback() {
                    anyhow::bail!(
                        "`forgeway ui --insecure-no-auth` is only permitted on loopback bind addresses (127.0.0.1 or ::1); pass `--token` to bind on `{bind}`"
                    );
                }
            }
            let engine = Arc::new(ForgewayEngine::open_or_default(&cli.root)?);
            let vapid = engine.vapid_keys().clone();
            let handler: Arc<dyn InteractiveConsoleHandler> = engine;
            let handle = start_interactive_ui_server_with_options(
                bind,
                handler,
                token,
                vapid,
                insecure_no_auth,
            )
            .await?;
            eprintln!(
                "Forgeway Interactive Web Console + PWA listening on http://{}",
                handle.local_addr()
            );
            tokio::signal::ctrl_c().await?;
            handle.shutdown().await;
            Ok(ExitCode::SUCCESS)
        }

        Commands::Tui(TuiArgs {
            once,
            tab,
            width,
            height,
        }) => {
            let engine = Arc::new(ForgewayEngine::open_or_default(&cli.root)?);
            if once {
                let snap = engine.dashboard_snapshot()?;
                let active_alarms = engine
                    .alarm_store()
                    .list_active_alarms()
                    .unwrap_or_default();
                let rendered = render_snapshot_with_alarms_headless(
                    &snap,
                    &active_alarms,
                    tab.into(),
                    width,
                    height,
                )?;
                print!("{rendered}");
            } else {
                let provider_engine = Arc::clone(&engine);
                let alarm_engine = Arc::clone(&engine);
                run_tui_interactive_with_alarms(
                    Arc::new(move || provider_engine.dashboard_snapshot()),
                    Some(Arc::new(move || {
                        alarm_engine
                            .alarm_store()
                            .list_active_alarms()
                            .map_err(|e| fw_protocol::ProtocolError::Operation(e.to_string()))
                    })),
                    Duration::from_millis(500),
                )?;
            }
            Ok(ExitCode::SUCCESS)
        }

        Commands::Up(up_args) => {
            let UpArgs {
                cloud,
                engine: iac_engine_arg,
                project,
                region,
                instance_type,
                k8s,
                flux,
                control_plane_url,
                out,
                overwrite,
                open_pr,
                branch,
                base_branch,
                github_repo,
                github_api_url,
                aurora_cluster,
                aurora_only,
                aurora_kms_key,
            } = *up_args;
            let engine = ForgewayEngine::open_or_default(&cli.root)?;
            let provider: CloudProvider = cloud.into();
            let iac_engine: IacEngineKind = iac_engine_arg.into();
            let default_region = match provider {
                CloudProvider::Aws => "us-east-1",
                CloudProvider::Gcp => "us-central1",
                CloudProvider::Azure => "eastus2",
            };
            let raw_name =
                project.unwrap_or_else(|| sanitize_cloud_name(&engine.config().project.name));
            let resolved_region = region.unwrap_or_else(|| default_region.to_string());
            let plan = if aurora_only {
                if provider != CloudProvider::Aws {
                    anyhow::bail!("--aurora-only requires --cloud aws");
                }
                let src_cluster = aurora_cluster.ok_or_else(|| {
                    anyhow::anyhow!("--aurora-only requires --aurora-cluster <cluster-id>")
                })?;
                generate_aws_aurora_iam_plan_for_engine(
                    &AwsAuroraIamOptions {
                        project_name: raw_name.clone(),
                        region: resolved_region,
                        source_cluster_id: src_cluster,
                        kms_key_arn: aurora_kms_key,
                    },
                    iac_engine,
                )?
            } else {
                let opts = CloudUpOptions {
                    provider,
                    project_name: raw_name.clone(),
                    region: resolved_region,
                    fork_instance_type: instance_type,
                    include_managed_k8s: k8s,
                    include_flux_gitops: flux,
                    control_plane_url,
                };
                if let Some(src_cluster) = aurora_cluster {
                    generate_cloud_plan_with_aurora_addon_with_kms(
                        &opts,
                        iac_engine,
                        &src_cluster,
                        aurora_kms_key.as_deref(),
                    )?
                } else {
                    generate_cloud_plan_for_engine(&opts, iac_engine)?
                }
            };
            let out_dir = out.unwrap_or_else(|| cli.root.clone());
            let written = write_cloud_plan(&plan, &out_dir, overwrite)?;

            let mut pr_info: Option<serde_json::Value> = None;
            if open_pr {
                let branch_name = branch.unwrap_or_else(|| {
                    format!("forgeway/up-{:?}-{}", provider, raw_name).to_ascii_lowercase()
                });
                let base =
                    base_branch.unwrap_or_else(|| engine.config().project.default_branch.clone());
                run_checked_git(&cli.root, &["checkout", "-B", &branch_name])?;
                let mut add_args: Vec<std::ffi::OsString> = vec!["add".into(), "--".into()];
                for path in &written {
                    add_args.push(path.as_os_str().to_os_string());
                }
                run_checked_git_os(&cli.root, &add_args)?;
                let diff_status = std::process::Command::new("git")
                    .arg("-C")
                    .arg(&cli.root)
                    .args(["diff", "--cached", "--quiet"])
                    .status()?;
                match diff_status.code() {
                    Some(1) => {
                        let commit_msg = format!(
                            "Provision {:?} infrastructure and GitOps delivery for {}",
                            provider, raw_name
                        );
                        run_checked_git(&cli.root, &["commit", "-m", &commit_msg])?;
                    }
                    Some(0) => {}
                    _ => anyhow::bail!("git diff --cached failed with status {diff_status}"),
                }
                let origin_check = std::process::Command::new("git")
                    .arg("-C")
                    .arg(&cli.root)
                    .args(["remote", "get-url", "origin"])
                    .output()?;
                if origin_check.status.success()
                    && !String::from_utf8_lossy(&origin_check.stdout)
                        .trim()
                        .is_empty()
                {
                    run_checked_git(&cli.root, &["push", "-u", "origin", &branch_name])?;
                }
                if let (Some(repo_slug), Ok(token)) = (github_repo, std::env::var("GITHUB_TOKEN")) {
                    if !token.trim().is_empty() {
                        let api = github_api_url
                            .or_else(|| std::env::var("GITHUB_API_URL").ok())
                            .unwrap_or_else(|| "https://api.github.com".to_string());
                        let adapter = GitHubRestAdapter::new(&api, token, "forgeway/1.0")?;
                        let pr = adapter
                            .open_pull_request(
                                &repo_slug,
                                &branch_name,
                                &base,
                                &format!(
                                    "Forgeway up: {:?} cluster and delivery ({})",
                                    provider, raw_name
                                ),
                                &format!(
                                    "Generated {} {} + GitOps files for `{}` in `{}`.",
                                    written.len(),
                                    iac_engine,
                                    raw_name,
                                    plan.region,
                                ),
                            )
                            .await?;
                        pr_info = Some(serde_json::to_value(&pr)?);
                    }
                }
            }

            if cli.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "plan": plan,
                        "iac_engine": iac_engine,
                        "written_paths": written,
                        "pull_request": pr_info,
                    }))?
                );
            } else {
                println!(
                    "Generated {} {} / GitOps files for {:?} ({}):",
                    written.len(),
                    iac_engine,
                    plan.provider,
                    plan.region,
                );
                for p in &written {
                    println!("  {}", p.display());
                }
            }
            Ok(ExitCode::SUCCESS)
        }

        Commands::Autoscale(AutoscaleArgs {
            cloud,
            pool_name,
            min_vcpus,
            max_vcpus,
            arch,
            no_spot,
            no_nvme,
            consolidate_secs,
            out,
        }) => {
            let spec = NodeAutoscalingSpec {
                pool_name,
                provider: cloud.into(),
                min_vcpus,
                max_vcpus,
                architectures: arch,
                spot_allowed: !no_spot,
                local_nvme_required: !no_nvme,
                consolidate_idle_after_secs: consolidate_secs,
            };
            let generated = render_node_autoscaling_manifest(&spec)?;
            if let Some(ref out_path) = out {
                if let Some(parent) = out_path.parent() {
                    if !parent.as_os_str().is_empty() {
                        fs::create_dir_all(parent)?;
                    }
                }
                fs::write(out_path, &generated.content)?;
            }
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&generated)?);
            } else {
                print!("{}", generated.content);
            }
            Ok(ExitCode::SUCCESS)
        }

        Commands::Mcp {
            http,
            token,
            oauth_issuer,
            oauth_resource,
            oauth_audience,
            oauth_ca_cert,
            platform_tools,
            ui_apps,
        } => {
            let engine = Arc::new(ForgewayEngine::open_or_default(&cli.root)?);
            let ext: Arc<dyn ForgewayPlatformExtensions> =
                Arc::clone(&engine) as Arc<dyn ForgewayPlatformExtensions>;
            let audit_engine = Arc::clone(&engine);
            let server_base = if platform_tools {
                McpServer::new(engine).with_platform_extensions(ext)
            } else {
                McpServer::new(engine).with_verification_oracle(ext)
            }
            .with_ui_app_tools(ui_apps);
            let mut server = server_base.with_tool_observer(move |ev| {
                let detail = serde_json::json!({
                    "arguments_json": ev.arguments_json,
                    "error_message": ev.error_message,
                });
                if let Err(err) = audit_engine.record_audit(
                    AuditSurface::Mcp,
                    "mcp-client",
                    &format!("mcp.{}", ev.tool_name),
                    &ev.tool_name,
                    ev.succeeded,
                    &detail,
                ) {
                    eprintln!(
                        "warning: failed to record MCP audit entry for `{}`: {err}",
                        ev.tool_name
                    );
                }
            });
            if let Some(ref tok) = token {
                if tok.trim().is_empty() {
                    anyhow::bail!("mcp --token must not be empty or whitespace");
                }
                server = server.with_bearer_token(tok.clone());
            }
            if let Some(http_bind) = http {
                if let Some(issuer_raw) = oauth_issuer {
                    let issuer = issuer_raw.trim().to_string();
                    if !issuer.starts_with("https://")
                        || issuer["https://".len()..].trim_matches('/').is_empty()
                    {
                        anyhow::bail!(
                            "mcp --oauth-issuer must be an https:// URL; refusing to start MCP HTTP server"
                        );
                    }
                    let resource = oauth_resource
                        .map(|r| r.trim().to_string())
                        .filter(|r| !r.is_empty())
                        .unwrap_or_else(|| format!("http://{http_bind}/mcp"));
                    let audience = oauth_audience
                        .map(|a| a.trim().to_string())
                        .filter(|a| !a.is_empty())
                        .unwrap_or_else(|| resource.clone());
                    let mut verifier = OidcJwksVerifier::new(&issuer, &audience)
                        .context("invalid --oauth-issuer / --oauth-audience for MCP HTTP server")?;
                    if let Some(ca_path) = oauth_ca_cert {
                        let pem = fs::read(&ca_path).with_context(|| {
                            format!("failed reading --oauth-ca-cert `{}`", ca_path.display())
                        })?;
                        verifier = verifier
                            .with_root_certificate_pem(&pem)
                            .context("invalid --oauth-ca-cert")?;
                    }
                    verifier.refresh_jwks().await.context(
                        "failed to fetch OIDC discovery/JWKS from --oauth-issuer; refusing to start MCP HTTP server",
                    )?;
                    let verifier = Arc::new(verifier);
                    server = server
                        .with_oauth_resource_metadata(issuer, resource)
                        .with_async_bearer_validator(move |bearer_tok| {
                            let v = Arc::clone(&verifier);
                            async move { v.verify_bearer_token(&bearer_tok).await.is_ok() }
                        });
                } else if token.is_none() {
                    anyhow::bail!(
                        "mcp --http requires --token or --oauth-issuer; refusing to serve unauthenticated MCP HTTP"
                    );
                }
                let server = Arc::new(server);
                let handle = server.start_http_server(http_bind).await?;
                eprintln!(
                    "Forgeway MCP Streamable HTTP server listening on http://{}/mcp",
                    handle.local_addr()
                );
                tokio::signal::ctrl_c().await?;
                handle.shutdown().await;
            } else {
                let server = Arc::new(server);
                let stdin = io::stdin();
                let stdout = io::stdout();
                server.serve_stdio(stdin.lock(), stdout.lock())?;
            }
            Ok(ExitCode::SUCCESS)
        }

        Commands::Telemetry { action } => match *action {
            TelemetryCommands::Gateway {
                bind,
                clickhouse_url,
                clickhouse_db,
                clickhouse_user,
                clickhouse_password,
                clickhouse_ca_cert,
            } => {
                let engine = ForgewayEngine::open_or_default(&cli.root)?;
                let discovered = engine.telemetry_store().discovered_services()?;
                let obs = generate_service_observability(engine.config(), &discovered, 0.99, 250.0);
                let alarm_engine = Arc::new(AlarmEngine::with_rules(
                    Arc::clone(engine.alarm_store()),
                    obs.alert_rules,
                ));
                let mut gw = TelemetryGatewayServer::with_alarm_engine(
                    Arc::clone(engine.telemetry_store()),
                    alarm_engine,
                );
                let resolved_ch = clickhouse_url.or_else(|| std::env::var("CLICKHOUSE_URL").ok());
                if let Some(ch_url) = resolved_ch {
                    let mut ch_cfg = ClickHouseConfig::new(ch_url, clickhouse_db);
                    if let Some(u) = clickhouse_user {
                        ch_cfg = ch_cfg.with_username(u);
                    }
                    if let Some(p) = clickhouse_password {
                        ch_cfg = ch_cfg.with_password(p);
                    }
                    if let Some(ca_path) = clickhouse_ca_cert {
                        ch_cfg = ch_cfg.with_root_certificate_pem(&fs::read(ca_path)?);
                    }
                    let ch_client = Arc::new(ClickHouseClient::new(ch_cfg)?);
                    ch_client.ensure_schema().await?;
                    gw = gw.with_clickhouse_client(ch_client);
                }
                let gw = Arc::new(gw);
                let handle = gw.start_http_server(bind).await?;
                eprintln!(
                    "Forgeway OTLP Telemetry Gateway listening on http://{}",
                    handle.local_addr()
                );
                tokio::signal::ctrl_c().await?;
                handle.shutdown().await;
                Ok(ExitCode::SUCCESS)
            }
            TelemetryCommands::Generate {
                slo,
                p99_ms,
                out,
                overwrite,
            } => {
                let engine = ForgewayEngine::open_or_default(&cli.root)?;
                let discovered = engine.telemetry_store().discovered_services()?;
                let bundle =
                    generate_service_observability(engine.config(), &discovered, slo, p99_ms);
                let out_dir = out.unwrap_or_else(|| cli.root.clone());
                let written = write_observability_bundle(&bundle, &out_dir, overwrite)?;
                if cli.json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "bundle": bundle,
                            "written_paths": written,
                        }))?
                    );
                } else {
                    println!(
                        "Generated Perses dashboards & SLO alerts for {} service(s):",
                        bundle.services.len()
                    );
                    for p in &written {
                        println!("  {}", p.display());
                    }
                }
                Ok(ExitCode::SUCCESS)
            }
            TelemetryCommands::Query { service, window } => {
                let engine = ForgewayEngine::open_or_default(&cli.root)?;
                let summary = engine
                    .telemetry_store()
                    .service_slo_summary(&service, window)?;
                if cli.json {
                    println!("{}", serde_json::to_string_pretty(&summary)?);
                } else {
                    println!(
                        "Service `{}` — spans: {}, errors: {} ({:.2}%), p50: {:.1}ms, p95: {:.1}ms, p99: {:.1}ms",
                        summary.service_name,
                        summary.total_spans,
                        summary.error_spans,
                        summary.error_rate * 100.0,
                        summary.p50_ms,
                        summary.p95_ms,
                        summary.p99_ms
                    );
                }
                Ok(ExitCode::SUCCESS)
            }
            TelemetryCommands::Promql { query, time_ms } => {
                let engine = ForgewayEngine::open_or_default(&cli.root)?;
                let eval = evaluate_promql_instant(engine.telemetry_store(), &query, time_ms)?;
                let api_json = eval.to_prometheus_api_json();
                println!("{}", serde_json::to_string_pretty(&api_json)?);
                Ok(ExitCode::SUCCESS)
            }
            TelemetryCommands::ClickhouseDdl => {
                print!("{}", render_clickhouse_schema_sql());
                Ok(ExitCode::SUCCESS)
            }
        },

        Commands::Alarm { action } => {
            let engine = ForgewayEngine::open_or_default(&cli.root)?;
            match *action {
                AlarmCommands::List { all } => {
                    let alarms = if all {
                        engine.alarm_store().list_alarms(None)?
                    } else {
                        engine.alarm_store().list_active_alarms()?
                    };
                    if cli.json {
                        println!("{}", serde_json::to_string_pretty(&alarms)?);
                    } else if alarms.is_empty() {
                        println!("No active alarms.");
                    } else {
                        for a in alarms {
                            println!(
                                "{}  {:?}  [{:?}] {} — {}",
                                a.alarm_id, a.state, a.severity, a.service, a.title
                            );
                        }
                    }
                    Ok(ExitCode::SUCCESS)
                }
                AlarmCommands::Eval {
                    slo,
                    p99_ms,
                    push_subject,
                    push_ca_cert,
                    #[cfg(feature = "test-utils")]
                    push_allow_loopback,
                } => {
                    let discovered = engine.telemetry_store().discovered_services()?;
                    let obs =
                        generate_service_observability(engine.config(), &discovered, slo, p99_ms);
                    let active = engine
                        .alarm_engine()
                        .evaluate_service_rules(engine.telemetry_store(), &obs.alert_rules)?;
                    if !active.is_empty() && !engine.push_store().is_empty()? {
                        let mut push_client =
                            WebPushClient::new(engine.vapid_keys().clone(), push_subject)?;
                        #[cfg(feature = "test-utils")]
                        {
                            push_client =
                                push_client.with_allow_loopback_for_tests(push_allow_loopback);
                        }
                        if let Some(ca_path) = push_ca_cert {
                            push_client =
                                push_client.with_root_certificate_pem(&fs::read(ca_path)?)?;
                        }
                        for alarm in &active {
                            let _ = push_client
                                .broadcast_alarm(engine.push_store(), alarm)
                                .await;
                        }
                    }
                    if cli.json {
                        println!("{}", serde_json::to_string_pretty(&active)?);
                    } else {
                        println!("Evaluated SLO rules: {} active alarm(s).", active.len());
                    }
                    Ok(ExitCode::SUCCESS)
                }
                AlarmCommands::Ack { alarm_id, by } => {
                    let updated = engine.alarm_engine().acknowledge_alarm(&alarm_id, &by)?;
                    engine.record_audit(
                        AuditSurface::Cli,
                        &by,
                        "alarm.ack",
                        &alarm_id,
                        true,
                        &serde_json::json!({ "service": updated.service }),
                    )?;
                    if cli.json {
                        println!("{}", serde_json::to_string_pretty(&updated)?);
                    } else {
                        println!(
                            "Acknowledged alarm `{}` by `{}`.",
                            updated.alarm_id,
                            updated.acknowledged_by.as_deref().unwrap_or(&by)
                        );
                    }
                    Ok(ExitCode::SUCCESS)
                }
                AlarmCommands::Resolve { alarm_id } => {
                    let updated = engine.alarm_engine().resolve_alarm(&alarm_id)?;
                    if cli.json {
                        println!("{}", serde_json::to_string_pretty(&updated)?);
                    } else {
                        println!("Resolved alarm `{}`.", updated.alarm_id);
                    }
                    Ok(ExitCode::SUCCESS)
                }
            }
        }

        Commands::AwsEmulator {
            bind,
            state_dir,
            region,
        } => {
            let loaded_cfg = fw_cli::read_forgeway_toml_raw(&cli.root)?
                .map(|(p, raw)| {
                    ForgewayConfig::from_toml_str(&raw)
                        .map_err(|e| anyhow::anyhow!("{}: {e}", p.display()))
                })
                .transpose()?;
            let resolved_region = region
                .filter(|s| !s.trim().is_empty())
                .or_else(|| {
                    loaded_cfg
                        .as_ref()
                        .and_then(|c| c.aws.region.clone())
                        .filter(|s| !s.trim().is_empty())
                })
                .or_else(|| {
                    std::env::var("AWS_REGION")
                        .ok()
                        .filter(|s| !s.trim().is_empty())
                })
                .or_else(|| {
                    std::env::var("AWS_DEFAULT_REGION")
                        .ok()
                        .filter(|s| !s.trim().is_empty())
                })
                .unwrap_or_else(|| "us-east-1".to_string());
            let status_file = cli.root.join(".forgeway").join("aws-emulator-status.json");
            let emu_server = match &state_dir {
                Some(dir) if dir.join("s3_manifest.json").is_file() => {
                    AwsEmulatorServer::open_from_dir(dir)?
                }
                _ => AwsEmulatorServer::new(),
            }
            .with_region(resolved_region.clone())
            .with_status_file(status_file);
            let emu = Arc::new(emu_server);
            let handle = Arc::clone(&emu).start_http_server(bind).await?;
            eprintln!(
                "Forgeway Local AWS Emulator (9 services: S3/SQS/DynamoDB/STS/KMS/SecretsManager/SSM/IAM/EventBridge, region={}) listening on http://{}",
                resolved_region,
                handle.local_addr()
            );
            tokio::signal::ctrl_c().await?;
            if let Some(dir) = &state_dir {
                let _ = emu.save_to_dir(dir);
            }
            handle.shutdown().await;
            Ok(ExitCode::SUCCESS)
        }

        Commands::Changelog { action } => {
            let engine = ForgewayEngine::open_or_default(&cli.root)?;
            match *action {
                ChangelogCommands::List { limit } => {
                    let entries = engine.store().list_changelog_entries(limit)?;
                    if cli.json {
                        println!("{}", serde_json::to_string_pretty(&entries)?);
                    } else if entries.is_empty() {
                        println!("No signed change-log entries.");
                    } else {
                        for e in entries {
                            println!(
                                "{}  {:?}  {}  approved_by={} ({})",
                                e.entry_id, e.gate_action, e.repo, e.approved_by, e.approval_source
                            );
                        }
                    }
                    Ok(ExitCode::SUCCESS)
                }
                ChangelogCommands::Verify { entry_path, pubkey } => {
                    let raw = fs::read_to_string(entry_path)?;
                    let entry: SignedChangeLogEntry = serde_json::from_str(&raw)?;
                    let key_hex = pubkey.unwrap_or_else(|| engine.public_key_hex());
                    let valid = engine.changelog_verify(&entry, &key_hex)?;
                    if cli.json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&serde_json::json!({
                                "entry_id": entry.entry_id,
                                "verified": valid,
                            }))?
                        );
                    } else if valid {
                        println!("VERIFIED changelog entry `{}`", entry.entry_id);
                    } else {
                        println!("INVALID changelog entry `{}`", entry.entry_id);
                    }
                    Ok(if valid {
                        ExitCode::SUCCESS
                    } else {
                        ExitCode::from(2)
                    })
                }
            }
        }

        Commands::SlackApprove(SlackApproveArgs {
            payload_path,
            secret,
            timestamp,
            signature,
            max_skew_secs,
        }) => {
            let raw_body = fs::read(payload_path)?;
            let now_secs = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            if !verify_slack_signature(
                secret.as_bytes(),
                &timestamp,
                &signature,
                &raw_body,
                now_secs,
                max_skew_secs,
            ) {
                anyhow::bail!("invalid or expired X-Slack-Signature");
            }
            let decision = parse_slack_interaction_payload(&raw_body)?;
            let record = PrApprovalRecord::from_slack_decision(&decision);
            let engine = ForgewayEngine::open_or_default(&cli.root)?;
            engine.store().record_pr_approval(&record)?;
            let target = format!("{}#{}", record.repo, record.pr_number);
            engine.record_audit(
                AuditSurface::Slack,
                &record.actor_handle,
                if record.approved {
                    "pr.approve"
                } else {
                    "pr.reject"
                },
                &target,
                true,
                &serde_json::json!({
                    "commit_sha": record.commit_sha,
                    "approved": record.approved,
                }),
            )?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&record)?);
            } else {
                println!(
                    "Recorded Slack PR #{} decision (approved={}) by `{}` for `{}` ({})",
                    record.pr_number,
                    record.approved,
                    record.actor_handle,
                    record.repo,
                    record.commit_sha
                );
            }
            Ok(ExitCode::SUCCESS)
        }

        Commands::Audit { action } => {
            let engine = ForgewayEngine::open_or_default(&cli.root)?;
            match *action {
                AuditCommands::List { limit } => {
                    let entries = engine.audit_store().list_entries(limit)?;
                    if cli.json {
                        println!("{}", serde_json::to_string_pretty(&entries)?);
                    } else if entries.is_empty() {
                        println!("No signed action audit entries.");
                    } else {
                        for e in entries {
                            println!(
                                "{}  {:?}  {} -> {} ({}, allowed={})",
                                e.audit_id, e.surface, e.actor, e.action, e.target, e.allowed
                            );
                        }
                    }
                    Ok(ExitCode::SUCCESS)
                }
                AuditCommands::Verify { entry_path, pubkey } => {
                    let raw = fs::read_to_string(entry_path)?;
                    let entry: SignedActionAuditEntry = serde_json::from_str(&raw)?;
                    let key_hex = pubkey.unwrap_or_else(|| engine.public_key_hex());
                    let valid = engine.audit_verify(&entry, &key_hex)?;
                    if cli.json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&serde_json::json!({
                                "audit_id": entry.audit_id,
                                "verified": valid,
                            }))?
                        );
                    } else if valid {
                        println!("VERIFIED audit entry `{}`", entry.audit_id);
                    } else {
                        println!("INVALID audit entry `{}`", entry.audit_id);
                    }
                    Ok(if valid {
                        ExitCode::SUCCESS
                    } else {
                        ExitCode::from(2)
                    })
                }
            }
        }

        Commands::Profile { action } => {
            let engine = ForgewayEngine::open_or_default(&cli.root)?;
            run_profile_command(&engine, action, cli.json).await
        }

        Commands::Ci { action } => {
            let engine = ForgewayEngine::open_or_default(&cli.root)?;
            run_ci_command(&engine, action, cli.json)
        }

        Commands::Platform { .. } => unreachable!("unwrapped before dispatch"),

        Commands::Doctor(args) => doctor_cmd::run_doctor_command(&cli.root, args, cli.json),

        Commands::Status => {
            let engine = ForgewayEngine::open_or_default(&cli.root)?;
            let snap = engine.dashboard_snapshot()?;

            if cli.json {
                let mut val = serde_json::to_value(&snap)?;
                if let Some(obj) = val.as_object_mut() {
                    obj.insert(
                        "project".to_string(),
                        serde_json::Value::String(snap.project_name.clone()),
                    );
                    obj.insert(
                        "mode".to_string(),
                        serde_json::to_value(snap.approval_mode)?,
                    );
                }
                println!("{}", serde_json::to_string_pretty(&val)?);
            } else {
                println!(
                    "Project: {} (mode: {:?})",
                    snap.project_name, snap.approval_mode
                );
                println!("Receipt verifying key: {}", snap.public_key_hex);
                println!("Active forks:          {}", snap.active_forks.len());
                println!("Recorded proof runs:   {}", snap.recent_runs.len());
                println!("Signed DSSE receipts:  {}", snap.recent_receipts.len());
                println!("Tracked incidents:     {}", snap.recent_incidents.len());
                println!("Control-plane jobs:    {}", snap.queued_jobs.len());
            }
            Ok(ExitCode::SUCCESS)
        }
    }
}

fn load_sql_files(path: &Path) -> anyhow::Result<Vec<(String, String)>> {
    if path.is_dir() {
        let mut out = Vec::new();
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            let p = entry.path();
            if p.extension().and_then(|s| s.to_str()) == Some("sql") && p.is_file() {
                let name = p
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("migration.sql")
                    .to_string();
                out.push((name, fs::read_to_string(&p)?));
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(out)
    } else {
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("migration.sql")
            .to_string();
        Ok(vec![(name, fs::read_to_string(path)?)])
    }
}

fn load_sql_lint(path: &Path) -> anyhow::Result<fw_protocol::SqlMigrationLintReport> {
    if path.is_dir() {
        Ok(lint_migrations_dir(path)?)
    } else {
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("migration.sql")
            .to_string();
        let body = fs::read_to_string(path)?;
        Ok(lint_sql_migrations(&[(name, body)]))
    }
}

fn sanitize_cloud_name(raw: &str) -> String {
    let mut s: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    while s.contains("--") {
        s = s.replace("--", "-");
    }
    let trimmed = s.trim_matches('-');
    let truncated: String = trimmed.chars().take(48).collect();
    let clean = truncated.trim_end_matches('-');
    if clean.is_empty() {
        "forgeway-app".to_string()
    } else {
        clean.to_string()
    }
}

fn validate_github_repo_slug(repo: &str) -> anyhow::Result<()> {
    if repo.chars().any(|c| c.is_whitespace() || c.is_control()) {
        anyhow::bail!(
            "GitHub repository `{repo}` must be in `owner/repo` format without whitespace or control characters"
        );
    }
    let mut parts = repo.split('/');
    let (Some(owner), Some(name), None) = (parts.next(), parts.next(), parts.next()) else {
        anyhow::bail!("GitHub repository `{repo}` must be in `owner/repo` format");
    };
    for seg in [owner, name] {
        if seg.is_empty()
            || seg == "."
            || seg == ".."
            || !seg
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        {
            anyhow::bail!(
                "GitHub repository `{repo}` has an invalid segment `{seg}` (expected `owner/repo`)"
            );
        }
    }
    Ok(())
}

/// Validates `[iac].binary` loaded from `forgeway.toml`: only bare allowed engine names
/// (`tofu` or `terraform`) resolved via `PATH` are permitted. Relative/absolute paths,
/// path separators, scripts, and arbitrary executables are rejected so an untrusted
/// repository cannot achieve code execution via `forgeway.toml`.
fn resolve_safe_config_iac_binary(raw: &str) -> anyhow::Result<PathBuf> {
    if raw.contains('/') || raw.contains('\\') || raw.contains('\0') {
        anyhow::bail!(
            "refusing untrusted `[iac].binary = {raw:?}` in forgeway.toml: \
             paths and scripts are not allowed in repository config; \
             only bare engine names (`tofu` or `terraform`) resolved via PATH are permitted, \
             or pass `--iac-binary <path>` explicitly on the CLI"
        );
    }
    let engine = match raw {
        "tofu" => IacEngineKind::OpenTofu,
        "terraform" => IacEngineKind::Terraform,
        #[cfg(windows)]
        s if s.eq_ignore_ascii_case("tofu.exe") => IacEngineKind::OpenTofu,
        #[cfg(windows)]
        s if s.eq_ignore_ascii_case("terraform.exe") => IacEngineKind::Terraform,
        _ => anyhow::bail!(
            "refusing untrusted `[iac].binary = {raw:?}` in forgeway.toml: \
             only bare engine names (`tofu` or `terraform`) resolved via PATH are permitted, \
             or pass `--iac-binary <path>` explicitly on the CLI"
        ),
    };
    Ok(locate_engine_binary(engine, None)?)
}

fn is_loopback_endpoint(endpoint: &str) -> bool {
    let without_scheme = endpoint
        .strip_prefix("https://")
        .or_else(|| endpoint.strip_prefix("http://"))
        .unwrap_or(endpoint);
    let authority = without_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    let host_port = authority
        .rsplit_once('@')
        .map(|(_, hp)| hp)
        .unwrap_or(authority);
    let host = if let Some(rest) = host_port.strip_prefix('[') {
        rest.split(']').next().unwrap_or_default()
    } else {
        host_port.split(':').next().unwrap_or_default()
    };
    matches!(
        host.to_ascii_lowercase().as_str(),
        "localhost" | "127.0.0.1" | "::1"
    )
}

fn resolve_llm_api_key(
    explicit: Option<String>,
    env_var: &str,
    flag_name: &str,
    endpoint: &str,
) -> anyhow::Result<String> {
    if let Some(k) = explicit.filter(|s| !s.trim().is_empty()) {
        return Ok(k);
    }
    if let Ok(k) = std::env::var(env_var) {
        if !k.trim().is_empty() {
            return Ok(k);
        }
    }
    if is_loopback_endpoint(endpoint) {
        return Ok("local-loopback-test-key".to_string());
    }
    anyhow::bail!("missing API key for `{endpoint}`: pass `{flag_name}` or set `{env_var}`")
}

fn run_checked_git(root: &Path, args: &[&str]) -> anyhow::Result<()> {
    let os_args: Vec<std::ffi::OsString> = args.iter().map(Into::into).collect();
    run_checked_git_os(root, &os_args)
}

fn run_checked_git_os(root: &Path, args: &[std::ffi::OsString]) -> anyhow::Result<()> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let cmd_str = args
            .iter()
            .map(|a| a.to_string_lossy())
            .collect::<Vec<_>>()
            .join(" ");
        anyhow::bail!(
            "git {cmd_str} failed (status {:?}): {}{}",
            output.status.code(),
            stderr.trim(),
            if stderr.trim().is_empty() && !stdout.trim().is_empty() {
                stdout.trim()
            } else {
                ""
            }
        );
    }
    Ok(())
}
