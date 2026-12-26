//! Incident and canary rollback-to-PR attribution (`ReleaseFeedbackStore`).

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use fw_protocol::{now_utc_rfc3339, RiskLevel};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};

use crate::error::RolloutError;

/// Actionable review feedback hint derived from historical production incidents and
/// canary rollbacks overlapping a candidate PR's modified files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseFeedbackHint {
    pub risk_floor: RiskLevel,
    pub offending_pr_numbers: Vec<u64>,
    pub incident_ids: Vec<String>,
    pub hotspot_files: Vec<String>,
    #[serde(default)]
    pub reasons: Vec<String>,
    pub summary: String,
}

/// SQLite WAL-backed store attributing production incidents and rollbacks to the PRs and
/// source files that introduced them, raising the asymmetric risk floor on future PRs
/// touching historical incident hotspots.
pub struct ReleaseFeedbackStore {
    conn: Mutex<Connection>,
}

impl std::fmt::Debug for ReleaseFeedbackStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReleaseFeedbackStore")
            .finish_non_exhaustive()
    }
}

impl ReleaseFeedbackStore {
    /// Opens (or creates) a SQLite WAL-backed release feedback store at `path`.
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self, RolloutError> {
        let path_ref = path.as_ref();
        if let Some(parent) = path_ref.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let conn = Connection::open(path_ref)?;
        Self::from_connection(conn)
    }

    /// Opens an ephemeral in-memory SQLite release feedback store.
    pub fn open_in_memory() -> Result<Self, RolloutError> {
        let conn = Connection::open_in_memory()?;
        Self::from_connection(conn)
    }

    fn from_connection(conn: Connection) -> Result<Self, RolloutError> {
        conn.busy_timeout(Duration::from_millis(5_000))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             PRAGMA foreign_keys=ON;

             CREATE TABLE IF NOT EXISTS release_incidents (
                 id              INTEGER PRIMARY KEY AUTOINCREMENT,
                 incident_id     TEXT NOT NULL,
                 pr_number       INTEGER NOT NULL,
                 commit_sha      TEXT NOT NULL,
                 reason          TEXT NOT NULL DEFAULT '',
                 recorded_at_utc TEXT NOT NULL,
                 UNIQUE(incident_id, pr_number)
             );

             CREATE TABLE IF NOT EXISTS release_incident_files (
                 incident_row_id INTEGER NOT NULL REFERENCES release_incidents(id) ON DELETE CASCADE,
                 file_path       TEXT NOT NULL,
                 UNIQUE(incident_row_id, file_path)
             );

             CREATE INDEX IF NOT EXISTS idx_release_incident_files_path
                 ON release_incident_files(file_path);",
        )?;

