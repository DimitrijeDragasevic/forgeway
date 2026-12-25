//! Flaky-Test Quarantine Store (`product-plan.md §3.8`).
//!
//! SQLite WAL-backed engine tracking per-test pass/fail outcomes across base commits.
//! Automatically quarantines non-deterministic tests when the **identical `commit_sha`**
//! exhibits both `passed == true` and `passed == false` (or when Twin-Fork proof reports
//! [`FlakeVerdict::PreExistingBaseFlake`]), and separates impacted test plans into
//! blocking `must_gate_tests` vs. `quarantined_non_blocking_tests`.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use fw_protocol::{now_utc_rfc3339, FlakeVerdict};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::error::RolloutError;

/// Classification of a test's determinism state inside [`FlakyTestStore`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TestQuarantineStatus {
    Healthy,
    FailingDeterministic,
    QuarantinedFlake,
}

impl TestQuarantineStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Healthy => "healthy",
            Self::FailingDeterministic => "failing_deterministic",
            Self::QuarantinedFlake => "quarantined_flake",
        }
    }
}

/// Metadata record for a quarantined flaky test.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuarantinedTestRecord {
    pub test_id: String,
    pub language: String,
    pub status: TestQuarantineStatus,
    pub trigger_commit_sha: String,
    pub reason: String,
    pub pass_count: u64,
    pub fail_count: u64,
    pub quarantined_at_utc: String,
}

/// Result of filtering TIA-selected impacted tests against [`FlakyTestStore`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilteredTestPlan {
    pub must_gate_tests: Vec<String>,
    pub quarantined_non_blocking_tests: Vec<String>,
}

/// SQLite WAL-backed flaky-test detection and quarantine store.
pub struct FlakyTestStore {
    conn: Mutex<Connection>,
}

impl std::fmt::Debug for FlakyTestStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FlakyTestStore").finish_non_exhaustive()
    }
}

impl FlakyTestStore {
    /// Opens (or creates) a SQLite WAL-backed flaky-test quarantine store at `path`.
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

    /// Opens an ephemeral in-memory SQLite flaky-test quarantine store.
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

             CREATE TABLE IF NOT EXISTS test_observations (
                 id              INTEGER PRIMARY KEY AUTOINCREMENT,
                 test_id         TEXT NOT NULL,
                 language        TEXT NOT NULL,
                 commit_sha      TEXT NOT NULL,
                 passed          INTEGER NOT NULL,
                 observed_at_utc TEXT NOT NULL
             );

             CREATE INDEX IF NOT EXISTS idx_test_obs_lookup
                 ON test_observations(test_id, commit_sha);

