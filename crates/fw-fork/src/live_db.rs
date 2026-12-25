//! Live relational database masking, object-storage Copy-on-Write environment
//! cloning, post-fork connection reset retry helpers, and optional native
//! PostgreSQL (`pg_ctl`) daemon supervision.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::LazyLock;

use fw_protocol::{MaskingReport, StorageBackendKind, StorageBackendPreference};
use regex::{Captures, Regex};
use rusqlite::types::{Value, ValueRef};
use rusqlite::{params_from_iter, Connection, OpenFlags, TransactionBehavior};
use serde::{Deserialize, Serialize};
use tokio_postgres::types::ToSql;

use crate::masker::{
    is_already_masked_email_value, is_already_masked_phone, is_already_masked_pii_tag,
    is_already_masked_ssn, is_already_scrubbed, is_already_scrubbed_token, ShadowMasker,
    SEEDED_ADMIN_EMAIL, SEEDED_MEMBER_EMAIL,
};
use crate::postgres::prepare_postgres_fork;
use crate::storage::{
    clone_directory_cow, compute_delta_bytes_against_parent, write_file_cow_safe,
};
use crate::ForkError;

const SQLITE_EXTENSIONS: &[&str] = &["db", "sqlite", "sqlite3"];

const OBJECT_METADATA_EXTRA_EXTENSIONS: &[&str] = &["meta", "headers"];

const OBJECT_METADATA_TEXT_EXTENSIONS: &[&str] = &[
    "meta",
    "headers",
    "json",
    "jsonl",
    "xml",
    "yaml",
    "yml",
    "toml",
    "env",
    "txt",
    "csv",
    "properties",
];

static RE_OBJECT_SECRET_HEADER_LINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?im)^(\s*(?:x-amz-server-side-encryption-customer-key|x-amz-security-token|x-goog-encryption-key|x-amz-copy-source-server-side-encryption-customer-key|authorization|proxy-authorization|x-api-key|x-auth-token|cookie|set-cookie|x-(?:amz|goog)-meta-[a-z0-9_-]*(?:secret|token|key|password|credential)[a-z0-9_-]*)\s*:\s*)([^\r\n]+)$",
    )
    .expect("valid object metadata header regex")
});

static RE_OBJECT_SECRET_JSON_KV: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)("(?:x-amz-server-side-encryption-customer-key|x-amz-security-token|x-goog-encryption-key|authorization|x-api-key|x-auth-token|x-(?:amz|goog)-meta-[a-z0-9_-]*(?:secret|token|key|password|credential)[a-z0-9_-]*)"\s*:\s*")([^"\r\n]+)(")"#,
    )
    .expect("valid object metadata JSON secret regex")
});

#[derive(Debug, Clone)]
struct TableColumnMeta {
    name: String,
    pk_ordinal: i64,
}

#[derive(Debug)]
struct PendingRowUpdate {
    key_values: Vec<Value>,
    updated_columns: Vec<(String, String)>,
}

/// Summary of an object-storage bucket/object Copy-on-Write environment fork.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjectStorageForkReport {
    pub source_root: String,
    pub target_root: String,
    pub backend_used: StorageBackendKind,
    pub buckets_cloned: usize,
    pub objects_cloned: usize,
    pub metadata_files_scrubbed: usize,
    pub fields_masked: usize,
    pub secrets_scrubbed: usize,
    pub logical_bytes: u64,
    pub physical_delta_bytes: u64,
}

/// Outcome of establishing or recovering a database/service connection across a
/// CoW fork or VM snapshot restore boundary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForkConnectionOutcome<C> {
    pub connection: C,
    pub attempts: u32,
    pub stale_resets_recovered: u64,
}

/// Result of attempting to start an isolated ephemeral PostgreSQL daemon for a
/// prepared `PGDATA` fork.
#[derive(Debug)]
pub enum PostgresDaemonStatus {
    Started(PostgresForkDaemon),
    Unavailable { reason: String },
}

/// RAII supervisor for an isolated `pg_ctl`-managed PostgreSQL fork bound to
/// `127.0.0.1:<port>`. Automatically stops the server with `-m immediate` on `Drop`.
#[derive(Debug)]
pub struct PostgresForkDaemon {
    pg_ctl_bin: PathBuf,
    pgdata: PathBuf,
    fork_id: String,
    port: u16,
    stopped: bool,
}

impl PostgresForkDaemon {
    /// Prepares `pgdata` for isolated loopback operation and starts PostgreSQL
    /// if `pg_ctl` is discoverable via `PG_CTL_BIN` or `PATH`.
    ///
    /// Cleanly returns [`PostgresDaemonStatus::Unavailable`] when PostgreSQL
    /// server tooling is not installed on the host.
    pub fn start(
        pgdata: &Path,
        fork_id: &str,
        port: u16,
    ) -> Result<PostgresDaemonStatus, ForkError> {
        Self::start_with_pg_ctl(discover_pg_ctl(), pgdata, fork_id, port)
    }

    /// Starts an isolated PostgreSQL fork using an explicit `pg_ctl` path (or
    /// reports [`PostgresDaemonStatus::Unavailable`] when `None`).
    pub fn start_with_pg_ctl(
        pg_ctl_bin: Option<PathBuf>,
        pgdata: &Path,
        fork_id: &str,
        port: u16,
    ) -> Result<PostgresDaemonStatus, ForkError> {
        prepare_postgres_fork(pgdata, fork_id, port)?;

        let Some(bin) = pg_ctl_bin else {
            return Ok(PostgresDaemonStatus::Unavailable {
                reason: "pg_ctl binary not found via PG_CTL_BIN or PATH".to_string(),
            });
        };

        let log_path = pgdata.join("postgres.forgeway.log");
        let postmaster_opts = format!("-h 127.0.0.1 -p {port}");
        let output = Command::new(&bin)
            .env("PGHOST", "127.0.0.1")
            .env("PGPORT", port.to_string())
            .arg("-D")
            .arg(pgdata)
            .arg("-l")
            .arg(&log_path)
            .arg("-w")
            .arg("-o")
            .arg(&postmaster_opts)
            .arg("start")
            .output()
            .map_err(|e| ForkError::PostgresConfig {
                path: pgdata.display().to_string(),
                reason: format!("failed to invoke `{}`: {e}", bin.display()),
            })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
            let detail = if !stderr.is_empty() { stderr } else { stdout };
            return Err(ForkError::PostgresConfig {
                path: pgdata.display().to_string(),
                reason: format!(
                    "`pg_ctl start` exited with {:?}: {}",
                    output.status.code(),
                    detail
                ),
            });
        }

        Ok(PostgresDaemonStatus::Started(Self {
            pg_ctl_bin: bin,
            pgdata: pgdata.to_path_buf(),
            fork_id: fork_id.to_string(),
            port,
            stopped: false,
        }))
    }

    /// Returns the isolated `PGDATA` directory path.
    pub fn pgdata(&self) -> &Path {
        &self.pgdata
    }

    /// Returns the `fork_id` associated with this daemon.
    pub fn fork_id(&self) -> &str {
        &self.fork_id
    }

    /// Returns the loopback TCP port (`127.0.0.1:<port>`).
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Returns the loopback bind address (`127.0.0.1`).
    pub fn host(&self) -> &'static str {
        "127.0.0.1"
    }

    /// Formats a `postgres://` loopback connection URI for `db_name`.
    pub fn connection_uri(&self, db_name: &str) -> String {
        format!("postgres://127.0.0.1:{}/{db_name}", self.port)
    }

    /// Explicitly stops the PostgreSQL daemon via `pg_ctl -D <pgdata> stop -m immediate`.
    pub fn stop(&mut self) -> Result<(), ForkError> {
        if self.stopped {
            return Ok(());
        }

        let output = Command::new(&self.pg_ctl_bin)
            .arg("-D")
            .arg(&self.pgdata)
            .args(["stop", "-m", "immediate"])
            .output()
            .map_err(|e| ForkError::PostgresConfig {
                path: self.pgdata.display().to_string(),
                reason: format!("failed to invoke `pg_ctl stop`: {e}"),
            })?;

        self.stopped = true;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(ForkError::PostgresConfig {
                path: self.pgdata.display().to_string(),
                reason: format!(
                    "`pg_ctl stop -m immediate` exited with {:?}: {stderr}",
                    output.status.code()
                ),
            });
        }

        Ok(())
    }
}

impl Drop for PostgresForkDaemon {
    fn drop(&mut self) {
        if !self.stopped {
            let _ = Command::new(&self.pg_ctl_bin)
                .arg("-D")
                .arg(&self.pgdata)
                .args(["stop", "-m", "immediate"])
                .output();
            self.stopped = true;
        }
    }
}

/// Discovers `pg_ctl` via `PG_CTL_BIN` (if set), `PATH`, or standard Linux/Homebrew
/// PostgreSQL installation directories.
pub fn discover_pg_ctl() -> Option<PathBuf> {
    if let Some(explicit) = std::env::var_os("PG_CTL_BIN") {
        if explicit.is_empty() {
            return None;
        }
        let candidate = PathBuf::from(explicit);
        return is_executable_file(&candidate).then_some(candidate);
    }

    let bin_name = if cfg!(windows) {
        "pg_ctl.exe"
    } else {
        "pg_ctl"
    };

    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(bin_name);
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }

    // Standard Homebrew (macOS) and Debian/Ubuntu (`/usr/lib/postgresql/*/bin`) locations.
    let mut candidates: Vec<PathBuf> = Vec::new();
    for root in ["/usr/lib/postgresql", "/opt/homebrew/opt", "/usr/local/opt"] {
        if let Ok(entries) = fs::read_dir(root) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let name_s = name.to_string_lossy();
                if root == "/usr/lib/postgresql" || name_s.starts_with("postgresql") {
                    let cand = entry.path().join("bin").join(bin_name);
                    if is_executable_file(&cand) {
                        candidates.push(cand);
                    }
                }
            }
        }
    }
    candidates.sort();
    candidates.pop()
}

/// Metadata for a detached PostgreSQL daemon started for a live fork.
#[derive(Debug, Clone)]
pub struct DetachedPostgresInfo {
    pub pid: u32,
    pub port: u16,
    pub pgdata: PathBuf,
    pub pg_ctl_bin: PathBuf,
    pub run_as_user: Option<String>,
}

