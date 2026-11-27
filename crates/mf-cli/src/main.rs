use std::fs;
use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use clap::{Args, Parser, Subcommand, ValueEnum};
use mf_browser::{build_deterministic_preload_js, build_headless_chromium_args};
use mf_cli::{detect_and_build_config, MakefastEngine};
use mf_cloud::{generate_cloud_plan, write_cloud_plan, CloudUpOptions};
use mf_control::{ControlPlaneConfig, ControlPlaneServer};
use mf_forge_mcp::McpServer;
use mf_gate::{lint_migrations_dir, lint_sql_migrations};
use mf_incident::{parse_alert_webhook, reproduce_and_prove_incident, IncidentReproRequest};
use mf_protocol::{
    now_utc_rfc3339, AlertSource, ApprovalMode, CloudProvider, DbLockProof, ForkSpec, GateAction,
    GoldenSnapshotEntry, IncidentReproStatus, MakefastOperations, ProofBundleInput,
    SignedAuditReceipt, StorageBackendPreference,
};
use mf_replay::{load_corpus, run_trifork_proof_live};
use mf_ui::{render_snapshot_headless, run_tui_interactive, start_ui_server, TuiTab};

#[derive(Debug, Parser)]
#[command(
    name = "makefast",
    version,
    about = "Stateful system fork, deterministic traffic/browser replay, PR proof gate, and cloud platform"
)]
struct Cli {
    /// Repository root containing `makefast.toml` and `.makefast/` state.
    #[arg(long, global = true, default_value = ".")]
    root: PathBuf,

