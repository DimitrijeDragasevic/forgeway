//! Post-State Database Multiset Differ & Read-Only SQL Invariant Evaluator.
//!
//! Compares final relational state across `Base-A`, optional `Base-B` (volatile column
//! noise oracle), and `Candidate` databases for both SQLite files (`rusqlite`) and live
//! PostgreSQL URIs (`tokio_postgres`), catching silent row corruption, missing audit rows,
//! balance drift, and foreign-key / integrity violations behind `200 OK` HTTP responses.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use fw_protocol::{DbPostStateDiffReport, DbTableStateDelta, InvariantOutcome};
use rusqlite::{types::ValueRef, Connection, OpenFlags};
use serde_json::{Map, Number, Value};
use tokio_postgres::{types::Type, NoTls};

use crate::ReplayError;

type TableRowMap = BTreeMap<String, Value>;

#[derive(Debug, Clone, Default)]
struct DatabaseSnapshot {
    engine: String,
    tables: BTreeMap<String, TableSnapshot>,
    integrity_ok: bool,
    foreign_key_violations: usize,
}

#[derive(Debug, Clone, Default)]
struct TableSnapshot {
    columns: Vec<String>,
    sequence_columns: BTreeSet<String>,
    rows: Vec<TableRowMap>,
}

/// Returns `true` when `dsn` is a PostgreSQL connection URI (`postgres://` or `postgresql://`).
pub fn is_postgres_uri(dsn: &str) -> bool {
    let trimmed = dsn.trim();
    trimmed.starts_with("postgres://") || trimmed.starts_with("postgresql://")
}

/// Diffs final database table multisets and relational integrity across `Base-A`, optional
/// `Base-B` (used to automatically mask volatile timestamp/UUID/nonce columns where
/// `Base-A != Base-B`), and `Candidate`.
pub async fn diff_database_post_state_async(
    base_a_db: &str,
    base_b_db: Option<&str>,
    candidate_db: &str,
) -> Result<DbPostStateDiffReport, ReplayError> {
    let base_a = capture_db_snapshot_async(base_a_db, false).await?;
    let base_b = match base_b_db.map(str::trim).filter(|s| !s.is_empty()) {
        Some(bb) => Some(capture_db_snapshot_async(bb, false).await?),
        None => None,
    };
    let candidate = capture_db_snapshot_async(candidate_db, true).await?;

    Ok(compute_snapshot_diff(&base_a, base_b.as_ref(), &candidate))
}