/// Prepares `pgdata` and starts a detached PostgreSQL server on `127.0.0.1:<port>`
/// (inside `netns_name` on Linux when provided), returning its live postmaster PID.
pub fn start_detached_postgres(
    pgdata: &Path,
    fork_id: &str,
    port: u16,
    pg_ctl_override: Option<PathBuf>,
    netns_name: Option<&str>,
) -> Result<DetachedPostgresInfo, ForkError> {
    prepare_postgres_fork(pgdata, fork_id, port)?;

    let pg_ctl_bin = pg_ctl_override
        .or_else(discover_pg_ctl)
        .ok_or_else(|| ForkError::PostgresConfig {
            path: pgdata.display().to_string(),
            reason: "PostgreSQL server binary `pg_ctl` not found (set PG_CTL_BIN, pass --pg-ctl, or install PostgreSQL)".to_string(),
        })?;

    let log_path = pgdata.join("postgres.forgeway.log");
    let postmaster_opts = format!("-h 127.0.0.1 -p {port}");
    let run_as_postgres = crate::postgres::is_linux_postgres_owned(pgdata);
    let run_as_user = if run_as_postgres {
        Some("postgres".to_string())
    } else {
        None
    };

    #[cfg(target_os = "linux")]
    let output = {
        let mut cmd = if let Some(ns) = netns_name {
            let mut c = crate::isolation::privileged_command("ip");
            c.args(["netns", "exec", ns]);
            if run_as_postgres {
                c.args(["sudo", "-n", "-u", "postgres"]);
            } else if !crate::isolation::is_effective_root() {
                if let Ok(user) = std::env::var("USER") {
                    if !user.is_empty() && user != "root" {
                        c.args(["sudo", "-n", "-u", &user]);
                    }
                }
            }
            c.arg(&pg_ctl_bin);
            c
        } else if run_as_postgres {
            let mut c = Command::new("sudo");
            c.args(["-n", "-u", "postgres"]).arg(&pg_ctl_bin);
            c
        } else {
            Command::new(&pg_ctl_bin)
        };
        cmd.arg("-D")
            .arg(pgdata)
            .arg("-l")
            .arg(&log_path)
            .arg("-w")
            .arg("-o")
            .arg(&postmaster_opts)
            .arg("start")
            .output()
            .map_err(|e| ForkError::PostgresConfig {
                path: pgdata.display().to_string(),
                reason: format!("failed to spawn `{}`: {e}", pg_ctl_bin.display()),
            })?
    };

    #[cfg(not(target_os = "linux"))]
    let output = {
        let _ = netns_name;
        Command::new(&pg_ctl_bin)
            .env("PGHOST", "127.0.0.1")
            .env("PGPORT", port.to_string())
            .arg("-D")
            .arg(pgdata)
            .arg("-l")
            .arg(&log_path)
            .arg("-w")
            .arg("-o")
            .arg(&postmaster_opts)
            .arg("start")
            .output()
            .map_err(|e| ForkError::PostgresConfig {
                path: pgdata.display().to_string(),
                reason: format!("failed to spawn `{}`: {e}", pg_ctl_bin.display()),
            })?
    };

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        let pg_log = fs::read_to_string(&log_path)
            .ok()
            .map(|s| {
                s.lines()
                    .rev()
                    .take(12)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect::<Vec<_>>()
                    .join(" | ")
            })
            .unwrap_or_default();
        return Err(ForkError::PostgresConfig {
            path: pgdata.display().to_string(),
            reason: format!(
                "`pg_ctl start` exited with {:?}: {detail}{}",
                output.status.code(),
                if pg_log.is_empty() {
                    String::new()
                } else {
                    format!(" [log: {pg_log}]")
                }
            ),
        });
    }

    let pid = read_postmaster_pid(pgdata, run_as_postgres).unwrap_or(0);
    Ok(DetachedPostgresInfo {
        pid,
        port,
        pgdata: pgdata.to_path_buf(),
        pg_ctl_bin,
        run_as_user,
    })
}

/// Cleanly stops a detached PostgreSQL daemon using `pg_ctl stop -m fast`
/// (falling back to `-m immediate` and direct PID termination).
pub fn stop_detached_postgres(
    pgdata: &Path,
    pg_ctl_bin: Option<&Path>,
    pid: Option<u32>,
    run_as_user: Option<&str>,
) {
    let bin = pg_ctl_bin.map(Path::to_path_buf).or_else(discover_pg_ctl);

    if let Some(pg_ctl) = bin {
        for mode in ["fast", "immediate"] {
            #[cfg(target_os = "linux")]
            let ok = {
                let mut cmd = if let Some(user) = run_as_user {
                    let mut c = Command::new("sudo");
                    c.args(["-n", "-u", user]).arg(&pg_ctl);
                    c
                } else {
                    Command::new(&pg_ctl)
                };
                cmd.arg("-D")
                    .arg(pgdata)
                    .args(["stop", "-m", mode])
                    .output()
                    .is_ok_and(|o| o.status.success())
            };
            #[cfg(not(target_os = "linux"))]
            let ok = {
                let _ = run_as_user;
                Command::new(&pg_ctl)
                    .arg("-D")
                    .arg(pgdata)
                    .args(["stop", "-m", mode])
                    .output()
                    .is_ok_and(|o| o.status.success())
            };
            if ok {
                break;
            }
        }
    }

    if let Some(p) = pid {
        if crate::compute::is_pid_alive(p) {
            crate::compute::stop_pid_gracefully(p);
        }
    }
}

