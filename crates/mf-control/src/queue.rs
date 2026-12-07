//! Durable SQLite WAL job queue with atomic `IMMEDIATE`-transaction lease claiming,
//! bounded retry transitions, and crashed-worker lease reclamation.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use chrono::DateTime;
use mf_protocol::{now_utc_rfc3339, sha256_hex, ControlJob, JobKind, JobStatus};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::ControlError;

static JOB_NONCE_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Persisted worker execution summary attached when a job completes via `/api/v1/jobs/complete`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompletedJobResult {
    pub job_id: String,
    pub worker_id: String,
    pub completed_at_utc: String,
    pub result_summary: Value,
}

/// Thread-safe, crash-recoverable SQLite WAL job queue for the Makefast control plane.
pub struct JobQueue {
    conn: Mutex<Connection>,
}

impl std::fmt::Debug for JobQueue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JobQueue").finish_non_exhaustive()
    }
}

impl JobQueue {
    /// Opens (or creates) a persistent SQLite job queue at `path` configured with
    /// `PRAGMA journal_mode=WAL` and a 5,000 ms busy timeout.
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self, ControlError> {
        let path_ref = path.as_ref();
        if let Some(parent) = path_ref.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let conn = Connection::open(path_ref)?;
        Self::from_connection(conn)
    }

    /// Opens an ephemeral in-memory SQLite job queue initialized with the control schema.
    pub fn open_in_memory() -> Result<Self, ControlError> {
        let conn = Connection::open_in_memory()?;
        Self::from_connection(conn)
    }