fn compute_snapshot_diff(
    base_a: &DatabaseSnapshot,
    base_b: Option<&DatabaseSnapshot>,
    candidate: &DatabaseSnapshot,
) -> DbPostStateDiffReport {
    let mut all_tables: BTreeSet<String> = base_a.tables.keys().cloned().collect();
    for t in candidate.tables.keys() {
        all_tables.insert(t.clone());
    }

    let mut table_deltas = Vec::with_capacity(all_tables.len());
    let mut tables_changed = 0usize;
    let mut auto_masked_columns_total = 0usize;

    for table_name in &all_tables {
        let base_tbl = base_a.tables.get(table_name);
        let cand_tbl = candidate.tables.get(table_name);

        let base_rows = base_tbl.map(|t| t.rows.as_slice()).unwrap_or(&[]);
        let cand_rows = cand_tbl.map(|t| t.rows.as_slice()).unwrap_or(&[]);

        // Determine volatile columns where Base-A != Base-B on the same workload.
        let mut masked_cols: BTreeSet<String> = BTreeSet::new();
        if let (Some(bt_a), Some(snap_b)) = (base_tbl, base_b) {
            if let Some(bt_b) = snap_b.tables.get(table_name) {
                let mut candidate_cols: BTreeSet<&str> =
                    bt_a.columns.iter().map(String::as_str).collect();
                for c in &bt_b.columns {
                    candidate_cols.insert(c.as_str());
                }
                for col in &candidate_cols {
                    let ms_a = column_value_multiset(&bt_a.rows, col);
                    let ms_b = column_value_multiset(&bt_b.rows, col);
                    if ms_a != ms_b {
                        masked_cols.insert((*col).to_string());
                    }
                }
                // Second pass: if concurrent unordered inserts swapped auto-increment / sequence
                // surrogate IDs across rows (leaving marginal column multisets equal while
                // `(business_cols, seq_id)` row pairs differ between Base-A and Base-B),
                // mask surrogate sequence columns that reconcile Base-A with Base-B.
                let mut cur_diff = multiset_symmetric_distance(
                    &canonical_row_multiset(&bt_a.rows, &masked_cols),
                    &canonical_row_multiset(&bt_b.rows, &masked_cols),
                );
                if cur_diff > 0 {
                    for seq_col in &bt_a.sequence_columns {
                        if masked_cols.contains(seq_col) {
                            continue;
                        }
                        if masked_cols.len() + 1 >= candidate_cols.len() {
                            break;
                        }
                        let mut trial = masked_cols.clone();
                        trial.insert(seq_col.clone());
                        let next_diff = multiset_symmetric_distance(
                            &canonical_row_multiset(&bt_a.rows, &trial),
                            &canonical_row_multiset(&bt_b.rows, &trial),
                        );
                        if next_diff < cur_diff {
                            masked_cols = trial;
                            cur_diff = next_diff;
                            if cur_diff == 0 {
                                break;
                            }
                        }
                    }
                }
            }
        }

        auto_masked_columns_total += masked_cols.len();

        let base_multiset = canonical_row_multiset(base_rows, &masked_cols);
        let cand_multiset = canonical_row_multiset(cand_rows, &masked_cols);

        let mut missing_rows = 0usize;
        let mut extra_rows = 0usize;
        let mut sample_differences = Vec::new();

        // Check table existence drift even when both tables happen to have 0 rows.
        if base_tbl.is_none() && cand_tbl.is_some() {
            sample_differences.push(format!("+ table `{table_name}` added in candidate"));
        } else if base_tbl.is_some() && cand_tbl.is_none() {
            sample_differences.push(format!("- table `{table_name}` missing in candidate"));
        }

        for (row_json, &base_count) in &base_multiset {
            let cand_count = cand_multiset.get(row_json).copied().unwrap_or(0);
            if base_count > cand_count {
                let diff = base_count - cand_count;
                missing_rows += diff;
                if sample_differences.len() < 5 {
                    sample_differences.push(format!("- expected {row_json} (x{diff})"));
                }
            }
        }
        for (row_json, &cand_count) in &cand_multiset {
            let base_count = base_multiset.get(row_json).copied().unwrap_or(0);
            if cand_count > base_count {
                let diff = cand_count - base_count;
                extra_rows += diff;
                if sample_differences.len() < 5 {
                    sample_differences.push(format!("+ candidate {row_json} (x{diff})"));
                }
            }
        }

        let schema_presence_same = base_tbl.is_some() == cand_tbl.is_some();
        let identical = schema_presence_same && missing_rows == 0 && extra_rows == 0;
        if !identical {
            tables_changed += 1;
        }

        table_deltas.push(DbTableStateDelta {
            table: table_name.clone(),
            base_row_count: base_rows.len(),
            candidate_row_count: cand_rows.len(),
            auto_masked_columns: masked_cols.into_iter().collect(),
            missing_rows,
            extra_rows,
            sample_differences,
            identical,
        });
    }

    let passed =
        tables_changed == 0 && candidate.integrity_ok && candidate.foreign_key_violations == 0;

    let summary = if passed {
        format!(
            "Post-state DB verified ({}): {} table(s) identical ({} volatile column(s) masked, 0 FK violations).",
            candidate.engine,
            all_tables.len(),
            auto_masked_columns_total
        )
    } else {
        let mut parts = Vec::new();
        if tables_changed > 0 {
            let changed_names: Vec<&str> = table_deltas
                .iter()
                .filter(|d| !d.identical)
                .map(|d| d.table.as_str())
                .take(4)
                .collect();
            parts.push(format!(
                "{tables_changed}/{} table(s) diverged [{}]",
                all_tables.len(),
                changed_names.join(", ")
            ));
        }
        if !candidate.integrity_ok {
            parts.push("database integrity check failed".to_string());
        }
        if candidate.foreign_key_violations > 0 {
            parts.push(format!(
                "{} foreign-key orphan violation(s)",
                candidate.foreign_key_violations
            ));
        }
        format!(
            "Post-state DB drift detected ({}): {}",
            candidate.engine,
            parts.join("; ")
        )
    };

    DbPostStateDiffReport {
        engine: candidate.engine.clone(),
        tables_checked: all_tables.len(),
        tables_changed,
        auto_masked_columns_total,
        integrity_ok: candidate.integrity_ok,
        foreign_key_violations: candidate.foreign_key_violations,
        table_deltas,
        passed,
        summary,
    }
}

