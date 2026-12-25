//! Embedded offline-first SQLite state, DSSE receipt, signed change-log, and
//! PR approval store.

use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use fw_gate::SignedChangeLogEntry;
use fw_protocol::{ForkHandle, ProofRunSummary, SignedAuditReceipt};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::error::ForgeMcpError;
use crate::slack::SlackApprovalDecision;

/// Recorded human approval or rejection decision linked to a specific `(repo, pr_number, commit_sha)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrApprovalRecord {
    pub repo: String,
    pub pr_number: u64,
    pub commit_sha: String,
    pub actor_handle: String,
    pub approved: bool,
    pub source: String,
    pub recorded_at_utc: String,
}

impl PrApprovalRecord {
    /// Converts a parsed [`SlackApprovalDecision`] into a persistable [`PrApprovalRecord`].
    pub fn from_slack_decision(decision: &SlackApprovalDecision) -> Self {
        Self {
            repo: decision.repo.clone(),
            pr_number: decision.pr_number,
            commit_sha: decision.commit_sha.clone(),
            actor_handle: decision.actor_handle.clone(),
            approved: decision.approved,
            source: "slack".to_string(),
            recorded_at_utc: decision.action_ts.clone(),
        }
    }

    /// Projects this persisted approval record into a [`fw_protocol::ConsolePrApproval`] wire DTO.
    pub fn to_console_approval(&self) -> fw_protocol::ConsolePrApproval {
        fw_protocol::ConsolePrApproval {
            repo: self.repo.clone(),
            pr_number: self.pr_number,
            commit_sha: self.commit_sha.clone(),
            actor_handle: self.actor_handle.clone(),
            approved: self.approved,
            source: self.source.clone(),
            recorded_at_utc: self.recorded_at_utc.clone(),
        }
    }
}

impl From<&PrApprovalRecord> for fw_protocol::ConsolePrApproval {
    fn from(record: &PrApprovalRecord) -> Self {
        record.to_console_approval()
    }
}

impl From<PrApprovalRecord> for fw_protocol::ConsolePrApproval {
    fn from(record: PrApprovalRecord) -> Self {
        fw_protocol::ConsolePrApproval {
            repo: record.repo,
            pr_number: record.pr_number,
            commit_sha: record.commit_sha,
            actor_handle: record.actor_handle,
            approved: record.approved,
            source: record.source,
            recorded_at_utc: record.recorded_at_utc,
        }
    }
}

impl From<&SlackApprovalDecision> for PrApprovalRecord {
    fn from(decision: &SlackApprovalDecision) -> Self {
        Self::from_slack_decision(decision)
    }
}

