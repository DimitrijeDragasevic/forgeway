//! FK-preserving deterministic PostgreSQL relational database subsetter (e.g. 1%).
//!
//! Connects read-only (`REPEATABLE READ READ ONLY`) to a source PostgreSQL / Aurora
//! database, deterministically samples `percent%` of large tables while preserving
//! small lookup tables intact, closes every foreign-key dependency transitively
//! (including multi-hop chains, composite FKs, self-references, and cycles), streams
//! only the selected rows into a target database (or a new local CoW `PGDATA` golden
//! directory), syncs all sequences, verifies zero FK violations, and optionally scrubs
//! PII/secrets via [`ShadowMasker`].

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

use bytes::Bytes;
use futures_util::{pin_mut, SinkExt, TryStreamExt};
use fw_protocol::MaskingReport;
use serde::{Deserialize, Serialize};
use tokio_postgres::NoTls;

use crate::compute::allocate_free_loopback_port;
use crate::live_db::{mask_postgres_database, start_detached_postgres, stop_detached_postgres};
use crate::masker::ShadowMasker;
use crate::ForkError;

/// Configuration for FK-preserving PostgreSQL relational subsetting.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubsetConfig {
    /// Target percentage of rows to sample from large tables (`0.0 < percent <= 100.0`).
    /// Defaults to `1.0` (1%).
    pub percent: f64,
    /// Tables with at most this many rows are copied in full (preserves lookup/reference
    /// tables such as `plans`, `roles`, `countries`). Defaults to `100`.
    pub min_rows_keep_all: usize,
    /// Optional hard cap on initially sampled rows per table (before FK parent closure).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rows_per_table: Option<usize>,
    /// Deterministic sampling seed so repeated runs select identical rows.
    pub seed: String,
    /// Run [`ShadowMasker`] SQL PII/secret scrubbing on the subsetted target database.
    pub mask_pii: bool,
    /// Secret salt for deterministic HMAC PII masking when `mask_pii` is enabled.
    pub mask_salt: String,
    /// Optional allowlist of `table` or `schema.table` names (empty = all user tables).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub include_tables: Vec<String>,
    /// Optional denylist of `table` or `schema.table` names excluded from subsetting.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude_tables: Vec<String>,
    /// Maximum fixpoint rounds when walking deep self-referencing FK chains.
    pub max_closure_rounds: usize,
}

impl Default for SubsetConfig {
    fn default() -> Self {
        Self {
            percent: 1.0,
            min_rows_keep_all: 100,
            max_rows_per_table: None,
            seed: "forgeway-subset-v1".to_string(),
            mask_pii: true,
            mask_salt: "forgeway-default-salt".to_string(),
            include_tables: Vec::new(),
            exclude_tables: Vec::new(),
            max_closure_rounds: 64,
        }
    }
}

impl SubsetConfig {
    pub fn validate(&self) -> Result<(), ForkError> {
        if !self.percent.is_finite() || self.percent <= 0.0 || self.percent > 100.0 {
            return Err(ForkError::PostgresSubset {
                reason: format!(
                    "subset percent must be > 0.0 and <= 100.0, got {}",
                    self.percent
                ),
            });
        }
        if self.seed.trim().is_empty() {
            return Err(ForkError::PostgresSubset {
                reason: "subset seed must not be empty".to_string(),
            });
        }
        if self.max_closure_rounds == 0 {
            return Err(ForkError::PostgresSubset {
                reason: "max_closure_rounds must be >= 1".to_string(),
            });
        }
        Ok(())
    }
}

/// Per-table summary emitted by [`subset_postgres_database`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubsetTableReport {
    pub schema: String,
    pub table: String,
    pub source_rows: usize,
    pub sampled_rows: usize,
    pub closure_added_rows: usize,
    pub final_rows: usize,
    pub kept_full_lookup: bool,
    pub actual_percent: f64,
}

/// Complete report returned by [`subset_postgres_database`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubsetReport {
    pub requested_percent: f64,
    pub seed: String,
    pub tables: Vec<SubsetTableReport>,
    pub total_source_rows: usize,
    pub total_subset_rows: usize,
    pub overall_percent: f64,
    pub closure_rounds: usize,
    pub fk_constraints_checked: usize,
    pub fk_violations: usize,
    pub sequences_reset: usize,
    pub masked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub masking_report: Option<MaskingReport>,
    pub duration_ms: u64,
}

/// Result returned by [`subset_postgres_to_local_dir`], which produces a clean,
/// scrubbed, ready-to-fork local PostgreSQL `PGDATA` golden directory.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalSubsetGoldenReport {
    pub target_dir: PathBuf,
    pub database_name: String,
    pub subset: SubsetReport,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct TableId {
    schema: String,
    table: String,
}

impl TableId {
    fn qualified_sql(&self) -> String {
        format!("{}.{}", quote_ident(&self.schema), quote_ident(&self.table))
    }