fn multiset_symmetric_distance(a: &BTreeMap<String, usize>, b: &BTreeMap<String, usize>) -> usize {
    let mut dist = 0usize;
    for (k, &ca) in a {
        let cb = b.get(k).copied().unwrap_or(0);
        dist += ca.abs_diff(cb);
    }
    for (k, &cb) in b {
        if !a.contains_key(k) {
            dist += cb;
        }
    }
    dist
}

fn column_value_multiset(rows: &[TableRowMap], col: &str) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for r in rows {
        let key = r
            .get(col)
            .and_then(|v| serde_json::to_string(v).ok())
            .unwrap_or_else(|| "null".to_string());
        *counts.entry(key).or_insert(0) += 1;
    }
    counts
}

fn canonical_row_multiset(
    rows: &[TableRowMap],
    masked_cols: &BTreeSet<String>,
) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for r in rows {
        let mut obj = Map::new();
        for (k, v) in r {
            if !masked_cols.contains(k) {
                obj.insert(k.clone(), canonicalize_json_value(v));
            }
        }
        let serialized =
            serde_json::to_string(&Value::Object(obj)).unwrap_or_else(|_| "{}".to_string());
        *counts.entry(serialized).or_insert(0) += 1;
    }
    counts
}

fn canonicalize_json_value(val: &Value) -> Value {
    match val {
        Value::Number(n) => {
            if let Some(f) = n.as_f64() {
                if f.is_finite() {
                    // Normalize `-0.0` and near-integer floats cleanly.
                    let norm = if f.abs() < 1e-12 { 0.0 } else { f };
                    if norm.fract() == 0.0 && norm >= (i64::MIN as f64) && norm <= (i64::MAX as f64)
                    {
                        return Value::Number(Number::from(norm as i64));
                    }
                    let rounded = (norm * 1_000_000.0).round() / 1_000_000.0;
                    if let Some(num) = Number::from_f64(rounded) {
                        return Value::Number(num);
                    }
                }
            }
            val.clone()
        }
        Value::Array(items) => Value::Array(items.iter().map(canonicalize_json_value).collect()),
        Value::Object(map) => {
            let mut sorted: BTreeMap<&String, Value> = BTreeMap::new();
            for (k, v) in map {
                sorted.insert(k, canonicalize_json_value(v));
            }
            let mut out = Map::new();
            for (k, v) in sorted {
                out.insert(k.clone(), v);
            }
            Value::Object(out)
        }
        _ => val.clone(),
    }
}

async fn capture_db_snapshot_async(
    dsn: &str,
    check_integrity: bool,
) -> Result<DatabaseSnapshot, ReplayError> {
    if is_postgres_uri(dsn) {
        capture_postgres_snapshot(dsn.trim(), check_integrity).await
    } else {
        let path = dsn.trim().to_string();
        tokio::task::spawn_blocking(move || {
            capture_sqlite_snapshot(Path::new(&path), check_integrity)
        })
        .await
        .map_err(|e| ReplayError::InvalidInput(format!("sqlite snapshot task join error: {e}")))?
    }
}