             CREATE TABLE IF NOT EXISTS quarantined_tests (
                 test_id            TEXT PRIMARY KEY,
                 language           TEXT NOT NULL,
                 status             TEXT NOT NULL,
                 trigger_commit_sha TEXT NOT NULL,
                 reason             TEXT NOT NULL,
                 quarantined_at_utc TEXT NOT NULL
             );",
        )?;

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

    /// Records a single pass/fail execution observation for `test_id` at `commit_sha`.
    ///
    /// When the **identical `commit_sha`** exhibits both `passed == true` and
    /// `passed == false`, `test_id` is automatically marked [`TestQuarantineStatus::QuarantinedFlake`].
    pub fn record_test_observation(
        &self,
        test_id: &str,
        language: &str,
        commit_sha: &str,
        passed: bool,
    ) -> Result<TestQuarantineStatus, RolloutError> {
        let norm_test = normalize_test_identifier(test_id)?;
        let norm_lang = normalize_non_empty(language, "language")?;
        let norm_sha = normalize_non_empty(commit_sha, "commit_sha")?;

        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        let now = now_utc_rfc3339();

        tx.execute(
            "INSERT INTO test_observations (test_id, language, commit_sha, passed, observed_at_utc)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![norm_test, norm_lang, norm_sha, i32::from(passed), now],
        )?;

        let (saw_pass, saw_fail): (i64, i64) = tx.query_row(
            "SELECT
                 COALESCE(MAX(CASE WHEN passed = 1 THEN 1 ELSE 0 END), 0),
                 COALESCE(MAX(CASE WHEN passed = 0 THEN 1 ELSE 0 END), 0)
             FROM test_observations
             WHERE test_id = ?1 AND commit_sha = ?2",
            params![norm_test, norm_sha],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;

        if saw_pass == 1 && saw_fail == 1 {
            let reason = format!(
                "non-deterministic pass and fail observed on identical commit `{norm_sha}`"
            );
            tx.execute(
                "INSERT INTO quarantined_tests
                     (test_id, language, status, trigger_commit_sha, reason, quarantined_at_utc)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(test_id) DO UPDATE SET
                     language = excluded.language,
                     status = excluded.status,
                     trigger_commit_sha = excluded.trigger_commit_sha,
                     reason = excluded.reason,
                     quarantined_at_utc = excluded.quarantined_at_utc",
                params![
                    norm_test,
                    norm_lang,
                    TestQuarantineStatus::QuarantinedFlake.as_str(),
                    norm_sha,
                    reason,
                    now,
                ],
            )?;
            tx.commit()?;
            return Ok(TestQuarantineStatus::QuarantinedFlake);
        }

        let already_quarantined: Option<String> = tx
            .query_row(
                "SELECT status FROM quarantined_tests WHERE test_id = ?1",
                params![norm_test],
                |row| row.get(0),
            )
            .optional()?;

        tx.commit()?;

        if already_quarantined.is_some() {
            Ok(TestQuarantineStatus::QuarantinedFlake)
        } else if passed {
            Ok(TestQuarantineStatus::Healthy)
        } else {
            Ok(TestQuarantineStatus::FailingDeterministic)
        }
    }

    /// Records a Twin-Fork [`FlakeVerdict`] outcome (`fw-browser` / Twin-Fork DeFlaker):
    /// immediately quarantines `test_id` when `verdict == FlakeVerdict::PreExistingBaseFlake`.
    pub fn record_flake_verdict(
        &self,
        test_id: &str,
        language: &str,
        commit_sha: &str,
        verdict: FlakeVerdict,
    ) -> Result<TestQuarantineStatus, RolloutError> {
        match verdict {
            FlakeVerdict::DeterministicPass => {
                self.record_test_observation(test_id, language, commit_sha, true)
            }
            FlakeVerdict::TrueCandidateRegression => {
                self.record_test_observation(test_id, language, commit_sha, false)
            }
            FlakeVerdict::PreExistingBaseFlake => {
                let norm_test = normalize_test_identifier(test_id)?;
                let norm_lang = normalize_non_empty(language, "language")?;
                let norm_sha = normalize_non_empty(commit_sha, "commit_sha")?;

                let mut conn = self.lock_conn()?;
                let tx = conn.transaction()?;
                let now = now_utc_rfc3339();

                tx.execute(
                    "INSERT INTO test_observations (test_id, language, commit_sha, passed, observed_at_utc)
                     VALUES (?1, ?2, ?3, 0, ?4)",
                    params![norm_test, norm_lang, norm_sha, now],
                )?;

                let reason = format!(
                    "Twin-Fork DeFlaker detected PreExistingBaseFlake on base commit `{norm_sha}`"
                );
                tx.execute(
                    "INSERT INTO quarantined_tests
                         (test_id, language, status, trigger_commit_sha, reason, quarantined_at_utc)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT(test_id) DO UPDATE SET
                         language = excluded.language,
                         status = excluded.status,
                         trigger_commit_sha = excluded.trigger_commit_sha,
                         reason = excluded.reason,
                         quarantined_at_utc = excluded.quarantined_at_utc",
                    params![
                        norm_test,
                        norm_lang,
                        TestQuarantineStatus::QuarantinedFlake.as_str(),
                        norm_sha,
                        reason,
                        now,
                    ],
                )?;

                tx.commit()?;
                Ok(TestQuarantineStatus::QuarantinedFlake)
            }
        }
    }

    /// Returns `true` if `test_id` is currently quarantined as a flaky test.
    pub fn is_quarantined(&self, test_id: &str) -> Result<bool, RolloutError> {
        let norm_test = normalize_test_identifier(test_id)?;
        let conn = self.lock_conn()?;
        let found: Option<i32> = conn
            .query_row(
                "SELECT 1 FROM quarantined_tests WHERE test_id = ?1",
                params![norm_test],
                |row| row.get(0),
            )
            .optional()?;
        Ok(found.is_some())
    }

    /// Returns `(pass_count, fail_count)` recorded for `(test_id, commit_sha)`.
    pub fn commit_observation_counts(
        &self,
        test_id: &str,
        commit_sha: &str,
    ) -> Result<(u64, u64), RolloutError> {
        let norm_test = normalize_test_identifier(test_id)?;
        let norm_sha = normalize_non_empty(commit_sha, "commit_sha")?;
        let conn = self.lock_conn()?;
        let (passes, fails): (i64, i64) = conn.query_row(
            "SELECT
                 COALESCE(SUM(CASE WHEN passed = 1 THEN 1 ELSE 0 END), 0),
                 COALESCE(SUM(CASE WHEN passed = 0 THEN 1 ELSE 0 END), 0)
             FROM test_observations
             WHERE test_id = ?1 AND commit_sha = ?2",
            params![norm_test, norm_sha],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        Ok((passes.max(0) as u64, fails.max(0) as u64))
    }

    /// Removes `test_id` from quarantine (e.g. after a deflake fix lands), returning `true`
    /// if a quarantine entry existed.
    pub fn release_quarantine(&self, test_id: &str) -> Result<bool, RolloutError> {
        let norm_test = normalize_test_identifier(test_id)?;
        let conn = self.lock_conn()?;
        let affected = conn.execute(
            "DELETE FROM quarantined_tests WHERE test_id = ?1",
            params![norm_test],
        )?;
        Ok(affected > 0)
    }

    /// Lists all currently quarantined flaky tests ordered deterministically by `test_id`.
    pub fn list_quarantined_tests(&self) -> Result<Vec<QuarantinedTestRecord>, RolloutError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT
                 qt.test_id,
                 qt.language,
                 qt.trigger_commit_sha,
                 qt.reason,
                 qt.quarantined_at_utc,
                 COALESCE((SELECT COUNT(*) FROM test_observations o WHERE o.test_id = qt.test_id AND o.passed = 1), 0),
                 COALESCE((SELECT COUNT(*) FROM test_observations o WHERE o.test_id = qt.test_id AND o.passed = 0), 0)
             FROM quarantined_tests qt
             ORDER BY qt.test_id ASC",
        )?;

        let rows = stmt.query_map([], |row| {
            let pass_cnt: i64 = row.get(5)?;
            let fail_cnt: i64 = row.get(6)?;
            Ok(QuarantinedTestRecord {
                test_id: row.get(0)?,
                language: row.get(1)?,
                status: TestQuarantineStatus::QuarantinedFlake,
                trigger_commit_sha: row.get(2)?,
                reason: row.get(3)?,
                quarantined_at_utc: row.get(4)?,
                pass_count: pass_cnt.max(0) as u64,
                fail_count: fail_cnt.max(0) as u64,
            })
        })?;

        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Partitions TIA `impacted_tests` into blocking `must_gate_tests` vs.
    /// `quarantined_non_blocking_tests`.
    pub fn filter_selected_tests_excluding_quarantined(
        &self,
        impacted_tests: &[String],
    ) -> Result<FilteredTestPlan, RolloutError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare("SELECT test_id FROM quarantined_tests")?;
        let quarantined_rows = stmt.query_map([], |row| row.get::<_, String>(0))?;

        let mut quarantined_set = BTreeSet::new();
        for q in quarantined_rows {
            quarantined_set.insert(q?);
        }

        let mut seen = BTreeSet::new();
        let mut must_gate_tests = Vec::new();
        let mut quarantined_non_blocking_tests = Vec::new();

        for raw_test in impacted_tests {
            let norm = normalize_test_identifier(raw_test)?;
            if !seen.insert(norm.clone()) {
                continue;
            }
            if quarantined_set.contains(&norm) {
                quarantined_non_blocking_tests.push(norm);
            } else {
                must_gate_tests.push(norm);
            }
        }

        Ok(FilteredTestPlan {
            must_gate_tests,
            quarantined_non_blocking_tests,
        })
    }
}

fn normalize_non_empty(raw: &str, field: &str) -> Result<String, RolloutError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(RolloutError::InvalidInput(format!(
            "{field} must not be empty"
        )));
    }
    Ok(trimmed.to_string())
}

fn normalize_test_identifier(raw: &str) -> Result<String, RolloutError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(RolloutError::InvalidInput(
            "test_id must not be empty".to_string(),
        ));
    }
    if trimmed.contains("::") {
        return Ok(trimmed.to_string());
    }
    let norm = trimmed
        .replace('\\', "/")
        .split('/')
        .filter(|seg| !seg.is_empty() && *seg != ".")
        .collect::<Vec<_>>()
        .join("/");
    if norm.is_empty() {
        return Err(RolloutError::InvalidInput(
            "test_id must not resolve to empty path".to_string(),
        ));
    }
    Ok(norm)
}
