//! CLI handlers for automated CI pipeline bootstrapping (`makefast ci init`)
//! and empirical Dual-Fork CI pipeline optimization (`makefast ci optimize`).

use std::process::ExitCode;

use clap::{Subcommand, ValueEnum};
use mf_cli::MakefastEngine;
use mf_protocol::{CiApplyMode, CiInitRequest, CiOptimizationRequest, CiProviderKind};

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CiProviderArg {
    Github,
    Gitlab,
}

impl From<CiProviderArg> for CiProviderKind {
    fn from(val: CiProviderArg) -> Self {
        match val {
            CiProviderArg::Github => CiProviderKind::GithubActions,
            CiProviderArg::Gitlab => CiProviderKind::GitlabCi,
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum CiCommands {
    /// Bootstrap a parallelized, cached GitHub Actions or GitLab CI pipeline wired with Makefast
    /// Dual-Fork `profile auto` and DSSE PR proof gating.
    Init {
        /// CI provider (`github` or `gitlab`).
        #[arg(long, value_enum, default_value = "github")]
        provider: CiProviderArg,

        /// Destination workflow path relative to `--root`.
        #[arg(long)]
        workflow: Option<String>,

        /// Write the generated workflow to disk (previews YAML on stdout when omitted).
        #[arg(long)]
        write: bool,

        /// Overwrite an existing workflow file when `--write` is set.
        #[arg(long)]
        overwrite: bool,
    },

    /// Analyze an existing CI pipeline, detect bottlenecks & runner hardware sizing, synthesize
    /// a faster parallel/cached workflow (preserving 100% of tests), and optionally verify
    /// speedup empirically across Dual CoW Forks.
    Optimize {
        /// Source workflow path relative to `--root` (auto-detects `.github/workflows/*.yml` when omitted).
        #[arg(long)]
        workflow: Option<String>,

        /// Empirically execute Baseline vs. Optimized pipeline steps across two isolated CoW forks.
        #[arg(long)]
        verify: bool,

        /// Write the optimized workflow file in place (or to `--output`).
        #[arg(long)]
        write: bool,

        /// Create or update a non-default `makefast/*`, `fix/*`, or `feat/*` branch with the optimized workflow.
        #[arg(long)]
        branch: Option<String>,

        /// Optional output workflow path relative to `--root`.
        #[arg(long)]
        output: Option<String>,
    },
}

pub fn run_ci_command(
    engine: &MakefastEngine,
    action: CiCommands,
    json_out: bool,
) -> anyhow::Result<ExitCode> {
    match action {
        CiCommands::Init {
            provider,
            workflow,
            write,
            overwrite,
        } => {
            let resp = engine.ci_init(&CiInitRequest {
                provider: Some(provider.into()),
                workflow_path: workflow,
                write,
                overwrite,
            })?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&resp)?);
            } else {
                println!(
                    "Makefast CI Workflow ({:?} · stack={}): {}",
                    resp.provider, resp.detected_language, resp.workflow_path
                );
                println!("Cache strategy: {}", resp.cache_strategy);
                println!("Test command:   {}", resp.detected_test_cmd);
                if resp.written {
                    println!("Status:         written to `{}`", resp.workflow_path);
                } else {
                    println!("Status:         preview (pass `--write` to save)\n");
                    println!("{}", resp.workflow_yaml);
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        CiCommands::Optimize {
            workflow,
            verify,
            write,
            branch,
            output,
        } => {
            let apply_mode = if branch.is_some() {
                CiApplyMode::CreateBranch
            } else if write {
                CiApplyMode::WriteFile
            } else {
                CiApplyMode::Preview
            };
            let report = engine.ci_optimize(&CiOptimizationRequest {
                workflow_path: workflow,
                verify_in_forks: verify,
                apply_mode: Some(apply_mode),
                target_branch: branch,
                output_path: output,
            })?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!(
                    "Makefast CI Pipeline Optimization ({}) [{}]",
                    report.source_workflow_path,
                    if report.verified_empirically {
                        "empirically verified on Dual CoW Forks"
                    } else {
                        "DAG critical-path analysis"
                    }
                );
                println!(
                    "Hardware:      {} ({} logical cores, {:.1} GiB RAM)",
                    report.hardware_profile.cpu_model,
                    report.hardware_profile.logical_cores,
                    report.hardware_profile.total_ram_gib
                );
                println!(
                    "Critical Path: {} ms -> {} ms ({:.2}x faster, -{:.1}% wall time, {} test step(s) preserved)",
                    report.baseline_critical_path_ms,
                    report.optimized_critical_path_ms,
                    report.speedup_factor,
                    report.savings_pct,
                    report.preserved_test_count
                );
                for finding in &report.findings {
                    println!(
                        "  - [{}] {:?} ({}, -{} ms): {}",
                        finding.id,
                        finding.kind,
                        finding.job_id,
                        finding.estimated_savings_ms,
                        finding.recommendation
                    );
                }
                for sizing in &report.runner_sizing {
                    println!(
                        "Runner Sizing: {} -> {} ({} vCPU / {} GB RAM, Peak RSS {:.1} MB)",
                        sizing.current_runs_on,
                        sizing.recommended_tier,
                        sizing.recommended_vcpus,
                        sizing.recommended_ram_gb,
                        sizing.measured_peak_rss_mb
                    );
                }
                if let Some(ref b) = report.proposed_branch {
                    println!("Committed optimized workflow onto branch `{b}`");
                } else if let Some(ref w) = report.written_path {
                    println!("Wrote optimized workflow to `{w}`");
                } else if !report.unified_diff.is_empty() {
                    println!("\n{}", report.unified_diff);
                }
            }
            Ok(ExitCode::SUCCESS)
        }
    }
}
