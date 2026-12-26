//! Unified Split-Plane Verification Oracle engine powering `forgeway compare`,
//! `forgeway prove` (with real Postgres `pg_locks` & SQLite migration proof), and
//! the `forgeway mcp` Verification Oracle tools (`compare_branch`, `sql_prove`,
//! `replay_traffic`, `browser_prove`, `inspect_trace`).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use fw_agent::{
    decouple_hardlinks_in_worktree, materialize_git_ref_in_fork, maybe_start_fork_pg_proxy,
    run_auto_measure_pipeline, spawn_ephemeral_fork_server, AutoMeasureContext,
};
use fw_browser::{
    probe_browser_routes_with_boundary_mutations, prove_routes_with_live_browser, BrowserError,
};
use fw_fork::{ForkCreateOptions, ForkManager};
use fw_gate::{
    evaluate_gate_with_primary_proof, lint_sql_migrations, sign_receipt, verify_receipt,
};
use fw_protocol::{
    now_utc_rfc3339, AutoMeasureRequest, BrowserPolicyConfig, BrowserProofReport,
    BrowserProveRequest, CiStepReport, CompareBranchRequest, CompareBranchResponse, DbLockProof,
    ExternalCheckSignal, ForkSpec, InspectTraceRequest, InspectTraceResponse, ProofBundleInput,
    ProofRunSummary, ProtocolError, ReplayTrafficRequest, RiskLevel, SqlProveRequest,
    SqlProveResponse, StorageBackendPreference, TriForkProofReport, VerifyPropertiesRequest,
    VerifyPropertiesResponse,
};
use fw_replay::{
    diff_database_post_state_async, explore_api_properties_async, load_corpus,
    parse_openapi_routes, parse_route_strings, prove_endpoint_concurrency_races_async,
    prove_postgres_migrations_under_replay, prove_sqlite_migrations_under_replay,
    routes_from_discovered, run_trifork_proof_measured, ExploreRouteSpec, PostgresMigrationConfig,
    PropertyExploreConfig, RaceProverConfig,
};
use fw_telemetry::{
    enrich_profile_failure_reasons, evaluate_genai_budgets, load_replay_sessions_for_console,
    render_feature_profile_markdown, AlarmEngine,
};

use crate::{
    invariants::evaluate_configured_invariants_async, persist_replay_corpus_in_state_dir,
    ForgewayEngine,
};

/// Returns true when `live_db` is a PostgreSQL connection URI (`postgres://` or `postgresql://`).
pub fn is_postgres_dsn(live_db: &str) -> bool {
    let trimmed = live_db.trim();
    trimmed.starts_with("postgres://") || trimmed.starts_with("postgresql://")
}

/// Loads all `.sql` files from a single SQL file or sorted directory.
pub fn load_sql_migration_files(path: &Path) -> Result<Vec<(String, String)>, ProtocolError> {
    let mut files = Vec::new();
    if path.is_file() {
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("migration.sql")
            .to_string();
        let sql = fs::read_to_string(path).map_err(|e| {
            ProtocolError::Operation(format!("failed to read SQL file `{}`: {e}", path.display()))
        })?;
        files.push((name, sql));
        return Ok(files);
    }
    if !path.is_dir() {
        return Err(ProtocolError::Operation(format!(
            "migrations path `{}` does not exist",
            path.display()
        )));
    }
    let mut entries: Vec<PathBuf> = fs::read_dir(path)
        .map_err(|e| {
            ProtocolError::Operation(format!(
                "failed to list migrations directory `{}`: {e}",
                path.display()
            ))
        })?
        .filter_map(|e| e.ok().map(|de| de.path()))
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("sql"))
        })
        .collect();
    entries.sort();
    for p in entries {
        let name = p
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("migration.sql")
            .to_string();
        let sql = fs::read_to_string(&p).map_err(|e| {
            ProtocolError::Operation(format!("failed to read SQL file `{}`: {e}", p.display()))
        })?;
        files.push((name, sql));
    }
    Ok(files)
}

/// Executes live migration lock proving against either a live PostgreSQL instance
/// (`postgres://` / `postgresql://` via `prove_postgres_migrations_under_replay` and `pg_locks`)
/// or a SQLite database file (via `prove_sqlite_migrations_under_replay`).
pub async fn prove_live_db_migrations(
    live_db: &str,
    migration_files: &[(String, String)],
    workload_queries: &[String],
    max_allowed_lock_ms: u64,
) -> Result<(String, DbLockProof, Vec<String>), ProtocolError> {
    let mut failure_reasons = Vec::new();

    if is_postgres_dsn(live_db) {
        let cfg = PostgresMigrationConfig {
            max_allowed_lock_ms,
            ..PostgresMigrationConfig::default()
        };
        let report = prove_postgres_migrations_under_replay(
            live_db.trim(),
            migration_files,
            workload_queries,
            &cfg,
        )
        .await
        .map_err(|e| ProtocolError::Operation(format!("postgres migration proof failed: {e}")))?;

        for ddl_err in &report.ddl_errors {
            failure_reasons.push(format!("PostgreSQL migration DDL error: {ddl_err}"));
        }
        for lock_err in &report.lock_timeout_failures {
            failure_reasons.push(format!(
                "PostgreSQL migration lock_timeout exceeded: {lock_err}"
            ));
        }
        for reg in &report.plan_regressions {
            failure_reasons.push(format!(
                "PostgreSQL query plan regression on `{}`: {} -> {}",
                reg.query,
                reg.before_plan.join(" / "),
                reg.after_plan.join(" / ")
            ));
        }
        if !report.db_lock_proof.passed {
            failure_reasons.push(format!(
                "PostgreSQL ACCESS EXCLUSIVE lock duration {}ms exceeded limit {}ms (blocked queries: {})",
                report.db_lock_proof.max_access_exclusive_ms,
                report.db_lock_proof.max_allowed_lock_ms,
                report.db_lock_proof.blocked_queries_observed
            ));
        }
        Ok((
            "postgres".to_string(),
            report.db_lock_proof,
            failure_reasons,
        ))
    } else {
        let db_path = Path::new(live_db);
        let res = prove_sqlite_migrations_under_replay(
            db_path,
            migration_files,
            workload_queries,
            max_allowed_lock_ms,
            4,
        )
        .await
        .map_err(|e| ProtocolError::Operation(format!("sqlite migration proof failed: {e}")))?;

        if !res.integrity_ok {
            failure_reasons
                .push("SQLite PRAGMA integrity_check failed after migration".to_string());
        }
        if res.foreign_key_violations > 0 {
            failure_reasons.push(format!(
                "SQLite migration introduced {} foreign key violation(s)",
                res.foreign_key_violations
            ));
        }
        for reg in &res.plan_regressions {
            failure_reasons.push(format!(
                "SQLite query plan regression on `{}`: {} -> {}",
                reg.query,
                reg.before_plan.join(" / "),
                reg.after_plan.join(" / ")
            ));
        }
        if !res.db_lock_proof.passed {
            failure_reasons.push(format!(
                "SQLite migration write lock {}ms exceeded limit {}ms (blocked readers: {})",
                res.db_lock_proof.max_access_exclusive_ms,
                res.db_lock_proof.max_allowed_lock_ms,
                res.db_lock_proof.blocked_queries_observed
            ));
        }
        Ok(("sqlite".to_string(), res.db_lock_proof, failure_reasons))
    }
}

fn resolve_workspace_or_abs_path(root_dir: &Path, raw: &str) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        root_dir.join(p)
    }
}

impl ForgewayEngine {
    /// Executes static SQL migration lock lint plus optional live SQLite or PostgreSQL
    /// (`pg_locks` / `EXPLAIN`) migration lock proving.
    pub async fn sql_prove_async(
        &self,
        req: &SqlProveRequest,
    ) -> Result<SqlProveResponse, ProtocolError> {
        let mig_path = resolve_workspace_or_abs_path(self.root_dir(), &req.migrations_dir);
        let files = load_sql_migration_files(&mig_path)?;
        let sql_lint = lint_sql_migrations(&files);

        let mut failure_reasons = Vec::new();
        if !sql_lint.passed {
            for finding in &sql_lint.findings {
                failure_reasons.push(format!(
                    "SQL lint [{}] {}: {}",
                    finding.rule_id, finding.file, finding.message
                ));
            }
        }

        let max_lock_ms = req
            .max_allowed_lock_ms
            .unwrap_or(self.config().fork.max_lock_ms);
        let (engine_kind, db_lock_proof) = if let Some(ref live_db) = req.live_db {
            let resolved_db = if is_postgres_dsn(live_db) {
                live_db.clone()
            } else {
                resolve_workspace_or_abs_path(self.root_dir(), live_db)
                    .display()
                    .to_string()
            };
            let (kind, proof, live_failures) =
                prove_live_db_migrations(&resolved_db, &files, &req.workload_queries, max_lock_ms)
                    .await?;
            failure_reasons.extend(live_failures);
            (kind, Some(proof))
        } else {
            ("static".to_string(), None)
        };

        let passed = sql_lint.passed
            && db_lock_proof.as_ref().is_none_or(|p| p.passed)
            && failure_reasons.is_empty();

        Ok(SqlProveResponse {
            sql_lint,
            engine: engine_kind,
            db_lock_proof,
            passed,
            failure_reasons,
        })
    }