    fn matches_filter(&self, pattern: &str) -> bool {
        let p = pattern.trim();
        p == self.table || p == format!("{}.{}", self.schema, self.table)
    }
}

#[derive(Debug, Clone)]
struct TableMeta {
    id: TableId,
    /// Non-generated columns in table ordinal order (used for `COPY`).
    copy_columns: Vec<String>,
    /// Primary key columns in key order; empty means fall back to `ctid`.
    pk_columns: Vec<String>,
    row_count: usize,
}

#[derive(Debug, Clone)]
struct ForeignKeyMeta {
    name: String,
    child: TableId,
    child_cols: Vec<String>,
    parent: TableId,
    parent_cols: Vec<String>,
}

#[derive(Debug, Clone)]
struct SequenceMeta {
    seq_schema: String,
    seq_name: String,
    table: TableId,
    column: String,
}

/// Quotes a PostgreSQL identifier safely (`"` -> `""`).
fn quote_ident(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

/// Quotes a PostgreSQL string literal safely (`'` -> `''`).
fn quote_literal(val: &str) -> String {
    format!("'{}'", val.replace('\'', "''"))
}

/// Extracts a deterministic, human-readable text key expression for row identity.
fn key_select_expr(meta: &TableMeta) -> String {
    if meta.pk_columns.is_empty() {
        "ctid::text".to_string()
    } else if meta.pk_columns.len() == 1 {
        format!("{}::text", quote_ident(&meta.pk_columns[0]))
    } else {
        let parts: Vec<String> = meta
            .pk_columns
            .iter()
            .map(|c| format!("{}::text", quote_ident(c)))
            .collect();
        format!("json_build_array({})::text", parts.join(", "))
    }
}

/// Builds a `WHERE` clause matching a batch of serialized row keys from `key_select_expr`.
fn key_batch_where_clause(meta: &TableMeta, keys: &[String]) -> String {
    let expr = key_select_expr(meta);
    let quoted: Vec<String> = keys.iter().map(|k| quote_literal(k)).collect();
    format!("{expr} IN ({})", quoted.join(", "))
}

/// Builds a `WHERE` clause matching a batch of JSON-array-serialized column tuples
/// against `cols` on `table` (supports single-column and composite multi-column FKs).
fn tuple_batch_where_clause(cols: &[String], tuples_json: &[String]) -> String {
    let expr = if cols.len() == 1 {
        format!("{}::text", quote_ident(&cols[0]))
    } else {
        let parts: Vec<String> = cols
            .iter()
            .map(|c| format!("{}::text", quote_ident(c)))
            .collect();
        format!("json_build_array({})::text", parts.join(", "))
    };
    let quoted: Vec<String> = tuples_json.iter().map(|v| quote_literal(v)).collect();
    format!("{expr} IN ({})", quoted.join(", "))
}

fn fk_tuple_select_expr(cols: &[String]) -> String {
    if cols.len() == 1 {
        format!("{}::text", quote_ident(&cols[0]))
    } else {
        let parts: Vec<String> = cols
            .iter()
            .map(|c| format!("{}::text", quote_ident(c)))
            .collect();
        format!("json_build_array({})::text", parts.join(", "))
    }
}

fn fk_not_null_clause(cols: &[String]) -> String {
    cols.iter()
        .map(|c| format!("{} IS NOT NULL", quote_ident(c)))
        .collect::<Vec<_>>()
        .join(" AND ")
}

/// Discovers an executable binary (`pg_dump`, `psql`, `initdb`, `pg_ctl`) on `PATH` or
/// standard Homebrew/PostgreSQL install locations.
fn find_pg_tool(name: &str) -> Result<PathBuf, ForkError> {
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let cand = dir.join(name);
            if cand.is_file() {
                return Ok(cand);
            }
        }
    }
    let extra_dirs = [
        "/opt/homebrew/bin",
        "/usr/local/bin",
        "/opt/homebrew/opt/postgresql@18/bin",
        "/opt/homebrew/opt/postgresql@17/bin",
        "/opt/homebrew/opt/postgresql@16/bin",
        "/usr/lib/postgresql/18/bin",
        "/usr/lib/postgresql/17/bin",
        "/usr/lib/postgresql/16/bin",
        "/usr/lib/postgresql/15/bin",
    ];
    for dir in extra_dirs {
        let cand = Path::new(dir).join(name);
        if cand.is_file() {
            return Ok(cand);
        }
    }
    Err(ForkError::PostgresSubset {
        reason: format!("required PostgreSQL binary `{name}` not found on PATH"),
    })
}

