//! Embedded offline-first SQLite state & DSSE audit store.

use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use mf_protocol::{ForkHandle, ProofRunSummary, SignedAuditReceipt};
use rusqlite::{params, Connection, OptionalExtension};

use crate::error::ForgeMcpError;

/// Thread-safe local SQLite state and audit receipt store backed by WAL mode.
pub struct StateStore {
    conn: Mutex<Connection>,
}

impl std::fmt::Debug for StateStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StateStore").finish_non_exhaustive()
    }
}

impl StateStore {
    /// Opens (or creates) a persistent SQLite database at `path` with WAL mode enabled.
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self, ForgeMcpError> {
        let path_ref = path.as_ref();
        if let Some(parent) = path_ref.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let conn = Connection::open(path_ref)?;
        Self::from_connection(conn)
    }

    /// Opens an ephemeral in-memory SQLite database initialized with the Makefast schema.
    pub fn open_in_memory() -> Result<Self, ForgeMcpError> {
        let conn = Connection::open_in_memory()?;
        Self::from_connection(conn)
    }

    fn from_connection(conn: Connection) -> Result<Self, ForgeMcpError> {
        conn.busy_timeout(Duration::from_millis(5_000))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             PRAGMA foreign_keys=ON;

             CREATE TABLE IF NOT EXISTS forks (
                 fork_id                 TEXT PRIMARY KEY,
                 created_at_utc          TEXT NOT NULL,
                 source_dir              TEXT NOT NULL,
                 fork_dir                TEXT NOT NULL,
                 backend_used            TEXT NOT NULL,
                 duration_ms             INTEGER NOT NULL,
                 physical_delta_bytes    INTEGER NOT NULL,
                 logical_bytes           INTEGER NOT NULL,
                 db_port                 INTEGER,
                 virtual_time_offset_sec INTEGER NOT NULL,
                 network_sealed          INTEGER NOT NULL,
                 egress_stub_endpoint    TEXT,
                 payload_json            TEXT NOT NULL
             );

             CREATE INDEX IF NOT EXISTS idx_forks_created_at
                 ON forks(created_at_utc);

             CREATE TABLE IF NOT EXISTS proof_runs (
                 run_id           TEXT PRIMARY KEY,
                 created_at_utc   TEXT NOT NULL,
                 repo             TEXT NOT NULL,
                 pr_number        INTEGER,
                 candidate_commit TEXT NOT NULL,
                 action           TEXT NOT NULL,
                 computed_risk    TEXT NOT NULL,
                 checks_passed    INTEGER NOT NULL,
                 receipt_id       TEXT,
                 payload_json     TEXT NOT NULL
             );

             CREATE INDEX IF NOT EXISTS idx_proof_runs_created_at
                 ON proof_runs(created_at_utc DESC);

             CREATE TABLE IF NOT EXISTS audit_receipts (
                 receipt_id               TEXT PRIMARY KEY,
                 created_at_utc           TEXT NOT NULL,
                 statement_sha256         TEXT NOT NULL,
                 compliance_controls_json TEXT NOT NULL,
                 payload_json             TEXT NOT NULL
             );

             CREATE INDEX IF NOT EXISTS idx_audit_receipts_created_at
                 ON audit_receipts(created_at_utc DESC);",
        )?;

        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn lock_conn(&self) -> Result<MutexGuard<'_, Connection>, ForgeMcpError> {
        self.conn
            .lock()
            .map_err(|e| ForgeMcpError::LockPoisoned(e.to_string()))
    }

    /// Returns the active SQLite `journal_mode` (e.g. `"wal"` for file-backed stores).
    pub fn journal_mode(&self) -> Result<String, ForgeMcpError> {
        let conn = self.lock_conn()?;
        let mode: String = conn.query_row("PRAGMA journal_mode;", [], |row| row.get(0))?;
        Ok(mode.to_ascii_lowercase())
    }

    /// Inserts or updates a `ForkHandle` record by `fork_id`.
    pub fn upsert_fork(&self, handle: &ForkHandle) -> Result<(), ForgeMcpError> {
        let backend_str = serde_json::to_string(&handle.backend_used)?;
        let backend_clean = backend_str.trim_matches('"');
        let payload_json = serde_json::to_string(handle)?;
        let duration_ms = u64_to_sql_i64(handle.duration_ms);
        let physical_delta_bytes = u64_to_sql_i64(handle.physical_delta_bytes);
        let logical_bytes = u64_to_sql_i64(handle.logical_bytes);
        let db_port = handle.db_port.map(i64::from);
        let network_sealed = i64::from(handle.network_sealed);

        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO forks (
                 fork_id,
                 created_at_utc,
                 source_dir,
                 fork_dir,
                 backend_used,
                 duration_ms,
                 physical_delta_bytes,
                 logical_bytes,
                 db_port,
                 virtual_time_offset_sec,
                 network_sealed,
                 egress_stub_endpoint,
                 payload_json
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
             ON CONFLICT(fork_id) DO UPDATE SET
                 created_at_utc          = excluded.created_at_utc,
                 source_dir              = excluded.source_dir,
                 fork_dir                = excluded.fork_dir,
                 backend_used            = excluded.backend_used,
                 duration_ms             = excluded.duration_ms,
                 physical_delta_bytes    = excluded.physical_delta_bytes,
                 logical_bytes           = excluded.logical_bytes,
                 db_port                 = excluded.db_port,
                 virtual_time_offset_sec = excluded.virtual_time_offset_sec,
                 network_sealed          = excluded.network_sealed,
                 egress_stub_endpoint    = excluded.egress_stub_endpoint,
                 payload_json            = excluded.payload_json",
            params![
                handle.fork_id,
                handle.created_at_utc,
                handle.source_dir,
                handle.fork_dir,
                backend_clean,
                duration_ms,
                physical_delta_bytes,
                logical_bytes,
                db_port,
                handle.virtual_time_offset_sec,
                network_sealed,
                handle.egress_stub_endpoint,
                payload_json,
            ],
        )?;
        Ok(())
    }

    /// Lists all active fork handles ordered by creation timestamp and `fork_id`.
    pub fn list_forks(&self) -> Result<Vec<ForkHandle>, ForgeMcpError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare("SELECT payload_json FROM forks ORDER BY created_at_utc ASC, fork_id ASC")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;

        let mut out = Vec::new();
        for row in rows {
            let raw = row?;
            out.push(serde_json::from_str::<ForkHandle>(&raw)?);
        }
        Ok(out)
    }

    /// Deletes a fork record by `fork_id`, returning `true` if a record was removed.
    pub fn remove_fork(&self, fork_id: &str) -> Result<bool, ForgeMcpError> {
        let conn = self.lock_conn()?;
        let deleted = conn.execute("DELETE FROM forks WHERE fork_id = ?1", params![fork_id])?;
        Ok(deleted > 0)
    }

    /// Records (or updates) a `ProofRunSummary` by `run_id`.
    pub fn record_proof_run(&self, summary: &ProofRunSummary) -> Result<(), ForgeMcpError> {
        let action_json = serde_json::to_string(&summary.decision.action)?;
        let action_clean = action_json.trim_matches('"');
        let risk_json = serde_json::to_string(&summary.decision.computed_risk)?;
        let risk_clean = risk_json.trim_matches('"');
        let checks_passed = i64::from(summary.decision.checks_passed);
        let pr_number = summary.pr_number.map(u64_to_sql_i64);
        let payload_json = serde_json::to_string(summary)?;

        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO proof_runs (
                 run_id,
                 created_at_utc,
                 repo,
                 pr_number,
                 candidate_commit,
                 action,
                 computed_risk,
                 checks_passed,
                 receipt_id,
                 payload_json
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(run_id) DO UPDATE SET
                 created_at_utc   = excluded.created_at_utc,
                 repo             = excluded.repo,
                 pr_number        = excluded.pr_number,
                 candidate_commit = excluded.candidate_commit,
                 action           = excluded.action,
                 computed_risk    = excluded.computed_risk,
                 checks_passed    = excluded.checks_passed,
                 receipt_id       = excluded.receipt_id,
                 payload_json     = excluded.payload_json",
            params![
                summary.run_id,
                summary.created_at_utc,
                summary.repo,
                pr_number,
                summary.candidate_commit,
                action_clean,
                risk_clean,
                checks_passed,
                summary.receipt_id,
                payload_json,
            ],
        )?;
        Ok(())
    }

    /// Lists up to `limit` most recent proof runs (newest first).
    pub fn list_proof_runs(&self, limit: usize) -> Result<Vec<ProofRunSummary>, ForgeMcpError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let sql_limit = usize_to_sql_i64(limit);
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT payload_json
             FROM proof_runs
             ORDER BY created_at_utc DESC, rowid DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![sql_limit], |row| row.get::<_, String>(0))?;

        let mut out = Vec::new();
        for row in rows {
            let raw = row?;
            out.push(serde_json::from_str::<ProofRunSummary>(&raw)?);
        }
        Ok(out)
    }

    /// Saves (or updates) a `SignedAuditReceipt` by `receipt_id`.
    pub fn save_receipt(&self, receipt: &SignedAuditReceipt) -> Result<(), ForgeMcpError> {
        let compliance_json = serde_json::to_string(&receipt.compliance_controls)?;
        let payload_json = serde_json::to_string(receipt)?;

        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO audit_receipts (
                 receipt_id,
                 created_at_utc,
                 statement_sha256,
                 compliance_controls_json,
                 payload_json
             ) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(receipt_id) DO UPDATE SET
                 created_at_utc           = excluded.created_at_utc,
                 statement_sha256         = excluded.statement_sha256,
                 compliance_controls_json = excluded.compliance_controls_json,
                 payload_json             = excluded.payload_json",
            params![
                receipt.receipt_id,
                receipt.created_at_utc,
                receipt.statement_sha256,
                compliance_json,
                payload_json,
            ],
        )?;
        Ok(())
    }

    /// Retrieves a `SignedAuditReceipt` by `receipt_id` if present.
    pub fn get_receipt(
        &self,
        receipt_id: &str,
    ) -> Result<Option<SignedAuditReceipt>, ForgeMcpError> {
        let conn = self.lock_conn()?;
        let raw: Option<String> = conn
            .query_row(
                "SELECT payload_json FROM audit_receipts WHERE receipt_id = ?1",
                params![receipt_id],
                |row| row.get(0),
            )
            .optional()?;
        match raw {
            Some(json) => Ok(Some(serde_json::from_str::<SignedAuditReceipt>(&json)?)),
            None => Ok(None),
        }
    }

    /// Lists up to `limit` most recent signed audit receipts (newest first).
    pub fn list_receipts(&self, limit: usize) -> Result<Vec<SignedAuditReceipt>, ForgeMcpError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let sql_limit = usize_to_sql_i64(limit);
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT payload_json
             FROM audit_receipts
             ORDER BY created_at_utc DESC, rowid DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![sql_limit], |row| row.get::<_, String>(0))?;

        let mut out = Vec::new();
        for row in rows {
            let raw = row?;
            out.push(serde_json::from_str::<SignedAuditReceipt>(&raw)?);
        }
        Ok(out)
    }
}

fn u64_to_sql_i64(val: u64) -> i64 {
    i64::try_from(val).unwrap_or(i64::MAX)
}

fn usize_to_sql_i64(val: usize) -> i64 {
    i64::try_from(val).unwrap_or(i64::MAX)
}