    /// Blocking wrapper around [`Self::sql_prove_async`] for sync MCP handlers.
    pub fn sql_prove_blocking(
        &self,
        req: &SqlProveRequest,
    ) -> Result<SqlProveResponse, ProtocolError> {
        run_async_from_sync(self.sql_prove_async(req))
    }

    /// Runs a live Tri-Fork differential HTTP replay against `base_a`, `base_b`, and `candidate`.
    pub async fn replay_traffic_async(
        &self,
        req: &ReplayTrafficRequest,
    ) -> Result<TriForkProofReport, ProtocolError> {
        let corpus_path = resolve_workspace_or_abs_path(self.root_dir(), &req.corpus_path);
        let corpus = load_corpus(&corpus_path).map_err(|e| {
            ProtocolError::Operation(format!(
                "failed to load replay corpus `{}`: {e}",
                corpus_path.display()
            ))
        })?;
        let _ = persist_replay_corpus_in_state_dir(self.state_dir(), &corpus);
        let measured = run_trifork_proof_measured(
            &corpus,
            &req.base_a,
            &req.base_b,
            &req.candidate,
            &self.config().replay,
        )
        .await
        .map_err(|e| ProtocolError::Operation(format!("tri-fork replay failed: {e}")))?;
        Ok(measured.report)
    }

    /// Blocking wrapper around [`Self::replay_traffic_async`].
    pub fn replay_traffic_blocking(
        &self,
        req: &ReplayTrafficRequest,
    ) -> Result<TriForkProofReport, ProtocolError> {
        run_async_from_sync(self.replay_traffic_async(req))
    }

    /// Runs a deterministic Headless Chrome screenshot & DOM visual diff proof.
    pub async fn browser_prove_async(
        &self,
        req: &BrowserProveRequest,
    ) -> Result<BrowserProofReport, ProtocolError> {
        let mut policy: BrowserPolicyConfig = self.config().browser.clone();
        let env_browser = std::env::var("FORGEWAY_BROWSER_BINARY").ok();
        policy.binary_path = crate::resolve_safe_browser_binary(
            env_browser,
            policy.binary_path.as_deref(),
            self.root_dir(),
        )?;
        if !req.routes.is_empty() {
            policy.routes = req.routes.clone();
        } else if policy.routes.is_empty() {
            policy.routes = vec!["/".to_string()];
        }
        let epoch_ms = req.epoch_ms.unwrap_or(1_735_689_600_000);
        prove_routes_with_live_browser(
            &policy,
            &req.base_url,
            &req.candidate_url,
            BTreeMap::new(),
            epoch_ms,
        )
        .await
        .map_err(|e| ProtocolError::Operation(format!("browser visual proof failed: {e}")))
    }

    /// Blocking wrapper around [`Self::browser_prove_async`].
    pub fn browser_prove_blocking(
        &self,
        req: &BrowserProveRequest,
    ) -> Result<BrowserProofReport, ProtocolError> {
        run_async_from_sync(self.browser_prove_async(req))
    }

    /// Returns live measured profiles (with failure reasons), trace waterfalls, and active sandboxes.
    pub fn inspect_trace(
        &self,
        req: &InspectTraceRequest,
    ) -> Result<InspectTraceResponse, ProtocolError> {
        let limit = req.limit.unwrap_or(10).clamp(1, 50);
        let mut profiles = self
            .telemetry_store()
            .list_feature_profiles(limit)
            .map_err(|e| ProtocolError::Operation(e.to_string()))?;
        if let Some(ref pid) = req.profile_id {
            let trimmed = pid.trim();
            if !trimmed.is_empty() {
                profiles.retain(|p| p.profile_id == trimmed);
            }
        }
        let active_forks = self.fork_manager().list_forks().unwrap_or_default();
        let recent_runs = self.store().list_proof_runs(limit).unwrap_or_default();
        let mut replay_sessions = load_replay_sessions_for_console(
            Some(self.state_dir()),
            self.config(),
            &active_forks,
            &recent_runs,
            Some(self.telemetry_store()),
        );
        replay_sessions.truncate(limit);
        Ok(InspectTraceResponse {
            profiles,
            replay_sessions,
            active_forks,
        })
    }

