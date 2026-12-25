//! Live concurrent SQL migration exclusive-lock duration & `EXPLAIN` query-plan
//! regression prover for both SQLite and PostgreSQL isolated database forks.

use std::cell::Cell;
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::time::{Duration, Instant};

use fw_protocol::DbLockProof;
use rusqlite::{Connection, ErrorCode, OpenFlags};
use serde::{Deserialize, Serialize};
use tokio::sync::Barrier as AsyncBarrier;
use tokio_postgres::NoTls;

use crate::ReplayError;

thread_local! {
    static READER_LOCK_WAIT_NS: Cell<u64> = const { Cell::new(0) };
}

/// Snapshot of SQLite `EXPLAIN QUERY PLAN` steps for a single `SELECT` query.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryPlanSnapshot {
    pub query: String,
    pub detail_steps: Vec<String>,
    pub uses_index_search: bool,
    pub has_full_table_scan: bool,
}

/// Query plan regression flagged when a workload `SELECT` degrades from an
/// indexed `SEARCH ... USING INDEX` plan to a full-table `SCAN` after migrations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryPlanRegression {
    pub query: String,
    pub before_plan: Vec<String>,
    pub after_plan: Vec<String>,
    pub regressed_tables: Vec<String>,
    pub reason: String,
}

/// Full live execution proof returned by [`prove_sqlite_migrations_under_replay`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveMigrationProofResult {
    pub db_lock_proof: DbLockProof,
    pub statements_executed: usize,
    pub reader_queries_executed: u64,
    pub before_plans: Vec<QueryPlanSnapshot>,
    pub after_plans: Vec<QueryPlanSnapshot>,
    pub plan_regressions: Vec<QueryPlanRegression>,
    pub foreign_key_violations: usize,
    pub integrity_ok: bool,
}

/// Configuration for [`prove_postgres_migrations_under_replay`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostgresMigrationConfig {
    /// PostgreSQL `lock_timeout` enforced on the migration session (default: `2000` ms).
    pub lock_timeout_ms: u64,
    /// PostgreSQL `statement_timeout` enforced on the migration session (default: `30000` ms).
    pub statement_timeout_ms: u64,
    /// Maximum tolerated `ACCESS EXCLUSIVE` lock hold duration in milliseconds (default: `250` ms).
    pub max_allowed_lock_ms: u64,
    /// Number of concurrent read/write probe worker connections (default: `4`).
    pub concurrent_probes: usize,
    /// Polling interval in milliseconds for `pg_locks` / `pg_stat_activity` inspection (default: `10` ms).
    pub lock_poll_interval_ms: u64,
}

impl Default for PostgresMigrationConfig {
    fn default() -> Self {
        Self {
            lock_timeout_ms: 2_000,
            statement_timeout_ms: 30_000,
            max_allowed_lock_ms: 250,
            concurrent_probes: 4,
            lock_poll_interval_ms: 10,
        }
    }
}

/// One `ACCESS EXCLUSIVE` lock observation captured from PostgreSQL `pg_locks` /
/// `pg_stat_activity` while migrations executed against a forked database.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostgresLockObservation {
    pub relation: String,
    pub mode: String,
    pub duration_ms: u64,
    pub blocked_pids: u64,
    pub statement_preview: String,
}

/// Full PostgreSQL migration lock & `EXPLAIN (FORMAT JSON)` proof report returned by
/// [`prove_postgres_migrations_under_replay`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MigrationProofReport {
    pub engine: String,
    pub db_lock_proof: DbLockProof,
    pub statements_executed: usize,
    pub probe_queries_executed: u64,
    pub lock_timeout_ms: u64,
    pub statement_timeout_ms: u64,
    pub lock_timeout_failures: Vec<String>,
    pub ddl_errors: Vec<String>,
    pub access_exclusive_observations: Vec<PostgresLockObservation>,
    pub before_plans: Vec<QueryPlanSnapshot>,
    pub after_plans: Vec<QueryPlanSnapshot>,
    pub plan_regressions: Vec<QueryPlanRegression>,
    pub passed: bool,
}