/// Transfers exact schema DDL (tables, types, PKs, FKs, indexes, sequences, triggers)
/// from `source_url` into `target_url` via `pg_dump --schema-only` -> `psql`.
fn transfer_schema_ddl(source_url: &str, target_url: &str) -> Result<(), ForkError> {
    let pg_dump = find_pg_tool("pg_dump")?;
    let psql = find_pg_tool("psql")?;

    let dump_out = Command::new(&pg_dump)
        .args([
            "--schema-only",
            "--no-owner",
            "--no-privileges",
            "--no-comments",
            source_url,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| ForkError::PostgresSubset {
            reason: format!("failed spawning pg_dump: {e}"),
        })?;

    if !dump_out.status.success() {
        return Err(ForkError::PostgresSubset {
            reason: format!(
                "pg_dump --schema-only failed ({}): {}",
                dump_out.status,
                String::from_utf8_lossy(&dump_out.stderr).trim()
            ),
        });
    }

    // Filter PostgreSQL 17+ `\restrict` / `\unrestrict` psql meta-commands if present
    // while preserving all SQL DDL statements verbatim.
    let raw_sql = String::from_utf8_lossy(&dump_out.stdout);
    let filtered_sql: String = raw_sql
        .lines()
        .filter(|line| {
            let trimmed = line.trim_start();
            !trimmed.starts_with("\\restrict") && !trimmed.starts_with("\\unrestrict")
        })
        .collect::<Vec<_>>()
        .join("\n");

    let mut psql_child = Command::new(&psql)
        .args(["--set", "ON_ERROR_STOP=1", "--quiet", target_url])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| ForkError::PostgresSubset {
            reason: format!("failed spawning psql: {e}"),
        })?;

    if let Some(mut stdin) = psql_child.stdin.take() {
        use std::io::Write;
        stdin
            .write_all(filtered_sql.as_bytes())
            .map_err(|e| ForkError::PostgresSubset {
                reason: format!("failed writing schema DDL to psql: {e}"),
            })?;
    }

    let psql_out = psql_child
        .wait_with_output()
        .map_err(|e| ForkError::PostgresSubset {
            reason: format!("failed waiting for psql: {e}"),
        })?;

    if !psql_out.status.success() {
        return Err(ForkError::PostgresSubset {
            reason: format!(
                "psql schema load failed ({}): {}",
                psql_out.status,
                String::from_utf8_lossy(&psql_out.stderr).trim()
            ),
        });
    }

    Ok(())
}

async fn connect_pg(url: &str, label: &str) -> Result<tokio_postgres::Client, ForkError> {
    let (client, connection) =
        tokio_postgres::connect(url, NoTls)
            .await
            .map_err(|e| ForkError::PostgresSubset {
                reason: format!("failed connecting to {label} PostgreSQL: {e}"),
            })?;
    tokio::spawn(async move {
        let _ = connection.await;
    });
    Ok(client)
}

async fn introspect_source(
    tx: &tokio_postgres::Transaction<'_>,
    cfg: &SubsetConfig,
) -> Result<
    (
        BTreeMap<TableId, TableMeta>,
        Vec<ForeignKeyMeta>,
        Vec<SequenceMeta>,
    ),
    ForkError,
