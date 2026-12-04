//! Forge-agnostic speculative bisecting Merge Queue backed by SQLite WAL.
//!
//! Proves the full speculative cumulative train `[PR_1..PR_N]` in 1 check on the happy
//! path, and uses `O(log N)` binary-search bisection over prefixes `[PR_1..PR_mid]` on
//! failure to isolate and evict only culprit regressing PRs while merging healthy PRs.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use mf_protocol::{now_utc_rfc3339, MergeQueueEntryStatus, MergeQueueItem};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};

use crate::error::RolloutError;

/// Structured summary returned by [`SpeculativeMergeQueue::evaluate_batch_with_bisection_report`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MergeQueueBisectionReport {
    pub items: Vec<MergeQueueItem>,
    pub merged_prs: Vec<u64>,
    pub evicted_prs: Vec<u64>,
    pub evaluations_run: usize,
}

/// Durable, forge-agnostic speculative merge queue with `O(log N)` binary-search bisection.
pub struct SpeculativeMergeQueue {
    conn: Mutex<Connection>,
}

impl std::fmt::Debug for SpeculativeMergeQueue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpeculativeMergeQueue")
            .finish_non_exhaustive()
    }
}

impl SpeculativeMergeQueue {
    /// Opens (or creates) a SQLite WAL-backed speculative merge queue at `path`.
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

    /// Opens an ephemeral in-memory SQLite merge queue initialized with the queue schema.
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

             CREATE TABLE IF NOT EXISTS merge_queue_entries (
                 seq             INTEGER PRIMARY KEY AUTOINCREMENT,
                 pr_number       INTEGER NOT NULL UNIQUE,
                 commit_sha      TEXT NOT NULL,
                 author          TEXT NOT NULL,
                 status          TEXT NOT NULL,
                 eviction_reason TEXT,
                 enqueued_at_utc TEXT NOT NULL,
                 updated_at_utc  TEXT NOT NULL
             );

             CREATE INDEX IF NOT EXISTS idx_merge_queue_status_seq
                 ON merge_queue_entries(status, seq ASC);",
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

    /// Returns the active SQLite `journal_mode` (e.g. `"wal"` for file-backed queues).
    pub fn journal_mode(&self) -> Result<String, RolloutError> {
        let conn = self.lock_conn()?;
        let mode: String = conn.query_row("PRAGMA journal_mode;", [], |row| row.get(0))?;
        Ok(mode.to_ascii_lowercase())
    }

    /// Enqueues a pull request into the speculative merge queue with `Queued` status.
    pub fn enqueue(
        &self,
        pr_number: u64,
        commit_sha: &str,
        author: &str,
    ) -> Result<MergeQueueItem, RolloutError> {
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
        let author_trimmed = author.trim();
        if author_trimmed.is_empty() {
            return Err(RolloutError::InvalidInput(
                "author must not be empty".to_string(),
            ));
        }

        let now = now_utc_rfc3339();
        let status_str = status_to_str(MergeQueueEntryStatus::Queued);
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO merge_queue_entries (
                 pr_number, commit_sha, author, status, eviction_reason, enqueued_at_utc, updated_at_utc
             ) VALUES (?1, ?2, ?3, ?4, NULL, ?5, ?5)
             ON CONFLICT(pr_number) DO UPDATE SET
                 commit_sha = excluded.commit_sha,
                 author = excluded.author,
                 status = excluded.status,
                 eviction_reason = NULL,
                 updated_at_utc = excluded.updated_at_utc",
            params![
                pr_number as i64,
                sha_trimmed,
                author_trimmed,
                status_str,
                now
            ],
        )?;

