//! Live concurrent SQL migration exclusive-lock duration & `EXPLAIN QUERY PLAN`
//! regression prover against an isolated Copy-on-Write database fork.

use std::cell::Cell;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

use mf_protocol::DbLockProof;
use rusqlite::{Connection, ErrorCode, OpenFlags};
use serde::{Deserialize, Serialize};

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

/// Executes `migration_sql_files` statement-by-statement against `forked_db_path`
/// while `concurrent_readers` worker tasks concurrently execute `workload_queries`,
/// measuring real exclusive write-lock hold duration (`max_access_exclusive_ms`),
/// counting `SQLITE_BUSY` / lock-wait stalls > 5 ms (`blocked_queries_observed`),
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
                                if lock_wait_ns > 5_000_000 {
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
                                if lock_wait_ns > 5_000_000 {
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
    const MAX_ATTEMPTS: i32 = 1000;
    if attempt >= MAX_ATTEMPTS {
        return false;
    }
    let sleep_started = Instant::now();
    std::thread::sleep(Duration::from_millis(1));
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
        || upper.contains("USING INDEX ")
        || upper.contains("USING COVERING INDEX ")
        || upper.contains("USING INTEGER PRIMARY KEY")
}

fn step_is_full_table_scan(detail: &str) -> bool {
    let upper = detail.trim().to_ascii_uppercase();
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
    // SQLite formats EQP details as `SEARCH [TABLE] <tbl> ...` or `SCAN [TABLE] <tbl> ...`.
    let mut parts = detail.split_whitespace();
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