    fn from_connection(conn: Connection) -> Result<Self, ControlError> {
        conn.busy_timeout(Duration::from_millis(5_000))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             PRAGMA foreign_keys=ON;

             CREATE TABLE IF NOT EXISTS control_jobs (
                 seq            INTEGER PRIMARY KEY AUTOINCREMENT,
                 job_id         TEXT NOT NULL UNIQUE,
                 kind           TEXT NOT NULL,
                 status         TEXT NOT NULL,
                 repo           TEXT NOT NULL,
                 pr_number      INTEGER,
                 commit_sha     TEXT NOT NULL,
                 payload_json   TEXT NOT NULL,
                 worker_id      TEXT,
                 created_at_utc TEXT NOT NULL,
                 updated_at_utc TEXT NOT NULL,
                 attempts       INTEGER NOT NULL DEFAULT 0,
                 last_error     TEXT
             );

             CREATE INDEX IF NOT EXISTS idx_control_jobs_status_seq
                 ON control_jobs(status, created_at_utc ASC, seq ASC);

             CREATE INDEX IF NOT EXISTS idx_control_jobs_status_updated
                 ON control_jobs(status, updated_at_utc ASC);

             CREATE TABLE IF NOT EXISTS control_job_results (
                 seq              INTEGER PRIMARY KEY AUTOINCREMENT,
                 job_id           TEXT NOT NULL UNIQUE,
                 worker_id        TEXT NOT NULL,
                 completed_at_utc TEXT NOT NULL,
                 result_json      TEXT NOT NULL
             );

             CREATE INDEX IF NOT EXISTS idx_control_job_results_seq
                 ON control_job_results(seq DESC);

             CREATE TABLE IF NOT EXISTS webhook_deliveries (
                 delivery_id     TEXT PRIMARY KEY,
                 received_at_utc TEXT NOT NULL,
                 job_id          TEXT
             );",
        )?;

        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn lock_conn(&self) -> Result<MutexGuard<'_, Connection>, ControlError> {
        self.conn
            .lock()
            .map_err(|e| ControlError::LockPoisoned(e.to_string()))
    }

    /// Returns the active SQLite `journal_mode` (e.g. `"wal"` for file-backed queues).
    pub fn journal_mode(&self) -> Result<String, ControlError> {
        let conn = self.lock_conn()?;
        let mode: String = conn.query_row("PRAGMA journal_mode;", [], |row| row.get(0))?;
        Ok(mode.to_ascii_lowercase())
    }

    /// Performs a lightweight liveness/readiness query (`SELECT 1`) against the SQLite queue.
    pub fn health_check(&self) -> Result<(), ControlError> {
        let conn = self.lock_conn()?;
        let val: i64 = conn.query_row("SELECT 1;", [], |row| row.get(0))?;
        if val != 1 {
            return Err(ControlError::InvalidInput(
                "unexpected SQLite health_check result".to_string(),
            ));
        }
        Ok(())
    }

    /// Atomically deduplicates a webhook delivery by `delivery_id` and enqueues a `Pending` job.
    ///
    /// Returns `Ok(Some(job))` when newly inserted, or `Ok(None)` when `delivery_id` was already seen.
    pub fn enqueue_with_delivery_id(
        &self,
        delivery_id: &str,
        kind: JobKind,
        repo: &str,
        pr_number: Option<u64>,
        commit_sha: &str,
        payload_json: &str,
    ) -> Result<Option<ControlJob>, ControlError> {
        let clean_delivery = delivery_id.trim();
        if clean_delivery.is_empty() {
            return Err(ControlError::InvalidInput(
                "delivery_id must not be empty".to_string(),
            ));
        }
        if repo.trim().is_empty() {
            return Err(ControlError::InvalidInput(
                "repo must not be empty".to_string(),
            ));
        }
        if commit_sha.trim().is_empty() {
            return Err(ControlError::InvalidInput(
                "commit_sha must not be empty".to_string(),
            ));
        }

        let now = now_utc_rfc3339();
        let nonce = JOB_NONCE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let id_material = format!(
            "{}:{}:{}:{}:{}:{}",
            job_kind_to_str(kind),
            repo,
            pr_number.unwrap_or(0),
            commit_sha,
            now,
            nonce
        );
        let job_id = format!("job-{}", &sha256_hex(id_material.as_bytes())[..16]);

        let job = ControlJob {
            job_id: job_id.clone(),
            kind,
            status: JobStatus::Pending,
            repo: repo.to_string(),
            pr_number,
            commit_sha: commit_sha.to_string(),
            payload_json: payload_json.to_string(),
            worker_id: None,
            created_at_utc: now.clone(),
            updated_at_utc: now.clone(),
            attempts: 0,
            last_error: None,
        };

        let sql_pr_number = pr_number.map(u64_to_sql_i64);
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let inserted = tx.execute(
            "INSERT OR IGNORE INTO webhook_deliveries (delivery_id, received_at_utc, job_id)
             VALUES (?1, ?2, ?3)",
            params![clean_delivery, now, job.job_id],
        )?;
        if inserted == 0 {
            tx.commit()?;
            return Ok(None);
        }

        tx.execute(
            "INSERT INTO control_jobs (
                 job_id,
                 kind,
                 status,
                 repo,
                 pr_number,
                 commit_sha,
                 payload_json,
                 worker_id,
                 created_at_utc,
                 updated_at_utc,
                 attempts,
                 last_error
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, ?8, ?9, 0, NULL)",
            params![
                job.job_id,
                job_kind_to_str(job.kind),
                job_status_to_str(job.status),
                job.repo,
                sql_pr_number,
                job.commit_sha,
                job.payload_json,
                job.created_at_utc,
                job.updated_at_utc,
            ],
        )?;
        tx.commit()?;
        Ok(Some(job))
    }

    /// Enqueues a new `Pending` job and persists it durably.
    pub fn enqueue(
        &self,
        kind: JobKind,
        repo: &str,
        pr_number: Option<u64>,
        commit_sha: &str,
        payload_json: &str,
    ) -> Result<ControlJob, ControlError> {
        if repo.trim().is_empty() {
            return Err(ControlError::InvalidInput(
                "repo must not be empty".to_string(),
            ));
        }
        if commit_sha.trim().is_empty() {
            return Err(ControlError::InvalidInput(
                "commit_sha must not be empty".to_string(),
            ));
        }

        let now = now_utc_rfc3339();
        let nonce = JOB_NONCE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let id_material = format!(
            "{}:{}:{}:{}:{}:{}",
            job_kind_to_str(kind),
            repo,
            pr_number.unwrap_or(0),
            commit_sha,
            now,
            nonce
        );
        let job_id = format!("job-{}", &sha256_hex(id_material.as_bytes())[..16]);

        let job = ControlJob {
            job_id: job_id.clone(),
            kind,
            status: JobStatus::Pending,
            repo: repo.to_string(),
            pr_number,
            commit_sha: commit_sha.to_string(),
            payload_json: payload_json.to_string(),
            worker_id: None,
            created_at_utc: now.clone(),
            updated_at_utc: now,
            attempts: 0,
            last_error: None,
        };

        let sql_pr_number = pr_number.map(u64_to_sql_i64);
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO control_jobs (
                 job_id,
                 kind,
                 status,
                 repo,
                 pr_number,
                 commit_sha,
                 payload_json,
                 worker_id,
                 created_at_utc,
                 updated_at_utc,
                 attempts,
                 last_error
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, ?8, ?9, 0, NULL)",
            params![
                job.job_id,
                job_kind_to_str(job.kind),
                job_status_to_str(job.status),
                job.repo,
                sql_pr_number,
                job.commit_sha,
                job.payload_json,
                job.created_at_utc,
                job.updated_at_utc,
            ],
        )?;

        Ok(job)
    }

    /// Atomically claims the oldest `Pending` job inside an `IMMEDIATE` SQLite transaction,
    /// incrementing `attempts`, setting `status = Running` and `worker_id = Some(worker_id)`,
    /// and updating `updated_at_utc`.
    pub fn claim_next(&self, worker_id: &str) -> Result<Option<ControlJob>, ControlError> {
        if worker_id.trim().is_empty() {
            return Err(ControlError::InvalidInput(
                "worker_id must not be empty".to_string(),
            ));
        }

        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let candidate = {
            let mut stmt = tx.prepare(
                "SELECT job_id, kind, status, repo, pr_number, commit_sha, payload_json,
                        worker_id, created_at_utc, updated_at_utc, attempts, last_error
                 FROM control_jobs
                 WHERE status = 'pending'
                 ORDER BY created_at_utc ASC, seq ASC
                 LIMIT 1",
            )?;
            stmt.query_row([], row_to_control_job).optional()?
        };

        let Some(parsed) = candidate else {
            tx.commit()?;
            return Ok(None);
        };

        let mut job = parsed?;
        let now = now_utc_rfc3339();
        job.attempts = job.attempts.saturating_add(1);
        job.status = JobStatus::Running;
        job.worker_id = Some(worker_id.to_string());
        job.updated_at_utc = now.clone();

        let updated = tx.execute(
            "UPDATE control_jobs
             SET status = 'running',
                 worker_id = ?1,
                 attempts = ?2,
                 updated_at_utc = ?3
             WHERE job_id = ?4 AND status = 'pending'",
            params![worker_id, i64::from(job.attempts), now, job.job_id],
        )?;

        if updated != 1 {
            tx.commit()?;
            return Ok(None);
        }

        tx.commit()?;
        Ok(Some(job))
    }

    /// Marks `job_id` as `Succeeded` if and only if it is currently `Running` and owned by `worker_id`.
    pub fn complete(&self, job_id: &str, worker_id: &str) -> Result<bool, ControlError> {
        self.complete_with_result(job_id, worker_id, None)
    }

    /// Marks `job_id` as `Succeeded` if and only if it is currently `Running` and owned by `worker_id`,
    /// atomically persisting an optional structured `result_summary` payload.
    pub fn complete_with_result(
        &self,
        job_id: &str,
        worker_id: &str,
        result_summary: Option<&Value>,
    ) -> Result<bool, ControlError> {
        if job_id.trim().is_empty() || worker_id.trim().is_empty() {
            return Ok(false);
        }

        let now = now_utc_rfc3339();
        let serialized_summary = result_summary.map(serde_json::to_string).transpose()?;
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let updated = tx.execute(
            "UPDATE control_jobs
             SET status = 'succeeded',
                 updated_at_utc = ?1
             WHERE job_id = ?2 AND worker_id = ?3 AND status = 'running'",
            params![now, job_id, worker_id],
        )?;
        if updated == 1 {
            if let Some(ref result_json) = serialized_summary {
                tx.execute(
                    "INSERT INTO control_job_results (
                         job_id,
                         worker_id,
                         completed_at_utc,
                         result_json
                     ) VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(job_id) DO UPDATE SET
                         worker_id = excluded.worker_id,
                         completed_at_utc = excluded.completed_at_utc,
                         result_json = excluded.result_json",
                    params![job_id, worker_id, now, result_json],
                )?;
            }
        }
        tx.commit()?;
        Ok(updated == 1)
    }

    /// Persists a completed job's `result_summary` directly (used when an external queue
    /// backend such as PostgreSQL owns the job lease transition).
    pub fn record_job_result(
        &self,
        job_id: &str,
        worker_id: &str,
        result_summary: &Value,
    ) -> Result<(), ControlError> {
        if job_id.trim().is_empty() || worker_id.trim().is_empty() {
            return Err(ControlError::InvalidInput(
                "job_id and worker_id must not be empty".to_string(),
            ));
        }

        let now = now_utc_rfc3339();
        let result_json = serde_json::to_string(result_summary)?;
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO control_job_results (
                 job_id,
                 worker_id,
                 completed_at_utc,
                 result_json
             ) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(job_id) DO UPDATE SET
                 worker_id = excluded.worker_id,
                 completed_at_utc = excluded.completed_at_utc,
                 result_json = excluded.result_json",
            params![job_id, worker_id, now, result_json],
        )?;
        Ok(())
    }

    /// Retrieves a single persisted [`CompletedJobResult`] by `job_id`, if present.
    pub fn get_job_result(&self, job_id: &str) -> Result<Option<CompletedJobResult>, ControlError> {
        let conn = self.lock_conn()?;
        let row_opt = conn
            .query_row(
                "SELECT job_id, worker_id, completed_at_utc, result_json
                 FROM control_job_results
                 WHERE job_id = ?1",
                params![job_id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                },
            )
            .optional()?;
        match row_opt {
            Some((job_id, worker_id, completed_at_utc, result_json)) => {
                let result_summary: Value = serde_json::from_str(&result_json)?;
                Ok(Some(CompletedJobResult {
                    job_id,
                    worker_id,
                    completed_at_utc,
                    result_summary,
                }))
            }
            None => Ok(None),
        }
    }

    /// Lists up to `limit` persisted [`CompletedJobResult`] records ordered from newest to oldest.
    pub fn list_job_results(&self, limit: usize) -> Result<Vec<CompletedJobResult>, ControlError> {
        if limit == 0 {
            return Ok(Vec::new());
        }

        let sql_limit = usize_to_sql_i64(limit);
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT job_id, worker_id, completed_at_utc, result_json
             FROM control_job_results
             ORDER BY seq DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![sql_limit], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (job_id, worker_id, completed_at_utc, result_json) = row?;
            let result_summary: Value = serde_json::from_str(&result_json)?;
            out.push(CompletedJobResult {
                job_id,
                worker_id,
                completed_at_utc,
                result_summary,
            });
        }
        Ok(out)
    }

    /// Records a job execution failure for `worker_id`.
    ///
    /// Transitions the job back to `Pending` (clearing `worker_id`) when `attempts < max_attempts`,
    /// or permanently to `Failed` when `attempts >= max_attempts`.
    pub fn fail(
        &self,
        job_id: &str,
        worker_id: &str,
        error_msg: &str,
        max_attempts: u32,
    ) -> Result<JobStatus, ControlError> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let existing: Option<(String, Option<String>, i64)> = tx
            .query_row(
                "SELECT status, worker_id, attempts FROM control_jobs WHERE job_id = ?1",
                params![job_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;

        let Some((status_raw, current_worker, attempts_raw)) = existing else {
            return Err(ControlError::NotFound(format!("job not found: {job_id}")));
        };

        let status = job_status_from_str(&status_raw)?;
        if status != JobStatus::Running || current_worker.as_deref() != Some(worker_id) {
            return Err(ControlError::Unauthorized(format!(
                "job `{job_id}` is not leased by worker `{worker_id}`"
            )));
        }

        let attempts = u32::try_from(attempts_raw.max(0)).unwrap_or(u32::MAX);
        let (next_status, next_worker) = if attempts < max_attempts {
            (JobStatus::Pending, None)
        } else {
            (JobStatus::Failed, Some(worker_id))
        };

        let now = now_utc_rfc3339();
        tx.execute(
            "UPDATE control_jobs
             SET status = ?1,
                 worker_id = ?2,
                 last_error = ?3,
                 updated_at_utc = ?4
             WHERE job_id = ?5",
            params![
                job_status_to_str(next_status),
                next_worker,
                error_msg,
                now,
                job_id
            ],
        )?;

        tx.commit()?;
        Ok(next_status)
    }

    /// Reclaims `Running` worker leases whose `updated_at_utc` is older than `older_than_utc`,
    /// returning stale jobs to `Pending` if `attempts < max_attempts` or `Failed` otherwise.
    pub fn reclaim_stale_leases(
        &self,
        older_than_utc: &str,
        max_attempts: u32,
    ) -> Result<usize, ControlError> {
        let parsed_cutoff = DateTime::parse_from_rfc3339(older_than_utc).ok();

        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let running_rows: Vec<(String, i64, String)> = {
            let mut stmt = tx.prepare(
                "SELECT job_id, attempts, updated_at_utc
                 FROM control_jobs
                 WHERE status = 'running'",
            )?;
            let mapped = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?;
            let mut collected = Vec::new();
            for item in mapped {
                collected.push(item?);
            }
            collected
        };

        let now = now_utc_rfc3339();
        let mut reclaimed = 0usize;

        for (job_id, attempts_raw, updated_at_utc) in running_rows {
            let is_stale = match (
                DateTime::parse_from_rfc3339(&updated_at_utc).ok(),
                parsed_cutoff,
            ) {
                (Some(updated_dt), Some(cutoff_dt)) => updated_dt < cutoff_dt,
                _ => updated_at_utc.as_str() < older_than_utc,
            };

            if !is_stale {
                continue;
            }

            let attempts = u32::try_from(attempts_raw.max(0)).unwrap_or(u32::MAX);
            let (next_status, reason) = if attempts < max_attempts {
                (
                    JobStatus::Pending,
                    "reclaimed stale running worker lease for retry",
                )
            } else {
                (
                    JobStatus::Failed,
                    "reclaimed stale running worker lease; max_attempts exhausted",
                )
            };

            let changed = tx.execute(
                "UPDATE control_jobs
                 SET status = ?1,
                     worker_id = NULL,
                     last_error = COALESCE(last_error, ?2),
                     updated_at_utc = ?3
                 WHERE job_id = ?4 AND status = 'running'",
                params![job_status_to_str(next_status), reason, now, job_id],
            )?;

            reclaimed += changed;
        }

        tx.commit()?;
        Ok(reclaimed)
    }

    /// Retrieves a single `ControlJob` by `job_id` if present.
    pub fn get_job(&self, job_id: &str) -> Result<Option<ControlJob>, ControlError> {
        let conn = self.lock_conn()?;
        let res = conn
            .query_row(
                "SELECT job_id, kind, status, repo, pr_number, commit_sha, payload_json,
                        worker_id, created_at_utc, updated_at_utc, attempts, last_error
                 FROM control_jobs
                 WHERE job_id = ?1",
                params![job_id],
                row_to_control_job,
            )
            .optional()?;
        match res {
            Some(parsed) => Ok(Some(parsed?)),
            None => Ok(None),
        }
    }

    /// Lists up to `limit` jobs ordered from newest to oldest.
    pub fn list_jobs(&self, limit: usize) -> Result<Vec<ControlJob>, ControlError> {
        if limit == 0 {
            return Ok(Vec::new());
        }

        let sql_limit = usize_to_sql_i64(limit);
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT job_id, kind, status, repo, pr_number, commit_sha, payload_json,
                    worker_id, created_at_utc, updated_at_utc, attempts, last_error
             FROM control_jobs
             ORDER BY seq DESC
             LIMIT ?1",
        )?;

        let rows = stmt.query_map(params![sql_limit], row_to_control_job)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }
}