    /// Unified Split-Plane branch comparison (`forgeway compare` & MCP `compare_branch`):
    /// runs Plane 2 (CoW dual-fork sandboxed tests + unperturbed A/B profiling + traces)
    /// alongside Plane 1 (SQL lint + live Postgres/SQLite lock proof + optional Tri-Fork
    /// replay + optional deterministic Chrome visual diff) and emits ONE verdict,
    /// ONE `Why This PR Failed` report, and ONE Ed25519 DSSE receipt.
    pub async fn compare_branch_async(
        &self,
        req: &CompareBranchRequest,
    ) -> Result<CompareBranchResponse, ProtocolError> {
        let auto_req = AutoMeasureRequest {
            app_name: req.app_name.clone(),
            feature_name: req.feature_name.clone(),
            baseline_ref: req.baseline_ref.clone(),
            candidate_ref: req.candidate_ref.clone(),
            rounds: req.rounds,
            warmup_rounds: req.warmup_rounds,
            concurrency: req.concurrency,
            emulate_target: req.emulate_target.clone(),
            build_cmd: req.build_cmd.clone(),
            start_cmd: req.start_cmd.clone(),
            health_path: req.health_path.clone(),
            extra_endpoints: req.extra_endpoints.clone(),
            ..Default::default()
        };

        let alarm_engine = AlarmEngine::new(self.alarm_store().clone());
        let ctx = AutoMeasureContext {
            root_dir: self.root_dir(),
            state_dir: self.state_dir(),
            config: self.config(),
            signer: self.signer(),
            state_store: self.store(),
            telemetry_store: self.telemetry_store(),
            alarm_engine: Some(&alarm_engine),
        };

        let auto_resp = run_auto_measure_pipeline(&ctx, &auto_req)
            .await
            .map_err(ProtocolError::from)?;

        let mut profile = auto_resp.profile;
        let discovery = auto_resp.discovery;
        let mut plane1_failures: Vec<String> = Vec::new();
        let mut sql_lint_out = None;
        let mut db_lock_proof_out = None;
        let mut tri_fork_out = None;
        let mut browser_proof_out = None;

        // Plane 1A: SQL migration lint + live SQLite/Postgres `pg_locks` proof
        let effective_mig_dir = req.migrations_dir.clone().or_else(|| {
            let default_dir = self.root_dir().join("migrations");
            if default_dir.is_dir() {
                Some("migrations".to_string())
            } else {
                None
            }
        });
        if let Some(mig_dir) = effective_mig_dir {
            let started = Instant::now();
            let sql_resp = self
                .sql_prove_async(&SqlProveRequest {
                    migrations_dir: mig_dir.clone(),
                    live_db: req.live_db.clone(),
                    workload_queries: req.workload_queries.clone(),
                    max_allowed_lock_ms: Some(self.config().fork.max_lock_ms),
                })
                .await?;
            let ms = started.elapsed().as_millis() as u64;

            profile.ci_steps.push(CiStepReport {
                name: "sql-migration-lint".to_string(),
                status: if sql_resp.sql_lint.passed {
                    "passed".to_string()
                } else {
                    "failed".to_string()
                },
                duration_ms: ms,
                detail: Some(format!(
                    "{} file(s) checked, {} finding(s)",
                    sql_resp.sql_lint.files_checked,
                    sql_resp.sql_lint.findings.len()
                )),
            });

            if let Some(ref lock_proof) = sql_resp.db_lock_proof {
                profile.ci_steps.push(CiStepReport {
                    name: format!("live-{}-lock-proof", sql_resp.engine),
                    status: if lock_proof.passed {
                        "passed".to_string()
                    } else {
                        "failed".to_string()
                    },
                    duration_ms: ms,
                    detail: Some(format!(
                        "max_lock={}ms (limit {}ms), blocked={}",
                        lock_proof.max_access_exclusive_ms,
                        lock_proof.max_allowed_lock_ms,
                        lock_proof.blocked_queries_observed
                    )),
                });
            }

            plane1_failures.extend(sql_resp.failure_reasons);
            sql_lint_out = Some(sql_resp.sql_lint);
            db_lock_proof_out = sql_resp.db_lock_proof;
        }

        // Plane 1B: Optional Tri-Fork functional traffic replay
        if let (Some(corpus), Some(ba), Some(bb), Some(cand)) = (
            req.corpus_path.as_ref(),
            req.base_a_url.as_ref(),
            req.base_b_url.as_ref(),
            req.candidate_url.as_ref(),
        ) {
            let started = Instant::now();
            let mut report = self
                .replay_traffic_async(&ReplayTrafficRequest {
                    corpus_path: corpus.clone(),
                    base_a: ba.clone(),
                    base_b: bb.clone(),
                    candidate: cand.clone(),
                })
                .await?;
            let ms = started.elapsed().as_millis() as u64;
            if let Some(ref lp) = db_lock_proof_out {
                if !lp.passed {
                    report.passed = false;
                }
                report.db_lock_proof = Some(lp.clone());
            }
            profile.ci_steps.push(CiStepReport {
                name: "tri-fork-replay".to_string(),
                status: if report.passed {
                    "passed".to_string()
                } else {
                    "failed".to_string()
                },
                duration_ms: ms,
                detail: Some(format!(
                    "{} exchanges, {} breaking delta(s)",
                    report.total_exchanges, report.breaking_deltas
                )),
            });
            if !report.passed {
                for d in report.deltas.iter().filter(|d| d.is_breaking) {
                    plane1_failures.push(format!(
                        "Tri-Fork replay regression on {} {}: {} -> {}",
                        d.method, d.path, d.base_summary, d.candidate_summary
                    ));
                }
                if report.breaking_deltas == 0 {
                    plane1_failures.push("Tri-Fork differential replay failed".to_string());
                }
            }
            tri_fork_out = Some(report);
        }

        // Plane 1C: Optional deterministic Headless Chrome visual diff proof
        if let (Some(b_url), Some(c_url)) = (
            req.browser_base_url.as_ref(),
            req.browser_candidate_url.as_ref(),
        ) {
            let started = Instant::now();
            let b_report = self
                .browser_prove_async(&BrowserProveRequest {
                    base_url: b_url.clone(),
                    candidate_url: c_url.clone(),
                    routes: req.browser_routes.clone(),
                    epoch_ms: None,
                })
                .await?;
            let ms = started.elapsed().as_millis() as u64;
            let total_diff_px: u64 = b_report.route_proofs.iter().map(|r| r.diff_pixels).sum();
            profile.ci_steps.push(CiStepReport {
                name: "browser-visual-proof".to_string(),
                status: if b_report.passed {
                    "passed".to_string()
                } else {
                    "failed".to_string()
                },
                duration_ms: ms,
                detail: Some(format!(
                    "{} route(s), {} differing pixel(s)",
                    b_report.routes_checked, total_diff_px
                )),
            });
            if !b_report.passed {
                plane1_failures.push(format!(
                    "Browser visual proof failed ({total_diff_px} differing pixels across {} routes)",
                    b_report.routes_checked
                ));
            }
            browser_proof_out = Some(b_report);
        }

        // Plane 1D: Explicit Post-State Database Multiset & Integrity Diff (`base_a_db` vs `candidate_db`)
        let mut db_diff_signal = None;
        if let (Some(raw_ba_db), Some(raw_cand_db)) =
            (req.base_a_db.as_ref(), req.candidate_db.as_ref())
        {
            let started = Instant::now();
            let resolved_ba = if is_postgres_dsn(raw_ba_db) {
                raw_ba_db.trim().to_string()
            } else {
                resolve_workspace_or_abs_path(self.root_dir(), raw_ba_db)
                    .display()
                    .to_string()
            };
            let resolved_bb = req.base_b_db.as_ref().map(|bb| {
                if is_postgres_dsn(bb) {
                    bb.trim().to_string()
                } else {
                    resolve_workspace_or_abs_path(self.root_dir(), bb)
                        .display()
                        .to_string()
                }
            });
            let resolved_cand = if is_postgres_dsn(raw_cand_db) {
                raw_cand_db.trim().to_string()
            } else {
                resolve_workspace_or_abs_path(self.root_dir(), raw_cand_db)
                    .display()
                    .to_string()
            };
            let db_diff = diff_database_post_state_async(
                &resolved_ba,
                resolved_bb.as_deref(),
                &resolved_cand,
            )
            .await
            .map_err(|e| ProtocolError::Operation(format!("post-state DB diff failed: {e}")))?;
            let ms = started.elapsed().as_millis() as u64;
            profile.ci_steps.push(CiStepReport {
                name: "db-post-state-diff".to_string(),
                status: if db_diff.passed {
                    "passed".to_string()
                } else {
                    "failed".to_string()
                },
                duration_ms: ms,
                detail: Some(db_diff.summary.clone()),
            });
            if !db_diff.passed {
                plane1_failures.push(db_diff.summary.clone());
            }
            db_diff_signal = Some(ExternalCheckSignal {
                source: "db-post-state-diff".to_string(),
                passed: db_diff.passed,
                raised_risk: if db_diff.passed {
                    None
                } else {
                    Some(RiskLevel::High)
                },
                summary: db_diff.summary.clone(),
            });
            profile.db_post_state_diff = Some(db_diff);
        }

        // Plane 1E: Declarative `[[invariants]]` (SQL + CEL + Hermetic Wasm + Non-Vacuity Witnesses)
        let mut invariants_signal = None;
        if !self.config().invariants.is_empty() {
            let started = Instant::now();
            let effective_cand_db = req
                .candidate_db
                .as_ref()
                .or(req.live_db.as_ref())
                .map(|raw| {
                    if is_postgres_dsn(raw) {
                        raw.trim().to_string()
                    } else {
                        resolve_workspace_or_abs_path(self.root_dir(), raw)
                            .display()
                            .to_string()
                    }
                })
                .or_else(|| {
                    let post_state_snap = self.state_dir().join("post-state-candidate.sqlite");
                    if post_state_snap.is_file() {
                        Some(post_state_snap.display().to_string())
                    } else {
                        discover_single_workspace_sqlite_db(self.root_dir())
                    }
                });
            let (inv_report, inv_failures) = evaluate_configured_invariants_async(
                self.root_dir(),
                &self.config().invariants,
                effective_cand_db.as_deref(),
                &profile,
                tri_fork_out.as_ref(),
                profile.db_post_state_diff.as_ref(),
            )
            .await?;
            let ms = started.elapsed().as_millis() as u64;
            let inv_summary = format!(
                "{}/{} invariant(s) passed ({} vacuous)",
                inv_report.passed_rules, inv_report.total_rules, inv_report.vacuous_rules
            );
            profile.ci_steps.push(CiStepReport {
                name: "data-invariants".to_string(),
                status: if inv_report.passed {
                    "passed".to_string()
                } else {
                    "failed".to_string()
                },
                duration_ms: ms,
                detail: Some(inv_summary.clone()),
            });
            plane1_failures.extend(inv_failures);
            invariants_signal = Some(ExternalCheckSignal {
                source: "data-invariants".to_string(),
                passed: inv_report.passed,
                raised_risk: if inv_report.passed {
                    None
                } else {
                    Some(RiskLevel::High)
                },
                summary: inv_summary,
            });
            profile.invariants = Some(inv_report);
        }

        // Plane 1F & 1G: Day-0 Choice-Sequence Stateful API Exploration & Concurrency Race Prover
        let do_explore = req
            .explore_properties
            .unwrap_or(self.config().verify.explore_properties);
        let do_races = req.prove_races.unwrap_or(self.config().verify.prove_races);
        let mut pbt_signal = None;
        let mut race_signal = None;

        if do_explore || do_races {
            let mut explore_routes: Vec<ExploreRouteSpec> = Vec::new();
            let openapi_candidate = req
                .openapi_path
                .as_ref()
                .map(|p| resolve_workspace_or_abs_path(self.root_dir(), p))
                .or_else(|| {
                    let default_oa = self.root_dir().join("openapi.json");
                    if default_oa.is_file() {
                        Some(default_oa)
                    } else {
                        None
                    }
                });
            if let Some(oa_path) = openapi_candidate {
                if let Ok(raw_oa) = fs::read_to_string(&oa_path) {
                    if let Ok(parsed_oa) = parse_openapi_routes(&raw_oa) {
                        explore_routes.extend(parsed_oa);
                    }
                }
            }
            for dr in routes_from_discovered(&discovery.discovered_routes) {
                if !explore_routes
                    .iter()
                    .any(|e| e.method == dr.method && e.path_template == dr.path_template)
                {
                    explore_routes.push(dr);
                }
            }
            for er in parse_route_strings(&req.extra_endpoints) {
                if !explore_routes
                    .iter()
                    .any(|e| e.method == er.method && e.path_template == er.path_template)
                {
                    explore_routes.push(er);
                }
            }

            let sql_invs: Vec<(String, String, bool)> = self
                .config()
                .invariants
                .iter()
                .filter_map(|inv| {
                    inv.sql
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|sql| (inv.name.clone(), sql.to_string(), inv.allow_vacuous))
                })
                .collect();

            let replays_dir = self.state_dir().join("replays");
            let explore_cases = req
                .explore_cases
                .unwrap_or(self.config().verify.explore_cases);
            let race_concurrency = self.config().verify.race_concurrency.max(2);

            if let Some(ref explicit_cand_url) = req.candidate_url {
                let live_db_resolved =
                    req.candidate_db
                        .as_ref()
                        .or(req.live_db.as_ref())
                        .map(|raw| {
                            if is_postgres_dsn(raw) {
                                raw.trim().to_string()
                            } else {
                                resolve_workspace_or_abs_path(self.root_dir(), raw)
                                    .display()
                                    .to_string()
                            }
                        });
                let clean_backup_guard = TempFileGuard(live_db_resolved.as_ref().and_then(|db| {
                    if !is_postgres_dsn(db) && Path::new(db).is_file() {
                        let tmp = self.state_dir().join(format!(
                            "plane1-clean-backup-{}-{}.sqlite",
                            std::process::id(),
                            &fw_protocol::sha256_hex(now_utc_rfc3339().as_bytes())[..8]
                        ));
                        fs::copy(Path::new(db), &tmp).ok().map(|_| tmp)
                    } else {
                        None
                    }
                }));
                let clean_backup = clean_backup_guard.0.clone();

                if do_explore {
                    let started = Instant::now();
                    let p_rep = explore_api_properties_async(
                        explicit_cand_url,
                        req.base_a_url.as_deref(),
                        &explore_routes,
                        &PropertyExploreConfig {
                            seed: self.config().browser.seed,
                            cases: explore_cases,
                            max_steps_per_case: 4,
                            max_shrink_probes: 36,
                            candidate_db: live_db_resolved.clone(),
                            clean_sqlite_backup: clean_backup.clone(),
                            sql_invariants: sql_invs.clone(),
                            replays_dir: Some(replays_dir.clone()),
                        },
                    )
                    .await
                    .map_err(|e| {
                        ProtocolError::Operation(format!("property exploration failed: {e}"))
                    })?;
                    let ms = started.elapsed().as_millis() as u64;
                    profile.ci_steps.push(CiStepReport {
                        name: "property-exploration".to_string(),
                        status: if p_rep.passed {
                            "passed".to_string()
                        } else {
                            "failed".to_string()
                        },
                        duration_ms: ms,
                        detail: Some(p_rep.summary.clone()),
                    });
                    if !p_rep.passed {
                        for cex in &p_rep.counterexamples {
                            plane1_failures.push(format!(
                                "Property `{}` failed (shrunk {} -> {} step(s)): {}",
                                cex.property, cex.original_steps, cex.shrunk_steps, cex.explanation
                            ));
                        }
                    }
                    pbt_signal = Some(ExternalCheckSignal {
                        source: "property-exploration".to_string(),
                        passed: p_rep.passed,
                        raised_risk: if p_rep.passed {
                            None
                        } else {
                            Some(RiskLevel::High)
                        },
                        summary: p_rep.summary.clone(),
                    });
                    profile.property_exploration = Some(p_rep);
                }

                if do_races {
                    let started = Instant::now();
                    let r_rep = prove_endpoint_concurrency_races_async(
                        explicit_cand_url,
                        &explore_routes,
                        &RaceProverConfig {
                            concurrency: race_concurrency,
                            pg_wire_barrier_used: false,
                            candidate_db: live_db_resolved,
                            clean_sqlite_backup: clean_backup.clone(),
                            sql_invariants: sql_invs,
                            replays_dir: Some(replays_dir),
                        },
                    )
                    .await
                    .map_err(|e| ProtocolError::Operation(format!("race proof failed: {e}")))?;
                    let ms = started.elapsed().as_millis() as u64;
                    profile.ci_steps.push(CiStepReport {
                        name: "concurrency-race-proof".to_string(),
                        status: if r_rep.passed {
                            "passed".to_string()
                        } else {
                            "failed".to_string()
                        },
                        duration_ms: ms,
                        detail: Some(r_rep.summary.clone()),
                    });
                    if !r_rep.passed {
                        for anom in &r_rep.anomalies {
                            plane1_failures.push(anom.explanation.clone());
                        }
                    }
                    race_signal = Some(ExternalCheckSignal {
                        source: "concurrency-race-proof".to_string(),
                        passed: r_rep.passed,
                        raised_risk: if r_rep.passed {
                            None
                        } else {
                            Some(RiskLevel::High)
                        },
                        summary: r_rep.summary.clone(),
                    });
                    profile.race_proof = Some(r_rep);
                }

                drop(clean_backup_guard);
            } else if let Some(start_tpl) = req
                .start_cmd
                .clone()
                .or_else(|| discovery.detected_start_cmd.clone())
            {
                // Auto-boot an isolated Plane 1 CoW fork server in system temp scratch so
                // destructive property exploration and concurrent race waves never touch the
                // user's working-tree database or active fork registry!
                let fork_id = format!(
                    "p1-verify-{}-{}",
                    std::process::id(),
                    &profile.profile_id[..profile.profile_id.len().min(10)]
                );
                let scratch_base = std::env::temp_dir().join(format!("forgeway-{fork_id}"));
                let _scratch_guard = TempDirGuard(scratch_base.clone());
                let scratch_root = scratch_base.join("forks");
                let _ = fs::create_dir_all(&scratch_root);
                let ephemeral_fm = ForkManager::new(scratch_base.join("fork-meta"))
                    .map(|fm| fm.with_allow_unsealed(true))
                    .map_err(|e| {
                        ProtocolError::Operation(format!(
                            "failed to initialize Plane 1 verification fork manager: {e}"
                        ))
                    })?;
                let fork_res = ephemeral_fm.create_fork_with_options(
                    &ForkSpec {
                        fork_id: fork_id.clone(),
                        source_dir: self.root_dir().to_string_lossy().into_owned(),
                        target_root: scratch_root.to_string_lossy().into_owned(),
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
                );
                match fork_res {
                    Ok(fork_handle) => {
                        let fork_dir = PathBuf::from(&fork_handle.fork_dir);
                        let _ = decouple_hardlinks_in_worktree(&fork_dir);
                        if !profile.candidate_ref.eq_ignore_ascii_case("WORKTREE") {
                            if let Err(e) =
                                materialize_git_ref_in_fork(&fork_dir, &profile.candidate_ref)
                            {
                                let _ = ephemeral_fm.destroy_fork(&fork_handle.fork_id);
                                let _ = fs::remove_dir_all(&scratch_base);
                                return Err(ProtocolError::from(e));
                            }
                        }
                        let fork_db = req
                            .candidate_db
                            .as_ref()
                            .map(|raw| {
                                if is_postgres_dsn(raw) {
                                    raw.trim().to_string()
                                } else {
                                    fork_dir.join(raw).display().to_string()
                                }
                            })
                            .or_else(|| discover_single_workspace_sqlite_db(&fork_dir));
                        let clean_backup_guard = TempFileGuard(fork_db.as_ref().and_then(|db| {
                            if !is_postgres_dsn(db) && Path::new(db).is_file() {
                                let tmp = scratch_base.join(format!("{fork_id}-clean.sqlite"));
                                fs::copy(Path::new(db), &tmp).ok().map(|_| tmp)
                            } else {
                                None
                            }
                        }));
                        let clean_backup = clean_backup_guard.0.clone();

                        let pg_proxy = maybe_start_fork_pg_proxy(
                            &fork_dir,
                            &profile.app_name,
                            "plane1-verify",
                            self.telemetry_store().clone(),
                        )
                        .await;
                        let health_probe = req
                            .health_path
                            .clone()
                            .or_else(|| {
                                explore_routes
                                    .iter()
                                    .find(|r| r.method == "GET")
                                    .map(|r| r.path_template.clone())
                            })
                            .unwrap_or_else(|| "/".to_string());

                        let mut fork_run_err: Option<ProtocolError> = None;
                        match spawn_ephemeral_fork_server(
                            &fork_dir,
                            &start_tpl,
                            &health_probe,
                            None,
                            pg_proxy.as_ref().map(|(_, u)| u.as_str()),
                            &profile.app_name,
                            "plane1-verify",
                        )
                        .await
                        {
                            Ok(mut srv) => {
                                let srv_url = srv.base_url();
                                if do_explore {
                                    let started = Instant::now();
                                    match explore_api_properties_async(
                                        &srv_url,
                                        None,
                                        &explore_routes,
                                        &PropertyExploreConfig {
                                            seed: self.config().browser.seed,
                                            cases: explore_cases,
                                            max_steps_per_case: 4,
                                            max_shrink_probes: 36,
                                            candidate_db: fork_db.clone(),
                                            clean_sqlite_backup: clean_backup.clone(),
                                            sql_invariants: sql_invs.clone(),
                                            replays_dir: Some(replays_dir.clone()),
                                        },
                                    )
                                    .await
                                    {
                                        Ok(p_rep) => {
                                            let ms = started.elapsed().as_millis() as u64;
                                            profile.ci_steps.push(CiStepReport {
                                                name: "property-exploration".to_string(),
                                                status: if p_rep.passed {
                                                    "passed".to_string()
                                                } else {
                                                    "failed".to_string()
                                                },
                                                duration_ms: ms,
                                                detail: Some(p_rep.summary.clone()),
                                            });
                                            if !p_rep.passed {
                                                for cex in &p_rep.counterexamples {
                                                    plane1_failures.push(format!(
                                                        "Property `{}` failed (shrunk {} -> {} step(s)): {}",
                                                        cex.property,
                                                        cex.original_steps,
                                                        cex.shrunk_steps,
                                                        cex.explanation
                                                    ));
                                                }
                                            }
                                            pbt_signal = Some(ExternalCheckSignal {
                                                source: "property-exploration".to_string(),
                                                passed: p_rep.passed,
                                                raised_risk: if p_rep.passed {
                                                    None
                                                } else {
                                                    Some(RiskLevel::High)
                                                },
                                                summary: p_rep.summary.clone(),
                                            });
                                            profile.property_exploration = Some(p_rep);
                                        }
                                        Err(e) => {
                                            fork_run_err = Some(ProtocolError::Operation(format!(
                                                "property exploration failed: {e}"
                                            )));
                                        }
                                    }
                                }

                                if fork_run_err.is_none() && do_races {
                                    if let Some((ref proxy_handle, _)) = pg_proxy {
                                        proxy_handle.enable_select_before_write_barrier(
                                            race_concurrency,
                                            120,
                                        );
                                    }
                                    let started = Instant::now();
                                    match prove_endpoint_concurrency_races_async(
                                        &srv_url,
                                        &explore_routes,
                                        &RaceProverConfig {
                                            concurrency: race_concurrency,
                                            pg_wire_barrier_used: pg_proxy.is_some(),
                                            candidate_db: fork_db,
                                            clean_sqlite_backup: clean_backup.clone(),
                                            sql_invariants: sql_invs,
                                            replays_dir: Some(replays_dir),
                                        },
                                    )
                                    .await
                                    {
                                        Ok(r_rep) => {
                                            let ms = started.elapsed().as_millis() as u64;
                                            profile.ci_steps.push(CiStepReport {
                                                name: "concurrency-race-proof".to_string(),
                                                status: if r_rep.passed {
                                                    "passed".to_string()
                                                } else {
                                                    "failed".to_string()
                                                },
                                                duration_ms: ms,
                                                detail: Some(r_rep.summary.clone()),
                                            });
                                            if !r_rep.passed {
                                                for anom in &r_rep.anomalies {
                                                    plane1_failures.push(anom.explanation.clone());
                                                }
                                            }
                                            race_signal = Some(ExternalCheckSignal {
                                                source: "concurrency-race-proof".to_string(),
                                                passed: r_rep.passed,
                                                raised_risk: if r_rep.passed {
                                                    None
                                                } else {
                                                    Some(RiskLevel::High)
                                                },
                                                summary: r_rep.summary.clone(),
                                            });
                                            profile.race_proof = Some(r_rep);
                                        }
                                        Err(e) => {
                                            fork_run_err = Some(ProtocolError::Operation(format!(
                                                "concurrency race proof failed: {e}"
                                            )));
                                        }
                                    }
                                    if let Some((ref proxy_handle, _)) = pg_proxy {
                                        proxy_handle.disable_select_before_write_barrier();
                                    }
                                }
                                srv.stop();
                            }
                            Err(e) => {
                                plane1_failures.push(format!(
                                    "Plane 1 verification server failed to boot: {e}"
                                ));
                            }
                        }
                        if let Some((proxy_handle, _)) = pg_proxy {
                            proxy_handle.shutdown().await;
                        }
                        drop(clean_backup_guard);
                        let _ = ephemeral_fm.destroy_fork(&fork_handle.fork_id);
                        if let Some(err) = fork_run_err {
                            return Err(err);
                        }
                    }
                    Err(e) => {
                        let _ = fs::remove_dir_all(&scratch_base);
                        return Err(ProtocolError::Operation(format!(
                            "failed to create Plane 1 verification CoW fork: {e}"
                        )));
                    }
                }
                let _ = fs::remove_dir_all(&scratch_base);
            }
        }

        // Plane 1H: Optional Headless Chrome CDP Boundary & Nullability Prober
        let do_browser_fuzz = req
            .browser_boundary_fuzz
            .unwrap_or(self.config().verify.browser_boundary_fuzz);
        let mut browser_fuzz_signal = None;
        if do_browser_fuzz {
            if let Some(target_b_url) = req
                .browser_candidate_url
                .as_ref()
                .or(req.candidate_url.as_ref())
            {
                let mut policy = self.config().browser.clone();
                let env_browser = std::env::var("FORGEWAY_BROWSER_BINARY").ok();
                policy.binary_path = crate::resolve_safe_browser_binary(
                    env_browser,
                    policy.binary_path.as_deref(),
                    self.root_dir(),
                )?;
                if !req.browser_routes.is_empty() {
                    policy.routes = req.browser_routes.clone();
                }
                let started = Instant::now();
                match probe_browser_routes_with_boundary_mutations(
                    &policy,
                    target_b_url,
                    &BTreeMap::new(),
                    1_735_689_600_000,
                )
                .await
                {
                    Ok(bf_rep) => {
                        let ms = started.elapsed().as_millis() as u64;
                        profile.ci_steps.push(CiStepReport {
                            name: "browser-boundary-probe".to_string(),
                            status: if bf_rep.passed {
                                "passed".to_string()
                            } else {
                                "failed".to_string()
                            },
                            duration_ms: ms,
                            detail: Some(bf_rep.summary.clone()),
                        });
                        if !bf_rep.passed {
                            for f in &bf_rep.findings {
                                plane1_failures.push(f.explanation.clone());
                            }
                        }
                        browser_fuzz_signal = Some(ExternalCheckSignal {
                            source: "browser-boundary-probe".to_string(),
                            passed: bf_rep.passed,
                            raised_risk: if bf_rep.passed {
                                None
                            } else {
                                Some(RiskLevel::High)
                            },
                            summary: bf_rep.summary.clone(),
                        });
                        profile.browser_boundary_probe = Some(bf_rep);
                    }
                    Err(BrowserError::BinaryNotFound(msg)) => {
                        profile.ci_steps.push(CiStepReport {
                            name: "browser-boundary-probe".to_string(),
                            status: "skipped".to_string(),
                            duration_ms: 0,
                            detail: Some(msg),
                        });
                    }
                    Err(e) => {
                        return Err(ProtocolError::Operation(format!(
                            "browser boundary probe failed: {e}"
                        )));
                    }
                }
            }
        }

        // Plane 1I: Optional Diff-Scoped Parallel CoW Mutation Adequacy Gate (`--mutate` / `[verify].mutate_diff`)
        let do_mutate = req.mutate_diff.unwrap_or(self.config().verify.mutate_diff);
        let mut mutation_signal = None;
        if do_mutate {
            let started = Instant::now();
            let mut_rep = fw_agent::verify_diff_mutations_in_workspace(
                self.root_dir(),
                self.state_dir(),
                &self.config().project.default_branch,
                self.config().verify.max_mutants,
                self.config().verify.min_mutation_score_pct,
                &fw_protocol::VerifyDiffMutationsRequest {
                    baseline_ref: Some(profile.baseline_ref.clone()),
                    candidate_ref: req.candidate_ref.clone(),
                    max_mutants: req.max_mutants,
                    min_mutation_score_pct: self.config().verify.min_mutation_score_pct,
                    test_cmd: None,
                },
            )
            .await?;
            let ms = started.elapsed().as_millis() as u64;
            profile.ci_steps.push(CiStepReport {
                name: "diff-mutation-gate".to_string(),
                status: if mut_rep.passed {
                    "passed".to_string()
                } else {
                    "failed".to_string()
                },
                duration_ms: ms,
                detail: Some(mut_rep.summary.clone()),
            });
            if !mut_rep.passed {
                plane1_failures.push(format!(
                    "Diff Mutation Coverage failed: {}",
                    mut_rep.summary
                ));
                for m in mut_rep.mutants.iter().filter(|m| !m.killed).take(5) {
                    plane1_failures.push(format!(
                        "Surviving mutant `{}` at `{}:{}` (`{}` -> `{}`): add a test covering this changed branch",
                        m.operator, m.file, m.line, m.original_snippet, m.mutated_snippet
                    ));
                }
            }
            mutation_signal = Some(ExternalCheckSignal {
                source: "diff-mutation-gate".to_string(),
                passed: mut_rep.passed,
                raised_risk: if mut_rep.passed {
                    None
                } else {
                    Some(RiskLevel::High)
                },
                summary: mut_rep.summary.clone(),
            });
            profile.diff_mutations = Some(mut_rep);
        }

        // Plane 1J: Sandboxed External Prover & PBT Suite Attestation (`[[verify.suites]]`)
        let mut prover_signals: Vec<ExternalCheckSignal> = Vec::new();
        if !self.config().verify.suites.is_empty() {
            let scratch_base = std::env::temp_dir().join(format!(
                "forgeway-prover-{}-{}",
                std::process::id(),
                &fw_protocol::sha256_hex(now_utc_rfc3339().as_bytes())[..10]
            ));
            let _prover_scratch_guard = TempDirGuard(scratch_base.clone());
            let _ = fs::create_dir_all(&scratch_base);
            let prover_fm = ForkManager::new(scratch_base.join("fm"))
                .map(|fm| fm.with_allow_unsealed(true))
                .map_err(|e| ProtocolError::Operation(format!("init prover ForkManager: {e}")))?;
            let forks_root = scratch_base.join("forks");
            let _ = fs::create_dir_all(&forks_root);
            let fork_handle = prover_fm
                .create_fork_with_options(
                    &ForkSpec {
                        fork_id: "plane1-prover".to_string(),
                        source_dir: self.root_dir().display().to_string(),
                        target_root: forks_root.display().to_string(),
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
                )
                .map_err(|e| {
                    let _ = fs::remove_dir_all(&scratch_base);
                    ProtocolError::Operation(format!("create prover CoW fork: {e}"))
                })?;
            let fork_dir = PathBuf::from(&fork_handle.fork_dir);
            let _ = decouple_hardlinks_in_worktree(&fork_dir);
            if let Some(ref cand_ref) = req.candidate_ref {
                if !cand_ref.eq_ignore_ascii_case("WORKTREE") {
                    if let Err(e) = materialize_git_ref_in_fork(&fork_dir, cand_ref) {
                        let _ = prover_fm.destroy_fork(&fork_handle.fork_id);
                        let _ = fs::remove_dir_all(&scratch_base);
                        return Err(ProtocolError::from(e));
                    }
                }
            }

            let backend = fw_agent::host_default_sandbox_backend();
            let backend_label = match backend {
                fw_protocol::AgentSandboxBackend::MacosSeatbelt => "macos_seatbelt",
                fw_protocol::AgentSandboxBackend::LinuxBubblewrap => "linux_bubblewrap",
                fw_protocol::AgentSandboxBackend::MicroVm => "micro_vm",
            };
            let inherited_env: BTreeMap<String, String> = std::env::vars().collect();

            for suite in &self.config().verify.suites {
                let exec_dir = match suite
                    .working_dir
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && *s != ".")
                {
                    Some(rel_wd) => match crate::confine_config_path_within_root(
                        &fork_dir,
                        rel_wd,
                        "verify.suites.working_dir",
                    ) {
                        Ok(p) => p,
                        Err(e) => {
                            let _ = prover_fm.destroy_fork(&fork_handle.fork_id);
                            let _ = fs::remove_dir_all(&scratch_base);
                            return Err(ProtocolError::InvalidConfig(e.to_string()));
                        }
                    },
                    None => fork_dir.clone(),
                };
                let argv = vec![
                    "/bin/sh".to_string(),
                    "-c".to_string(),
                    suite.command.clone(),
                ];
                let exec = fw_agent::run_command_in_sandbox(
                    backend,
                    &exec_dir,
                    &argv,
                    &inherited_env,
                    std::time::Duration::from_secs(120),
                )
                .await
                .map_err(|e| {
                    let _ = prover_fm.destroy_fork(&fork_handle.fork_id);
                    let _ = fs::remove_dir_all(&scratch_base);
                    ProtocolError::Operation(format!(
                        "external prover `{}` failed: {e}",
                        suite.name
                    ))
                })?;

                let combined_out = format!("{}\n{}", exec.stdout_utf8, exec.stderr_utf8);
                let output_sha256 = fw_protocol::sha256_hex(combined_out.as_bytes());
                let passed_suite = exec.succeeded();
                let exit_code = exec.exit_code.unwrap_or(-1);
                let summary = format!(
                    "suite `{}` ({}) {} in {}ms (sha256={})",
                    suite.name,
                    suite.kind,
                    if passed_suite { "passed" } else { "FAILED" },
                    exec.duration_ms,
                    &output_sha256[..12]
                );

                profile.ci_steps.push(CiStepReport {
                    name: format!("prover-{}", suite.name),
                    status: if passed_suite {
                        "passed".to_string()
                    } else {
                        "failed".to_string()
                    },
                    duration_ms: exec.duration_ms,
                    detail: Some(summary.clone()),
                });
                if !passed_suite {
                    plane1_failures.push(format!(
                        "Verification suite `{}` (`{}`) failed (exit {}): {}",
                        suite.name,
                        suite.command,
                        exit_code,
                        combined_out
                            .lines()
                            .find(|l| !l.trim().is_empty())
                            .unwrap_or("non-zero exit")
                    ));
                }
                prover_signals.push(ExternalCheckSignal {
                    source: format!("verify-suite:{}", suite.name),
                    passed: passed_suite,
                    raised_risk: if passed_suite {
                        None
                    } else {
                        Some(RiskLevel::High)
                    },
                    summary: format!("{} [output_sha256={output_sha256}]", summary),
                });
                profile
                    .prover_attestations
                    .push(fw_protocol::ExternalProverAttestation {
                        name: suite.name.clone(),
                        kind: suite.kind.clone(),
                        command: suite.command.clone(),
                        sandbox_backend: backend_label.to_string(),
                        network_denied: exec.network_denied,
                        exit_code,
                        duration_ms: exec.duration_ms,
                        output_sha256,
                        passed: passed_suite,
                        summary,
                    });
            }

            let _ = prover_fm.destroy_fork(&fork_handle.fork_id);
            let _ = fs::remove_dir_all(&scratch_base);
        }

        // Merge Plane 1 + Plane 2 failure reasons and escalate verdict if any Plane 1 check failed
        enrich_profile_failure_reasons(&mut profile);
        let mut genai_external_signal = None;
        if let Some(ref gd) = profile.genai {
            let genai_fails = evaluate_genai_budgets(gd, &self.config().genai);
            let genai_ok = genai_fails.is_empty();
            let detail = format!(
                "${:.4}/req ({:+.1}%), {:.0} tok/req ({:+.1}%)",
                gd.candidate.cost_per_req_usd,
                gd.cost_delta_pct,
                gd.candidate.tokens_per_req,
                gd.tokens_delta_pct
            );
            profile.ci_steps.push(CiStepReport {
                name: "ai-check".to_string(),
                status: if genai_ok {
                    "passed".to_string()
                } else {
                    "failed".to_string()
                },
                duration_ms: 0,
                detail: Some(detail.clone()),
            });
            if !genai_ok {
                for reason in &genai_fails {
                    if !profile.delta.failure_reasons.contains(reason)
                        && !plane1_failures.contains(reason)
                    {
                        plane1_failures.push(reason.clone());
                    }
                }
            }
            genai_external_signal = Some(ExternalCheckSignal {
                source: "ai-check".to_string(),
                passed: genai_ok,
                raised_risk: if genai_ok {
                    None
                } else {
                    Some(RiskLevel::High)
                },
                summary: if genai_ok {
                    detail
                } else {
                    genai_fails.join("; ")
                },
            });
        }
        if !plane1_failures.is_empty() {
            let mut merged = plane1_failures;
            merged.append(&mut profile.delta.failure_reasons);
            profile.delta.failure_reasons = merged;
            profile.delta.verdict = "blocked_regression".to_string();
        }

        // Non-blocking advisories (`review_perf`, e.g. mild laptop jitter) remain visible in
        // `failure_reasons`, while only `blocked_regression` fails the gate.
        let passed = profile.delta.verdict != "blocked_regression";
        let browser_diff_pixels = browser_proof_out
            .as_ref()
            .map(|bp| bp.route_proofs.iter().map(|r| r.diff_pixels).sum());

        // Sign ONE unified Split-Plane Ed25519 DSSE receipt
        let mut external_signals = vec![ExternalCheckSignal {
            source: "split-plane-compare".to_string(),
            passed,
            raised_risk: if passed { None } else { Some(RiskLevel::High) },
            summary: if passed {
                profile.delta.summary.clone()
            } else {
                profile
                    .delta
                    .failure_reasons
                    .first()
                    .cloned()
                    .unwrap_or_else(|| profile.delta.summary.clone())
            },
        }];
        if let Some(sig) = genai_external_signal {
            external_signals.push(sig);
        }
        if let Some(sig) = db_diff_signal {
            external_signals.push(sig);
        }
        if let Some(sig) = invariants_signal {
            external_signals.push(sig);
        }
        if let Some(sig) = pbt_signal {
            external_signals.push(sig);
        }
        if let Some(sig) = race_signal {
            external_signals.push(sig);
        }
        if let Some(sig) = browser_fuzz_signal {
            external_signals.push(sig);
        }
        if let Some(sig) = mutation_signal {
            external_signals.push(sig);
        }
        external_signals.extend(prover_signals);
        let bundle = ProofBundleInput {
            repo: format!("local/{}", profile.app_name),
            pr_number: None,
            base_commit: profile.baseline_ref.clone(),
            candidate_commit: profile.candidate_ref.clone(),
            change_category: Some("split-plane-compare".to_string()),
            environment: Some("local".to_string()),
            triggering_actor: "developer".to_string(),
            approving_actor: None,
            iac: None,
            sql_lint: sql_lint_out.clone(),
            tri_fork: tri_fork_out.clone(),
            browser: browser_proof_out.clone(),
            external_signals,
        };

        let (primary_risk, primary_passed) = match profile.delta.verdict.as_str() {
            "blocked_regression" => (RiskLevel::High, false),
            "review_perf" => (RiskLevel::Medium, true),
            _ => (RiskLevel::Low, true),
        };
        let primary_reasons = if profile.delta.failure_reasons.is_empty() {
            vec![profile.delta.summary.clone()]
        } else {
            profile.delta.failure_reasons.clone()
        };

        let decision = evaluate_gate_with_primary_proof(
            self.config(),
            &bundle,
            primary_passed,
            primary_risk,
            primary_reasons,
        );

        let receipt = sign_receipt(self.signer(), &bundle, decision.clone()).map_err(|e| {
            ProtocolError::Operation(format!("failed to sign compare receipt: {e}"))
        })?;
        let pubkey_hex = self.public_key_hex();
        let receipt_verified = matches!(verify_receipt(&receipt, &pubkey_hex), Ok(true));
        let receipt_id = receipt.receipt_id.clone();

        profile.receipt_id = Some(receipt_id.clone());
        profile.receipt_verified = receipt_verified;

        // Persist unified profile + proof run + receipt so `Changes` and `Traces` tabs show it immediately
        let _ = self.telemetry_store().save_feature_profile(&profile);
        let _ = self.store().save_receipt(&receipt);
        let _ = self.store().record_proof_run(&ProofRunSummary {
            run_id: format!(
                "cmp-{}",
                &profile.profile_id[..profile.profile_id.len().min(12)]
            ),
            created_at_utc: now_utc_rfc3339(),
            repo: bundle.repo,
            pr_number: None,
            candidate_commit: profile.candidate_ref.clone(),
            decision,
            receipt_id: Some(receipt_id.clone()),
            tri_fork_p99_delta_ms: Some(profile.delta.p99_delta_ms),
            browser_diff_pixels,
        });

        let markdown_report = render_feature_profile_markdown(&profile);
        let verdict = profile.delta.verdict.clone();
        let failure_reasons = profile.delta.failure_reasons.clone();

        let statistical_comparison = profile.statistical_comparison.clone();
        let db_post_state_diff = profile.db_post_state_diff.clone();
        let invariants = profile.invariants.clone();
        let property_exploration = profile.property_exploration.clone();
        let race_proof = profile.race_proof.clone();
        let browser_boundary_probe = profile.browser_boundary_probe.clone();
        let diff_mutations = profile.diff_mutations.clone();
        let prover_attestations = profile.prover_attestations.clone();

        Ok(CompareBranchResponse {
            profile,
            discovery,
            sql_lint: sql_lint_out,
            db_lock_proof: db_lock_proof_out,
            tri_fork: tri_fork_out,
            browser_proof: browser_proof_out,
            statistical_comparison,
            db_post_state_diff,
            invariants,
            property_exploration,
            race_proof,
            browser_boundary_probe,
            diff_mutations,
            prover_attestations,
            receipt_id,
            receipt_verified,
            verdict,
            passed,
            failure_reasons,
            markdown_report,
        })
    }

