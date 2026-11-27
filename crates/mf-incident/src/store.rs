//! SQLite WAL persistence store for pre-incident [`GoldenSnapshotEntry`] catalogs
//! and [`IncidentReport`] reproduction/fix-proof records.

use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use chrono::{DateTime, Utc};
use mf_protocol::{GoldenSnapshotEntry, IncidentReport};
use rusqlite::{params, Connection, OptionalExtension};

use crate::IncidentError;

/// Thread-safe SQLite WAL store managing golden snapshots and incident reports.
pub struct IncidentStore {
    conn: Mutex<Connection>,
}

impl std::fmt::Debug for IncidentStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IncidentStore").finish_non_exhaustive()
    }
}

impl IncidentStore {
    /// Opens (or creates) a file-backed SQLite store at `path` with `PRAGMA journal_mode=WAL;`.
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self, IncidentError> {
        let path_ref = path.as_ref();
        if let Some(parent) = path_ref.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let conn = Connection::open(path_ref)?;
        Self::from_connection(conn)
    }

    /// Opens an ephemeral in-memory SQLite store initialized with the incident schema.
    pub fn open_in_memory() -> Result<Self, IncidentError> {
        let conn = Connection::open_in_memory()?;
        Self::from_connection(conn)
    }

    fn from_connection(conn: Connection) -> Result<Self, IncidentError> {
        conn.busy_timeout(Duration::from_millis(5_000))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             PRAGMA foreign_keys=ON;

             CREATE TABLE IF NOT EXISTS golden_snapshots (
                 snapshot_id      TEXT PRIMARY KEY,
                 created_at_utc   TEXT NOT NULL,
                 created_epoch_ms INTEGER NOT NULL,
                 path             TEXT NOT NULL,
                 commit_sha       TEXT NOT NULL,
                 payload_json     TEXT NOT NULL
             );

             CREATE INDEX IF NOT EXISTS idx_golden_snapshots_created
                 ON golden_snapshots(created_epoch_ms ASC, snapshot_id ASC);

             CREATE TABLE IF NOT EXISTS incidents (
                 incident_id        TEXT PRIMARY KEY,
                 triggered_at_utc   TEXT NOT NULL,
                 triggered_epoch_ms INTEGER NOT NULL,
                 service            TEXT NOT NULL,
                 status             TEXT NOT NULL,
                 receipt_id         TEXT,
                 payload_json       TEXT NOT NULL
             );

             CREATE INDEX IF NOT EXISTS idx_incidents_triggered
                 ON incidents(triggered_epoch_ms DESC, incident_id DESC);",
        )?;

        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn lock_conn(&self) -> Result<MutexGuard<'_, Connection>, IncidentError> {
        self.conn
            .lock()
            .map_err(|e| IncidentError::LockPoisoned(e.to_string()))
    }

    /// Queries the active SQLite `journal_mode` (returns `"wal"` for file-backed stores).
    pub fn journal_mode(&self) -> Result<String, IncidentError> {
        let conn = self.lock_conn()?;
        let mode: String = conn.query_row("PRAGMA journal_mode;", [], |row| row.get(0))?;
        Ok(mode.to_ascii_lowercase())
    }

    /// Registers or updates a [`GoldenSnapshotEntry`] by `snapshot_id`.
    pub fn register_snapshot(&self, snap: &GoldenSnapshotEntry) -> Result<(), IncidentError> {
        let created_epoch_ms = parse_epoch_ms_lossy(&snap.created_at_utc);
        let payload_json = serde_json::to_string(snap)?;

        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO golden_snapshots (
                 snapshot_id,
                 created_at_utc,
                 created_epoch_ms,
                 path,
                 commit_sha,
                 payload_json
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(snapshot_id) DO UPDATE SET
                 created_at_utc   = excluded.created_at_utc,
                 created_epoch_ms = excluded.created_epoch_ms,
                 path             = excluded.path,
                 commit_sha       = excluded.commit_sha,
                 payload_json     = excluded.payload_json",
            params![
                snap.snapshot_id,
                snap.created_at_utc,
                created_epoch_ms,
                snap.path,
                snap.commit_sha,
                payload_json,
            ],
        )?;
        Ok(())
    }

    /// Lists all registered [`GoldenSnapshotEntry`] items ordered chronologically.
    pub fn list_snapshots(&self) -> Result<Vec<GoldenSnapshotEntry>, IncidentError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT payload_json
             FROM golden_snapshots
             ORDER BY created_epoch_ms ASC, snapshot_id ASC",
        )?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;

        let mut out = Vec::new();
        for row in rows {
            let raw = row?;
            out.push(serde_json::from_str::<GoldenSnapshotEntry>(&raw)?);
        }
        Ok(out)
    }

    /// Saves or updates an [`IncidentReport`] by `incident_id`.
    pub fn save_incident(&self, report: &IncidentReport) -> Result<(), IncidentError> {
        let triggered_epoch_ms = parse_epoch_ms_lossy(&report.alert.triggered_at_utc);
        let status_json = serde_json::to_string(&report.status)?;
        let status_clean = status_json.trim_matches('"');
        let payload_json = serde_json::to_string(report)?;

        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO incidents (
                 incident_id,
                 triggered_at_utc,
                 triggered_epoch_ms,
                 service,
                 status,
                 receipt_id,
                 payload_json
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(incident_id) DO UPDATE SET
                 triggered_at_utc   = excluded.triggered_at_utc,
                 triggered_epoch_ms = excluded.triggered_epoch_ms,
                 service            = excluded.service,
                 status             = excluded.status,
                 receipt_id         = excluded.receipt_id,
                 payload_json       = excluded.payload_json",
            params![
                report.incident_id,
                report.alert.triggered_at_utc,
                triggered_epoch_ms,
                report.alert.service,
                status_clean,
                report.receipt_id,
                payload_json,
            ],
        )?;
        Ok(())
    }

    /// Retrieves a persisted [`IncidentReport`] by `incident_id`, or `Ok(None)` if absent.
    pub fn get_incident(&self, incident_id: &str) -> Result<Option<IncidentReport>, IncidentError> {
        let conn = self.lock_conn()?;
        let raw: Option<String> = conn
            .query_row(
                "SELECT payload_json FROM incidents WHERE incident_id = ?1",
                params![incident_id],
                |row| row.get(0),
            )
            .optional()?;
        match raw {
            Some(json) => Ok(Some(serde_json::from_str::<IncidentReport>(&json)?)),
            None => Ok(None),
        }
    }

    /// Lists up to `limit` most recent [`IncidentReport`] entries (newest first).
    pub fn list_incidents(&self, limit: usize) -> Result<Vec<IncidentReport>, IncidentError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let sql_limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT payload_json
             FROM incidents
             ORDER BY triggered_epoch_ms DESC, rowid DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![sql_limit], |row| row.get::<_, String>(0))?;

        let mut out = Vec::new();
        for row in rows {
            let raw = row?;
            out.push(serde_json::from_str::<IncidentReport>(&raw)?);
        }
        Ok(out)
    }
}

fn parse_epoch_ms_lossy(raw_rfc3339: &str) -> i64 {
    DateTime::parse_from_rfc3339(raw_rfc3339.trim())
        .map(|dt| dt.with_timezone(&Utc).timestamp_millis())
        .unwrap_or(0)
}