fn quote_ident(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

fn capture_sqlite_snapshot(
    db_path: &Path,
    check_integrity: bool,
) -> Result<DatabaseSnapshot, ReplayError> {
    if !db_path.is_file() {
        return Err(ReplayError::InvalidInput(format!(
            "SQLite database file `{}` does not exist",
            db_path.display()
        )));
    }
    let conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let _ = conn.execute_batch("PRAGMA query_only = ON;");

    let mut table_names = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT name FROM sqlite_master \
             WHERE type = 'table' AND name NOT LIKE 'sqlite_%' \
             ORDER BY name ASC",
        )?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        for r in rows {
            table_names.push(r?);
        }
    }

    let mut tables = BTreeMap::new();
    for tbl in &table_names {
        let q_tbl = quote_ident(tbl);
        let mut col_stmt = conn.prepare(&format!("PRAGMA table_info({q_tbl})"))?;
        let col_rows = col_stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(1)?,
                row.get::<_, String>(2).unwrap_or_default(),
                row.get::<_, i64>(5).unwrap_or(0),
            ))
        })?;
        let mut columns = Vec::new();
        let mut pk_cols = Vec::new();
        for c in col_rows {
            let (col_name, col_ty, pk_idx) = c?;
            if pk_idx > 0 {
                pk_cols.push((col_name.clone(), col_ty));
            }
            columns.push(col_name);
        }
        let mut sequence_columns = BTreeSet::new();
        if pk_cols.len() == 1 && pk_cols[0].1.to_ascii_uppercase().contains("INT") {
            sequence_columns.insert(pk_cols[0].0.clone());
        }
        if columns.is_empty() {
            tables.insert(
                tbl.clone(),
                TableSnapshot {
                    columns,
                    sequence_columns,
                    rows: Vec::new(),
                },
            );
            continue;
        }

        let select_cols: Vec<String> = columns.iter().map(|c| quote_ident(c)).collect();
        let query = format!("SELECT {} FROM {q_tbl} LIMIT 50000", select_cols.join(", "));
        let mut stmt = conn.prepare(&query)?;
        let mut q_rows = stmt.query([])?;
        let mut rows = Vec::new();
        while let Some(row) = q_rows.next()? {
            let mut row_map = BTreeMap::new();
            for (idx, col_name) in columns.iter().enumerate() {
                let val = sqlite_value_to_json(row.get_ref(idx)?);
                row_map.insert(col_name.clone(), val);
            }
            rows.push(row_map);
        }
        tables.insert(
            tbl.clone(),
            TableSnapshot {
                columns,
                sequence_columns,
                rows,
            },
        );
    }

    let mut integrity_ok = true;
    let mut foreign_key_violations = 0usize;
    if check_integrity {
        if let Ok(mut stmt) = conn.prepare("PRAGMA integrity_check(5)") {
            if let Ok(mut rows) = stmt.query([]) {
                while let Ok(Some(r)) = rows.next() {
                    let msg: String = r.get(0).unwrap_or_default();
                    if !msg.eq_ignore_ascii_case("ok") {
                        integrity_ok = false;
                    }
                }
            }
        }
        if let Ok(mut fk_stmt) = conn.prepare("PRAGMA foreign_key_check") {
            if let Ok(mut fk_rows) = fk_stmt.query([]) {
                while let Ok(Some(_)) = fk_rows.next() {
                    foreign_key_violations += 1;
                }
            }
        }
    }

    Ok(DatabaseSnapshot {
        engine: "sqlite".to_string(),
        tables,
        integrity_ok,
        foreign_key_violations,
    })
}