/// Executes `migration_sql_files` statement-by-statement against `forked_db_path`
/// while `concurrent_readers` worker tasks concurrently execute `workload_queries`,
/// measuring real exclusive write-lock hold duration (`max_access_exclusive_ms`),
/// counting `SQLITE_BUSY` / lock-wait stalls exceeding the configured lock-stall threshold (`blocked_queries_observed`),
/// diffing `EXPLAIN QUERY PLAN` snapshots before vs. after migrations, and
/// verifying `PRAGMA foreign_key_check` & `PRAGMA integrity_check`.
pub async fn prove_sqlite_migrations_under_replay(
    forked_db_path: &Path,
    migration_sql_files: &[(String, String)],
    workload_queries: &[String],
    max_allowed_lock_ms: u64,
    concurrent_readers: usize,
) -> Result<LiveMigrationProofResult, ReplayError> {
    validate_forked_db_file(forked_db_path)?;

    let select_queries: Vec<String> = workload_queries
        .iter()
        .filter(|q| is_select_workload_query(q))
        .cloned()
        .collect();

    // Ensure WAL mode is active so concurrent readers and the migration writer
    // exercise realistic concurrent MVCC + schema-lock interactions cleanly.
    {
        let setup_conn = Connection::open_with_flags(
            forked_db_path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        setup_conn.busy_timeout(Duration::from_secs(5))?;
        let _ = setup_conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;");
    }

    // 1. Snapshot EXPLAIN QUERY PLAN for every SELECT query BEFORE migrations.
    let before_plans = {
        let db_path = forked_db_path.to_path_buf();
        let queries = select_queries.clone();
        tokio::task::spawn_blocking(move || snapshot_query_plans(&db_path, &queries))
            .await
            .map_err(|e| ReplayError::InvalidInput(format!("plan snapshot task panicked: {e}")))??
    };

    // 2. Spawn concurrent_readers worker tasks running workload_queries while
    //    the writer applies migration_sql_files statement-by-statement.
    let active_readers = if select_queries.is_empty() {
        0
    } else {
        concurrent_readers
    };

    let stop_flag = Arc::new(AtomicBool::new(false));
    let blocked_queries_counter = Arc::new(AtomicU64::new(0));
    let reader_queries_counter = Arc::new(AtomicU64::new(0));
    let start_barrier = Arc::new(Barrier::new(active_readers + 1));

    let stall_threshold_ns: u64 = max_allowed_lock_ms.clamp(25, 50).saturating_mul(1_000_000);
    let mut reader_handles = Vec::with_capacity(active_readers);
    for _ in 0..active_readers {
        let db_path = forked_db_path.to_path_buf();
        let queries = select_queries.clone();
        let stop = Arc::clone(&stop_flag);
        let blocked = Arc::clone(&blocked_queries_counter);
        let executed = Arc::clone(&reader_queries_counter);
        let barrier = Arc::clone(&start_barrier);

        reader_handles.push(tokio::task::spawn_blocking(
            move || -> Result<(), ReplayError> {
                let open_res = (|| -> Result<Connection, ReplayError> {
                    let conn = Connection::open_with_flags(
                        &db_path,
                        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
                    )?;
                    conn.execute_batch("PRAGMA query_only = ON;")?;
                    conn.busy_handler(Some(sqlite_reader_busy_callback))?;
                    Ok(conn)
                })();

                barrier.wait();
                let conn = open_res?;

                let mut completed_one_pass = false;
                while !stop.load(Ordering::Acquire) || !completed_one_pass {
                    for query in &queries {
                        READER_LOCK_WAIT_NS.with(|c| c.set(0));
                        let exec_res = execute_reader_probe(&conn, query);
                        let lock_wait_ns = READER_LOCK_WAIT_NS.with(|c| c.get());

                        match exec_res {
                            Ok(()) => {
                                executed.fetch_add(1, Ordering::Relaxed);
                                if lock_wait_ns > stall_threshold_ns {
                                    blocked.fetch_add(1, Ordering::Relaxed);
                                }
                            }
                            Err(rusqlite::Error::SqliteFailure(ffi_err, _))
                                if matches!(
                                    ffi_err.code,
                                    ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked
                                ) =>
                            {
                                blocked.fetch_add(1, Ordering::Relaxed);
                            }
                            Err(_) => {
                                // Transient schema reload during concurrent DDL (`SQLITE_SCHEMA`)
                                // is retried on the next loop pass; check if busy wait occurred.
                                if lock_wait_ns > stall_threshold_ns {
                                    blocked.fetch_add(1, Ordering::Relaxed);
                                }
                            }
                        }
                    }
                    completed_one_pass = true;
                    std::thread::sleep(Duration::from_micros(250));
                }

                Ok(())
            },
        ));
    }

    // 3. Apply migration_sql_files statement-by-statement on the writer connection
    //    and measure wall-clock exclusive lock hold duration.
    let writer_db_path = forked_db_path.to_path_buf();
    let files_owned: Vec<(String, String)> = migration_sql_files.to_vec();
    let writer_barrier = Arc::clone(&start_barrier);
    let writer_stop = Arc::clone(&stop_flag);

    let writer_res = tokio::task::spawn_blocking(move || -> Result<(usize, u64), ReplayError> {
        let writer_open_res = (|| -> Result<Connection, ReplayError> {
            let conn = Connection::open_with_flags(
                &writer_db_path,
                OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            conn.busy_timeout(Duration::from_secs(5))?;
            Ok(conn)
        })();

        writer_barrier.wait();
        let writer_conn = match writer_open_res {
            Ok(c) => c,
            Err(err) => {
                writer_stop.store(true, Ordering::Release);
                return Err(err);
            }
        };

        let mut statements_executed = 0usize;
        let mut max_exclusive_ms = 0u64;

        let apply_result = (|| -> Result<(), ReplayError> {
            for (_file_name, raw_sql) in &files_owned {
                let statements = split_and_normalize_sql_for_sqlite(&writer_conn, raw_sql)?;
                for stmt_sql in statements {
                    let lock_ms = execute_timed_migration_statement(&writer_conn, &stmt_sql)?;
                    max_exclusive_ms = max_exclusive_ms.max(lock_ms);
                    statements_executed += 1;
                }
            }
            Ok(())
        })();

        writer_stop.store(true, Ordering::Release);
        apply_result?;
        Ok((statements_executed, max_exclusive_ms))
    })
    .await
    .map_err(|e| ReplayError::InvalidInput(format!("migration writer task panicked: {e}")))?;

    stop_flag.store(true, Ordering::Release);
    for handle in reader_handles {
        let reader_outcome = handle
            .await
            .map_err(|e| ReplayError::InvalidInput(format!("reader task panicked: {e}")))?;
        reader_outcome?;
    }

    let (statements_executed, max_access_exclusive_ms) = writer_res?;

    // 4. Snapshot EXPLAIN QUERY PLAN AFTER migrations and check integrity + FKs.
    let (after_plans, foreign_key_violations, integrity_ok) = {
        let db_path = forked_db_path.to_path_buf();
        let queries = select_queries;
        tokio::task::spawn_blocking(move || -> Result<_, ReplayError> {
            let after = snapshot_query_plans(&db_path, &queries)?;
            let conn = Connection::open_with_flags(
                &db_path,
                OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            conn.execute_batch("PRAGMA query_only = ON;")?;
            let fk_violations = count_foreign_key_violations(&conn)?;
            let integrity_check_ok = check_database_integrity(&conn)?;
            let ok = fk_violations == 0 && integrity_check_ok;
            Ok((after, fk_violations, ok))
        })
        .await
        .map_err(|e| ReplayError::InvalidInput(format!("post-check task panicked: {e}")))??
    };

    let plan_regressions = detect_plan_regressions(&before_plans, &after_plans);
    let blocked_queries_observed = blocked_queries_counter.load(Ordering::Relaxed);
    let reader_queries_executed = reader_queries_counter.load(Ordering::Relaxed);

    let no_blocked_queries = active_readers == 0 || blocked_queries_observed == 0;
    let passed = max_access_exclusive_ms <= max_allowed_lock_ms
        && no_blocked_queries
        && plan_regressions.is_empty()
        && integrity_ok;

    let db_lock_proof = DbLockProof {
        migration_files_applied: migration_sql_files.len(),
        max_access_exclusive_ms,
        max_allowed_lock_ms,
        blocked_queries_observed,
        passed,
    };

    Ok(LiveMigrationProofResult {
        db_lock_proof,
        statements_executed,
        reader_queries_executed,
        before_plans,
        after_plans,
        plan_regressions,
        foreign_key_violations,
        integrity_ok,
    })
}

fn sqlite_reader_busy_callback(attempt: i32) -> bool {
    const MAX_ATTEMPTS: i32 = 4000;
    if attempt >= MAX_ATTEMPTS {
        return false;
    }
    let sleep_started = Instant::now();
    std::thread::sleep(Duration::from_micros(250));
    let slept_ns = sleep_started.elapsed().as_nanos() as u64;
    READER_LOCK_WAIT_NS.with(|c| c.set(c.get().saturating_add(slept_ns)));
    true
}

fn execute_reader_probe(conn: &Connection, query: &str) -> Result<(), rusqlite::Error> {
    let mut stmt = conn.prepare(query)?;
    let mut rows = stmt.raw_query();
    while let Some(_row) = rows.next()? {}
    Ok(())
}

fn execute_timed_migration_statement(
    conn: &Connection,
    stmt_sql: &str,
) -> Result<u64, ReplayError> {
    if is_non_transactional_sqlite_stmt(stmt_sql) {
        let started = Instant::now();
        conn.execute_batch(stmt_sql)?;
        return Ok(started.elapsed().as_millis() as u64);
    }

    conn.execute_batch("BEGIN EXCLUSIVE;")?;
    let lock_started = Instant::now();
    let exec_res = conn.execute_batch(stmt_sql);
    match exec_res {
        Ok(()) => {
            conn.execute_batch("COMMIT;")?;
            Ok(lock_started.elapsed().as_millis() as u64)
        }
        Err(err) => {
            let _ = conn.execute_batch("ROLLBACK;");
            Err(ReplayError::Sqlite(err))
        }
    }
}

fn snapshot_query_plans(
    db_path: &Path,
    select_queries: &[String],
) -> Result<Vec<QueryPlanSnapshot>, ReplayError> {
    let conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(Duration::from_secs(5))?;
    conn.execute_batch("PRAGMA query_only = ON;")?;

    let mut snapshots = Vec::with_capacity(select_queries.len());
    for query in select_queries {
        let clean = query.trim().trim_end_matches(';').trim();
        let explain_sql = format!("EXPLAIN QUERY PLAN {clean}");
        let mut stmt = conn.prepare(&explain_sql)?;
        let mut rows = stmt.raw_query();
        let mut detail_steps = Vec::new();
        while let Some(row) = rows.next()? {
            let detail: String = row.get(3)?;
            detail_steps.push(detail);
        }

        let uses_index_search = detail_steps.iter().any(|d| step_uses_index(d));
        let has_full_table_scan = detail_steps.iter().any(|d| step_is_full_table_scan(d));

        snapshots.push(QueryPlanSnapshot {
            query: query.clone(),
            detail_steps,
            uses_index_search,
            has_full_table_scan,
        });
    }

    Ok(snapshots)
}

fn detect_plan_regressions(
    before_plans: &[QueryPlanSnapshot],
    after_plans: &[QueryPlanSnapshot],
) -> Vec<QueryPlanRegression> {
    let mut regressions = Vec::new();

    for (before, after) in before_plans.iter().zip(after_plans.iter()) {
        let before_indexed_tables = collect_indexed_search_tables(&before.detail_steps);
        let after_scanned_tables = collect_full_scan_tables(&after.detail_steps);

        let regressed_tables: Vec<String> = before_indexed_tables
            .intersection(&after_scanned_tables)
            .cloned()
            .collect();

        let coarse_regression =
            before.uses_index_search && !before.has_full_table_scan && after.has_full_table_scan;

        if !regressed_tables.is_empty() || coarse_regression {
            let reason = if !regressed_tables.is_empty() {
                format!(
                    "table(s) [{}] regressed from indexed SEARCH ({}) to full-table SCAN ({})",
                    regressed_tables.join(", "),
                    before.detail_steps.join(" | "),
                    after.detail_steps.join(" | "),
                )
            } else {
                format!(
                    "query regressed from indexed SEARCH ({}) to full-table SCAN ({})",
                    before.detail_steps.join(" | "),
                    after.detail_steps.join(" | "),
                )
            };

            regressions.push(QueryPlanRegression {
                query: before.query.clone(),
                before_plan: before.detail_steps.clone(),
                after_plan: after.detail_steps.clone(),
                regressed_tables,
                reason,
            });
        }
    }

    regressions
}

fn step_uses_index(detail: &str) -> bool {
    let upper = detail.trim().to_ascii_uppercase();
    upper.starts_with("SEARCH ")
        || upper.starts_with("INDEX SCAN")
        || upper.starts_with("INDEX ONLY SCAN")
        || upper.starts_with("BITMAP INDEX SCAN")
        || upper.contains("USING INDEX ")
        || upper.contains("USING COVERING INDEX ")
        || upper.contains("USING INTEGER PRIMARY KEY")
}

fn step_is_full_table_scan(detail: &str) -> bool {
    let upper = detail.trim().to_ascii_uppercase();
    if upper.starts_with("SEQ SCAN") {
        return true;
    }
    upper.starts_with("SCAN ")
        && !upper.starts_with("SCAN SUBQUERY")
        && !upper.starts_with("SCAN CONSTANT")
        && !upper.contains("USING INDEX ")
        && !upper.contains("USING COVERING INDEX ")
        && !upper.contains("USING INTEGER PRIMARY KEY")
}

fn collect_indexed_search_tables(steps: &[String]) -> BTreeSet<String> {
    let mut tables = BTreeSet::new();
    for step in steps {
        if step_uses_index(step) {
            if let Some(tbl) = extract_table_from_eqp_detail(step) {
                tables.insert(tbl);
            }
        }
    }
    tables
}

fn collect_full_scan_tables(steps: &[String]) -> BTreeSet<String> {
    let mut tables = BTreeSet::new();
    for step in steps {
        if step_is_full_table_scan(step) {
            if let Some(tbl) = extract_table_from_eqp_detail(step) {
                tables.insert(tbl);
            }
        }
    }
    tables
}

fn extract_table_from_eqp_detail(detail: &str) -> Option<String> {
    // PostgreSQL normalized steps look like:
    //   `Seq Scan on orders`
    //   `Index Scan on orders using idx_orders_customer_email`
    //   `Index Only Scan on orders using idx_orders_customer_email`
    //   `Bitmap Index Scan on orders using idx_orders_status`
    let trimmed = detail.trim();
    let upper = trimmed.to_ascii_uppercase();
    if upper.starts_with("SEQ SCAN")
        || upper.starts_with("INDEX SCAN")
        || upper.starts_with("INDEX ONLY SCAN")
        || upper.starts_with("BITMAP INDEX SCAN")
    {
        if let Some(on_idx) = upper.find(" ON ") {
            let after_on = trimmed[on_idx + 4..].trim();
            let raw_tbl = after_on.split_whitespace().next()?;
            return Some(
                raw_tbl
                    .trim_matches('"')
                    .trim_matches('`')
                    .to_ascii_lowercase(),
            );
        }
        return None;
    }

    // SQLite formats EQP details as `SEARCH [TABLE] <tbl> ...` or `SCAN [TABLE] <tbl> ...`.
    let mut parts = trimmed.split_whitespace();
    let verb = parts.next()?;
    if !verb.eq_ignore_ascii_case("SEARCH") && !verb.eq_ignore_ascii_case("SCAN") {
        return None;
    }
    let second = parts.next()?;
    let raw_tbl = if second.eq_ignore_ascii_case("TABLE") {
        parts.next()?
    } else {
        second
    };
    Some(
        raw_tbl
            .trim_matches('"')
            .trim_matches('`')
            .to_ascii_lowercase(),
    )
}

/// Parses a PostgreSQL `EXPLAIN (FORMAT JSON)` document into a [`QueryPlanSnapshot`],
/// walking nested `"Plan"` / `"Plans"` trees to detect index scans and sequential scans.
pub fn parse_postgres_explain_json(
    query: &str,
    explain_json: &serde_json::Value,
) -> Result<QueryPlanSnapshot, ReplayError> {
    let root_plan = explain_json
        .as_array()
        .and_then(|arr| arr.first())
        .and_then(|entry| entry.get("Plan"))
        .or_else(|| explain_json.get("Plan"))
        .ok_or_else(|| {
            ReplayError::Postgres(format!(
                "unexpected EXPLAIN (FORMAT JSON) output for `{query}`: missing Plan node"
            ))
        })?;

    let mut detail_steps = Vec::new();
    collect_pg_plan_nodes(root_plan, None, &mut detail_steps);

    let uses_index_search = detail_steps.iter().any(|s| step_uses_index(s));
    let has_full_table_scan = detail_steps.iter().any(|s| step_is_full_table_scan(s));

    Ok(QueryPlanSnapshot {
        query: query.to_string(),
        detail_steps,
        uses_index_search,
        has_full_table_scan,
    })
}

fn collect_pg_plan_nodes(
    node: &serde_json::Value,
    parent_relation: Option<&str>,
    steps: &mut Vec<String>,
) {
    let node_type = node
        .get("Node Type")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("Unknown");
    let own_relation = node
        .get("Relation Name")
        .and_then(serde_json::Value::as_str);
    let effective_relation = own_relation.or(parent_relation);
    let index_name = node.get("Index Name").and_then(serde_json::Value::as_str);

    let step = match (effective_relation, index_name) {
        (Some(rel), Some(idx)) => format!("{node_type} on {rel} using {idx}"),
        (Some(rel), None) => format!("{node_type} on {rel}"),
        (None, Some(idx)) => format!("{node_type} using {idx}"),
        (None, None) => node_type.to_string(),
    };
    steps.push(step);

    if let Some(children) = node.get("Plans").and_then(serde_json::Value::as_array) {
        for child in children {
            collect_pg_plan_nodes(child, effective_relation, steps);
        }
    }
}

/// Compares before/after PostgreSQL (or SQLite) [`QueryPlanSnapshot`] slices and returns
/// any table-level or query-level sequential-scan regressions.
pub fn detect_postgres_plan_regressions(
    before_plans: &[QueryPlanSnapshot],
    after_plans: &[QueryPlanSnapshot],
) -> Vec<QueryPlanRegression> {
    detect_plan_regressions(before_plans, after_plans)
}

/// Connects to a live forked PostgreSQL database and proves `migration_sql_files` under
/// concurrent read/write probe load:
/// - Enforces `SET lock_timeout` and `SET statement_timeout` on the migration session
/// - Captures `EXPLAIN (FORMAT JSON)` plans before and after migrations to flag `Seq Scan` regressions
/// - Runs concurrent probe connections while polling `pg_locks` and `pg_stat_activity` for
///   `AccessExclusiveLock` durations and blocked queries (`pg_blocking_pids`)
/// - Fails closed on lock-timeout (`55P03`), unsafe DDL errors, lock-budget overruns,
///   blocked concurrent queries, or query-plan regressions.
pub async fn prove_postgres_migrations_under_replay(
    pg_conn_str: &str,
    migration_sql_files: &[(String, String)],
    workload_queries: &[String],
    config: &PostgresMigrationConfig,
) -> Result<MigrationProofReport, ReplayError> {
    if config.lock_timeout_ms == 0 {
        return Err(ReplayError::InvalidInput(
            "postgres lock_timeout_ms must be > 0".to_string(),
        ));
    }
    if config.statement_timeout_ms == 0 {
        return Err(ReplayError::InvalidInput(
            "postgres statement_timeout_ms must be > 0".to_string(),
        ));
    }

    let select_queries: Vec<String> = workload_queries
        .iter()
        .filter(|q| is_select_workload_query(q))
        .cloned()
        .collect();
    let probe_queries: Vec<String> = workload_queries
        .iter()
        .map(|q| q.trim().to_string())
        .filter(|q| !q.is_empty())
        .collect();

    // 1. Capture EXPLAIN (FORMAT JSON) plans BEFORE migrations.
    let (explain_client, explain_driver) = connect_postgres(pg_conn_str).await?;
    let before_plans = snapshot_postgres_plans(&explain_client, &select_queries).await?;

    // 2. Open dedicated migration writer connection and get its backend PID.
    let (writer_client, writer_driver) = connect_postgres(pg_conn_str).await?;
    let writer_pid: i32 = writer_client
        .query_one("SELECT pg_backend_pid()", &[])
        .await
        .map_err(|e| ReplayError::Postgres(format!("query pg_backend_pid: {e}")))?
        .get(0);
    enforce_postgres_timeouts(&writer_client, config).await?;

    let active_probes = if probe_queries.is_empty() {
        0
    } else {
        config.concurrent_probes
    };

    let stop_flag = Arc::new(AtomicBool::new(false));
    let blocked_queries_counter = Arc::new(AtomicU64::new(0));
    let probe_queries_counter = Arc::new(AtomicU64::new(0));
    let current_stmt_preview = Arc::new(Mutex::new(String::new()));
    let start_barrier = Arc::new(AsyncBarrier::new(active_probes + 2)); // probes + observer + writer

    // 3a. Spawn concurrent read/write probe workers.
    let mut probe_handles = Vec::with_capacity(active_probes);
    for _ in 0..active_probes {
        let conn_str = pg_conn_str.to_string();
        let queries = probe_queries.clone();
        let stop = Arc::clone(&stop_flag);
        let blocked = Arc::clone(&blocked_queries_counter);
        let executed = Arc::clone(&probe_queries_counter);
        let barrier = Arc::clone(&start_barrier);

        probe_handles.push(tokio::spawn(async move {
            let connect_res = connect_postgres(&conn_str).await;
            barrier.wait().await;
            let (client, driver) = connect_res?;

            let mut completed_one_pass = false;
            while !stop.load(Ordering::Acquire) || !completed_one_pass {
                for query in &queries {
                    let is_read = is_select_workload_query(query);
                    let res = if is_read {
                        client.simple_query(query).await.map(|_| ())
                    } else {
                        let wrapped =
                            format!("BEGIN; {}; ROLLBACK;", query.trim().trim_end_matches(';'));
                        client.batch_execute(&wrapped).await
                    };
                    match res {
                        Ok(()) => {
                            executed.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(err) => {
                            if is_pg_lock_timeout_error(&err) {
                                blocked.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                    }
                }
                completed_one_pass = true;
                tokio::time::sleep(Duration::from_millis(2)).await;
            }

            drop(client);
            driver.abort();
            Ok::<(), ReplayError>(())
        }));
    }

    // 3b. Spawn pg_locks & pg_stat_activity observer task.
    let observer_handle = {
        let conn_str = pg_conn_str.to_string();
        let stop = Arc::clone(&stop_flag);
        let blocked_counter = Arc::clone(&blocked_queries_counter);
        let stmt_preview = Arc::clone(&current_stmt_preview);
        let barrier = Arc::clone(&start_barrier);
        let poll_ms = config.lock_poll_interval_ms.max(5);

        tokio::spawn(async move {
            let connect_res = connect_postgres(&conn_str).await;
            barrier.wait().await;
            let (client, driver) = connect_res?;

            // Track active AccessExclusiveLock holds keyed by relation name.
            let mut active_holds: HashMap<String, (Instant, u64, String)> = HashMap::new();
            let mut observations: Vec<PostgresLockObservation> = Vec::new();
            let mut seen_blocked_queries: BTreeSet<(i32, String)> = BTreeSet::new();
            let mut max_observed_ms = 0u64;

            loop {
                let is_stopping = stop.load(Ordering::Acquire);

                // Query 1: active AccessExclusiveLock locks held by migration writer PID.
                if let Ok(rows) = client
                    .query(
                        "SELECT \
                             COALESCE(l.relation::regclass::text, l.locktype) AS rel_name, \
                             l.mode \
                         FROM pg_locks l \
                         WHERE l.pid = $1 \
                           AND l.granted = true \
                           AND l.mode = 'AccessExclusiveLock' \
                           AND l.locktype IN ('relation', 'extend', 'page', 'tuple')",
                        &[&writer_pid],
                    )
                    .await
                {
                    let mut current_rels: BTreeSet<String> = BTreeSet::new();
                    for row in &rows {
                        let rel: String = row.get(0);
                        current_rels.insert(rel);
                    }

                    // Query 2: peer backends waiting on our migration writer PID for > 15 ms.
                    let mut currently_blocked = 0u64;
                    if let Ok(wait_rows) = client
                        .query(
                            "SELECT \
                                 a.pid, \
                                 COALESCE(a.query_start::text, '') AS qstart \
                             FROM pg_stat_activity a \
                             WHERE a.pid <> $1 \
                               AND a.datname = current_database() \
                               AND a.wait_event_type = 'Lock' \
                               AND $1 = ANY(pg_blocking_pids(a.pid)) \
                               AND EXTRACT(EPOCH FROM (clock_timestamp() - a.query_start)) * 1000.0 >= 15.0",
                            &[&writer_pid],
                        )
                        .await
                    {
                        for wrow in &wait_rows {
                            let bpid: i32 = wrow.get(0);
                            let qstart: String = wrow.get(1);
                            currently_blocked += 1;
                            if seen_blocked_queries.insert((bpid, qstart)) {
                                blocked_counter.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                    }

                    let preview_now = stmt_preview
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();

                    for rel in &current_rels {
                        active_holds
                            .entry(rel.clone())
                            .and_modify(|(_, peak_blocked, _)| {
                                *peak_blocked = (*peak_blocked).max(currently_blocked);
                            })
                            .or_insert_with(|| {
                                (Instant::now(), currently_blocked, preview_now.clone())
                            });
                    }

                    // Finalize any holds that were released since last poll.
                    let released: Vec<String> = active_holds
                        .keys()
                        .filter(|rel| !current_rels.contains(*rel))
                        .cloned()
                        .collect();
                    for rel in released {
                        if let Some((started, peak_blocked, stmt)) = active_holds.remove(&rel) {
                            let dur_ms = started.elapsed().as_millis() as u64;
                            max_observed_ms = max_observed_ms.max(dur_ms);
                            observations.push(PostgresLockObservation {
                                relation: rel,
                                mode: "AccessExclusiveLock".to_string(),
                                duration_ms: dur_ms,
                                blocked_pids: peak_blocked,
                                statement_preview: stmt,
                            });
                        }
                    }
                }

                if is_stopping {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(poll_ms)).await;
            }

            for (rel, (started, peak_blocked, stmt)) in active_holds {
                let dur_ms = started.elapsed().as_millis() as u64;
                max_observed_ms = max_observed_ms.max(dur_ms);
                observations.push(PostgresLockObservation {
                    relation: rel,
                    mode: "AccessExclusiveLock".to_string(),
                    duration_ms: dur_ms,
                    blocked_pids: peak_blocked,
                    statement_preview: stmt,
                });
            }

            drop(client);
            driver.abort();
            Ok::<(Vec<PostgresLockObservation>, u64), ReplayError>((observations, max_observed_ms))
        })
    };

    // Wait for probes and observer to be connected and ready.
    start_barrier.wait().await;

    // 4. Execute migration statements sequentially on writer connection while tracking
    //    transaction/lock spans and failing closed on lock timeout or DDL error.
    let mut statements_executed = 0usize;
    let mut lock_timeout_failures: Vec<String> = Vec::new();
    let mut ddl_errors: Vec<String> = Vec::new();
    let mut max_writer_lock_ms = 0u64;
    let mut in_explicit_tx = false;
    let mut tx_exclusive_started: Option<Instant> = None;

    'files: for (file_name, raw_sql) in migration_sql_files {
        let statements = split_sql_statements(raw_sql);
        for stmt_sql in statements {
            let Some(first_kw) = first_sql_keyword_upper(&stmt_sql) else {
                continue;
            };

            // Never allow a migration script to silently disable our enforced lock/statement timeouts.
            if is_unsafe_pg_timeout_override(&stmt_sql) {
                ddl_errors.push(format!(
                    "{file_name}: refused unsafe timeout override `{}`",
                    truncate_sql_preview(&stmt_sql)
                ));
                if in_explicit_tx {
                    let _ = writer_client.batch_execute("ROLLBACK;").await;
                    in_explicit_tx = false;
                }
                break 'files;
            }

            if !in_explicit_tx {
                enforce_postgres_timeouts(&writer_client, config).await?;
            }

            let preview = truncate_sql_preview(&stmt_sql);
            {
                let mut guard = current_stmt_preview
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                *guard = preview.clone();
            }

            let takes_access_exclusive = stmt_likely_acquires_access_exclusive(&stmt_sql);
            let started = Instant::now();
            let exec_res = writer_client.batch_execute(&stmt_sql).await;

            match exec_res {
                Ok(()) => {
                    statements_executed += 1;
                    match first_kw.as_str() {
                        "BEGIN" | "START" => {
                            in_explicit_tx = true;
                            tx_exclusive_started = None;
                        }
                        "COMMIT" | "END" | "ROLLBACK" => {
                            if let Some(lock_start) = tx_exclusive_started.take() {
                                max_writer_lock_ms =
                                    max_writer_lock_ms.max(lock_start.elapsed().as_millis() as u64);
                            }
                            in_explicit_tx = false;
                        }
                        _ => {
                            if takes_access_exclusive {
                                if in_explicit_tx {
                                    tx_exclusive_started.get_or_insert(started);
                                } else {
                                    max_writer_lock_ms = max_writer_lock_ms
                                        .max(started.elapsed().as_millis() as u64);
                                }
                            }
                        }
                    }
                }
                Err(err) => {
                    let err_detail = format_pg_error(&err);
                    if is_pg_lock_timeout_error(&err) {
                        lock_timeout_failures.push(format!(
                            "{file_name}: `{preview}` failed with lock_timeout: {err_detail}"
                        ));
                    } else {
                        ddl_errors.push(format!("{file_name}: `{preview}` failed: {err_detail}"));
                    }
                    if in_explicit_tx {
                        let _ = writer_client.batch_execute("ROLLBACK;").await;
                        in_explicit_tx = false;
                    }
                    if let Some(lock_start) = tx_exclusive_started.take() {
                        max_writer_lock_ms =
                            max_writer_lock_ms.max(lock_start.elapsed().as_millis() as u64);
                    }
                    break 'files;
                }
            }
        }
    }

    if in_explicit_tx {
        let _ = writer_client.batch_execute("ROLLBACK;").await;
        if let Some(lock_start) = tx_exclusive_started.take() {
            max_writer_lock_ms = max_writer_lock_ms.max(lock_start.elapsed().as_millis() as u64);
        }
    }

    // 5. Stop probe workers and observer cleanly.
    stop_flag.store(true, Ordering::Release);

    let (access_exclusive_observations, max_observed_lock_ms) = observer_handle
        .await
        .map_err(|e| ReplayError::Postgres(format!("pg_locks observer task panicked: {e}")))??;

    for handle in probe_handles {
        let probe_res = handle
            .await
            .map_err(|e| ReplayError::Postgres(format!("postgres probe task panicked: {e}")))?;
        probe_res?;
    }

    drop(writer_client);
    writer_driver.abort();

    // 6. Snapshot EXPLAIN (FORMAT JSON) AFTER migrations (when migrations succeeded).
    let after_plans = if lock_timeout_failures.is_empty() && ddl_errors.is_empty() {
        snapshot_postgres_plans(&explain_client, &select_queries).await?
    } else {
        Vec::new()
    };

    drop(explain_client);
    explain_driver.abort();

    let plan_regressions = detect_plan_regressions(&before_plans, &after_plans);
    let max_access_exclusive_ms = max_observed_lock_ms.max(max_writer_lock_ms);
    let blocked_queries_observed = blocked_queries_counter.load(Ordering::Relaxed);
    let probe_queries_executed = probe_queries_counter.load(Ordering::Relaxed);

    let no_blocked_queries = active_probes == 0 || blocked_queries_observed == 0;
    let passed = lock_timeout_failures.is_empty()
        && ddl_errors.is_empty()
        && max_access_exclusive_ms <= config.max_allowed_lock_ms
        && no_blocked_queries
        && plan_regressions.is_empty();

    let db_lock_proof = DbLockProof {
        migration_files_applied: migration_sql_files.len(),
        max_access_exclusive_ms,
        max_allowed_lock_ms: config.max_allowed_lock_ms,
        blocked_queries_observed,
        passed,
    };

    Ok(MigrationProofReport {
        engine: "postgres".to_string(),
        db_lock_proof,
        statements_executed,
        probe_queries_executed,
        lock_timeout_ms: config.lock_timeout_ms,
        statement_timeout_ms: config.statement_timeout_ms,
        lock_timeout_failures,
        ddl_errors,
        access_exclusive_observations,
        before_plans,
        after_plans,
        plan_regressions,
        passed,
    })
}

async fn connect_postgres(
    conn_str: &str,
) -> Result<(tokio_postgres::Client, tokio::task::JoinHandle<()>), ReplayError> {
    let (client, connection) = tokio_postgres::connect(conn_str, NoTls)
        .await
        .map_err(|e| ReplayError::Postgres(format!("connect failed: {e}")))?;
    let driver = tokio::spawn(async move {
        let _ = connection.await;
    });
    Ok((client, driver))
}

async fn enforce_postgres_timeouts(
    client: &tokio_postgres::Client,
    config: &PostgresMigrationConfig,
) -> Result<(), ReplayError> {
    let sql = format!(
        "SET lock_timeout = '{}ms'; SET statement_timeout = '{}ms';",
        config.lock_timeout_ms, config.statement_timeout_ms
    );
    client
        .batch_execute(&sql)
        .await
        .map_err(|e| ReplayError::Postgres(format!("set timeouts failed: {e}")))
}

async fn snapshot_postgres_plans(
    client: &tokio_postgres::Client,
    select_queries: &[String],
) -> Result<Vec<QueryPlanSnapshot>, ReplayError> {
    let mut snapshots = Vec::with_capacity(select_queries.len());
    for query in select_queries {
        let clean = query.trim().trim_end_matches(';').trim();
        let explain_sql = format!("EXPLAIN (FORMAT JSON) {clean}");
        let row = client
            .query_one(&explain_sql, &[])
            .await
            .map_err(|e| ReplayError::Postgres(format!("EXPLAIN failed for `{clean}`: {e}")))?;
        let plan_json: serde_json::Value = row.get(0);
        snapshots.push(parse_postgres_explain_json(query, &plan_json)?);
    }
    Ok(snapshots)
}

fn is_pg_lock_timeout_error(err: &tokio_postgres::Error) -> bool {
    if let Some(db_err) = err.as_db_error() {
        let code = db_err.code().code();
        if code == "55P03" {
            return true;
        }
        if code == "57014"
            && db_err
                .message()
                .to_ascii_lowercase()
                .contains("lock timeout")
        {
            return true;
        }
    }
    err.to_string()
        .to_ascii_lowercase()
        .contains("lock timeout")
}

fn format_pg_error(err: &tokio_postgres::Error) -> String {
    if let Some(db_err) = err.as_db_error() {
        format!("[SQLSTATE {}] {}", db_err.code().code(), db_err.message())
    } else {
        err.to_string()
    }
}

fn is_unsafe_pg_timeout_override(stmt_sql: &str) -> bool {
    let spans = lex_word_and_cast_spans(stmt_sql);
    let words: Vec<&str> = spans.words.iter().map(|w| w.upper.as_str()).collect();
    if words.is_empty() {
        return false;
    }
    if words[0] == "RESET"
        && words
            .get(1)
            .is_some_and(|w| matches!(*w, "ALL" | "LOCK_TIMEOUT" | "STATEMENT_TIMEOUT"))
    {
        return true;
    }
    if words[0] == "SET"
        && words
            .iter()
            .any(|w| matches!(*w, "LOCK_TIMEOUT" | "STATEMENT_TIMEOUT"))
    {
        // Reject disabling timeout via `0`, `'0'`, `'0ms'`, `'0s'`, or `DEFAULT`.
        let compact: String = stmt_sql
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect::<String>()
            .to_ascii_lowercase();
        if compact.contains("=0")
            || compact.contains("='0'")
            || compact.contains("='0ms'")
            || compact.contains("='0s'")
            || compact.contains("=default")
            || compact.contains("to0")
            || compact.contains("to'0'")
            || compact.contains("todefault")
        {
            return true;
        }
    }
    false
}

fn stmt_likely_acquires_access_exclusive(stmt_sql: &str) -> bool {
    let spans = lex_word_and_cast_spans(stmt_sql);
    let words: Vec<&str> = spans.words.iter().map(|w| w.upper.as_str()).collect();
    let Some(first) = words.first().copied() else {
        return false;
    };
    match first {
        "ALTER" | "TRUNCATE" => true,
        "DROP" => !words.contains(&"CONCURRENTLY"),
        "LOCK" => {
            // `LOCK TABLE ...` defaults to ACCESS EXCLUSIVE unless another mode is specified.
            words.contains(&"EXCLUSIVE") || !words.contains(&"MODE")
        }
        "VACUUM" => words.contains(&"FULL"),
        "REINDEX" => !words.contains(&"CONCURRENTLY"),
        _ => false,
    }
}

fn truncate_sql_preview(sql: &str) -> String {
    let single_line: String = sql.split_whitespace().collect::<Vec<_>>().join(" ");
    const MAX_CHARS: usize = 120;
    if single_line.chars().count() <= MAX_CHARS {
        single_line
    } else {
        let prefix: String = single_line.chars().take(MAX_CHARS).collect();
        format!("{prefix}...")
    }
}

fn count_foreign_key_violations(conn: &Connection) -> Result<usize, rusqlite::Error> {
    let mut stmt = conn.prepare("PRAGMA foreign_key_check;")?;
    let mut rows = stmt.query([])?;
    let mut count = 0usize;
    while rows.next()?.is_some() {
        count += 1;
    }
    Ok(count)
}

fn check_database_integrity(conn: &Connection) -> Result<bool, rusqlite::Error> {
    let mut stmt = conn.prepare("PRAGMA integrity_check;")?;
    let results: Vec<String> = stmt
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(results.len() == 1 && results[0].eq_ignore_ascii_case("ok"))
}

fn validate_forked_db_file(path: &Path) -> Result<(), ReplayError> {
    let meta = fs::symlink_metadata(path).map_err(|e| {
        ReplayError::InvalidInput(format!(
            "forked database `{}` does not exist: {e}",
            path.display()
        ))
    })?;
    if meta.file_type().is_symlink() {
        return Err(ReplayError::InvalidInput(format!(
            "refusing to run migration prover on symlinked database `{}`",
            path.display()
        )));
    }
    if !meta.file_type().is_file() {
        return Err(ReplayError::InvalidInput(format!(
            "forked database `{}` is not a regular file",
            path.display()
        )));
    }
    Ok(())
}

fn is_select_workload_query(query: &str) -> bool {
    let first = first_sql_keyword_upper(query);
    matches!(first.as_deref(), Some("SELECT" | "WITH"))
}

fn is_non_transactional_sqlite_stmt(stmt_sql: &str) -> bool {
    let first = first_sql_keyword_upper(stmt_sql);
    matches!(first.as_deref(), Some("VACUUM" | "PRAGMA"))
}

/// Splits raw migration SQL into individual statements while safely ignoring
/// comments/string literals and normalizing PostgreSQL-specific clauses
/// (`SET [LOCAL|SESSION] ...`, `RESET ...`, `BEGIN`/`COMMIT`, `CONCURRENTLY`,
/// `ALTER TABLE IF EXISTS`, and `::type` literal casts) so repository migration
/// files execute cleanly on SQLite.
pub fn split_and_normalize_sql_for_sqlite(
    conn: &Connection,
    sql: &str,
) -> Result<Vec<String>, ReplayError> {
    let raw_statements = split_sql_statements(sql);
    let mut normalized = Vec::new();

    for raw in raw_statements {
        let Some(first_kw) = first_sql_keyword_upper(&raw) else {
            continue;
        };

        // PostgreSQL session/local timeout settings and explicit outer tx wrappers
        // are normalized to no-ops because each statement is timed individually.
        if matches!(
            first_kw.as_str(),
            "SET" | "RESET" | "BEGIN" | "START" | "COMMIT" | "END" | "ROLLBACK" | "LOCK"
        ) {
            continue;
        }

        let cleaned = strip_postgres_clauses_for_sqlite(conn, &raw)?;
        if let Some(stmt) = cleaned {
            if !stmt.trim().is_empty() {
                normalized.push(stmt);
            }
        }
    }

    Ok(normalized)
}

fn strip_postgres_clauses_for_sqlite(
    conn: &Connection,
    stmt: &str,
) -> Result<Option<String>, ReplayError> {
    let spans = lex_word_and_cast_spans(stmt);

    // Handle `ALTER TABLE IF EXISTS <tbl> ...`: if `<tbl>` is absent in `sqlite_master`,
    // treat as a clean no-op; otherwise strip `IF EXISTS` so SQLite executes `ALTER TABLE <tbl> ...`.
    let words: Vec<&WordSpan> = spans.words.iter().collect();
    let mut skip_ranges: Vec<(usize, usize)> = spans.type_cast_ranges;

    if words.len() >= 5
        && words[0].upper == "ALTER"
        && words[1].upper == "TABLE"
        && words[2].upper == "IF"
        && words[3].upper == "EXISTS"
    {
        let tbl_name = words[4].raw.trim_matches('"').trim_matches('`');
        let exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND lower(name) = lower(?1))",
            [tbl_name],
            |r| r.get(0),
        )?;
        if !exists {
            return Ok(None);
        }
        skip_ranges.push((words[2].start, words[3].end));
    }

    // Strip PostgreSQL `CONCURRENTLY` keyword on `CREATE [UNIQUE] INDEX CONCURRENTLY`
    // and `DROP INDEX CONCURRENTLY`.
    for (idx, w) in words.iter().enumerate() {
        if w.upper == "CONCURRENTLY" && idx >= 2 && words[idx - 1].upper == "INDEX" {
            skip_ranges.push((w.start, w.end));
        }
    }

    if skip_ranges.is_empty() {
        return Ok(Some(stmt.trim().to_string()));
    }

    skip_ranges.sort_by_key(|r| r.0);
    let mut rebuilt = String::with_capacity(stmt.len());
    let mut cursor = 0usize;
    for (start, end) in skip_ranges {
        if start < cursor {
            continue;
        }
        rebuilt.push_str(&stmt[cursor..start]);
        cursor = end;
    }
    rebuilt.push_str(&stmt[cursor..]);

    Ok(Some(rebuilt.trim().to_string()))
}

#[derive(Debug)]
struct WordSpan {
    start: usize,
    end: usize,
    raw: String,
    upper: String,
}

#[derive(Debug, Default)]
struct SpanAnalysis {
    words: Vec<WordSpan>,
    type_cast_ranges: Vec<(usize, usize)>,
}

fn lex_word_and_cast_spans(stmt: &str) -> SpanAnalysis {
    let bytes = stmt.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut analysis = SpanAnalysis::default();

    while i < len {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'-' && i + 1 < len && bytes[i + 1] == b'-' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            let mut depth = 1usize;
            while i < len && depth > 0 {
                if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if i + 1 < len && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        if b == b'\'' {
            i = skip_quoted_literal(stmt, i, b'\'');
            continue;
        }
        if b == b'$' {
            if let Some(tag) = parse_dollar_quote_tag(bytes, i) {
                i = skip_dollar_quoted_literal(stmt, i, tag);
                continue;
            }
        }
        if b == b'"' || b == b'`' {
            let start = i;
            let end = skip_quoted_literal(stmt, i, b);
            let raw = stmt[start..end].to_string();
            let upper = raw.to_ascii_uppercase();
            analysis.words.push(WordSpan {
                start,
                end,
                raw,
                upper,
            });
            i = end;
            continue;
        }
        if b == b':' && i + 1 < len && bytes[i + 1] == b':' {
            let cast_start = i;
            let mut j = i + 2;
            while j < len && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < len && (bytes[j].is_ascii_alphabetic() || bytes[j] == b'_') {
                while j < len && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
                    j += 1;
                }
                if j < len && bytes[j] == b'(' {
                    let mut depth = 1usize;
                    j += 1;
                    while j < len && depth > 0 {
                        if bytes[j] == b'(' {
                            depth += 1;
                        } else if bytes[j] == b')' {
                            depth -= 1;
                        }
                        j += 1;
                    }
                }
                if j + 1 < len && bytes[j] == b'[' && bytes[j + 1] == b']' {
                    j += 2;
                }
                analysis.type_cast_ranges.push((cast_start, j));
                i = j;
                continue;
            }
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < len
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'$')
            {
                i += 1;
            }
            let raw = stmt[start..i].to_string();
            let upper = raw.to_ascii_uppercase();
            analysis.words.push(WordSpan {
                start,
                end: i,
                raw,
                upper,
            });
            continue;
        }

        let ch = stmt[i..].chars().next().unwrap_or(' ');
        i += ch.len_utf8();
    }

    analysis
}

fn first_sql_keyword_upper(sql: &str) -> Option<String> {
    let spans = lex_word_and_cast_spans(sql);
    spans.words.first().map(|w| w.upper.clone())
}

/// Splits a SQL script into individual statements, preserving quoted strings,
/// line/block comments, and PostgreSQL `$$ ... $$` / `$tag$ ... $tag$` dollar-quoted blocks.
pub fn split_sql_statements(sql: &str) -> Vec<String> {
    let bytes = sql.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut stmt_start = 0usize;
    let mut has_token = false;
    let mut out = Vec::new();

    while i < len {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'-' && i + 1 < len && bytes[i + 1] == b'-' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            let mut depth = 1usize;
            while i < len && depth > 0 {
                if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if i + 1 < len && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        if b == b';' {
            if has_token {
                let slice = sql[stmt_start..i].trim();
                if !slice.is_empty() {
                    out.push(slice.to_string());
                }
            }
            i += 1;
            stmt_start = i;
            has_token = false;
            continue;
        }

        if !has_token {
            stmt_start = i;
            has_token = true;
        }

        if b == b'\'' || b == b'"' || b == b'`' {
            i = skip_quoted_literal(sql, i, b);
            continue;
        }

        if b == b'$' {
            if let Some(tag) = parse_dollar_quote_tag(bytes, i) {
                i = skip_dollar_quoted_literal(sql, i, tag);
                continue;
            }
        }

        let ch = sql[i..].chars().next().unwrap_or(' ');
        i += ch.len_utf8();
    }

    if has_token {
        let slice = sql[stmt_start..].trim();
        if !slice.is_empty() {
            out.push(slice.to_string());
        }
    }

    out
}

/// Parses a PostgreSQL dollar-quote delimiter starting at `start` (`$$` or `$tag$`,
/// where `tag` starts with `[A-Za-z_]` followed by `[A-Za-z0-9_]*`, never matching
/// positional parameters like `$1`).
fn parse_dollar_quote_tag(bytes: &[u8], start: usize) -> Option<&[u8]> {
    if bytes.get(start).copied() != Some(b'$') {
        return None;
    }
    let next = bytes.get(start + 1).copied()?;
    if next == b'$' {
        return Some(&bytes[start..start + 2]);
    }
    if !(next.is_ascii_alphabetic() || next == b'_') {
        return None;
    }
    let mut j = start + 2;
    while j < bytes.len() {
        let b = bytes[j];
        if b == b'$' {
            return Some(&bytes[start..=j]);
        }
        if !(b.is_ascii_alphanumeric() || b == b'_') {
            return None;
        }
        j += 1;
    }
    None
}

fn skip_dollar_quoted_literal(sql: &str, start: usize, tag: &[u8]) -> usize {
    let bytes = sql.as_bytes();
    let tag_len = tag.len();
    let mut i = start + tag_len;
    while i + tag_len <= bytes.len() {
        if &bytes[i..i + tag_len] == tag {
            return i + tag_len;
        }
        i += 1;
    }
    bytes.len()
}

fn skip_quoted_literal(sql: &str, start: usize, quote_byte: u8) -> usize {
    let bytes = sql.as_bytes();
    let len = bytes.len();
    let mut i = start + 1;
    while i < len {
        if bytes[i] == quote_byte {
            if i + 1 < len && bytes[i + 1] == quote_byte {
                i += 2;
                continue;
            }
            return i + 1;
        }
        let ch = sql[i..].chars().next().unwrap_or(' ');
        i += ch.len_utf8();
    }
    len
}