    /// Emit machine-readable JSON instead of human text summaries.
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum ModeArg {
    Shadow,
    Ask,
    Auto,
    Propose,
}

impl From<ModeArg> for ApprovalMode {
    fn from(val: ModeArg) -> Self {
        match val {
            ModeArg::Shadow => ApprovalMode::Shadow,
            ModeArg::Ask => ApprovalMode::Ask,
            ModeArg::Auto => ApprovalMode::Auto,
            ModeArg::Propose => ApprovalMode::Propose,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CloudArg {
    Aws,
    Gcp,
}

impl From<CloudArg> for CloudProvider {
    fn from(val: CloudArg) -> Self {
        match val {
            CloudArg::Aws => CloudProvider::Aws,
            CloudArg::Gcp => CloudProvider::Gcp,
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

#[derive(Debug, Subcommand)]
enum Commands {
    /// Detect repository stack, write `makefast.toml`, and initialize `.makefast/` state.
    Init {
        #[arg(long)]
        name: Option<String>,
        #[arg(long, value_enum, default_value_t = ModeArg::Shadow)]
        mode: ModeArg,
        #[arg(long)]
        force: bool,
    },

    /// Create, list, or destroy isolated Copy-on-Write system/database forks.
    Fork {
        #[command(subcommand)]
        action: ForkCommands,
    },

    /// Score an OpenTofu or Terraform `plan.json` for blast radius and monthly cost delta.
    Plan {
        path: PathBuf,
        #[arg(long)]
        engine: Option<String>,
    },

    /// Lint PostgreSQL SQL migration file(s) for zero-downtime lock hazards.
    SqlLint { path: PathBuf },

    /// Run Tri-Fork replay / bundle evaluation, sign a DSSE SOC 2 receipt, and render PR proof.
    Prove(Box<ProveArgs>),

    /// Verify a signed Ed25519 DSSE (`in-toto` v1) audit receipt.
    ReceiptVerify {
        receipt_path: PathBuf,
        #[arg(long)]
        pubkey: Option<String>,
    },

    /// Emit stock `chrome-headless-shell` deterministic flags or JS preload script.
    BrowserConfig {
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
    },

    /// Reproduce production alerts on pre-incident CoW snapshots and prove candidate fixes.
    Incident {
        #[command(subcommand)]
        action: Box<IncidentCommands>,
    },

    /// Start the HTTP/SSE Control Plane server (GitHub webhooks + signed VPC runner job queue).
    Serve {
        #[arg(long, default_value = "127.0.0.1:8788")]
        bind: SocketAddr,
        #[arg(long)]
        webhook_secret: Option<String>,
        #[arg(long)]
        agent_token: Option<String>,
    },

    /// Start the embedded air-gapped Web Console + PWA on localhost.
    Ui {
        #[arg(long, default_value = "127.0.0.1:8789")]
        bind: SocketAddr,
    },

    /// Launch the interactive `ratatui` Terminal UI (or render one frame with `--once`).
    Tui {
        #[arg(long)]
        once: bool,
        #[arg(long, value_enum, default_value_t = TabArg::Overview)]
        tab: TabArg,
        #[arg(long, default_value_t = 120)]
        width: u16,
        #[arg(long, default_value_t = 30)]
        height: u16,
    },

    /// Generate OpenTofu (`MPL-2.0`) AWS/GCP BYOC Fork-Pool, OIDC, K8s & Flux manifests.
    Up(Box<UpArgs>),

    /// Start the `2026-07-28` MCP tool server over stdio (default) or Streamable HTTP.
    Mcp {
        #[arg(long)]
        http: Option<SocketAddr>,
    },

    /// Show active forks, recent proof verdicts, incidents, queued jobs, and Ed25519 pubkey.
    Status,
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
    comment_out: Option<PathBuf>,
    #[arg(long)]
    receipt_out: Option<PathBuf>,
}

#[derive(Debug, Subcommand)]
enum ForkCommands {
    Create {
        fork_id: String,
        #[arg(long)]
        source: PathBuf,
        #[arg(long)]
        target_root: Option<PathBuf>,
        #[arg(long)]
        db_port: Option<u16>,
        #[arg(long)]
        no_mask: bool,
        #[arg(long, default_value = "makefast-default-salt")]
        salt: String,
        #[arg(long, default_value_t = 0)]
        virtual_time_offset_sec: i64,
        #[arg(long)]
        egress_stub: Option<String>,
    },
    List,
    Destroy {
        fork_id: String,
    },
}

#[derive(Debug, Subcommand)]
enum IncidentCommands {
    /// Register a pre-incident Golden Parent snapshot for deterministic incident replay.
    SnapshotRegister {
        snapshot_id: String,
        #[arg(long)]
        path: PathBuf,
        #[arg(long, default_value = "HEAD")]
        commit: String,
        #[arg(long)]
        created_at: Option<String>,
    },
    /// Reproduce an alert against recorded traffic and optionally prove a candidate fix.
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
        #[arg(long, default_value = "makefast-default-salt")]
        salt: String,
        #[arg(long, default_value_t = 60)]
        margin_secs: i64,
    },
    /// List recorded incident reproductions and proven fix PRs.
    List,
}

#[derive(Debug, Args)]
struct UpArgs {
    #[arg(long, value_enum)]
    cloud: CloudArg,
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
    #[arg(long, default_value = "https://control.makefast.internal")]
    control_plane_url: String,
    #[arg(long)]
    out: Option<PathBuf>,
    #[arg(long)]
    overwrite: bool,
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli).await {
        Ok(code) => code,
        Err(err) => {
            eprintln!("error: {err:#}");
            ExitCode::from(1)
        }
    }
}

async fn run(cli: Cli) -> anyhow::Result<ExitCode> {
    match cli.command {
        Commands::Init { name, mode, force } => {
            fs::create_dir_all(&cli.root)?;
            let cfg_path = cli.root.join("makefast.toml");
            if cfg_path.exists() && !force {
                anyhow::bail!(
                    "{} already exists (pass --force to overwrite)",
                    cfg_path.display()
                );
            }
            let cfg = detect_and_build_config(&cli.root, name.as_deref(), mode.into());
            let toml_text = cfg.to_toml_pretty()?;
            fs::write(&cfg_path, &toml_text)?;
            let engine = MakefastEngine::open_or_default(&cli.root)?;

            if cli.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "config_path": cfg_path,
                        "project": cfg.project.name,
                        "mode": cfg.approval.mode,
                        "public_key_hex": engine.public_key_hex(),
                    }))?
                );
            } else {
                println!("Initialized Makefast in {}", cfg_path.display());
                println!("  Project:        {}", cfg.project.name);
                println!("  Approval mode:  {:?}", cfg.approval.mode);
                println!("  Receipt pubkey: {}", engine.public_key_hex());
            }
            Ok(ExitCode::SUCCESS)
        }