    /// Blocking wrapper around [`Self::compare_branch_async`] for sync MCP handlers.
    pub fn compare_branch_blocking(
        &self,
        req: &CompareBranchRequest,
    ) -> Result<CompareBranchResponse, ProtocolError> {
        run_async_from_sync(self.compare_branch_async(req))
    }

    /// Standalone mathematical property, post-state DB diff, `[[invariants]]`, and concurrency
    /// race oracle (`verify_properties` MCP tool).
    pub async fn verify_properties_async(
        &self,
        req: &VerifyPropertiesRequest,
    ) -> Result<VerifyPropertiesResponse, ProtocolError> {
        let mut failure_reasons = Vec::new();

        // 1. Optional post-state DB diff
        let db_post_state_diff = if let (Some(raw_ba), Some(raw_cand)) =
            (&req.base_a_db, &req.candidate_db)
        {
            let ba = if is_postgres_dsn(raw_ba) {
                raw_ba.trim().to_string()
            } else {
                crate::confine_config_path_within_root(self.root_dir(), raw_ba, "base_a_db")
                    .map_err(|e| ProtocolError::InvalidConfig(e.to_string()))?
                    .display()
                    .to_string()
            };
            let bb = match req.base_b_db.as_ref() {
                Some(raw_bb) => Some(if is_postgres_dsn(raw_bb) {
                    raw_bb.trim().to_string()
                } else {
                    crate::confine_config_path_within_root(self.root_dir(), raw_bb, "base_b_db")
                        .map_err(|e| ProtocolError::InvalidConfig(e.to_string()))?
                        .display()
                        .to_string()
                }),
                None => None,
            };
            let cand = if is_postgres_dsn(raw_cand) {
                raw_cand.trim().to_string()
            } else {
                crate::confine_config_path_within_root(self.root_dir(), raw_cand, "candidate_db")
                    .map_err(|e| ProtocolError::InvalidConfig(e.to_string()))?
                    .display()
                    .to_string()
            };
            let diff = diff_database_post_state_async(&ba, bb.as_deref(), &cand)
                .await
                .map_err(|e| ProtocolError::Operation(format!("db post-state diff: {e}")))?;
            if !diff.passed {
                failure_reasons.push(diff.summary.clone());
            }
            Some(diff)
        } else {
            None
        };

        let resolved_cand_db = match req.candidate_db.as_ref() {
            Some(raw_cand) => Some(if is_postgres_dsn(raw_cand) {
                raw_cand.trim().to_string()
            } else {
                crate::confine_config_path_within_root(self.root_dir(), raw_cand, "candidate_db")
                    .map_err(|e| ProtocolError::InvalidConfig(e.to_string()))?
                    .display()
                    .to_string()
            }),
            None => discover_single_workspace_sqlite_db(self.root_dir()),
        };

        // 2. Collect routes for stateful property exploration & race proving
        let mut routes: Vec<ExploreRouteSpec> = Vec::new();
        if let Some(ref oa_rel) = req.openapi_path {
            let oa_path =
                crate::confine_config_path_within_root(self.root_dir(), oa_rel, "openapi_path")
                    .map_err(|e| ProtocolError::InvalidConfig(e.to_string()))?;
            let raw_oa = fs::read_to_string(&oa_path).map_err(|e| {
                ProtocolError::Operation(format!("failed reading `{}`: {e}", oa_path.display()))
            })?;
            routes.extend(
                parse_openapi_routes(&raw_oa)
                    .map_err(|e| ProtocolError::Operation(format!("invalid OpenAPI JSON: {e}")))?,
            );
        }
        for r in parse_route_strings(&req.routes) {
            if !routes
                .iter()
                .any(|e| e.method == r.method && e.path_template == r.path_template)
            {
                routes.push(r);
            }
        }

        let sql_invs: Vec<(String, String, bool)> = self
            .config()
            .invariants
            .iter()
            .filter_map(|inv| {
                inv.sql
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|sql| (inv.name.clone(), sql.to_string(), inv.allow_vacuous))
            })
            .collect();