fn read_postmaster_pid(pgdata: &Path, as_postgres: bool) -> Option<u32> {
    let pid_file = pgdata.join("postmaster.pid");
    if let Ok(raw) = fs::read_to_string(&pid_file) {
        if let Some(first) = raw.lines().next() {
            if let Ok(pid) = first.trim().parse::<u32>() {
                return Some(pid);
            }
        }
    }
    #[cfg(target_os = "linux")]
    if as_postgres {
        if let Ok(out) = Command::new("sudo")
            .args(["-n", "-u", "postgres", "head", "-n", "1"])
            .arg(&pid_file)
            .output()
        {
            if out.status.success() {
                if let Ok(pid) = String::from_utf8_lossy(&out.stdout).trim().parse::<u32>() {
                    return Some(pid);
                }
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = as_postgres;
    None
}

/// Copy-on-Write directory tree cloner wrapping [`clone_directory_cow`].
pub fn clone_tree(
    source: &Path,
    target: &Path,
    preference: StorageBackendPreference,
) -> Result<(StorageBackendKind, u64, u64), ForkError> {
    clone_directory_cow(source, target, preference)
}

/// Deterministically masks PII and secrets across all user tables in a cloned
/// SQLite database file (`db_path`) inside a single atomic transaction while
/// preserving primary/foreign key join consistency.
///
/// Rejects symlinked database files (and symlinked `-wal`/`-shm`/`-journal`
/// sidecars), preserves CoW/hardlink sharing when zero rows require masking,
/// and breaks Unix hardlinks prior to writing when `nlink > 1` so a hardlinked
/// Golden Parent `.db` can never be mutated.
pub fn mask_sqlite_file(db_path: &Path, masker: &ShadowMasker) -> Result<MaskingReport, ForkError> {
    reject_if_symlink_or_missing_file(db_path)?;
    for suffix in ["-wal", "-shm", "-journal"] {
        let sidecar = append_os_suffix(db_path, suffix);
        if let Ok(sidecar_meta) = fs::symlink_metadata(&sidecar) {
            if sidecar_meta.file_type().is_symlink() {
                return Err(ForkError::SymlinkRejected {
                    path: sidecar.display().to_string(),
                    reason: "refusing to open SQLite database with symlinked journal/WAL sidecar"
                        .to_string(),
                });
            }
        }
    }

    let file_len = fs::metadata(db_path)
        .map_err(|e| ForkError::io_at(db_path, e))?
        .len();
    if file_len == 0 {
        return Ok(MaskingReport {
            files_scanned: 1,
            fields_masked: 0,
            secrets_scrubbed: 0,
            seeded_accounts: vec![
                SEEDED_ADMIN_EMAIL.to_string(),
                SEEDED_MEMBER_EMAIL.to_string(),
            ],
        });
    }

    // Phase 1: Inspect tables and compute deterministic masked row updates read-only
    // so clean databases incur zero writes and keep 100% CoW/inode sharing.
    let mut table_plans: Vec<(String, Vec<String>, Vec<PendingRowUpdate>)> = Vec::new();
    let mut total_fields_masked = 0usize;
    let mut total_secrets_scrubbed = 0usize;

    {
        let ro_conn = Connection::open_with_flags(
            db_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        let tables = list_user_tables(&ro_conn)?;

        for table in tables {
            let cols = inspect_table_columns(&ro_conn, &table)?;
            // SQLite uses dynamic (manifest) typing: any column regardless of declared
            // type affinity (INTEGER, BLOB, NUMERIC, ANY, etc.) may store `ValueRef::Text`.
            // Inspect every column and check each cell's actual runtime storage class.
            let all_cols: Vec<String> = cols.iter().map(|c| c.name.clone()).collect();
            if all_cols.is_empty() {
                continue;
            }

            let Some(key_cols) = resolve_row_locator_columns(&ro_conn, &table, &cols) else {
                continue;
            };

            let select_cols_sql = key_cols
                .iter()
                .chain(all_cols.iter())
                .map(|c| quote_sqlite_ident(c))
                .collect::<Vec<_>>()
                .join(", ");
            let select_sql = format!(
                "SELECT {select_cols_sql} FROM {}",
                quote_sqlite_ident(&table)
            );

            let mut stmt = ro_conn.prepare(&select_sql)?;
            let mut rows = stmt.query([])?;
            let mut row_updates = Vec::new();

            while let Some(row) = rows.next()? {
                let mut key_values = Vec::with_capacity(key_cols.len());
                for idx in 0..key_cols.len() {
                    key_values.push(value_ref_to_owned(row.get_ref(idx)?));
                }

                let mut updated_columns = Vec::new();
                for (offset, col_name) in all_cols.iter().enumerate() {
                    let val_ref = row.get_ref(key_cols.len() + offset)?;
                    if let ValueRef::Text(raw_bytes) = val_ref {
                        let Ok(raw_str) = std::str::from_utf8(raw_bytes) else {
                            continue;
                        };
                        let (mut masked, fields, mut secrets) = masker.mask_str(raw_str);
                        if masked == raw_str
                            && is_sensitive_sqlite_column_name(col_name)
                            && !raw_str.trim().is_empty()
                            && !is_already_scrubbed(raw_str.trim())
                        {
                            masked = masker.scrub_token(raw_str);
                            secrets += 1;
                        }
                        total_fields_masked += fields;
                        total_secrets_scrubbed += secrets;
                        if masked != raw_str {
                            updated_columns.push((col_name.clone(), masked));
                        }
                    }
                }

                if !updated_columns.is_empty() {
                    row_updates.push(PendingRowUpdate {
                        key_values,
                        updated_columns,
                    });
                }
            }

            if !row_updates.is_empty() {
                table_plans.push((table, key_cols, row_updates));
            }
        }
    }

    // Phase 2: Only open read-write and mutate inside a single IMMEDIATE transaction
    // when at least one row has PII or secrets to mask.
    if !table_plans.is_empty() {
        ensure_hardlink_isolated_before_sqlite_write(db_path)?;

        let mut rw_conn = Connection::open_with_flags(
            db_path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        // Keep FK enforcement deferred/off while deterministically updating both
        // parent PK and child FK columns to identical HMAC tokens in one transaction.
        rw_conn.execute_batch("PRAGMA foreign_keys = OFF;")?;

        let tx = rw_conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for (table, key_cols, updates) in &table_plans {
            for row_upd in updates {
                let set_clause = row_upd
                    .updated_columns
                    .iter()
                    .enumerate()
                    .map(|(i, (col, _))| format!("{} = ?{}", quote_sqlite_ident(col), i + 1))
                    .collect::<Vec<_>>()
                    .join(", ");

                let set_len = row_upd.updated_columns.len();
                let where_clause = key_cols
                    .iter()
                    .enumerate()
                    .map(|(i, key_col)| {
                        format!("{} IS ?{}", quote_sqlite_ident(key_col), set_len + i + 1)
                    })
                    .collect::<Vec<_>>()
                    .join(" AND ");

                let update_sql = format!(
                    "UPDATE {} SET {set_clause} WHERE {where_clause}",
                    quote_sqlite_ident(table)
                );

                let mut params: Vec<Value> = Vec::with_capacity(set_len + row_upd.key_values.len());
                for (_, masked_val) in &row_upd.updated_columns {
                    params.push(Value::Text(masked_val.clone()));
                }
                params.extend(row_upd.key_values.iter().cloned());

                tx.execute(&update_sql, params_from_iter(params))?;
            }
        }
        tx.commit()?;

        // If the cloned DB used WAL mode, checkpoint and truncate WAL so all
        // masked pages reside cleanly in the main DB file with zero unmasked WAL frames.
        let journal_mode: String = rw_conn
            .query_row("PRAGMA journal_mode;", [], |r| r.get(0))
            .unwrap_or_default();
        if journal_mode.eq_ignore_ascii_case("wal") {
            let _ = rw_conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
        }

        // Rebuild the database file via VACUUM to wipe unmasked PII remnants from
        // SQLite freelist and overflow pages, then re-enable and verify foreign keys.
        rw_conn.execute_batch("VACUUM;")?;
        if journal_mode.eq_ignore_ascii_case("wal") {
            let _ = rw_conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
        }
        rw_conn.execute_batch("PRAGMA foreign_keys = ON;")?;
        let fk_violations = {
            let mut stmt = rw_conn.prepare("PRAGMA foreign_key_check;")?;
            let mut rows = stmt.query([])?;
            let mut count = 0usize;
            while rows.next()?.is_some() {
                count += 1;
            }
            count
        };
        if fk_violations > 0 {
            return Err(ForkError::InvalidTargetDir(
                db_path.display().to_string(),
                format!(
                    "SQLite masking verification failed: PRAGMA foreign_key_check reported {fk_violations} violation(s)"
                ),
            ));
        }
    }

    Ok(MaskingReport {
        files_scanned: 1,
        fields_masked: total_fields_masked,
        secrets_scrubbed: total_secrets_scrubbed,
        seeded_accounts: vec![
            SEEDED_ADMIN_EMAIL.to_string(),
            SEEDED_MEMBER_EMAIL.to_string(),
        ],
    })
}

/// Walks `fork_root` (skipping `.forgeway`), masks every `.db`, `.sqlite`, and
/// `.sqlite3` database via [`mask_sqlite_file`], and scrubs `.meta`/`.headers`
/// object-storage sidecars so `ForkManager::create_fork` covers both relational
/// SQLite databases and S3/GCS metadata sidecars.
pub fn mask_sqlite_databases_in_fork(
    fork_root: &Path,
    masker: &ShadowMasker,
) -> Result<MaskingReport, ForkError> {
    let root_meta = fs::symlink_metadata(fork_root)
        .map_err(|_| ForkError::InvalidSourceDir(fork_root.display().to_string()))?;
    if root_meta.file_type().is_symlink() {
        return Err(ForkError::SymlinkRejected {
            path: fork_root.display().to_string(),
            reason: "refusing to mask symlinked fork root".to_string(),
        });
    }
    if !root_meta.is_dir() {
        return Err(ForkError::InvalidSourceDir(fork_root.display().to_string()));
    }

    let mut report = MaskingReport {
        files_scanned: 0,
        fields_masked: 0,
        secrets_scrubbed: 0,
        seeded_accounts: vec![
            SEEDED_ADMIN_EMAIL.to_string(),
            SEEDED_MEMBER_EMAIL.to_string(),
        ],
    };
    walk_and_mask_live_data(fork_root, masker, &mut report)?;
    Ok(report)
}

/// Clones an object-storage directory (`source_dir` -> `target_dir`) using
/// Copy-on-Write sharing via [`clone_tree`] and optionally scrubs secret
/// metadata headers and PII in object metadata sidecars while preserving CoW
/// sharing on untouched binary object blobs.
pub fn fork_object_storage_dir(
    source_dir: &Path,
    target_dir: &Path,
    backend: StorageBackendPreference,
    masker: Option<&ShadowMasker>,
) -> Result<ObjectStorageForkReport, ForkError> {
    let src_meta = fs::symlink_metadata(source_dir)
        .map_err(|_| ForkError::InvalidSourceDir(source_dir.display().to_string()))?;
    if src_meta.file_type().is_symlink() {
        return Err(ForkError::SymlinkRejected {
            path: source_dir.display().to_string(),
            reason: "refusing to clone symlinked object-storage source directory".to_string(),
        });
    }
    if !src_meta.is_dir() {
        return Err(ForkError::InvalidSourceDir(
            source_dir.display().to_string(),
        ));
    }

    let (backend_used, _, _) = clone_tree(source_dir, target_dir, backend)?;

    let mut buckets_cloned = 0usize;
    let mut top_has_direct_files = false;
    for entry in fs::read_dir(target_dir).map_err(|e| ForkError::io_at(target_dir, e))? {
        let entry = entry.map_err(|e| ForkError::io_at(target_dir, e))?;
        let meta =
            fs::symlink_metadata(entry.path()).map_err(|e| ForkError::io_at(entry.path(), e))?;
        if meta.file_type().is_dir() {
            buckets_cloned += 1;
        } else if meta.file_type().is_file() {
            top_has_direct_files = true;
        }
    }
    if buckets_cloned == 0 && top_has_direct_files {
        buckets_cloned = 1;
    }

    let mut objects_cloned = 0usize;
    let mut metadata_files_scrubbed = 0usize;
    let mut fields_masked = 0usize;
    let mut secrets_scrubbed = 0usize;

    walk_object_storage_tree(
        target_dir,
        masker,
        &mut objects_cloned,
        &mut metadata_files_scrubbed,
        &mut fields_masked,
        &mut secrets_scrubbed,
    )?;

    let (logical_bytes, computed_delta) =
        compute_delta_bytes_against_parent(source_dir, target_dir)?;
    let physical_delta_bytes = if backend == StorageBackendPreference::Copy {
        logical_bytes
    } else {
        computed_delta
    };

    Ok(ObjectStorageForkReport {
        source_root: source_dir.display().to_string(),
        target_root: target_dir.display().to_string(),
        backend_used,
        buckets_cloned,
        objects_cloned,
        metadata_files_scrubbed,
        fields_masked,
        secrets_scrubbed,
        logical_bytes,
        physical_delta_bytes,
    })
}

/// Returns `true` if `err_msg` indicates a stale/reset TCP or database session
/// typical across a CoW fork or VM snapshot restore boundary (`ECONNRESET`,
/// `broken pipe`, `unexpected EOF`, `server closed the connection`, etc.).
pub fn is_stale_post_fork_connection_error(err_msg: &str) -> bool {
    let lower = err_msg.to_ascii_lowercase();
    const RESET_SIGNATURES: &[&str] = &[
        "connection reset",
        "econnreset",
        "broken pipe",
        "epipe",
        "connection aborted",
        "econnaborted",
        "unexpected eof",
        "early eof",
        "eof while",
        "eof on",
        "server closed the connection",
        "connection closed",
        "closed connection",
        "terminating connection",
        "admin shutdown",
        "socket closed",
        "not connected",
        "stale connection",
    ];
    RESET_SIGNATURES.iter().any(|sig| lower.contains(sig))
}

/// Synchronous post-fork connection wrapper executing 1 immediate reconnect
/// retry when a held/initial connection fails with a post-fork connection reset,
/// tracking `stale_resets_recovered`.
pub fn connect_with_fork_retry<C, E, F>(mut connect_fn: F) -> Result<ForkConnectionOutcome<C>, E>
where
    E: std::fmt::Display,
    F: FnMut() -> Result<C, E>,
{
    match connect_fn() {
        Ok(connection) => Ok(ForkConnectionOutcome {
            connection,
            attempts: 1,
            stale_resets_recovered: 0,
        }),
        Err(first_err) => {
            if !is_stale_post_fork_connection_error(&first_err.to_string()) {
                return Err(first_err);
            }
            let connection = connect_fn()?;
            Ok(ForkConnectionOutcome {
                connection,
                attempts: 2,
                stale_resets_recovered: 1,
            })
        }
    }
}

/// Asynchronous post-fork connection wrapper executing 1 immediate reconnect
/// retry when a held/initial connection fails with a post-fork connection reset,
/// tracking `stale_resets_recovered`.
pub async fn connect_with_fork_retry_async<C, E, F, Fut>(
    mut connect_fn: F,
) -> Result<ForkConnectionOutcome<C>, E>
where
    E: std::fmt::Display,
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<C, E>>,
{
    match connect_fn().await {
        Ok(connection) => Ok(ForkConnectionOutcome {
            connection,
            attempts: 1,
            stale_resets_recovered: 0,
        }),
        Err(first_err) => {
            if !is_stale_post_fork_connection_error(&first_err.to_string()) {
                return Err(first_err);
            }
            let connection = connect_fn().await?;
            Ok(ForkConnectionOutcome {
                connection,
                attempts: 2,
                stale_resets_recovered: 1,
            })
        }
    }
}

fn walk_and_mask_live_data(
    dir: &Path,
    masker: &ShadowMasker,
    report: &mut MaskingReport,
) -> Result<(), ForkError> {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .map_err(|e| ForkError::io_at(dir, e))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| ForkError::io_at(dir, e))?;
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        if entry.file_name() == ".forgeway" {
            continue;
        }
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).map_err(|e| ForkError::io_at(&path, e))?;
        let ft = meta.file_type();

        if ft.is_symlink() {
            if is_sqlite_path(&path) || is_extra_object_metadata_path(&path) {
                return Err(ForkError::SymlinkRejected {
                    path: path.display().to_string(),
                    reason: "refusing to mask symlinked database or metadata file".to_string(),
                });
            }
            continue;
        }

        if ft.is_dir() {
            walk_and_mask_live_data(&path, masker, report)?;
        } else if ft.is_file() {
            if is_sqlite_path(&path) {
                let sub = mask_sqlite_file(&path, masker)?;
                report.files_scanned += sub.files_scanned;
                report.fields_masked += sub.fields_masked;
                report.secrets_scrubbed += sub.secrets_scrubbed;
            } else if is_extra_object_metadata_path(&path) {
                let (scanned, fields, secrets, _) = scrub_metadata_file(&path, masker, true)?;
                report.files_scanned += scanned;
                report.fields_masked += fields;
                report.secrets_scrubbed += secrets;
            } else if is_json_metadata_sidecar_path(&path) {
                // ShadowMasker::mask_directory_in_place already scanned standard `.json` files
                // for PII/KV secrets; run a lightweight S3/GCS custom encryption/meta header pass
                // without double-counting `files_scanned`.
                let (_, fields, secrets, _) = scrub_metadata_file(&path, masker, true)?;
                report.fields_masked += fields;
                report.secrets_scrubbed += secrets;
            }
        }
    }

    Ok(())
}

fn walk_object_storage_tree(
    dir: &Path,
    masker: Option<&ShadowMasker>,
    objects_cloned: &mut usize,
    metadata_files_scrubbed: &mut usize,
    fields_masked: &mut usize,
    secrets_scrubbed: &mut usize,
) -> Result<(), ForkError> {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .map_err(|e| ForkError::io_at(dir, e))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| ForkError::io_at(dir, e))?;
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        if entry.file_name() == ".forgeway" {
            continue;
        }
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).map_err(|e| ForkError::io_at(&path, e))?;
        let ft = meta.file_type();

        if ft.is_symlink() {
            if masker.is_some() {
                return Err(ForkError::SymlinkRejected {
                    path: path.display().to_string(),
                    reason: "refusing to scrub symlinked entry in object-storage fork".to_string(),
                });
            }
            continue;
        }

        if ft.is_dir() {
            walk_object_storage_tree(
                &path,
                masker,
                objects_cloned,
                metadata_files_scrubbed,
                fields_masked,
                secrets_scrubbed,
            )?;
        } else if ft.is_file() {
            if is_extra_object_metadata_path(&path) || is_json_metadata_sidecar_path(&path) {
                if let Some(m) = masker {
                    let (_, f, s, dirty) = scrub_metadata_file(&path, m, true)?;
                    *fields_masked += f;
                    *secrets_scrubbed += s;
                    if dirty {
                        *metadata_files_scrubbed += 1;
                    }
                }
            } else {
                *objects_cloned += 1;
                if let Some(m) = masker {
                    if is_object_metadata_text_candidate(&path) {
                        let (_, f, s, dirty) = scrub_metadata_file(&path, m, true)?;
                        *fields_masked += f;
                        *secrets_scrubbed += s;
                        if dirty {
                            *metadata_files_scrubbed += 1;
                        }
                    }
                }
            }
        }
    }

    Ok(())
}