        // Backwards-compatible migration for existing release-feedback.db files created
        // before the `reason` column existed.
        let mut pragma_stmt = conn.prepare("PRAGMA table_info(release_incidents)")?;
        let has_reason = pragma_stmt
            .query_map([], |row| row.get::<_, String>(1))?
            .filter_map(Result::ok)
            .any(|col| col == "reason");
        drop(pragma_stmt);
        if !has_reason {
            conn.execute(
                "ALTER TABLE release_incidents ADD COLUMN reason TEXT NOT NULL DEFAULT ''",
                [],
            )?;
        }

        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn lock_conn(&self) -> Result<MutexGuard<'_, Connection>, RolloutError> {
        self.conn
            .lock()
            .map_err(|e| RolloutError::LockPoisoned(e.to_string()))
    }

    /// Returns the active SQLite `journal_mode`.
    pub fn journal_mode(&self) -> Result<String, RolloutError> {
        let conn = self.lock_conn()?;
        let mode: String = conn.query_row("PRAGMA journal_mode;", [], |row| row.get(0))?;
        Ok(mode.to_ascii_lowercase())
    }

    /// Records a production incident or canary rollback linked to `pr_number`, `commit_sha`,
    /// and the `touched_files` changed by that PR.
    pub fn record_release_incident(
        &self,
        pr_number: u64,
        commit_sha: &str,
        incident_id: &str,
        touched_files: &[String],
    ) -> Result<(), RolloutError> {
        self.record_release_incident_with_reason(
            pr_number,
            commit_sha,
            incident_id,
            "",
            touched_files,
        )
    }

    /// Records a production incident or canary rollback with a human-readable `reason`
    /// linked to `pr_number`, `commit_sha`, and the `touched_files` changed by that PR.
    pub fn record_release_incident_with_reason(
        &self,
        pr_number: u64,
        commit_sha: &str,
        incident_id: &str,
        reason: &str,
        touched_files: &[String],
    ) -> Result<(), RolloutError> {
        if pr_number == 0 {
            return Err(RolloutError::InvalidInput(
                "pr_number must be greater than 0".to_string(),
            ));
        }
        let sha_trimmed = commit_sha.trim();
        if sha_trimmed.is_empty() {
            return Err(RolloutError::InvalidInput(
                "commit_sha must not be empty".to_string(),
            ));
        }
        let inc_trimmed = incident_id.trim();
        if inc_trimmed.is_empty() {
            return Err(RolloutError::InvalidInput(
                "incident_id must not be empty".to_string(),
            ));
        }
        let reason_trimmed = reason.trim();

        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        let now = now_utc_rfc3339();

        tx.execute(
            "INSERT INTO release_incidents (incident_id, pr_number, commit_sha, reason, recorded_at_utc)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(incident_id, pr_number) DO UPDATE SET
                 commit_sha = excluded.commit_sha,
                 reason = CASE WHEN excluded.reason <> '' THEN excluded.reason ELSE release_incidents.reason END,
                 recorded_at_utc = excluded.recorded_at_utc",
            params![inc_trimmed, pr_number as i64, sha_trimmed, reason_trimmed, now],
        )?;

        let row_id: i64 = tx.query_row(
            "SELECT id FROM release_incidents WHERE incident_id = ?1 AND pr_number = ?2",
            params![inc_trimmed, pr_number as i64],
            |row| row.get(0),
        )?;

        for raw_file in touched_files {
            let norm = normalize_file_path(raw_file);
            if !norm.is_empty() {
                tx.execute(
                    "INSERT OR IGNORE INTO release_incident_files (incident_row_id, file_path)
                     VALUES (?1, ?2)",
                    params![row_id, norm],
                )?;
            }
        }

        tx.commit()?;
        Ok(())
    }

    /// Computes the historical [`RiskLevel`] floor and sorted culprit PR numbers for
    /// `candidate_files`:
    /// - `>= 2` prior incidents on overlapping files -> [`RiskLevel::High`]
    /// - `1` prior incident on overlapping files -> [`RiskLevel::Medium`]
    /// - `0` prior incidents -> [`RiskLevel::Low`]
    pub fn historical_risk_floor_for_files(
        &self,
        candidate_files: &[String],
    ) -> Result<(RiskLevel, Vec<u64>), RolloutError> {
        let normalized: BTreeSet<String> = candidate_files
            .iter()
            .map(|f| normalize_file_path(f))
            .filter(|f| !f.is_empty())
            .collect();

        if normalized.is_empty() {
            return Ok((RiskLevel::Low, Vec::new()));
        }

        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT ri.id, ri.pr_number
             FROM release_incidents ri
             INNER JOIN release_incident_files rif ON rif.incident_row_id = ri.id
             WHERE rif.file_path = ?1",
        )?;

        let mut matched_incident_ids: BTreeSet<i64> = BTreeSet::new();
        let mut matched_prs: BTreeSet<u64> = BTreeSet::new();

        for path in &normalized {
            let rows = stmt.query_map(params![path], |row| {
                let inc_id: i64 = row.get(0)?;
                let pr_num: i64 = row.get(1)?;
                Ok((inc_id, pr_num as u64))
            })?;
            for row in rows {
                let (inc_id, pr_num) = row?;
                matched_incident_ids.insert(inc_id);
                matched_prs.insert(pr_num);
            }
        }

        let risk = match matched_incident_ids.len() {
            0 => RiskLevel::Low,
            1 => RiskLevel::Medium,
            _ => RiskLevel::High,
        };

        Ok((risk, matched_prs.into_iter().collect()))
    }

    /// Records a canary rollback event linked to its offending PR, commit SHA, and touched
    /// files so future PRs touching those hotspot files automatically receive elevated
    /// review risk hints.
    pub fn record_canary_rollback(
        &self,
        pr_number: u64,
        commit_sha: &str,
        rollback_id: &str,
        touched_files: &[String],
    ) -> Result<(), RolloutError> {
        self.record_release_incident(pr_number, commit_sha, rollback_id, touched_files)
    }

    /// Records a canary rollback event with a persisted human-readable `reason`.
    pub fn record_canary_rollback_with_reason(
        &self,
        pr_number: u64,
        commit_sha: &str,
        rollback_id: &str,
        reason: &str,
        touched_files: &[String],
    ) -> Result<(), RolloutError> {
        self.record_release_incident_with_reason(
            pr_number,
            commit_sha,
            rollback_id,
            reason,
            touched_files,
        )
    }

    /// Retrieves a structured [`ReleaseFeedbackHint`] summarizing prior incidents/rollbacks,
    /// offending PRs, overlapping hotspot files, and the resulting [`RiskLevel`] floor for
    /// future code reviews touching `candidate_files`.
    pub fn feedback_hints_for_files(
        &self,
        candidate_files: &[String],
    ) -> Result<ReleaseFeedbackHint, RolloutError> {
        let normalized: BTreeSet<String> = candidate_files
            .iter()
            .map(|f| normalize_file_path(f))
            .filter(|f| !f.is_empty())
            .collect();

        if normalized.is_empty() {
            return Ok(ReleaseFeedbackHint {
                risk_floor: RiskLevel::Low,
                offending_pr_numbers: Vec::new(),
                incident_ids: Vec::new(),
                hotspot_files: Vec::new(),
                reasons: Vec::new(),
                summary: "no prior release incidents or rollbacks on candidate files".to_string(),
            });
        }

        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT ri.id, ri.incident_id, ri.pr_number, ri.reason
             FROM release_incidents ri
             INNER JOIN release_incident_files rif ON rif.incident_row_id = ri.id
             WHERE rif.file_path = ?1",
        )?;

        let mut matched_row_ids: BTreeSet<i64> = BTreeSet::new();
        let mut matched_incidents: BTreeSet<String> = BTreeSet::new();
        let mut matched_prs: BTreeSet<u64> = BTreeSet::new();
        let mut matched_reasons: BTreeSet<String> = BTreeSet::new();
        let mut hotspot_files: BTreeSet<String> = BTreeSet::new();

        for path in &normalized {
            let rows = stmt.query_map(params![path], |row| {
                let row_id: i64 = row.get(0)?;
                let incident_id: String = row.get(1)?;
                let pr_num: i64 = row.get(2)?;
                let reason: String = row.get(3)?;
                Ok((row_id, incident_id, pr_num as u64, reason))
            })?;
            for row in rows {
                let (row_id, incident_id, pr_num, reason) = row?;
                matched_row_ids.insert(row_id);
                matched_incidents.insert(incident_id);
                matched_prs.insert(pr_num);
                if !reason.trim().is_empty() {
                    matched_reasons.insert(reason);
                }
                hotspot_files.insert(path.clone());
            }
        }

        let risk_floor = match matched_row_ids.len() {
            0 => RiskLevel::Low,
            1 => RiskLevel::Medium,
            _ => RiskLevel::High,
        };

        let offending_pr_numbers: Vec<u64> = matched_prs.into_iter().collect();
        let incident_ids: Vec<String> = matched_incidents.into_iter().collect();
        let hotspot_files: Vec<String> = hotspot_files.into_iter().collect();
        let reasons: Vec<String> = matched_reasons.into_iter().collect();

        let summary = if offending_pr_numbers.is_empty() {
            "no prior release incidents or rollbacks on candidate files".to_string()
        } else {
            let prs_fmt = offending_pr_numbers
                .iter()
                .map(|p| format!("#{p}"))
                .collect::<Vec<_>>()
                .join(", ");
            let reason_suffix = if reasons.is_empty() {
                String::new()
            } else {
                format!(" [reasons: {}]", reasons.join("; "))
            };
            format!(
                "{:?} risk floor: {} prior release incident(s)/rollback(s) ({}) from PRs {} on hotspot file(s): {}{}",
                risk_floor,
                matched_row_ids.len(),
                incident_ids.join(", "),
                prs_fmt,
                hotspot_files.join(", "),
                reason_suffix,
            )
        };

        Ok(ReleaseFeedbackHint {
            risk_floor,
            offending_pr_numbers,
            incident_ids,
            hotspot_files,
            reasons,
            summary,
        })
    }
}