> {
    // 1. Discover user base tables
    let table_rows = tx
        .query(
            "SELECT t.table_schema, t.table_name \
             FROM information_schema.tables t \
             JOIN pg_catalog.pg_namespace n ON n.nspname = t.table_schema \
             JOIN pg_catalog.pg_class c ON c.relnamespace = n.oid AND c.relname = t.table_name \
             WHERE t.table_schema NOT IN ('pg_catalog', 'information_schema') \
               AND t.table_schema NOT LIKE 'pg_toast%' \
               AND t.table_schema NOT LIKE 'pg_temp_%' \
               AND t.table_type = 'BASE TABLE' \
               AND c.relkind = 'r' \
             ORDER BY t.table_schema, t.table_name",
            &[],
        )
        .await
        .map_err(|e| ForkError::PostgresSubset {
            reason: format!("failed listing source tables: {e}"),
        })?;

    let mut tables: BTreeMap<TableId, TableMeta> = BTreeMap::new();
    for row in table_rows {
        let id = TableId {
            schema: row.get(0),
            table: row.get(1),
        };
        if !cfg.include_tables.is_empty()
            && !cfg.include_tables.iter().any(|p| id.matches_filter(p))
        {
            continue;
        }
        if cfg.exclude_tables.iter().any(|p| id.matches_filter(p)) {
            continue;
        }
        tables.insert(
            id.clone(),
            TableMeta {
                id,
                copy_columns: Vec::new(),
                pk_columns: Vec::new(),
                row_count: 0,
            },
        );
    }

    // 2. Discover non-generated columns
    let col_rows = tx
        .query(
            "SELECT table_schema, table_name, column_name, \
                    COALESCE(is_generated, 'NEVER') = 'ALWAYS' AS is_gen \
             FROM information_schema.columns \
             WHERE table_schema NOT IN ('pg_catalog', 'information_schema') \
             ORDER BY table_schema, table_name, ordinal_position",
            &[],
        )
        .await
        .map_err(|e| ForkError::PostgresSubset {
            reason: format!("failed listing source columns: {e}"),
        })?;

    for row in col_rows {
        let id = TableId {
            schema: row.get(0),
            table: row.get(1),
        };
        let col_name: String = row.get(2);
        let is_gen: bool = row.get(3);
        if let Some(meta) = tables.get_mut(&id) {
            if !is_gen {
                meta.copy_columns.push(col_name);
            }
        }
    }

    // 3. Discover primary keys in exact column order
    let pk_rows = tx
        .query(
            "SELECT n.nspname, c.relname, a.attname \
             FROM pg_catalog.pg_constraint con \
             JOIN pg_catalog.pg_class c ON c.oid = con.conrelid \
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
             JOIN LATERAL unnest(con.conkey) WITH ORDINALITY AS k(attnum, ord) ON TRUE \
             JOIN pg_catalog.pg_attribute a ON a.attrelid = c.oid AND a.attnum = k.attnum \
             WHERE con.contype = 'p' \
               AND n.nspname NOT IN ('pg_catalog', 'information_schema') \
             ORDER BY n.nspname, c.relname, k.ord",
            &[],
        )
        .await
        .map_err(|e| ForkError::PostgresSubset {
            reason: format!("failed listing primary keys: {e}"),
        })?;

    for row in pk_rows {
        let id = TableId {
            schema: row.get(0),
            table: row.get(1),
        };
        let col: String = row.get(2);
        if let Some(meta) = tables.get_mut(&id) {
            meta.pk_columns.push(col);
        }
    }

    // 4. Exact row counts per table
    for meta in tables.values_mut() {
        let sql = format!("SELECT COUNT(*)::bigint FROM {}", meta.id.qualified_sql());
        let cnt: i64 = tx
            .query_one(&sql, &[])
            .await
            .map_err(|e| ForkError::PostgresSubset {
                reason: format!("failed counting rows in {}: {e}", meta.id.qualified_sql()),
            })?
            .get(0);
        meta.row_count = cnt.max(0) as usize;
    }

    // 5. Discover all foreign-key constraints with exact composite column pairing
    let fk_rows = tx
        .query(
            "SELECT con.conname, \
                    cn.nspname AS child_schema, cc.relname AS child_table, ca.attname AS child_col, \
                    pn.nspname AS parent_schema, pc.relname AS parent_table, pa.attname AS parent_col, \
                    k.ord \
             FROM pg_catalog.pg_constraint con \
             JOIN pg_catalog.pg_class cc ON cc.oid = con.conrelid \
             JOIN pg_catalog.pg_namespace cn ON cn.oid = cc.relnamespace \
             JOIN pg_catalog.pg_class pc ON pc.oid = con.confrelid \
             JOIN pg_catalog.pg_namespace pn ON pn.oid = pc.relnamespace \
             JOIN LATERAL unnest(con.conkey, con.confkey) WITH ORDINALITY AS k(c_att, p_att, ord) ON TRUE \
             JOIN pg_catalog.pg_attribute ca ON ca.attrelid = cc.oid AND ca.attnum = k.c_att \
             JOIN pg_catalog.pg_attribute pa ON pa.attrelid = pc.oid AND pa.attnum = k.p_att \
             WHERE con.contype = 'f' \
               AND cn.nspname NOT IN ('pg_catalog', 'information_schema') \
             ORDER BY cn.nspname, cc.relname, con.conname, k.ord",
            &[],
        )
        .await
        .map_err(|e| ForkError::PostgresSubset {
            reason: format!("failed listing foreign keys: {e}"),
        })?;

    let mut fk_map: BTreeMap<(TableId, String), ForeignKeyMeta> = BTreeMap::new();
    for row in fk_rows {
        let conname: String = row.get(0);
        let child = TableId {
            schema: row.get(1),
            table: row.get(2),
        };
        let child_col: String = row.get(3);
        let parent = TableId {
            schema: row.get(4),
            table: row.get(5),
        };
        let parent_col: String = row.get(6);

        if !tables.contains_key(&child) || !tables.contains_key(&parent) {
            continue;
        }
        let entry = fk_map
            .entry((child.clone(), conname.clone()))
            .or_insert_with(|| ForeignKeyMeta {
                name: conname,
                child,
                child_cols: Vec::new(),
                parent,
                parent_cols: Vec::new(),
            });
        entry.child_cols.push(child_col);
        entry.parent_cols.push(parent_col);
    }
    let fks: Vec<ForeignKeyMeta> = fk_map.into_values().collect();

    // 6. Discover owned sequences (serial / identity columns)
    let seq_rows = tx
        .query(
            "SELECT sn.nspname AS seq_schema, sc.relname AS seq_name, \
                    tn.nspname AS tbl_schema, tc.relname AS tbl_name, a.attname \
             FROM pg_catalog.pg_class sc \
             JOIN pg_catalog.pg_namespace sn ON sn.oid = sc.relnamespace \
             JOIN pg_catalog.pg_depend d ON d.objid = sc.oid AND d.deptype IN ('a', 'i') \
             JOIN pg_catalog.pg_class tc ON tc.oid = d.refobjid \
             JOIN pg_catalog.pg_namespace tn ON tn.oid = tc.relnamespace \
             JOIN pg_catalog.pg_attribute a ON a.attrelid = tc.oid AND a.attnum = d.refobjsubid \
             WHERE sc.relkind = 'S' \
               AND tn.nspname NOT IN ('pg_catalog', 'information_schema') \
             ORDER BY sn.nspname, sc.relname",
            &[],
        )
        .await
        .map_err(|e| ForkError::PostgresSubset {
            reason: format!("failed listing sequences: {e}"),
        })?;

    let mut sequences = Vec::new();
    for row in seq_rows {
        let table = TableId {
            schema: row.get(2),
            table: row.get(3),
        };
        if tables.contains_key(&table) {
            sequences.push(SequenceMeta {
                seq_schema: row.get(0),
                seq_name: row.get(1),
                table,
                column: row.get(4),
            });
        }
    }

    Ok((tables, fks, sequences))
}