fn scrub_metadata_file(
    path: &Path,
    masker: &ShadowMasker,
    include_header_rules: bool,
) -> Result<(usize, usize, usize, bool), ForkError> {
    let raw_bytes = fs::read(path).map_err(|e| ForkError::io_at(path, e))?;
    if raw_bytes.contains(&0) {
        return Ok((0, 0, 0, false));
    }
    let Ok(raw_str) = std::str::from_utf8(&raw_bytes) else {
        return Ok((0, 0, 0, false));
    };

    let mut header_secrets = 0usize;
    let stage1 = if include_header_rules {
        scrub_object_metadata_headers(raw_str, masker, &mut header_secrets)
    } else {
        raw_str.to_string()
    };

    let (masked, fields, mask_secrets) = masker.mask_str(&stage1);
    let dirty = masked != raw_str;
    if dirty {
        write_file_cow_safe(path, masked.as_bytes())?;
    }

    Ok((1, fields, header_secrets + mask_secrets, dirty))
}

fn scrub_object_metadata_headers(
    raw: &str,
    masker: &ShadowMasker,
    secrets_scrubbed: &mut usize,
) -> String {
    let pass1 = RE_OBJECT_SECRET_HEADER_LINE
        .replace_all(raw, |caps: &Captures<'_>| {
            let prefix = &caps[1];
            let val = caps[2].trim();
            if val.is_empty() || val.starts_with("SCRUBBED_") {
                return caps[0].to_string();
            }
            *secrets_scrubbed += 1;
            let (token_masked, _, _) = masker.mask_str(&format!("api_key={val}"));
            let replacement = token_masked
                .strip_prefix("api_key=")
                .unwrap_or(&token_masked);
            format!("{prefix}{replacement}")
        })
        .into_owned();

    RE_OBJECT_SECRET_JSON_KV
        .replace_all(&pass1, |caps: &Captures<'_>| {
            let prefix = &caps[1];
            let val = caps[2].trim();
            let suffix = &caps[3];
            if val.is_empty() || val.starts_with("SCRUBBED_") {
                return caps[0].to_string();
            }
            *secrets_scrubbed += 1;
            let (token_masked, _, _) = masker.mask_str(&format!("api_key={val}"));
            let replacement = token_masked
                .strip_prefix("api_key=")
                .unwrap_or(&token_masked);
            format!("{prefix}{replacement}{suffix}")
        })
        .into_owned()
}

fn reject_if_symlink_or_missing_file(path: &Path) -> Result<(), ForkError> {
    let meta = fs::symlink_metadata(path).map_err(|e| ForkError::io_at(path, e))?;
    if meta.file_type().is_symlink() {
        return Err(ForkError::SymlinkRejected {
            path: path.display().to_string(),
            reason: "SQLite database path must be a regular file, not a symlink".to_string(),
        });
    }
    if !meta.file_type().is_file() {
        return Err(ForkError::InvalidTargetDir(
            path.display().to_string(),
            "SQLite database path is not a regular file".to_string(),
        ));
    }
    Ok(())
}

fn ensure_hardlink_isolated_before_sqlite_write(db_path: &Path) -> Result<(), ForkError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;

        let meta = fs::symlink_metadata(db_path).map_err(|e| ForkError::io_at(db_path, e))?;
        if meta.nlink() > 1 {
            let bytes = fs::read(db_path).map_err(|e| ForkError::io_at(db_path, e))?;
            write_file_cow_safe(db_path, &bytes)?;
        }
        for suffix in ["-wal", "-shm", "-journal"] {
            let sidecar = append_os_suffix(db_path, suffix);
            if let Ok(sc_meta) = fs::symlink_metadata(&sidecar) {
                if sc_meta.file_type().is_file() && sc_meta.nlink() > 1 {
                    let bytes = fs::read(&sidecar).map_err(|e| ForkError::io_at(&sidecar, e))?;
                    write_file_cow_safe(&sidecar, &bytes)?;
                }
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = db_path;
    }
    Ok(())
}

fn list_user_tables(conn: &Connection) -> Result<Vec<String>, rusqlite::Error> {
    let mut stmt = conn.prepare(
        "SELECT name FROM sqlite_master \
         WHERE type = 'table' AND name NOT LIKE 'sqlite_%' \
         ORDER BY name",
    )?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
    rows.collect()
}

fn inspect_table_columns(
    conn: &Connection,
    table: &str,
) -> Result<Vec<TableColumnMeta>, rusqlite::Error> {
    let pragma_sql = format!("PRAGMA table_info({})", quote_sqlite_ident(table));
    let mut stmt = conn.prepare(&pragma_sql)?;
    let rows = stmt.query_map([], |row| {
        Ok(TableColumnMeta {
            name: row.get::<_, String>(1)?,
            pk_ordinal: row.get::<_, i64>(5)?,
        })
    })?;
    rows.collect()
}

fn resolve_row_locator_columns(
    conn: &Connection,
    table: &str,
    cols: &[TableColumnMeta],
) -> Option<Vec<String>> {
    let existing_lower: HashSet<String> =
        cols.iter().map(|c| c.name.to_ascii_lowercase()).collect();

    for alias in ["_rowid_", "rowid", "oid"] {
        if !existing_lower.contains(alias) {
            let probe = format!(
                "SELECT {} FROM {} LIMIT 0",
                quote_sqlite_ident(alias),
                quote_sqlite_ident(table)
            );
            if conn.prepare(&probe).is_ok() {
                return Some(vec![alias.to_string()]);
            }
        }
    }

    let mut pk_cols: Vec<&TableColumnMeta> = cols.iter().filter(|c| c.pk_ordinal > 0).collect();
    if !pk_cols.is_empty() {
        pk_cols.sort_by_key(|c| c.pk_ordinal);
        return Some(pk_cols.into_iter().map(|c| c.name.clone()).collect());
    }

    None
}

fn quote_sqlite_ident(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

fn value_ref_to_owned(val: ValueRef<'_>) -> Value {
    match val {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => Value::Integer(i),
        ValueRef::Real(f) => Value::Real(f),
        ValueRef::Text(bytes) => Value::Text(String::from_utf8_lossy(bytes).into_owned()),
        ValueRef::Blob(bytes) => Value::Blob(bytes.to_vec()),
    }
}

fn is_sensitive_sqlite_column_name(col_name: &str) -> bool {
    let lower = col_name.trim().to_ascii_lowercase();
    lower == "password"
        || lower == "passwd"
        || lower.ends_with("_password")
        || lower.ends_with("_secret")
        || lower == "secret"
        || lower == "api_key"
        || lower == "apikey"
        || lower.ends_with("_api_key")
        || lower == "access_token"
        || lower == "refresh_token"
        || lower == "auth_token"
        || lower == "private_key"
        || lower == "webhook_secret"
}

fn append_os_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

fn is_sqlite_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            SQLITE_EXTENSIONS
                .iter()
                .any(|cand| ext.eq_ignore_ascii_case(cand))
        })
}

fn is_extra_object_metadata_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            OBJECT_METADATA_EXTRA_EXTENSIONS
                .iter()
                .any(|cand| ext.eq_ignore_ascii_case(cand))
        })
}

fn is_json_metadata_sidecar_path(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".meta.json") || lower.ends_with(".headers.json") || lower == "metadata.json"
}

fn is_object_metadata_text_candidate(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            OBJECT_METADATA_TEXT_EXTENSIONS
                .iter()
                .any(|cand| ext.eq_ignore_ascii_case(cand))
        })
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

// ---------------------------------------------------------------------------
// Live Neon Database Branching API v2 Client & Post-Fork Postgres Probe
// ---------------------------------------------------------------------------

const DEFAULT_NEON_API_ORIGIN: &str = "https://console.neon.tech";
const DEFAULT_NEON_HTTP_TIMEOUT_SECS: u64 = 30;
const MAX_NEON_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

/// Metadata returned when creating an ephemeral Copy-on-Write Neon PostgreSQL branch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NeonBranchHandle {
    pub branch_id: String,
    pub host: String,
    pub connection_uri: String,
    pub duration_ms: u64,
}

/// HTTPS/HTTP client for Neon's Pageserver/Control-Plane Branching API v2
/// (`POST /api/v2/projects/{project_id}/branches` and
/// `DELETE /api/v2/projects/{project_id}/branches/{branch_id}`).
#[derive(Clone)]
pub struct NeonBranchClient {
    api_origin: String,
    api_key: String,
    extra_root_certs_pem: Vec<Vec<u8>>,
    http_client: reqwest::Client,
}

impl std::fmt::Debug for NeonBranchClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NeonBranchClient")
            .field("api_origin", &self.api_origin)
            .field("api_key", &"[REDACTED]")
            .field("extra_root_certs", &self.extra_root_certs_pem.len())
            .finish()
    }
}

impl NeonBranchClient {
    /// Creates a [`NeonBranchClient`] targeting `api_origin` (e.g. `https://console.neon.tech`
    /// or a self-hosted Neon control plane) authenticated with `api_key`.
    pub fn new(
        api_origin: impl Into<String>,
        api_key: impl Into<String>,
    ) -> Result<Self, ForkError> {
        let raw_origin = api_origin.into();
        let trimmed_origin = raw_origin.trim().trim_end_matches('/').to_string();
        if trimmed_origin.is_empty()
            || (!trimmed_origin.starts_with("https://") && !trimmed_origin.starts_with("http://"))
        {
            return Err(ForkError::NeonApi {
                status: 0,
                message: format!(
                    "Neon api_origin `{raw_origin}` must start with `https://` or `http://`"
                ),
            });
        }

        let api_key = api_key.into().trim().to_string();
        if api_key.is_empty() {
            return Err(ForkError::NeonApi {
                status: 0,
                message: "Neon api_key must not be empty".to_string(),
            });
        }

        let http_client = build_neon_reqwest_client(&[])?;
        Ok(Self {
            api_origin: trimmed_origin,
            api_key,
            extra_root_certs_pem: Vec::new(),
            http_client,
        })
    }