        Ok(MergeQueueItem {
            pr_number,
            commit_sha: sha_trimmed.to_string(),
            author: author_trimmed.to_string(),
            status: MergeQueueEntryStatus::Queued,
            eviction_reason: None,
        })
    }

    /// Lists all merge queue entries in FIFO enqueue order.
    pub fn list(&self) -> Result<Vec<MergeQueueItem>, RolloutError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT pr_number, commit_sha, author, status, eviction_reason
             FROM merge_queue_entries
             ORDER BY seq ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            let pr_i64: i64 = row.get(0)?;
            let commit_sha: String = row.get(1)?;
            let author: String = row.get(2)?;
            let status_raw: String = row.get(3)?;
            let eviction_reason: Option<String> = row.get(4)?;
            Ok((pr_i64, commit_sha, author, status_raw, eviction_reason))
        })?;

        let mut items = Vec::new();
        for row in rows {
            let (pr_i64, commit_sha, author, status_raw, eviction_reason) = row?;
            items.push(MergeQueueItem {
                pr_number: pr_i64 as u64,
                commit_sha,
                author,
                status: str_to_status(&status_raw)?,
                eviction_reason,
            });
        }
        Ok(items)
    }

    /// Evaluates the active speculative batch (`Queued` / `Speculating` PRs):
    /// - Runs `run_batch_proof` against the full cumulative train `[PR_1..PR_N]` first (`1` check
    ///   in the happy path).
    /// - On failure, performs `O(log N)` binary-search bisection over prefixes `[PR_1..PR_mid]`
    ///   to isolate the *first* regressing PR, marks it [`MergeQueueEntryStatus::EvictedRegression`]
    ///   with a diagnostic reason, removes it from the active prefix, and continues proving the
    ///   remaining healthy PRs.
    pub fn evaluate_batch_with_bisection<F>(
        &self,
        mut run_batch_proof: F,
    ) -> Result<Vec<MergeQueueItem>, RolloutError>
    where
        F: FnMut(&[MergeQueueItem]) -> bool,
    {
        let mut active: Vec<MergeQueueItem> = self
            .list()?
            .into_iter()
            .filter(|item| {
                matches!(
                    item.status,
                    MergeQueueEntryStatus::Queued | MergeQueueEntryStatus::Speculating
                )
            })
            .collect();

        if active.is_empty() {
            return self.list();
        }

        let original_order: Vec<u64> = active.iter().map(|i| i.pr_number).collect();

        // Transition all active candidates to `Speculating` before running batch proofs.
        for item in &mut active {
            item.status = MergeQueueEntryStatus::Speculating;
            item.eviction_reason = None;
            self.update_entry_status(item.pr_number, item.status, None)?;
        }

        let mut finalized: BTreeMap<u64, MergeQueueItem> = BTreeMap::new();
        // `healthy_prefix_len` tracks how many leading items in `active` are already proven good!
        let mut healthy_prefix_len: usize = 0;

        while healthy_prefix_len < active.len() {
            // 1. Optimistically test the entire remaining cumulative train.
            if run_batch_proof(&active) {
                break;
            }

            // 2. Binary-search bisection over `healthy_prefix_len .. active.len() - 1`
            //    Invariant: `active[..lo]` is proven healthy; `active[..=hi]` failed.
            let mut lo = healthy_prefix_len;
            let mut hi = active.len() - 1;
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                if run_batch_proof(&active[..=mid]) {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }

            let culprit_idx = lo;
            let mut culprit = active.remove(culprit_idx);
            let reason = if culprit_idx == 0 {
                format!(
                    "isolated by speculative bisection: head PR #{} ({}) failed batch proof",
                    culprit.pr_number, culprit.commit_sha
                )
            } else {
                let prev_pr = active[culprit_idx - 1].pr_number;
                format!(
                    "isolated by speculative bisection: cumulative prefix through PR #{} ({}) failed while prefix through PR #{} passed",
                    culprit.pr_number, culprit.commit_sha, prev_pr
                )
            };

            culprit.status = MergeQueueEntryStatus::EvictedRegression;
            culprit.eviction_reason = Some(reason.clone());
            self.update_entry_status(culprit.pr_number, culprit.status, Some(&reason))?;
            finalized.insert(culprit.pr_number, culprit);

            // Every item in `active[..culprit_idx]` was already proven good during bisection!
            healthy_prefix_len = culprit_idx;
        }

        // All remaining items in `active[..healthy_prefix_len]` passed cumulative batch proof.
        for mut healthy in active {
            healthy.status = MergeQueueEntryStatus::ReadyToMerge;
            healthy.eviction_reason = None;
            self.update_entry_status(healthy.pr_number, healthy.status, None)?;
            finalized.insert(healthy.pr_number, healthy);
        }

        let mut results = Vec::with_capacity(original_order.len());
        for pr_num in original_order {
            if let Some(item) = finalized.remove(&pr_num) {
                results.push(item);
            }
        }
        Ok(results)
    }

    /// Evaluates the active speculative batch using [`Self::evaluate_batch_with_bisection`]
    /// and returns a structured [`MergeQueueBisectionReport`] capturing `merged_prs`,
    /// `evicted_prs`, and exact `evaluations_run` count.
    pub fn evaluate_batch_with_bisection_report<F>(
        &self,
        mut run_batch_proof: F,
    ) -> Result<MergeQueueBisectionReport, RolloutError>
    where
        F: FnMut(&[MergeQueueItem]) -> bool,
    {
        let mut evaluations_run = 0usize;
        let items = self.evaluate_batch_with_bisection(|batch| {
            evaluations_run += 1;
            run_batch_proof(batch)
        })?;
        let merged_prs = items
            .iter()
            .filter(|i| i.status == MergeQueueEntryStatus::ReadyToMerge)
            .map(|i| i.pr_number)
            .collect();
        let evicted_prs = items
            .iter()
            .filter(|i| i.status == MergeQueueEntryStatus::EvictedRegression)
            .map(|i| i.pr_number)
            .collect();
        Ok(MergeQueueBisectionReport {
            items,
            merged_prs,
            evicted_prs,
            evaluations_run,
        })
    }

    fn update_entry_status(
        &self,
        pr_number: u64,
        status: MergeQueueEntryStatus,
        eviction_reason: Option<&str>,
    ) -> Result<(), RolloutError> {
        let conn = self.lock_conn()?;
        let now = now_utc_rfc3339();
        conn.execute(
            "UPDATE merge_queue_entries
             SET status = ?1, eviction_reason = ?2, updated_at_utc = ?3
             WHERE pr_number = ?4",
            params![
                status_to_str(status),
                eviction_reason,
                now,
                pr_number as i64
            ],
        )?;
        Ok(())
    }
}

fn status_to_str(status: MergeQueueEntryStatus) -> &'static str {
    match status {
        MergeQueueEntryStatus::Queued => "queued",
        MergeQueueEntryStatus::Speculating => "speculating",
        MergeQueueEntryStatus::ReadyToMerge => "ready_to_merge",
        MergeQueueEntryStatus::EvictedRegression => "evicted_regression",
    }
}

fn str_to_status(raw: &str) -> Result<MergeQueueEntryStatus, RolloutError> {
    match raw {
        "queued" => Ok(MergeQueueEntryStatus::Queued),
        "speculating" => Ok(MergeQueueEntryStatus::Speculating),
        "ready_to_merge" => Ok(MergeQueueEntryStatus::ReadyToMerge),
        "evicted_regression" => Ok(MergeQueueEntryStatus::EvictedRegression),
        other => Err(RolloutError::InvalidInput(format!(
            "unknown merge queue status: {other}"
        ))),
    }
}