        Commands::Fork { action } => {
            let engine = MakefastEngine::open_or_default(&cli.root)?;
            match action {
                ForkCommands::Create {
                    fork_id,
                    source,
                    target_root,
                    db_port,
                    no_mask,
                    salt,
                    virtual_time_offset_sec,
                    egress_stub,
                } => {
                    let target_dir =
                        target_root.unwrap_or_else(|| engine.state_dir().join("forks"));
                    fs::create_dir_all(&target_dir)?;
                    let spec = ForkSpec {
                        fork_id,
                        source_dir: source.to_string_lossy().into_owned(),
                        target_root: target_dir.to_string_lossy().into_owned(),
                        backend: engine.config().fork.backend,
                        mask_pii: !no_mask && engine.config().fork.mask_pii,
                        mask_salt: salt,
                        virtual_time_offset_sec,
                        db_port,
                        egress_stub_endpoint: egress_stub,
                    };
                    let handle = engine.fork_create(spec)?;
                    if cli.json {
                        println!("{}", serde_json::to_string_pretty(&handle)?);
                    } else {
                        println!(
                            "Created fork `{}` at {} via {:?} in {} ms (delta: {} B, logical: {} B)",
                            handle.fork_id,
                            handle.fork_dir,
                            handle.backend_used,
                            handle.duration_ms,
                            handle.physical_delta_bytes,
                            handle.logical_bytes
                        );
                    }
                    Ok(ExitCode::SUCCESS)
                }
                ForkCommands::List => {
                    let forks = engine.fork_list()?;
                    if cli.json {
                        println!("{}", serde_json::to_string_pretty(&forks)?);
                    } else if forks.is_empty() {
                        println!("No active forks.");
                    } else {
                        for f in forks {
                            println!(
                                "{}  {:?}  {}  ({} ms, delta {} B)",
                                f.fork_id,
                                f.backend_used,
                                f.fork_dir,
                                f.duration_ms,
                                f.physical_delta_bytes
                            );
                        }
                    }
                    Ok(ExitCode::SUCCESS)
                }
                ForkCommands::Destroy { fork_id } => {
                    let removed = engine.fork_destroy(&fork_id)?;
                    if cli.json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&serde_json::json!({
                                "fork_id": fork_id,
                                "removed": removed
                            }))?
                        );
                    } else if removed {
                        println!("Destroyed fork `{fork_id}`.");
                    } else {
                        println!("Fork `{fork_id}` did not exist.");
                    }
                    Ok(ExitCode::SUCCESS)
                }
            }
        }

        Commands::Plan { path, engine } => {
            let raw = fs::read_to_string(&path)?;
            let report = mf_gate::score_plan_json(&raw, engine.as_deref())?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!(
                    "IaC Plan ({}) — risk: {:?}, passed_policy: {}, monthly delta: ${:+.2}",
                    report.engine,
                    report.risk_floor,
                    report.passed_policy,
                    report.estimated_monthly_delta_usd
                );
                println!(
                    "  Actions: +{} ~{} -/+{} -{} (no-op {})",
                    report.actions.create,
                    report.actions.update,
                    report.actions.replace,
                    report.actions.delete,
                    report.actions.no_op
                );
            }
            Ok(if report.passed_policy {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(2)
            })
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

        Commands::Prove(prove_args) => {
            let ProveArgs {
                bundle,
                corpus,
                base_a,
                base_b,
                candidate,
                plan,
                migrations,
                measured_lock_ms,
                repo,
                pr,
                base_commit,
                candidate_commit,
                category,
                environment,
                actor,
                approver,
                comment_out,
                receipt_out,
            } = *prove_args;
            let engine = MakefastEngine::open_or_default(&cli.root)?;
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
            if let Some(mig_path) = migrations {
                let sql_report = load_sql_lint(&mig_path)?;
                mig_count = sql_report.files_checked;
                input.sql_lint = Some(sql_report);
            }

            if let Some(corpus_path) = corpus {
                let loaded_corpus = load_corpus(&corpus_path)?;
                let ba =
                    base_a.ok_or_else(|| anyhow::anyhow!("--base-a is required with --corpus"))?;
                let bb =
                    base_b.ok_or_else(|| anyhow::anyhow!("--base-b is required with --corpus"))?;
                let cand = candidate
                    .ok_or_else(|| anyhow::anyhow!("--candidate is required with --corpus"))?;
                let lock_proof = measured_lock_ms.map(|ms| {
                    let max_allowed = engine.config().fork.max_lock_ms;
                    DbLockProof {
                        migration_files_applied: mig_count,
                        max_access_exclusive_ms: ms,
                        max_allowed_lock_ms: max_allowed,
                        blocked_queries_observed: 0,
                        passed: ms <= max_allowed,
                    }
                });
                let tri = run_trifork_proof_live(
                    &loaded_corpus,
                    &ba,
                    &bb,
                    &cand,
                    &engine.config().replay,
                    lock_proof,
                )
                .await?;
                input.tri_fork = Some(tri);
            }

            let (decision, receipt, comment_md) = engine.prove_evaluate(input)?;

            if let Some(out_md) = comment_out {
                fs::write(out_md, &comment_md)?;
            }
            if let Some(out_rcpt) = receipt_out {
                fs::write(out_rcpt, serde_json::to_string_pretty(&receipt)?)?;
            }

            if cli.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "decision": decision,
                        "receipt": receipt,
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
            let engine = MakefastEngine::open_or_default(&cli.root)?;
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

        Commands::BrowserConfig {
            width,
            height,
            port,
            epoch_ms,
            preload_js,
        } => {
            let engine = MakefastEngine::open_or_default(&cli.root)?;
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

        Commands::Incident { action } => {
            let engine = MakefastEngine::open_or_default(&cli.root)?;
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
        } => {
            let engine = MakefastEngine::open_or_default(&cli.root)?;
            let cp_cfg = ControlPlaneConfig {
                webhook_secret: webhook_secret.map(|s| s.into_bytes()),
                agent_bearer_token: agent_token,
            };
            let server = Arc::new(ControlPlaneServer::new(
                Arc::clone(engine.job_queue()),
                engine.store_arc(),
                Arc::new(engine.cluster_job_signer()),
                cp_cfg,
            ));
            let handle = server.start_http_server(bind).await?;
            eprintln!(
                "Makefast Control Plane listening on http://{}",
                handle.local_addr()
            );
            tokio::signal::ctrl_c().await?;
            handle.shutdown().await;
            Ok(ExitCode::SUCCESS)
        }

        Commands::Ui { bind } => {
            let engine = Arc::new(MakefastEngine::open_or_default(&cli.root)?);
            let provider_engine = Arc::clone(&engine);
            let handle =
                start_ui_server(bind, Arc::new(move || provider_engine.dashboard_snapshot()))
                    .await?;
            eprintln!(
                "Makefast Web Console + PWA listening on http://{}",
                handle.local_addr()
            );
            tokio::signal::ctrl_c().await?;
            handle.shutdown().await;
            Ok(ExitCode::SUCCESS)
        }

        Commands::Tui {
            once,
            tab,
            width,
            height,
        } => {
            let engine = Arc::new(MakefastEngine::open_or_default(&cli.root)?);
            if once {
                let snap = engine.dashboard_snapshot()?;
                let rendered = render_snapshot_headless(&snap, tab.into(), width, height)?;
                print!("{rendered}");
            } else {
                let provider_engine = Arc::clone(&engine);
                run_tui_interactive(
                    Arc::new(move || provider_engine.dashboard_snapshot()),
                    Duration::from_millis(500),
                )?;
            }
            Ok(ExitCode::SUCCESS)
        }

        Commands::Up(up_args) => {
            let UpArgs {
                cloud,
                project,
                region,
                instance_type,
                k8s,
                flux,
                control_plane_url,
                out,
                overwrite,
            } = *up_args;
            let engine = MakefastEngine::open_or_default(&cli.root)?;
            let provider: CloudProvider = cloud.into();
            let default_region = match provider {
                CloudProvider::Aws => "us-east-1",
                CloudProvider::Gcp => "us-central1",
            };
            let raw_name =
                project.unwrap_or_else(|| sanitize_cloud_name(&engine.config().project.name));
            let opts = CloudUpOptions {
                provider,
                project_name: raw_name,
                region: region.unwrap_or_else(|| default_region.to_string()),
                fork_instance_type: instance_type,
                include_managed_k8s: k8s,
                include_flux_gitops: flux,
                control_plane_url,
            };
            let plan = generate_cloud_plan(&opts)?;
            let out_dir = out.unwrap_or_else(|| cli.root.clone());
            let written = write_cloud_plan(&plan, &out_dir, overwrite)?;

            if cli.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "plan": plan,
                        "written_paths": written,
                    }))?
                );
            } else {
                println!(
                    "Generated {} OpenTofu/GitOps files for {:?} ({}) — est. base ${:.2}/mo:",
                    written.len(),
                    plan.provider,
                    plan.region,
                    plan.estimated_base_monthly_usd
                );
                for p in &written {
                    println!("  {}", p.display());
                }
            }
            Ok(ExitCode::SUCCESS)
        }

        Commands::Mcp { http } => {
            let engine = Arc::new(MakefastEngine::open_or_default(&cli.root)?);
            let server = Arc::new(McpServer::new(engine));
            if let Some(addr) = http {
                let handle = server.start_http_server(addr).await?;
                eprintln!(
                    "Makefast MCP Streamable HTTP server listening on http://{}/mcp",
                    handle.local_addr()
                );
                tokio::signal::ctrl_c().await?;
                handle.shutdown().await;
            } else {
                let stdin = io::stdin();
                let stdout = io::stdout();
                server.serve_stdio(stdin.lock(), stdout.lock())?;
            }
            Ok(ExitCode::SUCCESS)
        }

        Commands::Status => {
            let engine = MakefastEngine::open_or_default(&cli.root)?;
            let snap = engine.dashboard_snapshot()?;
            let _ = StorageBackendPreference::Auto;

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

fn load_sql_lint(path: &Path) -> anyhow::Result<mf_protocol::SqlMigrationLintReport> {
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
        "makefast-app".to_string()
    } else {
        clean.to_string()
    }
}