    /// Creates a [`NeonBranchClient`] pointing at `https://console.neon.tech`.
    pub fn default_cloud(api_key: impl Into<String>) -> Result<Self, ForkError> {
        Self::new(DEFAULT_NEON_API_ORIGIN, api_key)
    }

    /// Trusts an additional PEM-encoded root CA certificate (`rustls`) for self-hosted
    /// or enterprise TLS-intercepted Neon API endpoints.
    pub fn with_root_certificate_pem(mut self, cert_pem: &[u8]) -> Result<Self, ForkError> {
        self.extra_root_certs_pem.push(cert_pem.to_vec());
        self.http_client = build_neon_reqwest_client(&self.extra_root_certs_pem)?;
        Ok(self)
    }

    /// Returns the configured Neon API base origin.
    pub fn api_origin(&self) -> &str {
        &self.api_origin
    }

    /// Creates an instant Copy-on-Write PostgreSQL branch (`read_write` compute endpoint)
    /// under `project_id` (optionally forked from `parent_id`).
    pub async fn create_branch(
        &self,
        project_id: &str,
        parent_id: Option<&str>,
    ) -> Result<NeonBranchHandle, ForkError> {
        validate_safe_neon_segment(project_id, "project_id")?;
        if let Some(pid) = parent_id {
            validate_safe_neon_segment(pid, "parent_id")?;
        }

        let url = format!("{}/api/v2/projects/{project_id}/branches", self.api_origin);
        let mut body_obj = serde_json::Map::new();
        let mut branch_spec = serde_json::Map::new();
        if let Some(pid) = parent_id {
            body_obj.insert(
                "parent_id".to_string(),
                serde_json::Value::String(pid.to_string()),
            );
            branch_spec.insert(
                "parent_id".to_string(),
                serde_json::Value::String(pid.to_string()),
            );
        }
        body_obj.insert("branch".to_string(), serde_json::Value::Object(branch_spec));
        body_obj.insert(
            "endpoints".to_string(),
            serde_json::json!([{ "type": "read_write" }]),
        );

        let started = std::time::Instant::now();
        let resp = self
            .http_client
            .post(&url)
            .bearer_auth(&self.api_key)
            .header(reqwest::header::ACCEPT, "application/json")
            .json(&serde_json::Value::Object(body_obj))
            .send()
            .await
            .map_err(|e| ForkError::NeonApi {
                status: 0,
                message: format!("POST `{url}` transport error: {e}"),
            })?;

        let status = resp.status();
        let raw_bytes = read_bounded_reqwest_bytes(resp, MAX_NEON_RESPONSE_BYTES).await?;
        let duration_ms = started.elapsed().as_millis() as u64;

        if !status.is_success() {
            return Err(ForkError::NeonApi {
                status: status.as_u16(),
                message: String::from_utf8_lossy(&raw_bytes).into_owned(),
            });
        }

        let parsed: serde_json::Value = serde_json::from_slice(&raw_bytes)?;
        let branch_id = parsed
            .pointer("/branch/id")
            .or_else(|| parsed.get("branch_id"))
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| ForkError::NeonApi {
                status: status.as_u16(),
                message: "Neon create_branch response missing `branch.id`".to_string(),
            })?
            .to_string();