        let clean_backup_guard = TempFileGuard(resolved_cand_db.as_ref().and_then(|db| {
            if !is_postgres_dsn(db) && Path::new(db).is_file() {
                let tmp = self.state_dir().join(format!(
                    "verify-props-clean-{}-{}.sqlite",
                    std::process::id(),
                    &fw_protocol::sha256_hex(now_utc_rfc3339().as_bytes())[..8]
                ));
                fs::copy(Path::new(db), &tmp).ok().map(|_| tmp)
            } else {
                None
            }
        }));
        let clean_backup = clean_backup_guard.0.clone();
        let replays_dir = self.state_dir().join("replays");

        let mut property_exploration = None;
        let mut race_proof = None;
        if let Some(ref target_url) = req.target_url {
            let p_rep = explore_api_properties_async(
                target_url,
                req.baseline_url.as_deref(),
                &routes,
                &PropertyExploreConfig {
                    seed: req.seed.unwrap_or(self.config().browser.seed),
                    cases: req
                        .explore_cases
                        .unwrap_or(self.config().verify.explore_cases),
                    max_steps_per_case: 4,
                    max_shrink_probes: 36,
                    candidate_db: resolved_cand_db.clone(),
                    clean_sqlite_backup: clean_backup.clone(),
                    sql_invariants: sql_invs.clone(),
                    replays_dir: Some(replays_dir.clone()),
                },
            )
            .await
            .map_err(|e| ProtocolError::Operation(format!("property exploration failed: {e}")))?;
            if !p_rep.passed {
                for cex in &p_rep.counterexamples {
                    failure_reasons.push(format!(
                        "Property `{}` failed (shrunk {} -> {} step(s)): {}",
                        cex.property, cex.original_steps, cex.shrunk_steps, cex.explanation
                    ));
                }
            }
            property_exploration = Some(p_rep);

            if req.prove_races.unwrap_or(self.config().verify.prove_races) {
                let r_rep = prove_endpoint_concurrency_races_async(
                    target_url,
                    &routes,
                    &RaceProverConfig {
                        concurrency: req
                            .race_concurrency
                            .unwrap_or(self.config().verify.race_concurrency)
                            .max(2),
                        pg_wire_barrier_used: false,
                        candidate_db: resolved_cand_db.clone(),
                        clean_sqlite_backup: clean_backup.clone(),
                        sql_invariants: sql_invs,
                        replays_dir: Some(replays_dir),
                    },
                )
                .await
                .map_err(|e| ProtocolError::Operation(format!("race proof failed: {e}")))?;
                if !r_rep.passed {
                    for anom in &r_rep.anomalies {
                        failure_reasons.push(anom.explanation.clone());
                    }
                }
                race_proof = Some(r_rep);
            }
        }