fn sqlite_value_to_json(v: ValueRef<'_>) -> Value {
    match v {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => Value::Number(Number::from(i)),
        ValueRef::Real(f) => Number::from_f64(f)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        ValueRef::Text(bytes) => {
            let s = String::from_utf8_lossy(bytes).into_owned();
            // If a column stores JSON text, keep string fidelity directly.
            Value::String(s)
        }
        ValueRef::Blob(bytes) => {
            let mut hex_str = String::with_capacity(bytes.len() * 2 + 4);
            hex_str.push_str("0x");
            for b in bytes {
                use std::fmt::Write;
                let _ = write!(&mut hex_str, "{b:02x}");
            }
            Value::String(hex_str)
        }
    }
}

async fn capture_postgres_snapshot(
    dsn: &str,
    check_integrity: bool,
) -> Result<DatabaseSnapshot, ReplayError> {
    let (client, connection) = tokio_postgres::connect(dsn, NoTls)
        .await
        .map_err(|e| ReplayError::Postgres(format!("connect failed: {e}")))?;
    tokio::spawn(async move {
        let _ = connection.await;
    });

    client
        .batch_execute("BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY;")
        .await
        .map_err(|e| ReplayError::Postgres(format!("begin read-only tx failed: {e}")))?;

    let tbl_rows = client
        .query(
            "SELECT table_name FROM information_schema.tables \
             WHERE table_schema = 'public' AND table_type = 'BASE TABLE' \
             ORDER BY table_name ASC",
            &[],
        )
        .await
        .map_err(|e| ReplayError::Postgres(format!("list tables failed: {e}")))?;

    let mut tables = BTreeMap::new();
    for tr in tbl_rows {
        let tbl: String = tr.get(0);
        let col_rows = client
            .query(
                "SELECT column_name, COALESCE(column_default, ''), COALESCE(is_identity, 'NO') \
                 FROM information_schema.columns \
                 WHERE table_schema = 'public' AND table_name = $1 \
                 ORDER BY ordinal_position ASC",
                &[&tbl],
            )
            .await
            .map_err(|e| ReplayError::Postgres(format!("list columns for `{tbl}` failed: {e}")))?;
        let mut columns = Vec::with_capacity(col_rows.len());
        let mut sequence_columns = BTreeSet::new();
        for r in col_rows {
            let c_name: String = r.get(0);
            let c_def: String = r.get(1);
            let c_ident: String = r.get(2);
            if c_def.contains("nextval(") || c_ident.eq_ignore_ascii_case("YES") {
                sequence_columns.insert(c_name.clone());
            }
            columns.push(c_name);
        }
        if columns.is_empty() {
            tables.insert(
                tbl,
                TableSnapshot {
                    columns,
                    sequence_columns,
                    rows: Vec::new(),
                },
            );
            continue;
        }
        // Project each column via `to_jsonb(t)` so arbitrary Postgres types (UUID, NUMERIC,
        // TIMESTAMPTZ, JSONB, arrays, booleans, ints) serialize losslessly without custom OIDs.
        let q_tbl = quote_ident(&tbl);
        let data_rows = client
            .query(
                &format!("SELECT to_jsonb(t)::text FROM public.{q_tbl} AS t LIMIT 50000"),
                &[],
            )
            .await
            .map_err(|e| ReplayError::Postgres(format!("read rows from `{tbl}` failed: {e}")))?;
        let mut rows = Vec::with_capacity(data_rows.len());
        for dr in data_rows {
            let raw_json: String = dr.get(0);
            if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&raw_json) {
                let mut map = BTreeMap::new();
                for (k, v) in obj {
                    map.insert(k, v);
                }
                rows.push(map);
            }
        }
        tables.insert(
            tbl,
            TableSnapshot {
                columns,
                sequence_columns,
                rows,
            },
        );
    }

    let mut integrity_ok = true;
    let mut foreign_key_violations = 0usize;
    if check_integrity {
        // Check unvalidated constraints and check live FK orphan counts across public tables.
        if let Ok(unval) = client
            .query(
                "SELECT COUNT(*)::bigint FROM pg_constraint c \
                 JOIN pg_namespace n ON n.oid = c.connamespace \
                 WHERE n.nspname = 'public' AND c.contype IN ('c', 'f') AND NOT c.convalidated",
                &[],
            )
            .await
        {
            if let Some(r) = unval.first() {
                let cnt: i64 = r.get(0);
                if cnt > 0 {
                    integrity_ok = false;
                }
            }
        }

        if let Ok(fk_defs) = client
            .query(
                "SELECT tc.table_name, kcu.column_name, ccu.table_name AS foreign_table_name, \
                        ccu.column_name AS foreign_column_name \
                 FROM information_schema.table_constraints AS tc \
                 JOIN information_schema.key_column_usage AS kcu \
                   ON tc.constraint_name = kcu.constraint_name AND tc.table_schema = kcu.table_schema \
                 JOIN information_schema.constraint_column_usage AS ccu \
                   ON ccu.constraint_name = tc.constraint_name AND ccu.table_schema = tc.table_schema \
                 WHERE tc.constraint_type = 'FOREIGN KEY' AND tc.table_schema = 'public'",
                &[],
            )
            .await
        {
            for fk in fk_defs {
                let child_tbl: String = fk.get(0);
                let child_col: String = fk.get(1);
                let parent_tbl: String = fk.get(2);
                let parent_col: String = fk.get(3);
                let orphan_sql = format!(
                    "SELECT COUNT(*)::bigint FROM public.{} c \
                     LEFT JOIN public.{} p ON c.{} = p.{} \
                     WHERE c.{} IS NOT NULL AND p.{} IS NULL",
                    quote_ident(&child_tbl),
                    quote_ident(&parent_tbl),
                    quote_ident(&child_col),
                    quote_ident(&parent_col),
                    quote_ident(&child_col),
                    quote_ident(&parent_col),
                );
                if let Ok(res) = client.query_one(&orphan_sql, &[]).await {
                    let orphans: i64 = res.get(0);
                    if orphans > 0 {
                        foreign_key_violations += orphans as usize;
                    }
                }
            }
        }
    }

    let _ = client.batch_execute("COMMIT;").await;

    Ok(DatabaseSnapshot {
        engine: "postgres".to_string(),
        tables,
        integrity_ok,
        foreign_key_violations,
    })
}