        let host = parsed
            .pointer("/endpoints/0/host")
            .or_else(|| parsed.get("host"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("localhost")
            .to_string();

        let connection_uri = parsed
            .pointer("/connection_uris/0/connection_uri")
            .or_else(|| parsed.get("connection_uri"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format!("postgresql://{host}/neondb"));

        Ok(NeonBranchHandle {
            branch_id,
            host,
            connection_uri,
            duration_ms,
        })
    }

    /// Deletes an ephemeral Neon PostgreSQL branch via
    /// `DELETE {api_origin}/api/v2/projects/{project_id}/branches/{branch_id}`.
    pub async fn delete_branch(&self, project_id: &str, branch_id: &str) -> Result<(), ForkError> {
        validate_safe_neon_segment(project_id, "project_id")?;
        validate_safe_neon_segment(branch_id, "branch_id")?;

        let url = format!(
            "{}/api/v2/projects/{project_id}/branches/{branch_id}",
            self.api_origin
        );
        let resp = self
            .http_client
            .delete(&url)
            .bearer_auth(&self.api_key)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await
            .map_err(|e| ForkError::NeonApi {
                status: 0,
                message: format!("DELETE `{url}` transport error: {e}"),
            })?;

        let status = resp.status();
        let raw_bytes = read_bounded_reqwest_bytes(resp, MAX_NEON_RESPONSE_BYTES).await?;
        if !status.is_success() && status.as_u16() != 404 {
            return Err(ForkError::NeonApi {
                status: status.as_u16(),
                message: String::from_utf8_lossy(&raw_bytes).into_owned(),
            });
        }
        Ok(())
    }
}

/// Connects to `postgres_url` via `tokio_postgres::connect` (`NoTls`), executes `SELECT 1`
/// to confirm query readiness, and automatically retries once if the first connection
/// encounters a post-fork / post-restore TCP reset (`measurements/real-app stage B`).
pub async fn probe_postgres_ready_with_retry(
    postgres_url: &str,
) -> Result<ForkConnectionOutcome<()>, ForkError> {
    let trimmed = postgres_url.trim();
    if trimmed.is_empty() {
        return Err(ForkError::PostgresConnect {
            reason: "postgres_url must not be empty".to_string(),
        });
    }

    connect_with_fork_retry_async(|| async {
        let (client, connection) = tokio_postgres::connect(trimmed, tokio_postgres::NoTls)
            .await
            .map_err(|e| ForkError::PostgresConnect {
                reason: e.to_string(),
            })?;

        let conn_task = tokio::spawn(async move {
            let _ = connection.await;
        });

        let query_res =
            client
                .simple_query("SELECT 1")
                .await
                .map_err(|e| ForkError::PostgresConnect {
                    reason: e.to_string(),
                });
        drop(client);
        let _ = conn_task.await;
        query_res?;
        Ok(())
    })
    .await
}

fn build_neon_reqwest_client(extra_pems: &[Vec<u8>]) -> Result<reqwest::Client, ForkError> {
    let mut builder = reqwest::Client::builder()
        .use_rustls_tls()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(
            DEFAULT_NEON_HTTP_TIMEOUT_SECS,
        ));

    for pem in extra_pems {
        let certs = reqwest::Certificate::from_pem_bundle(pem).map_err(|e| ForkError::NeonApi {
            status: 0,
            message: format!("invalid root certificate PEM: {e}"),
        })?;
        for cert in certs {
            builder = builder.add_root_certificate(cert);
        }
    }

    builder.build().map_err(|e| ForkError::NeonApi {
        status: 0,
        message: format!("failed to build Neon reqwest rustls client: {e}"),
    })
}

async fn read_bounded_reqwest_bytes(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, ForkError> {
    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| ForkError::NeonApi {
        status: resp.status().as_u16(),
        message: format!("error reading Neon HTTP body: {e}"),
    })? {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(ForkError::NeonApi {
                status: resp.status().as_u16(),
                message: format!("Neon HTTP response body exceeded {max_bytes} byte limit"),
            });
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

fn validate_safe_neon_segment(value: &str, field: &str) -> Result<(), ForkError> {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || trimmed != value
        || trimmed.contains('/')
        || trimmed.contains("..")
        || trimmed.contains('\0')
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(ForkError::NeonApi {
            status: 0,
            message: format!("invalid `{field}` identifier `{value}`"),
        });
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Live PostgreSQL PK/FK-Preserving PII & Secret Masking
// ---------------------------------------------------------------------------

/// Sensitivity classification derived from PostgreSQL column or JSON key names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SensitiveColumnKind {
    None,
    Email,
    Phone,
    Ssn,
    PersonName,
    Address,
    Secret,
}

/// Foreign key constraint metadata inspected from `pg_catalog.pg_constraint`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PgForeignKeyConstraint {
    pub constraint_name: String,
    pub child_schema: String,
    pub child_table: String,
    pub child_columns: Vec<String>,
    pub parent_schema: String,
    pub parent_table: String,
    pub parent_columns: Vec<String>,
    pub deferrable: bool,
    pub initially_deferred: bool,
    pub constraint_def: String,
}

/// Execution plan for foreign key constraints touched by deterministic column updates.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PgFkMaskingPlan {
    pub deferrable_fks: Vec<PgForeignKeyConstraint>,
    pub drop_and_recreate_fks: Vec<PgForeignKeyConstraint>,
}

#[derive(Debug, Clone)]
struct PgCandidateColumn {
    name: String,
    data_type: String,
    udt_schema: String,
    udt_name: String,
    max_len: Option<i32>,
    is_generated: bool,
}

#[derive(Debug)]
struct PendingPgRowUpdate {
    ctid: String,
    /// `(column_name, sql_cast_suffix, masked_value)`
    updated_columns: Vec<(String, String, String)>,
}

/// Quotes a PostgreSQL identifier safely (`"` -> `""`).
pub fn quote_pg_ident(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

/// Formats a safely double-quoted `schema.table` reference for PostgreSQL SQL.
pub fn quote_pg_qualified_table(schema: &str, table: &str) -> String {
    format!("{}.{}", quote_pg_ident(schema), quote_pg_ident(table))
}

/// Classifies a PostgreSQL column name into a [`SensitiveColumnKind`] aligned
/// with [`ShadowMasker`] heuristics.
pub fn classify_sensitive_pg_column(col_name: &str) -> SensitiveColumnKind {
    classify_sensitive_identifier(col_name, true)
}

fn classify_sensitive_json_key(key: &str) -> SensitiveColumnKind {
    classify_sensitive_identifier(key, false)
}

fn classify_sensitive_identifier(name: &str, match_bare_name: bool) -> SensitiveColumnKind {
    let lower = name.trim().to_ascii_lowercase().replace('-', "_");
    if lower.is_empty() {
        return SensitiveColumnKind::None;
    }

    // 1. Secrets / credentials / tokens (highest priority so e.g. `email_token` is a secret).
    if matches!(
        lower.as_str(),
        "password"
            | "passwd"
            | "pass_hash"
            | "password_hash"
            | "pass_digest"
            | "password_digest"
            | "encrypted_password"
            | "hashed_password"
            | "secret"
            | "api_key"
            | "apikey"
            | "private_key"
            | "secret_key"
            | "access_key"
            | "signing_key"
            | "encryption_key"
            | "master_key"
            | "ssh_key"
            | "gpg_key"
            | "token"
            | "credential"
            | "credentials"
            | "authorization"
            | "auth_header"
            | "cookie"
            | "session_cookie"
    ) || lower.ends_with("_password")
        || lower.ends_with("_passwd")
        || lower.ends_with("_secret")
        || lower.starts_with("secret_")
        || lower.ends_with("_api_key")
        || lower.ends_with("_apikey")
        || lower.ends_with("_private_key")
        || lower.ends_with("_secret_key")
        || lower.ends_with("_access_key")
        || lower.ends_with("_token")
        || lower.starts_with("token_")
        || lower.ends_with("_credential")
        || lower.ends_with("_credentials")
    {
        return SensitiveColumnKind::Secret;
    }

    // 2. Email columns (before Address so `email_address` classifies as Email).
    if matches!(
        lower.as_str(),
        "email" | "e_mail" | "mail_address" | "email_addr"
    ) || lower.ends_with("_email")
        || lower.starts_with("email_")
        || lower.ends_with("_e_mail")
    {
        return SensitiveColumnKind::Email;
    }

    // 3. Phone columns.
    if matches!(
        lower.as_str(),
        "phone" | "mobile" | "telephone" | "cell_phone" | "fax" | "fax_number"
    ) || lower.ends_with("_phone")
        || lower.starts_with("phone_")
        || lower.ends_with("_mobile")
        || lower.starts_with("mobile_")
        || lower.ends_with("_telephone")
    {
        return SensitiveColumnKind::Phone;
    }

    // 4. SSN / government tax & national ID columns.
    if matches!(
        lower.as_str(),
        "ssn"
            | "social_security"
            | "social_security_number"
            | "tax_id"
            | "national_id"
            | "passport_number"
            | "driver_license"
            | "drivers_license"
    ) || lower.ends_with("_ssn")
        || lower.starts_with("ssn_")
    {
        return SensitiveColumnKind::Ssn;
    }

    // 5. Personal name columns (avoids technical `*_name` like `table_name`, `product_name`, etc.).
    if (match_bare_name && lower == "name")
        || matches!(
            lower.as_str(),
            "full_name"
                | "first_name"
                | "last_name"
                | "given_name"
                | "family_name"
                | "middle_name"
                | "surname"
                | "maiden_name"
                | "legal_name"
                | "display_name"
                | "real_name"
                | "preferred_name"
                | "nick_name"
                | "nickname"
                | "username"
                | "user_name"
                | "customer_name"
                | "contact_name"
                | "person_name"
                | "account_name"
                | "member_name"
                | "employee_name"
                | "patient_name"
                | "holder_name"
                | "cardholder_name"
                | "recipient_name"
                | "billing_name"
                | "shipping_name"
                | "owner_name"
                | "author_name"
        )
    {
        return SensitiveColumnKind::PersonName;
    }

    // 6. Postal/physical address columns (excludes technical bind/host/socket addresses).
    if !matches!(
        lower.as_str(),
        "bind_address"
            | "listen_address"
            | "server_address"
            | "host_address"
            | "socket_address"
            | "mac_address"
            | "network_address"
            | "remote_address"
            | "local_address"
    ) && (matches!(
        lower.as_str(),
        "address"
            | "street"
            | "street_address"
            | "street_line1"
            | "street_line2"
            | "address_line1"
            | "address_line2"
            | "home_address"
            | "mailing_address"
            | "billing_address"
            | "shipping_address"
            | "postal_address"
            | "residential_address"
    ) || lower.ends_with("_address")
        || lower.starts_with("address_"))
    {
        return SensitiveColumnKind::Address;
    }

    SensitiveColumnKind::None
}

/// Propagates [`SensitiveColumnKind`] and minimum `character_maximum_length`
/// across foreign key pairs so parent and child columns always receive identical
/// deterministic masked values even when their column names differ.
pub fn propagate_sensitive_kinds_across_fks(
    col_kinds: &mut HashMap<(String, String, String), SensitiveColumnKind>,
    col_max_lens: &mut HashMap<(String, String, String), Option<i32>>,
    fks: &[PgForeignKeyConstraint],
) {
    let mut changed = true;
    while changed {
        changed = false;
        for fk in fks {
            for (child_col, parent_col) in fk.child_columns.iter().zip(fk.parent_columns.iter()) {
                let child_key = (
                    fk.child_schema.clone(),
                    fk.child_table.clone(),
                    child_col.clone(),
                );
                let parent_key = (
                    fk.parent_schema.clone(),
                    fk.parent_table.clone(),
                    parent_col.clone(),
                );
                let child_kind = col_kinds
                    .get(&child_key)
                    .copied()
                    .unwrap_or(SensitiveColumnKind::None);
                let parent_kind = col_kinds
                    .get(&parent_key)
                    .copied()
                    .unwrap_or(SensitiveColumnKind::None);

                let unified_kind = match (parent_kind, child_kind) {
                    (SensitiveColumnKind::None, other) => other,
                    (parent_non_none, _) => parent_non_none,
                };
                if unified_kind != child_kind {
                    col_kinds.insert(child_key.clone(), unified_kind);
                    changed = true;
                }
                if unified_kind != parent_kind {
                    col_kinds.insert(parent_key.clone(), unified_kind);
                    changed = true;
                }

                let child_max = col_max_lens.get(&child_key).copied().flatten();
                let parent_max = col_max_lens.get(&parent_key).copied().flatten();
                let unified_max = match (child_max, parent_max) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (Some(a), None) => Some(a),
                    (None, Some(b)) => Some(b),
                    (None, None) => None,
                };
                if unified_max != child_max {
                    col_max_lens.insert(child_key, unified_max);
                    changed = true;
                }
                if unified_max != parent_max {
                    col_max_lens.insert(parent_key, unified_max);
                    changed = true;
                }
            }
        }
    }
}

/// Partitions foreign key constraints affected by `masked_columns` into deferrable
/// constraints (handled via `SET CONSTRAINTS ALL DEFERRED`) and non-deferrable
/// constraints (temporarily dropped and re-added with full validation inside the
/// same atomic transaction).
pub fn plan_fk_constraints_for_masked_columns(
    fks: &[PgForeignKeyConstraint],
    masked_columns: &HashSet<(String, String, String)>,
) -> PgFkMaskingPlan {
    let mut plan = PgFkMaskingPlan::default();
    for fk in fks {
        let touches_child = fk.child_columns.iter().any(|col| {
            masked_columns.contains(&(fk.child_schema.clone(), fk.child_table.clone(), col.clone()))
        });
        let touches_parent = fk.parent_columns.iter().any(|col| {
            masked_columns.contains(&(
                fk.parent_schema.clone(),
                fk.parent_table.clone(),
                col.clone(),
            ))
        });
        if touches_child || touches_parent {
            if fk.deferrable {
                plan.deferrable_fks.push(fk.clone());
            } else {
                plan.drop_and_recreate_fks.push(fk.clone());
            }
        }
    }
    plan
}

/// Deterministically masks PII and secrets across every non-template database
/// inside an already-running, isolated forked PostgreSQL instance at `(host, port)`.
///
/// Refuses non-local hosts to guarantee remote/production servers can never be touched.
pub async fn mask_postgres_instance_in_fork(
    host: &str,
    port: u16,
    user: &str,
    masker: &ShadowMasker,
) -> Result<MaskingReport, ForkError> {
    mask_postgres_instance_in_fork_with_password(host, port, user, None, masker).await
}

/// Same as [`mask_postgres_instance_in_fork`], with an optional password when the
/// forked PostgreSQL instance requires password authentication.
pub async fn mask_postgres_instance_in_fork_with_password(
    host: &str,
    port: u16,
    user: &str,
    password: Option<&str>,
    masker: &ShadowMasker,
) -> Result<MaskingReport, ForkError> {
    if !is_local_pg_host(host) {
        return Err(ForkError::PostgresMasking {
            reason: format!(
                "refusing to mask PostgreSQL on non-local host `{host}` (only loopback or local Unix socket allowed)"
            ),
        });
    }
    if port == 0 {
        return Err(ForkError::PostgresMasking {
            reason: "PostgreSQL fork port must be non-zero".to_string(),
        });
    }
    if user.trim().is_empty() {
        return Err(ForkError::PostgresMasking {
            reason: "PostgreSQL user must not be empty".to_string(),
        });
    }

    let (mut maint_client, maint_task) =
        connect_pg_fork_client(host, port, user, password, "postgres").await?;

    let db_rows = maint_client
        .query(
            "SELECT datname \
             FROM pg_database \
             WHERE datistemplate = false AND datallowconn = true \
             ORDER BY datname",
            &[],
        )
        .await
        .map_err(|e| ForkError::PostgresMasking {
            reason: format!("failed to enumerate non-template PostgreSQL databases: {e}"),
        })?;

    let db_names: Vec<String> = db_rows.into_iter().map(|r| r.get::<_, String>(0)).collect();

    let mut total = MaskingReport {
        files_scanned: 0,
        fields_masked: 0,
        secrets_scrubbed: 0,
        seeded_accounts: vec![
            SEEDED_ADMIN_EMAIL.to_string(),
            SEEDED_MEMBER_EMAIL.to_string(),
        ],
    };

    for db_name in db_names {
        let sub_report = if db_name == "postgres" {
            mask_postgres_database(&mut maint_client, masker).await?
        } else {
            let (mut db_client, db_task) =
                connect_pg_fork_client(host, port, user, password, &db_name).await?;
            let res = mask_postgres_database(&mut db_client, masker).await;
            drop(db_client);
            let _ = db_task.await;
            res?
        };
        total.files_scanned += sub_report.files_scanned;
        total.fields_masked += sub_report.fields_masked;
        total.secrets_scrubbed += sub_report.secrets_scrubbed;
    }

    drop(maint_client);
    let _ = maint_task.await;

    Ok(total)
}

/// Deterministically masks PII and secrets across all user tables in a single
/// PostgreSQL database connection inside an atomic transaction, preserving PK/FK
/// referential integrity and running a fail-closed post-mask verification scan
/// before committing.
pub async fn mask_postgres_database(
    client: &mut tokio_postgres::Client,
    masker: &ShadowMasker,
) -> Result<MaskingReport, ForkError> {
    let tx = client
        .transaction()
        .await
        .map_err(|e| ForkError::PostgresMasking {
            reason: format!("failed to start PostgreSQL masking transaction: {e}"),
        })?;

    // 1. Discover all ordinary user base tables (excludes pg_catalog, information_schema,
    //    pg_toast, temp schemas, and partitioned parent stubs whose leaf partitions hold rows).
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
        .map_err(|e| ForkError::PostgresMasking {
            reason: format!("failed to enumerate user tables: {e}"),
        })?;

    let user_tables: Vec<(String, String)> = table_rows
        .into_iter()
        .map(|r| (r.get::<_, String>(0), r.get::<_, String>(1)))
        .collect();
    let tables_scanned = user_tables.len();
    let user_table_set: HashSet<(String, String)> = user_tables.iter().cloned().collect();

    // 2. Discover candidate text-like columns (including generated flag so we skip
    //    generated columns during updates while still scanning them during verification).
    let col_rows = tx
        .query(
            "SELECT \
                 c.table_schema, \
                 c.table_name, \
                 c.column_name, \
                 c.data_type, \
                 c.udt_schema, \
                 c.udt_name, \
                 c.character_maximum_length, \
                 COALESCE(c.is_generated, 'NEVER') = 'ALWAYS' AS is_gen \
             FROM information_schema.columns c \
             JOIN information_schema.tables t \
               ON t.table_schema = c.table_schema AND t.table_name = c.table_name \
             WHERE t.table_schema NOT IN ('pg_catalog', 'information_schema') \
               AND t.table_schema NOT LIKE 'pg_toast%' \
               AND t.table_schema NOT LIKE 'pg_temp_%' \
               AND t.table_type = 'BASE TABLE' \
               AND ( \
                   c.data_type IN ('character varying', 'text', 'character', 'json', 'jsonb') \
                   OR (c.data_type = 'USER-DEFINED' AND c.udt_name = 'citext') \
               ) \
             ORDER BY c.table_schema, c.table_name, c.ordinal_position",
            &[],
        )
        .await
        .map_err(|e| ForkError::PostgresMasking {
            reason: format!("failed to inspect candidate columns: {e}"),
        })?;

    let mut table_columns: BTreeMap<(String, String), Vec<PgCandidateColumn>> = BTreeMap::new();
    let mut col_kinds: HashMap<(String, String, String), SensitiveColumnKind> = HashMap::new();
    let mut col_max_lens: HashMap<(String, String, String), Option<i32>> = HashMap::new();

    for row in col_rows {
        let schema: String = row.get(0);
        let table: String = row.get(1);
        if !user_table_set.contains(&(schema.clone(), table.clone())) {
            continue;
        }
        let name: String = row.get(2);
        let data_type: String = row.get(3);
        let udt_schema: String = row.get(4);
        let udt_name: String = row.get(5);
        let max_len: Option<i32> = row.get(6);
        let is_generated: bool = row.get(7);

        let key = (schema.clone(), table.clone(), name.clone());
        let kind = if data_type == "json" || data_type == "jsonb" {
            SensitiveColumnKind::None
        } else {
            classify_sensitive_pg_column(&name)
        };
        col_kinds.insert(key.clone(), kind);
        col_max_lens.insert(key, max_len);

        table_columns
            .entry((schema, table))
            .or_default()
            .push(PgCandidateColumn {
                name,
                data_type,
                udt_schema,
                udt_name,
                max_len,
                is_generated,
            });
    }

    // 3. Load all foreign key constraints in user schemas and propagate sensitivity + max_len.
    let fk_rows = tx
        .query(
            "SELECT \
                 c.conname, \
                 ns_child.nspname AS child_schema, \
                 rel_child.relname AS child_table, \
                 ns_parent.nspname AS parent_schema, \
                 rel_parent.relname AS parent_table, \
                 c.condeferrable, \
                 c.condeferred, \
                 pg_catalog.pg_get_constraintdef(c.oid, true) AS constraint_def, \
                 ARRAY( \
                     SELECT a.attname::text \
                     FROM unnest(c.conkey) WITH ORDINALITY AS k(attnum, ord) \
                     JOIN pg_catalog.pg_attribute a \
                       ON a.attrelid = c.conrelid AND a.attnum = k.attnum \
                     ORDER BY k.ord \
                 ) AS child_cols, \
                 ARRAY( \
                     SELECT a.attname::text \
                     FROM unnest(c.confkey) WITH ORDINALITY AS k(attnum, ord) \
                     JOIN pg_catalog.pg_attribute a \
                       ON a.attrelid = c.confrelid AND a.attnum = k.attnum \
                     ORDER BY k.ord \
                 ) AS parent_cols \
             FROM pg_catalog.pg_constraint c \
             JOIN pg_catalog.pg_class rel_child ON rel_child.oid = c.conrelid \
             JOIN pg_catalog.pg_namespace ns_child ON ns_child.oid = rel_child.relnamespace \
             JOIN pg_catalog.pg_class rel_parent ON rel_parent.oid = c.confrelid \
             JOIN pg_catalog.pg_namespace ns_parent ON ns_parent.oid = rel_parent.relnamespace \
             WHERE c.contype = 'f' \
               AND ns_child.nspname NOT IN ('pg_catalog', 'information_schema') \
               AND ns_child.nspname NOT LIKE 'pg_toast%' \
               AND ns_child.nspname NOT LIKE 'pg_temp_%' \
             ORDER BY ns_child.nspname, rel_child.relname, c.conname",
            &[],
        )
        .await
        .map_err(|e| ForkError::PostgresMasking {
            reason: format!("failed to inspect foreign key constraints: {e}"),
        })?;

    let fks: Vec<PgForeignKeyConstraint> = fk_rows
        .into_iter()
        .map(|r| PgForeignKeyConstraint {
            constraint_name: r.get(0),
            child_schema: r.get(1),
            child_table: r.get(2),
            parent_schema: r.get(3),
            parent_table: r.get(4),
            deferrable: r.get(5),
            initially_deferred: r.get(6),
            constraint_def: r.get(7),
            child_columns: r.get(8),
            parent_columns: r.get(9),
        })
        .collect();

    propagate_sensitive_kinds_across_fks(&mut col_kinds, &mut col_max_lens, &fks);

    // 4. Compute deterministic masked updates across all non-generated candidate columns.
    let mut table_plans: Vec<(String, String, Vec<PendingPgRowUpdate>)> = Vec::new();
    let mut masked_columns: HashSet<(String, String, String)> = HashSet::new();
    let mut total_fields_masked = 0usize;
    let mut total_secrets_scrubbed = 0usize;

    for ((schema, table), cols) in &table_columns {
        let writable_cols: Vec<&PgCandidateColumn> =
            cols.iter().filter(|c| !c.is_generated).collect();
        if writable_cols.is_empty() {
            continue;
        }

        let qualified_table = quote_pg_qualified_table(schema, table);
        let select_exprs = writable_cols
            .iter()
            .map(|c| format!("{}::text", quote_pg_ident(&c.name)))
            .collect::<Vec<_>>()
            .join(", ");
        let non_blank_predicates = writable_cols
            .iter()
            .map(|c| {
                format!(
                    "NULLIF(btrim({}::text), '') IS NOT NULL",
                    quote_pg_ident(&c.name)
                )
            })
            .collect::<Vec<_>>()
            .join(" OR ");

        let select_sql = format!(
            "SELECT ctid::text, {select_exprs} FROM {qualified_table} WHERE ({non_blank_predicates})"
        );

        let rows = tx
            .query(&select_sql, &[])
            .await
            .map_err(|e| ForkError::PostgresMasking {
                reason: format!("failed to scan table {qualified_table}: {e}"),
            })?;

        let mut row_updates = Vec::new();
        for row in rows {
            let ctid: String = row.get(0);
            let mut updated_columns = Vec::new();

            for (idx, col) in writable_cols.iter().enumerate() {
                let Some(raw_val) = row.get::<_, Option<String>>(idx + 1) else {
                    continue;
                };
                if raw_val.trim().is_empty() {
                    continue;
                }

                let key = (schema.clone(), table.clone(), col.name.clone());
                let kind = col_kinds
                    .get(&key)
                    .copied()
                    .unwrap_or(SensitiveColumnKind::None);
                let max_len = col_max_lens.get(&key).copied().flatten().or(col.max_len);

                let (masked_val, changed, fields, secrets) =
                    if col.data_type == "json" || col.data_type == "jsonb" {
                        mask_pg_json_cell(&raw_val, masker)?
                    } else {
                        let (m, f, s) = mask_text_for_column(&raw_val, kind, max_len, masker);
                        let dirty = m != raw_val;
                        (m, dirty, f, s)
                    };

                total_fields_masked += fields;
                total_secrets_scrubbed += secrets;

                if changed {
                    masked_columns.insert(key);
                    updated_columns.push((col.name.clone(), pg_param_cast_suffix(col), masked_val));
                }
            }

            if !updated_columns.is_empty() {
                row_updates.push(PendingPgRowUpdate {
                    ctid,
                    updated_columns,
                });
            }
        }

        if !row_updates.is_empty() {
            table_plans.push((schema.clone(), table.clone(), row_updates));
        }
    }

    // 5. Apply updates atomically while preserving 100% FK referential integrity.
    if !table_plans.is_empty() {
        let fk_plan = plan_fk_constraints_for_masked_columns(&fks, &masked_columns);

        if !fk_plan.deferrable_fks.is_empty() {
            tx.batch_execute("SET CONSTRAINTS ALL DEFERRED")
                .await
                .map_err(|e| ForkError::PostgresMasking {
                    reason: format!("failed to defer foreign key constraints: {e}"),
                })?;
        }

        for fk in &fk_plan.drop_and_recreate_fks {
            let child_qualified = quote_pg_qualified_table(&fk.child_schema, &fk.child_table);
            let drop_sql = format!(
                "ALTER TABLE {child_qualified} DROP CONSTRAINT {}",
                quote_pg_ident(&fk.constraint_name)
            );
            tx.batch_execute(&drop_sql)
                .await
                .map_err(|e| ForkError::PostgresMasking {
                    reason: format!(
                        "failed to drop non-deferrable FK `{}` on {child_qualified} inside masking transaction: {e}",
                        fk.constraint_name
                    ),
                })?;
        }

        for (schema, table, updates) in &table_plans {
            let qualified_table = quote_pg_qualified_table(schema, table);
            for row_upd in updates {
                let set_clause = row_upd
                    .updated_columns
                    .iter()
                    .enumerate()
                    .map(|(i, (col_name, cast_suffix, _))| {
                        format!("{} = ${}{}", quote_pg_ident(col_name), i + 1, cast_suffix)
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                let ctid_param_idx = row_upd.updated_columns.len() + 1;
                let update_sql = format!(
                    "UPDATE {qualified_table} SET {set_clause} WHERE ctid = ${ctid_param_idx}::text::tid"
                );

                let mut params: Vec<&(dyn ToSql + Sync)> =
                    Vec::with_capacity(row_upd.updated_columns.len() + 1);
                for (_, _, val) in &row_upd.updated_columns {
                    params.push(val);
                }
                params.push(&row_upd.ctid);

                let affected = tx.execute(&update_sql, &params).await.map_err(|e| {
                    ForkError::PostgresMasking {
                        reason: format!("failed updating masked row in {qualified_table}: {e}"),
                    }
                })?;
                if affected != 1 {
                    return Err(ForkError::PostgresMasking {
                        reason: format!(
                            "expected 1 row updated in {qualified_table} for ctid {}, got {affected}",
                            row_upd.ctid
                        ),
                    });
                }
            }
        }

        for fk in &fk_plan.drop_and_recreate_fks {
            let child_qualified = quote_pg_qualified_table(&fk.child_schema, &fk.child_table);
            let add_sql = format!(
                "ALTER TABLE {child_qualified} ADD CONSTRAINT {} {}",
                quote_pg_ident(&fk.constraint_name),
                fk.constraint_def
            );
            tx.batch_execute(&add_sql)
                .await
                .map_err(|e| ForkError::PostgresMasking {
                    reason: format!(
                        "FK integrity re-validation failed recreating `{}` on {child_qualified}: {e}",
                        fk.constraint_name
                    ),
                })?;
        }

        if !fk_plan.deferrable_fks.is_empty() {
            tx.batch_execute("SET CONSTRAINTS ALL IMMEDIATE")
                .await
                .map_err(|e| ForkError::PostgresMasking {
                    reason: format!("deferred FK integrity validation failed before commit: {e}"),
                })?;
        }
    }

    // 6. Fail-closed post-mask verification scan across every user table before COMMIT.
    verify_postgres_database_masked(&tx, &table_columns, &col_kinds, masker).await?;

    tx.commit().await.map_err(|e| ForkError::PostgresMasking {
        reason: format!("failed to commit PostgreSQL masking transaction: {e}"),
    })?;

    Ok(MaskingReport {
        files_scanned: tables_scanned,
        fields_masked: total_fields_masked,
        secrets_scrubbed: total_secrets_scrubbed,
        seeded_accounts: vec![
            SEEDED_ADMIN_EMAIL.to_string(),
            SEEDED_MEMBER_EMAIL.to_string(),
        ],
    })
}

async fn verify_postgres_database_masked(
    tx: &tokio_postgres::Transaction<'_>,
    table_columns: &BTreeMap<(String, String), Vec<PgCandidateColumn>>,
    col_kinds: &HashMap<(String, String, String), SensitiveColumnKind>,
    masker: &ShadowMasker,
) -> Result<(), ForkError> {
    for ((schema, table), cols) in table_columns {
        if cols.is_empty() {
            continue;
        }
        let qualified_table = quote_pg_qualified_table(schema, table);
        let select_exprs = cols
            .iter()
            .map(|c| format!("{}::text", quote_pg_ident(&c.name)))
            .collect::<Vec<_>>()
            .join(", ");
        let non_blank_predicates = cols
            .iter()
            .map(|c| {
                format!(
                    "NULLIF(btrim({}::text), '') IS NOT NULL",
                    quote_pg_ident(&c.name)
                )
            })
            .collect::<Vec<_>>()
            .join(" OR ");
        let verify_sql =
            format!("SELECT {select_exprs} FROM {qualified_table} WHERE ({non_blank_predicates})");

        let rows = tx
            .query(&verify_sql, &[])
            .await
            .map_err(|e| ForkError::PostgresMasking {
                reason: format!("post-mask verification query failed on {qualified_table}: {e}"),
            })?;

        for row in rows {
            for (idx, col) in cols.iter().enumerate() {
                let Some(val) = row.get::<_, Option<String>>(idx) else {
                    continue;
                };
                let trimmed = val.trim();
                if trimmed.is_empty() {
                    continue;
                }

                if col.data_type == "json" || col.data_type == "jsonb" {
                    let (_, changed, fields, secrets) = mask_pg_json_cell(&val, masker)?;
                    if changed || fields > 0 || secrets > 0 {
                        return Err(ForkError::PostgresMasking {
                            reason: format!(
                                "post-mask verification failed: unmasked PII or secret remained in {qualified_table}.{}",
                                quote_pg_ident(&col.name)
                            ),
                        });
                    }
                    continue;
                }

                let (re_masked, fields, secrets) = masker.mask_str(&val);
                if fields > 0 || secrets > 0 || re_masked != val {
                    return Err(ForkError::PostgresMasking {
                        reason: format!(
                            "post-mask verification failed: raw PII or secret pattern remained in {qualified_table}.{}",
                            quote_pg_ident(&col.name)
                        ),
                    });
                }

                if !col.is_generated {
                    let key = (schema.clone(), table.clone(), col.name.clone());
                    let kind = col_kinds
                        .get(&key)
                        .copied()
                        .unwrap_or(SensitiveColumnKind::None);
                    if kind != SensitiveColumnKind::None
                        && !is_already_masked_for_kind(trimmed, kind)
                    {
                        return Err(ForkError::PostgresMasking {
                            reason: format!(
                                "post-mask verification failed: unmasked sensitive `{kind:?}` value remained in {qualified_table}.{}",
                                quote_pg_ident(&col.name)
                            ),
                        });
                    }
                }
            }
        }
    }
    Ok(())
}

fn pg_param_cast_suffix(col: &PgCandidateColumn) -> String {
    if col.data_type == "json" {
        "::text::json".to_string()
    } else if col.data_type == "jsonb" {
        "::text::jsonb".to_string()
    } else if col.data_type == "USER-DEFINED" && col.udt_name == "citext" {
        format!(
            "::text::{}.{}",
            quote_pg_ident(&col.udt_schema),
            quote_pg_ident(&col.udt_name)
        )
    } else {
        "::text".to_string()
    }
}

fn mask_pg_json_cell(
    raw_json: &str,
    masker: &ShadowMasker,
) -> Result<(String, bool, usize, usize), ForkError> {
    let parsed: serde_json::Value =
        serde_json::from_str(raw_json).map_err(|e| ForkError::PostgresMasking {
            reason: format!("failed to parse JSON/JSONB value during PostgreSQL masking: {e}"),
        })?;
    let mut fields = 0usize;
    let mut secrets = 0usize;
    let masked_val = mask_json_value_recursive(&parsed, None, masker, &mut fields, &mut secrets);
    let changed = fields > 0 || secrets > 0 || masked_val != parsed;
    if !changed {
        return Ok((raw_json.to_string(), false, 0, 0));
    }
    let encoded = serde_json::to_string(&masked_val)?;
    Ok((encoded, true, fields, secrets))
}

fn mask_json_value_recursive(
    val: &serde_json::Value,
    parent_key: Option<&str>,
    masker: &ShadowMasker,
    fields: &mut usize,
    secrets: &mut usize,
) -> serde_json::Value {
    match val {
        serde_json::Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                out.insert(
                    k.clone(),
                    mask_json_value_recursive(v, Some(k.as_str()), masker, fields, secrets),
                );
            }
            serde_json::Value::Object(out)
        }
        serde_json::Value::Array(arr) => serde_json::Value::Array(
            arr.iter()
                .map(|item| mask_json_value_recursive(item, parent_key, masker, fields, secrets))
                .collect(),
        ),
        serde_json::Value::String(s) => {
            let kind = parent_key
                .map(classify_sensitive_json_key)
                .unwrap_or(SensitiveColumnKind::None);
            let (masked, f, sc) = mask_text_for_column(s, kind, None, masker);
            *fields += f;
            *secrets += sc;
            serde_json::Value::String(masked)
        }
        other => other.clone(),
    }
}

fn mask_text_for_column(
    raw: &str,
    kind: SensitiveColumnKind,
    max_len: Option<i32>,
    masker: &ShadowMasker,
) -> (String, usize, usize) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return (raw.to_string(), 0, 0);
    }

    let (pattern_masked, mut fields, mut secrets) = masker.mask_str(raw);

    if kind == SensitiveColumnKind::None {
        let fitted = fit_masked_to_max_len(pattern_masked, kind, max_len);
        return (fitted, fields, secrets);
    }

    // If the column already holds a scrubbed/masked/seeded value and `mask_str`
    // found zero embedded raw PII/secrets, keep it strictly idempotent.
    if fields == 0 && secrets == 0 && is_already_masked_for_kind(trimmed, kind) {
        return (raw.to_string(), 0, 0);
    }

    // If `mask_str` already produced a fully masked value for this column's kind
    // (e.g. `"alice@corp.com"` -> `"u_<hex>@masked.invalid"`, or `"sk_live_..."` -> `"SCRUBBED_..."`),
    // keep that exact output so SQL/JSON/text fixtures remain 100% join-consistent.
    if is_already_masked_for_kind(pattern_masked.trim(), kind) {
        let fitted = fit_masked_to_max_len(pattern_masked, kind, max_len);
        return (fitted, fields, secrets);
    }

    // Otherwise deterministically replace the entire sensitive cell according to `kind`.
    let replaced = match kind {
        SensitiveColumnKind::Secret => {
            if secrets == 0 {
                secrets += 1;
            }
            masker.scrub_token(trimmed)
        }
        SensitiveColumnKind::Email => {
            if fields == 0 {
                fields += 1;
            }
            masker.mask_email_value(trimmed)
        }
        SensitiveColumnKind::Phone => {
            if fields == 0 {
                fields += 1;
            }
            masker.mask_phone_value(trimmed)
        }
        SensitiveColumnKind::Ssn => {
            if fields == 0 {
                fields += 1;
            }
            masker.mask_ssn_value(trimmed)
        }
        SensitiveColumnKind::PersonName => {
            if fields == 0 {
                fields += 1;
            }
            masker.mask_name_value(trimmed)
        }
        SensitiveColumnKind::Address => {
            if fields == 0 {
                fields += 1;
            }
            masker.mask_address_value(trimmed)
        }
        SensitiveColumnKind::None => unreachable!(),
    };

    (
        fit_masked_to_max_len(replaced, kind, max_len),
        fields,
        secrets,
    )
}