impl From<SlackApprovalDecision> for PrApprovalRecord {
    fn from(decision: SlackApprovalDecision) -> Self {
        Self::from_slack_decision(&decision)
    }
}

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

    /// Opens an ephemeral in-memory SQLite database initialized with the Forgeway schema.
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
                 ON audit_receipts(created_at_utc DESC);

             CREATE TABLE IF NOT EXISTS changelog_entries (
                 entry_id          TEXT PRIMARY KEY,
                 created_at_utc    TEXT NOT NULL,
                 repo              TEXT NOT NULL,
                 pr_number         INTEGER,
                 commit_sha        TEXT NOT NULL,
                 approved_by       TEXT NOT NULL,
                 approval_source   TEXT NOT NULL,
                 gate_action       TEXT NOT NULL,
                 ai_council_passed INTEGER NOT NULL,
                 receipt_id        TEXT,
                 payload_sha256    TEXT NOT NULL,
                 payload_json      TEXT NOT NULL
             );

             CREATE INDEX IF NOT EXISTS idx_changelog_entries_created_at
                 ON changelog_entries(created_at_utc DESC);

             CREATE TABLE IF NOT EXISTS pr_approvals (
                 repo            TEXT NOT NULL,
                 pr_number       INTEGER NOT NULL,
                 commit_sha      TEXT NOT NULL,
                 actor_handle    TEXT NOT NULL,
                 approved        INTEGER NOT NULL,
                 source          TEXT NOT NULL,
                 recorded_at_utc TEXT NOT NULL,
                 payload_json    TEXT NOT NULL,
                 PRIMARY KEY (repo, pr_number, commit_sha)
             );

             CREATE INDEX IF NOT EXISTS idx_pr_approvals_repo_pr
                 ON pr_approvals(repo, pr_number);",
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

    /// Default upper bound for [`StateStore::list_forks`] to prevent unbounded reads.
    pub const DEFAULT_LIST_FORKS_LIMIT: usize = 1_000;

    /// Lists up to [`DEFAULT_LIST_FORKS_LIMIT`] active fork handles ordered by creation timestamp and `fork_id`.
    pub fn list_forks(&self) -> Result<Vec<ForkHandle>, ForgeMcpError> {
        self.list_forks_with_limit(Self::DEFAULT_LIST_FORKS_LIMIT)
    }

    /// Lists up to `limit` active fork handles ordered by creation timestamp and `fork_id`.
    pub fn list_forks_with_limit(&self, limit: usize) -> Result<Vec<ForkHandle>, ForgeMcpError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let sql_limit = usize_to_sql_i64(limit);
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT payload_json FROM forks ORDER BY created_at_utc ASC, fork_id ASC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![sql_limit], |row| row.get::<_, String>(0))?;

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

    /// Appends a `SignedAuditReceipt` by `receipt_id` (append-only).
    ///
    /// Re-inserting an identical receipt payload is idempotent (`Ok(())`), whereas attempting
    /// to overwrite an existing `receipt_id` with a differing payload is rejected.
    pub fn save_receipt(&self, receipt: &SignedAuditReceipt) -> Result<(), ForgeMcpError> {
        let compliance_json = serde_json::to_string(&receipt.compliance_controls)?;
        let payload_json = serde_json::to_string(receipt)?;

        let conn = self.lock_conn()?;
        let inserted = conn.execute(
            "INSERT INTO audit_receipts (
                 receipt_id,
                 created_at_utc,
                 statement_sha256,
                 compliance_controls_json,
                 payload_json
             ) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(receipt_id) DO NOTHING",
            params![
                receipt.receipt_id,
                receipt.created_at_utc,
                receipt.statement_sha256,
                compliance_json,
                payload_json,
            ],
        )?;
        if inserted == 0 {
            let existing: Option<String> = conn
                .query_row(
                    "SELECT payload_json FROM audit_receipts WHERE receipt_id = ?1",
                    params![receipt.receipt_id],
                    |row| row.get(0),
                )
                .optional()?;
            if existing.as_deref() != Some(payload_json.as_str()) {
                return Err(ForgeMcpError::InvalidInput(format!(
                    "append-only violation: refusing to overwrite existing audit receipt `{}` with differing payload",
                    receipt.receipt_id
                )));
            }
        }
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

    /// Appends a signed change-log entry in `changelog_entries` (append-only).
    ///
    /// Re-inserting an identical entry payload is idempotent (`Ok(())`), whereas attempting
    /// to overwrite an existing `entry_id` with a differing payload is rejected.
    pub fn save_changelog_entry(&self, entry: &SignedChangeLogEntry) -> Result<(), ForgeMcpError> {
        let action_json = serde_json::to_string(&entry.gate_action)?;
        let action_clean = action_json.trim_matches('"');
        let pr_number = entry.pr_number.map(u64_to_sql_i64);
        let ai_passed = i64::from(entry.ai_council_passed);
        let payload_json = serde_json::to_string(entry)?;

        let conn = self.lock_conn()?;
        let inserted = conn.execute(
            "INSERT INTO changelog_entries (
                 entry_id,
                 created_at_utc,
                 repo,
                 pr_number,
                 commit_sha,
                 approved_by,
                 approval_source,
                 gate_action,
                 ai_council_passed,
                 receipt_id,
                 payload_sha256,
                 payload_json
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
             ON CONFLICT(entry_id) DO NOTHING",
            params![
                entry.entry_id,
                entry.created_at_utc,
                entry.repo,
                pr_number,
                entry.commit_sha,
                entry.approved_by,
                entry.approval_source,
                action_clean,
                ai_passed,
                entry.receipt_id,
                entry.payload_sha256,
                payload_json,
            ],
        )?;
        if inserted == 0 {
            let existing: Option<String> = conn
                .query_row(
                    "SELECT payload_json FROM changelog_entries WHERE entry_id = ?1",
                    params![entry.entry_id],
                    |row| row.get(0),
                )
                .optional()?;
            if existing.as_deref() != Some(payload_json.as_str()) {
                return Err(ForgeMcpError::InvalidInput(format!(
                    "append-only violation: refusing to overwrite existing changelog entry `{}` with differing payload",
                    entry.entry_id
                )));
            }
        }
        Ok(())
    }

    /// Retrieves a [`SignedChangeLogEntry`] by `entry_id` if present.
    pub fn get_changelog_entry(
        &self,
        entry_id: &str,
    ) -> Result<Option<SignedChangeLogEntry>, ForgeMcpError> {
        let conn = self.lock_conn()?;
        let raw: Option<String> = conn
            .query_row(
                "SELECT payload_json FROM changelog_entries WHERE entry_id = ?1",
                params![entry_id],
                |row| row.get(0),
            )
            .optional()?;
        match raw {
            Some(json) => Ok(Some(serde_json::from_str::<SignedChangeLogEntry>(&json)?)),
            None => Ok(None),
        }
    }

    /// Lists up to `limit` most recent signed change-log entries (newest first).
    pub fn list_changelog_entries(
        &self,
        limit: usize,
    ) -> Result<Vec<SignedChangeLogEntry>, ForgeMcpError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let sql_limit = usize_to_sql_i64(limit);
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT payload_json
             FROM changelog_entries
             ORDER BY created_at_utc DESC, rowid DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![sql_limit], |row| row.get::<_, String>(0))?;

        let mut out = Vec::new();
        for row in rows {
            let raw = row?;
            out.push(serde_json::from_str::<SignedChangeLogEntry>(&raw)?);
        }
        Ok(out)
    }

    /// Records (or updates) a human approval/rejection decision for `(repo, pr_number, commit_sha)`.
    pub fn record_pr_approval(&self, approval: &PrApprovalRecord) -> Result<(), ForgeMcpError> {
        let pr_sql = u64_to_sql_i64(approval.pr_number);
        let approved_sql = i64::from(approval.approved);
        let payload_json = serde_json::to_string(approval)?;

        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO pr_approvals (
                 repo,
                 pr_number,
                 commit_sha,
                 actor_handle,
                 approved,
                 source,
                 recorded_at_utc,
                 payload_json
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(repo, pr_number, commit_sha) DO UPDATE SET
                 actor_handle    = excluded.actor_handle,
                 approved        = excluded.approved,
                 source          = excluded.source,
                 recorded_at_utc = excluded.recorded_at_utc,
                 payload_json    = excluded.payload_json",
            params![
                approval.repo,
                pr_sql,
                approval.commit_sha,
                approval.actor_handle,
                approved_sql,
                approval.source,
                approval.recorded_at_utc,
                payload_json,
            ],
        )?;
        Ok(())
    }

    /// Retrieves the recorded approval decision for `(repo, pr_number, commit_sha)` if present.
    pub fn get_pr_approval(
        &self,
        repo: &str,
        pr_number: u64,
        commit_sha: &str,
    ) -> Result<Option<PrApprovalRecord>, ForgeMcpError> {
        let pr_sql = u64_to_sql_i64(pr_number);
        let conn = self.lock_conn()?;
        let raw: Option<String> = conn
            .query_row(
                "SELECT payload_json
                 FROM pr_approvals
                 WHERE repo = ?1 AND pr_number = ?2 AND commit_sha = ?3",
                params![repo, pr_sql, commit_sha],
                |row| row.get(0),
            )
            .optional()?;
        match raw {
            Some(json) => Ok(Some(serde_json::from_str::<PrApprovalRecord>(&json)?)),
            None => Ok(None),
        }
    }

    /// Lists up to `limit` most recent recorded PR approval/rejection decisions across all repositories and PRs (newest first).
    pub fn list_pr_approvals(&self, limit: usize) -> Result<Vec<PrApprovalRecord>, ForgeMcpError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let sql_limit = usize_to_sql_i64(limit);
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT payload_json
             FROM pr_approvals
             ORDER BY recorded_at_utc DESC, rowid DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![sql_limit], |row| row.get::<_, String>(0))?;

        let mut out = Vec::new();
        for row in rows {
            let raw = row?;
            out.push(serde_json::from_str::<PrApprovalRecord>(&raw)?);
        }
        Ok(out)
    }

    /// Lists all recorded approval decisions across commits for `(repo, pr_number)`.
    pub fn list_pr_approvals_for_pr(
        &self,
        repo: &str,
        pr_number: u64,
    ) -> Result<Vec<PrApprovalRecord>, ForgeMcpError> {
        let pr_sql = u64_to_sql_i64(pr_number);
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT payload_json
             FROM pr_approvals
             WHERE repo = ?1 AND pr_number = ?2
             ORDER BY recorded_at_utc DESC, rowid DESC",
        )?;
        let rows = stmt.query_map(params![repo, pr_sql], |row| row.get::<_, String>(0))?;

        let mut out = Vec::new();
        for row in rows {
            let raw = row?;
            out.push(serde_json::from_str::<PrApprovalRecord>(&raw)?);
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