        drop(clean_backup_guard);

        // 3. Evaluate `[[invariants]]` configured in `forgeway.toml` (fail-closed on vacuity!)
        let invariants = if !self.config().invariants.is_empty() {
            let mut outcomes = Vec::new();
            for r in &self.config().invariants {
                if let Some(ref sql) = r.sql {
                    let out = if let Some(ref db) = resolved_cand_db {
                        fw_replay::evaluate_sql_invariant_async(db, &r.name, sql, r.allow_vacuous)
                            .await
                            .map_err(|e| ProtocolError::Operation(e.to_string()))?
                    } else {
                        fw_protocol::InvariantOutcome {
                            name: r.name.clone(),
                            kind: "sql".to_string(),
                            route: r.route.clone(),
                            evaluations: 0,
                            vacuous: true,
                            passed: r.allow_vacuous,
                            detail: if r.allow_vacuous {
                                "no candidate_db available (allowed via allow_vacuous=true)"
                                    .to_string()
                            } else {
                                "no candidate_db available for SQL invariant (vacuous check failed closed)"
                                    .to_string()
                            },
                        }
                    };
                    if !out.passed {
                        failure_reasons.push(format!(
                            "Data Invariant `{}` failed: {}",
                            r.name, out.detail
                        ));
                    }
                    outcomes.push(out);
                } else {
                    let kind = if r.wasm_module.is_some() {
                        "wasm"
                    } else {
                        "cel"
                    };
                    let out = fw_protocol::InvariantOutcome {
                        name: r.name.clone(),
                        kind: kind.to_string(),
                        route: r.route.clone(),
                        evaluations: 0,
                        vacuous: true,
                        passed: r.allow_vacuous,
                        detail: if r.allow_vacuous {
                            format!(
                                "{kind} invariant skipped in standalone verify_properties (allow_vacuous=true)"
                            )
                        } else {
                            format!(
                                "{kind} trace invariant requires `compare_branch` workload traces (vacuous check failed closed)"
                            )
                        },
                    };
                    if !out.passed {
                        failure_reasons.push(format!(
                            "Data Invariant `{}` failed: {}",
                            r.name, out.detail
                        ));
                    }
                    outcomes.push(out);
                }
            }
            let total = outcomes.len();
            let passed_cnt = outcomes.iter().filter(|o| o.passed).count();
            let vac_cnt = outcomes.iter().filter(|o| o.vacuous).count();
            Some(fw_protocol::InvariantVerificationReport {
                total_rules: total,
                passed_rules: passed_cnt,
                failed_rules: total.saturating_sub(passed_cnt),
                vacuous_rules: vac_cnt,
                outcomes,
                passed: passed_cnt == total,
            })
        } else {
            None
        };