/// Validates that a declarative SQL `[[invariants]]` query is strictly read-only (`SELECT` / `WITH`).
pub fn validate_readonly_sql_invariant(sql: &str) -> Result<(), ReplayError> {
    let trimmed = sql.trim().trim_end_matches(';').trim();
    if trimmed.is_empty() {
        return Err(ReplayError::InvalidInput(
            "SQL invariant query must not be empty".to_string(),
        ));
    }
    if trimmed.contains(';') {
        return Err(ReplayError::InvalidInput(
            "SQL invariant query must be a single read-only SELECT/WITH statement without `;`"
                .to_string(),
        ));
    }
    let first_word = trimmed
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_uppercase();
    if !matches!(first_word.as_str(), "SELECT" | "WITH") {
        return Err(ReplayError::InvalidInput(format!(
            "SQL invariant must begin with SELECT or WITH (got `{first_word}`)"
        )));
    }
    for tok in trimmed.split(|c: char| !c.is_ascii_alphanumeric() && c != '_') {
        let up = tok.to_ascii_uppercase();
        if matches!(
            up.as_str(),
            "INSERT"
                | "UPDATE"
                | "DELETE"
                | "DROP"
                | "ALTER"
                | "TRUNCATE"
                | "CREATE"
                | "ATTACH"
                | "DETACH"
                | "VACUUM"
                | "REINDEX"
                | "GRANT"
                | "REVOKE"
        ) {
            return Err(ReplayError::InvalidInput(format!(
                "SQL invariant contains prohibited mutating keyword `{up}`"
            )));
        }
    }
    Ok(())
}