fn row_to_control_job(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<ControlJob, ControlError>> {
    let job_id: String = row.get(0)?;
    let kind_raw: String = row.get(1)?;
    let status_raw: String = row.get(2)?;
    let repo: String = row.get(3)?;
    let pr_number_raw: Option<i64> = row.get(4)?;
    let commit_sha: String = row.get(5)?;
    let payload_json: String = row.get(6)?;
    let worker_id: Option<String> = row.get(7)?;
    let created_at_utc: String = row.get(8)?;
    let updated_at_utc: String = row.get(9)?;
    let attempts_raw: i64 = row.get(10)?;
    let last_error: Option<String> = row.get(11)?;

    let parse = || -> Result<ControlJob, ControlError> {
        let kind = job_kind_from_str(&kind_raw)?;
        let status = job_status_from_str(&status_raw)?;
        let pr_number = pr_number_raw
            .map(|n| {
                u64::try_from(n).map_err(|_| {
                    ControlError::InvalidInput(format!("negative pr_number in sqlite: {n}"))
                })
            })
            .transpose()?;
        let attempts = u32::try_from(attempts_raw.max(0)).unwrap_or(u32::MAX);

        Ok(ControlJob {
            job_id,
            kind,
            status,
            repo,
            pr_number,
            commit_sha,
            payload_json,
            worker_id,
            created_at_utc,
            updated_at_utc,
            attempts,
            last_error,
        })
    };

    Ok(parse())
}

fn job_kind_to_str(kind: JobKind) -> &'static str {
    match kind {
        JobKind::PrProof => "pr_proof",
        JobKind::MergeGroupProof => "merge_group_proof",
        JobKind::IncidentRepro => "incident_repro",
    }
}

