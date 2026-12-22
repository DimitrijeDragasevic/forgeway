//! `makefast compare` (`alias = "check"`) — Unified Split-Plane branch verification command.
//! Combines Plane 1 (sandboxed tests, SQL/Postgres `pg_locks` migration proof, Tri-Fork replay,
//! deterministic Chrome visual diff) and Plane 2 (unperturbed A/B latency, RSS, SQL & CPU traces)
//! into one verdict, one `Why This PR Failed` report, and one Ed25519 DSSE receipt.

use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Result;
use clap::Args;
use mf_cli::MakefastEngine;
use mf_protocol::CompareBranchRequest;

#[derive(Debug, Args)]
pub struct CompareArgs {
    /// Application name (defaults to `project.name` in `makefast.toml`).
    #[arg(long)]
    pub app: Option<String>,

    /// Feature or PR name (auto-derived from branch when omitted).
    #[arg(long, alias = "feature")]
    pub name: Option<String>,

    /// Baseline git ref (defaults to `main` or `HEAD~1`).
    #[arg(long, alias = "baseline-ref")]
    pub base: Option<String>,

    /// Candidate git ref or `WORKTREE` (defaults to current working tree / `HEAD`).
    #[arg(long, alias = "candidate-ref")]
    pub head: Option<String>,

    /// Number of unmeasured warmup passes before timed rounds.
    #[arg(long, default_value_t = 1)]
    pub warmup_rounds: usize,

    /// Timed A/B benchmark rounds per discovered endpoint or test target.
    #[arg(long, default_value_t = 5)]
    pub rounds: usize,

    /// Concurrent HTTP benchmark workers.
    #[arg(long, default_value_t = 4)]
    pub concurrency: usize,

    /// Optional target machine preset (e.g. `aws-fargate-nano`, `aws-t4g-micro`).
    #[arg(long, alias = "emulate-target")]
    pub target: Option<String>,

    /// Optional build command override.
    #[arg(long)]
    pub build_cmd: Option<String>,

    /// Optional service start command override.
    #[arg(long)]
    pub start_cmd: Option<String>,

    /// Optional HTTP health endpoint path.
    #[arg(long)]
    pub health_path: Option<String>,

    /// Extra HTTP endpoints to probe (`GET /path` or `POST /path`).
    #[arg(long = "endpoint")]
    pub endpoints: Vec<String>,

    /// SQL migrations directory to lint and optionally lock-prove (auto-detects `migrations/`).
    #[arg(long)]
    pub migrations: Option<String>,

    /// Live SQLite file path or `postgres://` / `postgresql://` URI for real migration lock proof (`pg_locks`).
    #[arg(long)]
    pub live_db: Option<String>,

    /// Concurrent read probe SQL queries executed during live migration lock proof.
    #[arg(long, value_delimiter = ';')]
    pub workload_query: Vec<String>,

    /// Optional recorded HTTP replay corpus path for Tri-Fork functional proof.
    #[arg(long)]
    pub corpus: Option<String>,
    #[arg(long)]
    pub base_a: Option<String>,
    #[arg(long)]
    pub base_b: Option<String>,
    #[arg(long)]
    pub candidate: Option<String>,

    /// Optional deterministic Headless Chrome visual diff URLs and routes.
    #[arg(long)]
    pub browser_base: Option<String>,
    #[arg(long)]
    pub browser_candidate: Option<String>,
    #[arg(long, value_delimiter = ',')]
    pub browser_routes: Vec<String>,

    /// Optional SQLite paths or PostgreSQL URIs for post-state DB equivalence & SQL `[[invariants]]`.
    #[arg(long)]
    pub base_a_db: Option<String>,
    #[arg(long)]
    pub base_b_db: Option<String>,
    #[arg(long)]
    pub candidate_db: Option<String>,

    /// Optional OpenAPI 3.0/3.1 JSON path for Day-0 stateful property exploration.
    #[arg(long)]
    pub openapi: Option<String>,

    /// Run Day-0 choice-sequence stateful API exploration & counterexample shrinking.
    #[arg(long)]
    pub explore: bool,

    /// Number of property-based sequence cases to explore when `--explore` is enabled.
    #[arg(long)]
    pub explore_cases: Option<usize>,

    /// Run language-agnostic concurrency race & transaction-isolation anomaly proving.
    #[arg(long)]
    pub prove_races: bool,

    /// Run diff-scoped parallel CoW mutation testing on modified lines.
    #[arg(long)]
    pub mutate: bool,

    /// Maximum diff-scoped mutants to test when `--mutate` is enabled.
    #[arg(long)]
    pub max_mutants: Option<usize>,

    /// Probe frontend routes with schema-edge (`null`, `[]`, `0`, UTF-8) payloads in Headless Chrome.
    #[arg(long)]
    pub browser_fuzz: bool,

    /// Write the rendered Markdown PR report (`Why This PR Failed` + metrics) to a file.
    #[arg(long)]
    pub markdown_out: Option<PathBuf>,
}

pub async fn run_compare_command(
    engine: &MakefastEngine,
    args: CompareArgs,
    json_output: bool,
) -> Result<ExitCode> {
    let req = CompareBranchRequest {
        app_name: args.app,
        feature_name: args.name,
        baseline_ref: args.base,
        candidate_ref: args.head,
        rounds: Some(args.rounds),
        warmup_rounds: Some(args.warmup_rounds),
        concurrency: Some(args.concurrency),
        emulate_target: args.target,
        build_cmd: args.build_cmd,
        start_cmd: args.start_cmd,
        health_path: args.health_path,
        extra_endpoints: args.endpoints,
        migrations_dir: args.migrations,
        live_db: args.live_db,
        workload_queries: args.workload_query,
        corpus_path: args.corpus,
        base_a_url: args.base_a,
        base_b_url: args.base_b,
        candidate_url: args.candidate,
        browser_base_url: args.browser_base,
        browser_candidate_url: args.browser_candidate,
        browser_routes: args.browser_routes,
        base_a_db: args.base_a_db,
        base_b_db: args.base_b_db,
        candidate_db: args.candidate_db,
        openapi_path: args.openapi,
        explore_properties: if args.explore { Some(true) } else { None },
        explore_cases: args.explore_cases,
        prove_races: if args.prove_races { Some(true) } else { None },
        mutate_diff: if args.mutate { Some(true) } else { None },
        max_mutants: args.max_mutants,
        browser_boundary_fuzz: if args.browser_fuzz { Some(true) } else { None },
    };

    let resp = engine.compare_branch_async(&req).await?;

    if let Some(md_path) = args.markdown_out {
        fs::write(&md_path, &resp.markdown_report)?;
    }

    if json_output {
        println!("{}", serde_json::to_string_pretty(&resp)?);
    } else {
        println!("{}", resp.markdown_report);
        println!(
            "Receipt: {} (verified={})",
            resp.receipt_id, resp.receipt_verified
        );
    }

    if resp.passed {
        Ok(ExitCode::SUCCESS)
    } else {
        Ok(ExitCode::from(2))
    }
}