fn normalize_file_path(raw: &str) -> String {
    raw.trim()
        .replace('\\', "/")
        .split('/')
        .filter(|seg| !seg.is_empty() && *seg != ".")
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rollback_reason_persists_and_migrates_legacy_schema() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("legacy-feedback.db");

        // Create a pre-migration DB lacking the `reason` column.
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE release_incidents (
                    id              INTEGER PRIMARY KEY AUTOINCREMENT,
                    incident_id     TEXT NOT NULL,
                    pr_number       INTEGER NOT NULL,
                    commit_sha      TEXT NOT NULL,
                    recorded_at_utc TEXT NOT NULL,
                    UNIQUE(incident_id, pr_number)
                );
                CREATE TABLE release_incident_files (
                    incident_row_id INTEGER NOT NULL REFERENCES release_incidents(id) ON DELETE CASCADE,
                    file_path       TEXT NOT NULL,
                    UNIQUE(incident_row_id, file_path)
                );",
            )
            .unwrap();
        }

        let store = ReleaseFeedbackStore::open(&db_path).unwrap();
        store
            .record_canary_rollback_with_reason(
                42,
                "abc1234",
                "rollback-checkout-pr42",
                "p99 spiked > 2.5x",
                &["src/checkout.rs".to_string()],
            )
            .unwrap();

        let hint = store
            .feedback_hints_for_files(&["src/checkout.rs".to_string()])
            .unwrap();
        assert_eq!(hint.risk_floor, RiskLevel::Medium);
        assert_eq!(hint.offending_pr_numbers, vec![42]);
        assert_eq!(hint.reasons, vec!["p99 spiked > 2.5x".to_string()]);
        assert!(hint.summary.contains("p99 spiked > 2.5x"));
    }
}