/// Extracts a deterministic, FK-preserving subset (default 1%) from `source_url` into
/// `target_url`, syncs all sequences, verifies zero FK violations, and optionally scrubs
/// PII/secrets via [`ShadowMasker`].
///
/// The source connection runs strictly inside a `REPEATABLE READ READ ONLY` transaction
/// (safe on production read replicas / Aurora reader endpoints; never writes to source).
pub async fn subset_postgres_database(
    source_url: &str,
    target_url: &str,
    cfg: &SubsetConfig,
) -> Result<SubsetReport, ForkError> {
    cfg.validate()?;
    let started = Instant::now();

    // 1. Copy exact schema DDL from source to target first.
    transfer_schema_ddl(source_url, target_url)?;

    // 2. Open read-only snapshot transaction on source.
    let mut source_client = connect_pg(source_url, "source").await?;
    let source_tx = source_client
        .build_transaction()
        .isolation_level(tokio_postgres::IsolationLevel::RepeatableRead)
        .read_only(true)
        .start()
        .await
        .map_err(|e| ForkError::PostgresSubset {
            reason: format!("failed starting source READ ONLY transaction: {e}"),
        })?;

    let (tables, fks, sequences) = introspect_source(&source_tx, cfg).await?;

    // 3. Initial deterministic sampling per table.
    let mut selected: BTreeMap<TableId, BTreeSet<String>> = BTreeMap::new();
    let mut initial_counts: HashMap<TableId, usize> = HashMap::new();
    let mut kept_full_lookup: HashSet<TableId> = HashSet::new();

    for (tid, meta) in &tables {
        let mut keys = BTreeSet::new();
        if meta.row_count == 0 {
            selected.insert(tid.clone(), keys);
            initial_counts.insert(tid.clone(), 0);
            continue;
        }

        let key_expr = key_select_expr(meta);
        if meta.row_count <= cfg.min_rows_keep_all
            || (cfg.percent >= 100.0 && cfg.max_rows_per_table.is_none())
        {
            kept_full_lookup.insert(tid.clone());
            let sql = format!("SELECT {key_expr} FROM {}", tid.qualified_sql());
            let rows = source_tx
                .query(&sql, &[])
                .await
                .map_err(|e| ForkError::PostgresSubset {
                    reason: format!(
                        "failed selecting full lookup table {}: {e}",
                        tid.qualified_sql()
                    ),
                })?;
            for r in rows {
                let k: String = r.get(0);
                keys.insert(k);
            }
        } else {
            let mut target_n = ((meta.row_count as f64) * (cfg.percent / 100.0)).ceil() as usize;
            target_n = target_n.max(1).min(meta.row_count);
            if let Some(cap) = cfg.max_rows_per_table {
                target_n = target_n.min(cap.max(1));
            }
            let seed_lit = quote_literal(&cfg.seed);
            let sql = format!(
                "SELECT {key_expr} FROM {} ORDER BY md5({seed_lit} || ':' || {key_expr}) LIMIT {target_n}",
                tid.qualified_sql()
            );
            let rows = source_tx
                .query(&sql, &[])
                .await
                .map_err(|e| ForkError::PostgresSubset {
                    reason: format!("failed sampling table {}: {e}", tid.qualified_sql()),
                })?;
            for r in rows {
                let k: String = r.get(0);
                keys.insert(k);
            }
        }

        initial_counts.insert(tid.clone(), keys.len());
        selected.insert(tid.clone(), keys);
    }

    // 4. Iterative upward FK closure until fixpoint (handles multi-hop, composite, self-ref, and cyclic FKs).
    let mut frontier: BTreeMap<TableId, Vec<String>> = selected
        .iter()
        .map(|(tid, ks)| (tid.clone(), ks.iter().cloned().collect()))
        .collect();
    let mut closure_rounds = 0usize;

    for _round in 0..cfg.max_closure_rounds {
        let mut next_frontier: BTreeMap<TableId, BTreeSet<String>> = BTreeMap::new();
        let mut added_any = false;

        for fk in &fks {
            let child_keys = match frontier.get(&fk.child) {
                Some(ks) if !ks.is_empty() => ks,
                _ => continue,
            };
            let child_meta = &tables[&fk.child];
            let parent_meta = &tables[&fk.parent];

            // Collect distinct non-null FK tuples referenced by newly selected child rows.
            let mut ref_tuples: BTreeSet<String> = BTreeSet::new();
            let fk_expr = fk_tuple_select_expr(&fk.child_cols);
            let not_null = fk_not_null_clause(&fk.child_cols);

            for chunk in child_keys.chunks(500) {
                let where_keys = key_batch_where_clause(child_meta, chunk);
                let sql = format!(
                    "SELECT DISTINCT {fk_expr} FROM {} WHERE ({where_keys}) AND ({not_null})",
                    fk.child.qualified_sql()
                );
                let rows =
                    source_tx
                        .query(&sql, &[])
                        .await
                        .map_err(|e| ForkError::PostgresSubset {
                            reason: format!(
                                "failed reading FK `{}` references from {}: {e}",
                                fk.name,
                                fk.child.qualified_sql()
                            ),
                        })?;
                for r in rows {
                    if let Some(val) = r.get::<_, Option<String>>(0) {
                        ref_tuples.insert(val);
                    }
                }
            }

            if ref_tuples.is_empty() {
                continue;
            }

            // Resolve parent row keys matching those referenced tuples.
            let parent_key_expr = key_select_expr(parent_meta);
            let ref_vec: Vec<String> = ref_tuples.into_iter().collect();
            for chunk in ref_vec.chunks(500) {
                let where_parent = tuple_batch_where_clause(&fk.parent_cols, chunk);
                let sql = format!(
                    "SELECT {parent_key_expr} FROM {} WHERE {where_parent}",
                    fk.parent.qualified_sql()
                );
                let rows =
                    source_tx
                        .query(&sql, &[])
                        .await
                        .map_err(|e| ForkError::PostgresSubset {
                            reason: format!(
                                "failed resolving parent rows for FK `{}` on {}: {e}",
                                fk.name,
                                fk.parent.qualified_sql()
                            ),
                        })?;
                let parent_set = selected.entry(fk.parent.clone()).or_default();
                for r in rows {
                    let pk: String = r.get(0);
                    if parent_set.insert(pk.clone()) {
                        next_frontier
                            .entry(fk.parent.clone())
                            .or_default()
                            .insert(pk);
                        added_any = true;
                    }
                }
            }
        }

        closure_rounds += 1;
        if !added_any {
            break;
        }
        frontier = next_frontier
            .into_iter()
            .map(|(tid, ks)| (tid, ks.into_iter().collect()))
            .collect();
    }

    // 5. Stream selected rows into target DB via native COPY OUT -> COPY IN.
    let mut target_client = connect_pg(target_url, "target").await?;
    let target_tx = target_client
        .transaction()
        .await
        .map_err(|e| ForkError::PostgresSubset {
            reason: format!("failed starting target load transaction: {e}"),
        })?;

    // Disable triggers & FK ordering friction during bulk load; we re-enable and verify
    // every single FK constraint explicitly right after loading.
    target_tx
        .batch_execute("SET session_replication_role = 'replica';")
        .await
        .map_err(|e| ForkError::PostgresSubset {
            reason: format!("failed setting replica replication role on target: {e}"),
        })?;

    for (tid, meta) in &tables {
        let keys = match selected.get(tid) {
            Some(ks) if !ks.is_empty() => ks,
            _ => continue,
        };
        if meta.copy_columns.is_empty() {
            continue;
        }

        let col_list: String = meta
            .copy_columns
            .iter()
            .map(|c| quote_ident(c))
            .collect::<Vec<_>>()
            .join(", ");

        let keys_vec: Vec<String> = keys.iter().cloned().collect();
        let copy_in_sql = format!("COPY {} ({col_list}) FROM STDIN", tid.qualified_sql());

        let sink =
            target_tx
                .copy_in(&copy_in_sql)
                .await
                .map_err(|e| ForkError::PostgresSubset {
                    reason: format!("COPY IN failed on {}: {e}", tid.qualified_sql()),
                })?;
        pin_mut!(sink);

        if keys_vec.len() == meta.row_count {
            let copy_out_sql = format!(
                "COPY (SELECT {col_list} FROM {}) TO STDOUT",
                tid.qualified_sql()
            );
            let stream =
                source_tx
                    .copy_out(&copy_out_sql)
                    .await
                    .map_err(|e| ForkError::PostgresSubset {
                        reason: format!("COPY OUT failed on {}: {e}", tid.qualified_sql()),
                    })?;
            pin_mut!(stream);
            while let Some(chunk) =
                stream
                    .try_next()
                    .await
                    .map_err(|e| ForkError::PostgresSubset {
                        reason: format!("COPY OUT stream error on {}: {e}", tid.qualified_sql()),
                    })?
            {
                sink.send(chunk)
                    .await
                    .map_err(|e| ForkError::PostgresSubset {
                        reason: format!("COPY IN write error on {}: {e}", tid.qualified_sql()),
                    })?;
            }
        } else {
            for chunk_keys in keys_vec.chunks(500) {
                let where_clause = key_batch_where_clause(meta, chunk_keys);
                let copy_out_sql = format!(
                    "COPY (SELECT {col_list} FROM {} WHERE {where_clause}) TO STDOUT",
                    tid.qualified_sql()
                );
                let stream = source_tx.copy_out(&copy_out_sql).await.map_err(|e| {
                    ForkError::PostgresSubset {
                        reason: format!("COPY OUT batch failed on {}: {e}", tid.qualified_sql()),
                    }
                })?;
                pin_mut!(stream);
                while let Some(chunk) =
                    stream
                        .try_next()
                        .await
                        .map_err(|e| ForkError::PostgresSubset {
                            reason: format!(
                                "COPY OUT stream error on {}: {e}",
                                tid.qualified_sql()
                            ),
                        })?
                {
                    sink.send(Bytes::from(chunk.to_vec())).await.map_err(|e| {
                        ForkError::PostgresSubset {
                            reason: format!("COPY IN batch error on {}: {e}", tid.qualified_sql()),
                        }
                    })?;
                }
            }
        }

        sink.finish().await.map_err(|e| ForkError::PostgresSubset {
            reason: format!("COPY IN finish failed on {}: {e}", tid.qualified_sql()),
        })?;
    }

    target_tx
        .batch_execute("SET session_replication_role = 'origin';")
        .await
        .map_err(|e| ForkError::PostgresSubset {
            reason: format!("failed restoring origin replication role on target: {e}"),
        })?;

    // 6. Sync every owned sequence to MAX(col) so subsequent INSERTs never collide.
    let mut sequences_reset = 0usize;
    for seq in &sequences {
        let seq_fq = format!(
            "{}.{}",
            quote_ident(&seq.seq_schema),
            quote_ident(&seq.seq_name)
        );
        let tbl_fq = seq.table.qualified_sql();
        let col_q = quote_ident(&seq.column);
        let sql = format!(
            "SELECT setval({seq_lit}, COALESCE((SELECT MAX({col_q})::bigint FROM {tbl_fq}), 1), \
             (SELECT COUNT(*) > 0 FROM {tbl_fq}))",
            seq_lit = quote_literal(&seq_fq)
        );
        target_tx
            .execute(&sql, &[])
            .await
            .map_err(|e| ForkError::PostgresSubset {
                reason: format!("failed syncing sequence {seq_fq}: {e}"),
            })?;
        sequences_reset += 1;
    }

    // 7. Fail-closed FK integrity verification across every foreign key on target.
    let mut fk_violations = 0usize;
    for fk in &fks {
        let join_cond: String = fk
            .child_cols
            .iter()
            .zip(fk.parent_cols.iter())
            .map(|(cc, pc)| format!("p.{} = c.{}", quote_ident(pc), quote_ident(cc)))
            .collect::<Vec<_>>()
            .join(" AND ");
        let not_null: String = fk
            .child_cols
            .iter()
            .map(|cc| format!("c.{} IS NOT NULL", quote_ident(cc)))
            .collect::<Vec<_>>()
            .join(" AND ");
        let sql = format!(
            "SELECT COUNT(*)::bigint FROM {} c \
             WHERE ({not_null}) AND NOT EXISTS ( \
               SELECT 1 FROM {} p WHERE {join_cond} \
             )",
            fk.child.qualified_sql(),
            fk.parent.qualified_sql()
        );
        let orphan_cnt: i64 = target_tx
            .query_one(&sql, &[])
            .await
            .map_err(|e| ForkError::PostgresSubset {
                reason: format!("FK verification query failed for `{}`: {e}", fk.name),
            })?
            .get(0);
        fk_violations += orphan_cnt.max(0) as usize;
    }

    if fk_violations > 0 {
        return Err(ForkError::PostgresSubset {
            reason: format!(
                "subset referential integrity check failed with {fk_violations} orphan FK row(s)"
            ),
        });
    }

    target_tx
        .commit()
        .await
        .map_err(|e| ForkError::PostgresSubset {
            reason: format!("failed committing subset target transaction: {e}"),
        })?;
    let _ = source_tx.rollback().await;

    // 8. Optional automatic PII/secret scrubbing on the subsetted target database.
    let masking_report = if cfg.mask_pii {
        let masker = ShadowMasker::new(&cfg.mask_salt);
        let report = mask_postgres_database(&mut target_client, &masker).await?;
        Some(report)
    } else {
        None
    };

    // 9. Assemble structured report.
    let mut table_reports = Vec::with_capacity(tables.len());
    let mut total_source_rows = 0usize;
    let mut total_subset_rows = 0usize;

    for (tid, meta) in &tables {
        let final_rows = selected.get(tid).map(|s| s.len()).unwrap_or(0);
        let sampled_rows = initial_counts.get(tid).copied().unwrap_or(0);
        let closure_added_rows = final_rows.saturating_sub(sampled_rows);
        let actual_percent = if meta.row_count == 0 {
            0.0
        } else {
            (final_rows as f64) * 100.0 / (meta.row_count as f64)
        };
        total_source_rows += meta.row_count;
        total_subset_rows += final_rows;
        table_reports.push(SubsetTableReport {
            schema: tid.schema.clone(),
            table: tid.table.clone(),
            source_rows: meta.row_count,
            sampled_rows,
            closure_added_rows,
            final_rows,
            kept_full_lookup: kept_full_lookup.contains(tid),
            actual_percent,
        });
    }

    let overall_percent = if total_source_rows == 0 {
        0.0
    } else {
        (total_subset_rows as f64) * 100.0 / (total_source_rows as f64)
    };

    Ok(SubsetReport {
        requested_percent: cfg.percent,
        seed: cfg.seed.clone(),
        tables: table_reports,
        total_source_rows,
        total_subset_rows,
        overall_percent,
        closure_rounds,
        fk_constraints_checked: fks.len(),
        fk_violations,
        sequences_reset,
        masked: cfg.mask_pii,
        masking_report,
        duration_ms: started.elapsed().as_millis() as u64,
    })
}