fn job_kind_from_str(raw: &str) -> Result<JobKind, ControlError> {
    match raw {
        "pr_proof" => Ok(JobKind::PrProof),
        "merge_group_proof" => Ok(JobKind::MergeGroupProof),
        "incident_repro" => Ok(JobKind::IncidentRepro),
        other => Err(ControlError::InvalidInput(format!(
            "unknown JobKind in sqlite: {other}"
        ))),
    }
}

fn job_status_to_str(status: JobStatus) -> &'static str {
    match status {
        JobStatus::Pending => "pending",
        JobStatus::Running => "running",
        JobStatus::Succeeded => "succeeded",
        JobStatus::Failed => "failed",
    }
}

fn job_status_from_str(raw: &str) -> Result<JobStatus, ControlError> {
    match raw {
        "pending" => Ok(JobStatus::Pending),
        "running" => Ok(JobStatus::Running),
        "succeeded" => Ok(JobStatus::Succeeded),
        "failed" => Ok(JobStatus::Failed),
        other => Err(ControlError::InvalidInput(format!(
            "unknown JobStatus in sqlite: {other}"
        ))),
    }
}

fn u64_to_sql_i64(val: u64) -> i64 {
    i64::try_from(val).unwrap_or(i64::MAX)
}

fn usize_to_sql_i64(val: usize) -> i64 {
    i64::try_from(val).unwrap_or(i64::MAX)
}