fn is_already_masked_for_kind(trimmed: &str, kind: SensitiveColumnKind) -> bool {
    if is_already_scrubbed_token(trimmed) {
        return true;
    }
    match kind {
        SensitiveColumnKind::None => true,
        SensitiveColumnKind::Email => is_already_masked_email_value(trimmed),
        SensitiveColumnKind::Phone => is_already_masked_phone(trimmed),
        SensitiveColumnKind::Ssn => is_already_masked_ssn(trimmed),
        SensitiveColumnKind::PersonName | SensitiveColumnKind::Address => {
            is_already_masked_pii_tag(trimmed)
        }
        SensitiveColumnKind::Secret => is_already_masked_secret_value(trimmed),
    }
}

fn is_already_masked_secret_value(trimmed: &str) -> bool {
    if is_already_scrubbed_token(trimmed) {
        return true;
    }
    // Accept `"Bearer SCRUBBED_<hex>"` (case-insensitive `Bearer`).
    if trimmed.len() > 7
        && trimmed[..6].eq_ignore_ascii_case("bearer")
        && trimmed.as_bytes()[6].is_ascii_whitespace()
    {
        return is_already_scrubbed_token(trimmed[6..].trim());
    }
    // Accept scrubbed database/service URIs like `postgres://user:SCRUBBED_<hex>@host/db`.
    if let Some((_, after_scheme)) = trimmed.split_once("://") {
        if let Some((userinfo, _)) = after_scheme.split_once('@') {
            if let Some((_, pw)) = userinfo.split_once(':') {
                return is_already_scrubbed_token(pw);
            }
        }
    }
    false
}