        let passed = failure_reasons.is_empty();
        Ok(VerifyPropertiesResponse {
            db_post_state_diff,
            invariants,
            property_exploration,
            race_proof,
            passed,
            failure_reasons,
        })
    }

    pub fn verify_properties_blocking(
        &self,
        req: &VerifyPropertiesRequest,
    ) -> Result<VerifyPropertiesResponse, ProtocolError> {
        run_async_from_sync(self.verify_properties_async(req))
    }

    /// Standalone parallel CoW diff-scoped mutation testing oracle (`verify_diff_mutations` MCP tool).
    pub async fn verify_diff_mutations_async(
        &self,
        req: &fw_protocol::VerifyDiffMutationsRequest,
    ) -> Result<fw_protocol::VerifyDiffMutationsResponse, ProtocolError> {
        let report = fw_agent::verify_diff_mutations_in_workspace(
            self.root_dir(),
            self.state_dir(),
            &self.config().project.default_branch,
            self.config().verify.max_mutants,
            self.config().verify.min_mutation_score_pct,
            req,
        )
        .await?;
        let mut failure_reasons = Vec::new();
        if !report.passed {
            failure_reasons.push(report.summary.clone());
            for m in report.mutants.iter().filter(|m| !m.killed).take(8) {
                failure_reasons.push(format!(
                    "Surviving mutant `{}` at `{}:{}` (`{}` -> `{}`)",
                    m.operator, m.file, m.line, m.original_snippet, m.mutated_snippet
                ));
            }
        }
        let passed = report.passed;
        Ok(fw_protocol::VerifyDiffMutationsResponse {
            report,
            passed,
            failure_reasons,
        })
    }

    pub fn verify_diff_mutations_blocking(
        &self,
        req: &fw_protocol::VerifyDiffMutationsRequest,
    ) -> Result<fw_protocol::VerifyDiffMutationsResponse, ProtocolError> {
        run_async_from_sync(self.verify_diff_mutations_async(req))
    }
}

fn run_async_from_sync<F, T>(fut: F) -> Result<T, ProtocolError>
where
    F: std::future::Future<Output = Result<T, ProtocolError>>,
{
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        tokio::task::block_in_place(|| handle.block_on(fut))
    } else {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(|e| ProtocolError::Operation(format!("tokio runtime init failed: {e}")))?;
        rt.block_on(fut)
    }
}

fn discover_single_workspace_sqlite_db(root_dir: &Path) -> Option<String> {
    let entries = fs::read_dir(root_dir).ok()?;
    let mut matches = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if matches!(ext.as_str(), "sqlite" | "sqlite3" | "db") {
            matches.push(path);
        }
    }
    matches.sort();
    matches.into_iter().next().map(|p| p.display().to_string())
}

struct TempFileGuard(Option<PathBuf>);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(path);
        }
    }
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