/// Evaluates a read-only boolean SQL invariant against a SQLite file or PostgreSQL URI,
/// enforcing non-vacuity (`0` rows or `NULL` boolean result fails when `!allow_vacuous`).
pub async fn evaluate_sql_invariant_async(
    db: &str,
    name: &str,
    sql: &str,
    allow_vacuous: bool,
) -> Result<InvariantOutcome, ReplayError> {
    validate_readonly_sql_invariant(sql)?;
    let query = sql.trim().trim_end_matches(';').trim().to_string();

    if is_postgres_uri(db) {
        evaluate_postgres_sql_invariant(db.trim(), name, &query, allow_vacuous).await
    } else {
        let db_path = db.trim().to_string();
        let inv_name = name.to_string();
        tokio::task::spawn_blocking(move || {
            evaluate_sqlite_sql_invariant(Path::new(&db_path), &inv_name, &query, allow_vacuous)
        })
        .await
        .map_err(|e| ReplayError::InvalidInput(format!("sqlite invariant join error: {e}")))?
    }
}

fn interpret_truthy_cell(val: &Value) -> Option<bool> {
    match val {
        Value::Bool(b) => Some(*b),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Some(i != 0)
            } else {
                n.as_f64().map(|f| f != 0.0 && f.is_finite())
            }
        }
        Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "t" | "1" | "yes" | "ok" => Some(true),
            "false" | "f" | "0" | "no" => Some(false),
            _ => None,
        },
        Value::Null => None,
        _ => None,
    }
}

fn evaluate_sqlite_sql_invariant(
    db_path: &Path,
    name: &str,
    sql: &str,
    allow_vacuous: bool,
) -> Result<InvariantOutcome, ReplayError> {
    if !db_path.is_file() {
        return Err(ReplayError::InvalidInput(format!(
            "SQLite database `{}` does not exist for invariant `{name}`",
            db_path.display()
        )));
    }
    let conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let _ = conn.execute_batch("PRAGMA query_only = ON;");

    let mut stmt = conn.prepare(sql)?;
    let col_count = stmt.column_count();
    if col_count == 0 {
        return Err(ReplayError::InvalidInput(format!(
            "SQL invariant `{name}` returned 0 columns"
        )));
    }

    let mut rows = stmt.query([])?;
    let mut evaluations = 0usize;
    let mut false_detail: Option<String> = None;
    let mut saw_null_only = true;
    let mut saw_any_null = false;

    while let Some(r) = rows.next()? {
        let first = sqlite_value_to_json(r.get_ref(0)?);
        match interpret_truthy_cell(&first) {
            Some(true) => {
                evaluations += 1;
                saw_null_only = false;
            }
            Some(false) => {
                evaluations += 1;
                saw_null_only = false;
                if false_detail.is_none() {
                    let mut extra = Vec::new();
                    for idx in 0..col_count.min(4) {
                        if let Ok(vref) = r.get_ref(idx) {
                            extra.push(sqlite_value_to_json(vref).to_string());
                        }
                    }
                    false_detail = Some(format!(
                        "SQL predicate evaluated to false (row values: [{}])",
                        extra.join(", ")
                    ));
                }
            }
            None => {
                saw_any_null = true;
            }
        }
    }

    if false_detail.is_none() && !saw_null_only && saw_any_null && !allow_vacuous {
        false_detail =
            Some("SQL predicate evaluated to NULL (UNKNOWN) on one or more rows".to_string());
    }

    let vacuous = evaluations == 0 || saw_null_only;
    let passed = if false_detail.is_some() {
        false
    } else if vacuous {
        allow_vacuous
    } else {
        true
    };

    let detail = if let Some(fd) = false_detail {
        fd
    } else if vacuous {
        if allow_vacuous {
            "SQL invariant returned 0 non-null boolean rows (allowed via allow_vacuous=true)"
                .to_string()
        } else {
            "SQL invariant returned 0 non-null boolean rows (vacuous check failed closed)"
                .to_string()
        }
    } else {
        format!("SQL predicate held across {evaluations} row(s)")
    };

    Ok(InvariantOutcome {
        name: name.to_string(),
        kind: "sql".to_string(),
        route: None,
        evaluations,
        vacuous,
        passed,
        detail,
    })
}