fn fit_masked_to_max_len(
    masked: String,
    kind: SensitiveColumnKind,
    max_len: Option<i32>,
) -> String {
    let Some(limit) = max_len.filter(|&n| n > 0).map(|n| n as usize) else {
        return masked;
    };
    if masked.chars().count() <= limit {
        return masked;
    }
    if kind == SensitiveColumnKind::Email {
        if let Some(hex_part) = masked
            .strip_prefix("u_")
            .and_then(|s| s.strip_suffix("@masked.invalid"))
        {
            const FIXED: usize = "u_@masked.invalid".len();
            if limit > FIXED {
                let keep = (limit - FIXED).min(hex_part.len());
                return format!("u_{}@masked.invalid", &hex_part[..keep]);
            }
        }
    }
    masked.chars().take(limit).collect()
}

fn is_local_pg_host(host: &str) -> bool {
    let trimmed = host.trim();
    trimmed == "127.0.0.1"
        || trimmed.eq_ignore_ascii_case("localhost")
        || trimmed == "::1"
        || trimmed.starts_with('/')
}

async fn connect_pg_fork_client(
    host: &str,
    port: u16,
    user: &str,
    password: Option<&str>,
    dbname: &str,
) -> Result<(tokio_postgres::Client, tokio::task::JoinHandle<()>), ForkError> {
    let outcome = connect_with_fork_retry_async(|| async {
        let mut cfg = tokio_postgres::Config::new();
        cfg.host(host);
        cfg.port(port);
        cfg.user(user);
        cfg.dbname(dbname);
        if let Some(pw) = password {
            cfg.password(pw);
        }
        let (client, connection) =
            cfg.connect(tokio_postgres::NoTls)
                .await
                .map_err(|e| ForkError::PostgresMasking {
                    reason: format!(
                        "failed to connect to forked PostgreSQL database `{dbname}` on {host}:{port}: {e}"
                    ),
                })?;
        let conn_task = tokio::spawn(async move {
            let _ = connection.await;
        });
        Ok::<_, ForkError>((client, conn_task))
    })
    .await?;

    Ok(outcome.connection)
}