/// Creates a brand-new local PostgreSQL `PGDATA` golden directory at `target_dir`
/// populated with an FK-preserving `percent%` (default 1%) scrubbed subset of
/// `source_url`, then cleanly shuts down PostgreSQL so `target_dir` is immediately
/// ready for `forgeway fork create --source <target_dir>`.
pub async fn subset_postgres_to_local_dir(
    source_url: &str,
    target_dir: &Path,
    cfg: &SubsetConfig,
) -> Result<LocalSubsetGoldenReport, ForkError> {
    cfg.validate()?;

    if target_dir.exists() {
        let mut entries = fs::read_dir(target_dir).map_err(|e| ForkError::io_at(target_dir, e))?;
        if entries.next().is_some() {
            return Err(ForkError::InvalidTargetDir(
                target_dir.display().to_string(),
                "target directory already exists and is non-empty".to_string(),
            ));
        }
    } else {
        fs::create_dir_all(target_dir).map_err(|e| ForkError::io_at(target_dir, e))?;
    }

    let initdb = find_pg_tool("initdb")?;
    let pg_ctl = find_pg_tool("pg_ctl")?;

    let init_out = Command::new(&initdb)
        .args([
            "-D",
            target_dir.to_str().ok_or_else(|| {
                ForkError::InvalidTargetDir(
                    target_dir.display().to_string(),
                    "non-UTF-8 path".to_string(),
                )
            })?,
            "-U",
            "postgres",
            "-A",
            "trust",
            "--encoding=UTF8",
            "--no-locale",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| ForkError::PostgresSubset {
            reason: format!("failed running initdb: {e}"),
        })?;

    if !init_out.status.success() {
        return Err(ForkError::PostgresSubset {
            reason: format!(
                "initdb failed ({}): {}",
                init_out.status,
                String::from_utf8_lossy(&init_out.stderr).trim()
            ),
        });
    }

    let port = allocate_free_loopback_port()?;
    let pg_info = start_detached_postgres(
        target_dir,
        "forgeway-subset-init",
        port,
        Some(pg_ctl.clone()),
        None,
    )?;

    let target_url = format!("postgresql://postgres@127.0.0.1:{port}/postgres");
    let res = subset_postgres_database(source_url, &target_url, cfg).await;

    // Always shut down the temporary Postgres daemon cleanly before returning.
    stop_detached_postgres(
        target_dir,
        Some(pg_ctl.as_path()),
        Some(pg_info.pid),
        pg_info.run_as_user.as_deref(),
    );
    let _ = fs::remove_file(target_dir.join("postgres.forgeway.log"));

    let subset = res?;
    Ok(LocalSubsetGoldenReport {
        target_dir: target_dir.to_path_buf(),
        database_name: "postgres".to_string(),
        subset,
    })
}