async fn evaluate_postgres_sql_invariant(
    dsn: &str,
    name: &str,
    sql: &str,
    allow_vacuous: bool,
) -> Result<InvariantOutcome, ReplayError> {
    let (client, connection) = tokio_postgres::connect(dsn, NoTls)
        .await
        .map_err(|e| ReplayError::Postgres(format!("connect failed: {e}")))?;
    tokio::spawn(async move {
        let _ = connection.await;
    });

    client
        .batch_execute("BEGIN TRANSACTION READ ONLY;")
        .await
        .map_err(|e| ReplayError::Postgres(format!("begin read-only tx failed: {e}")))?;

    let rows = client
        .query(sql, &[])
        .await
        .map_err(|e| ReplayError::Postgres(format!("SQL invariant `{name}` failed: {e}")))?;

    let mut evaluations = 0usize;
    let mut false_detail: Option<String> = None;
    let mut saw_null_only = true;
    let mut saw_any_null = false;

    for r in &rows {
        if r.is_empty() {
            continue;
        }
        let col_ty = r.columns()[0].type_();
        let val = if *col_ty == Type::BOOL {
            r.try_get::<_, Option<bool>>(0)
                .ok()
                .flatten()
                .map(Value::Bool)
                .unwrap_or(Value::Null)
        } else if *col_ty == Type::INT2 {
            r.try_get::<_, Option<i16>>(0)
                .ok()
                .flatten()
                .map(|v| Value::Number(Number::from(v)))
                .unwrap_or(Value::Null)
        } else if *col_ty == Type::INT4 {
            r.try_get::<_, Option<i32>>(0)
                .ok()
                .flatten()
                .map(|v| Value::Number(Number::from(v)))
                .unwrap_or(Value::Null)
        } else if *col_ty == Type::INT8 {
            r.try_get::<_, Option<i64>>(0)
                .ok()
                .flatten()
                .map(|v| Value::Number(Number::from(v)))
                .unwrap_or(Value::Null)
        } else {
            r.try_get::<_, Option<String>>(0)
                .ok()
                .flatten()
                .map(Value::String)
                .unwrap_or(Value::Null)
        };

        match interpret_truthy_cell(&val) {
            Some(true) => {
                evaluations += 1;
                saw_null_only = false;
            }
            Some(false) => {
                evaluations += 1;
                saw_null_only = false;
                if false_detail.is_none() {
                    false_detail = Some(format!(
                        "SQL predicate evaluated to false (first column = {val})"
                    ));
                }
            }
            None => {
                saw_any_null = true;
            }
        }
    }

    let _ = client.batch_execute("COMMIT;").await;

    if false_detail.is_none() && !saw_null_only && saw_any_null && !allow_vacuous {
        false_detail =
            Some("SQL predicate evaluated to NULL (UNKNOWN) on one or more rows".to_string());
    }

    let vacuous = evaluations == 0 || saw_null_only;
    let passed = if false_detail.is_some() {
        false
    } else if vacuous {
        allow_vacuous
    } else {
        true
    };

    let detail = if let Some(fd) = false_detail {
        fd
    } else if vacuous {
        if allow_vacuous {
            "SQL invariant returned 0 non-null boolean rows (allowed via allow_vacuous=true)"
                .to_string()
        } else {
            "SQL invariant returned 0 non-null boolean rows (vacuous check failed closed)"
                .to_string()
        }
    } else {
        format!("SQL predicate held across {evaluations} row(s)")
    };

    Ok(InvariantOutcome {
        name: name.to_string(),
        kind: "sql".to_string(),
        route: None,
        evaluations,
        vacuous,
        passed,
        detail,
    })
}
