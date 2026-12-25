//! Forge-agnostic speculative bisecting Merge Queue backed by SQLite WAL.
//!
//! Proves the full speculative cumulative train `[PR_1..PR_N]` in 1 check on the happy
//! path, and uses `O(log N)` binary-search bisection over prefixes `[PR_1..PR_mid]` on
//! failure to isolate and evict only culprit regressing PRs while merging healthy PRs.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use fw_protocol::{now_utc_rfc3339, MergeQueueEntryStatus, MergeQueueItem};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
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

/// Pinpointed 2-way semantic merge interaction where both `earlier_pr` and `evicted_pr` pass
/// individually on `main`, yet their combined speculative state violates an invariant or test.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairwiseSemanticConflict {
    pub earlier_pr: u64,
    pub evicted_pr: u64,
}

/// Extended report returned by [`SpeculativeMergeQueue::evaluate_batch_with_pairwise_bisection_report`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairwiseMergeQueueBisectionReport {
    pub items: Vec<MergeQueueItem>,
    pub merged_prs: Vec<u64>,
    pub evicted_prs: Vec<u64>,
    pub semantic_conflicts: Vec<PairwiseSemanticConflict>,
    pub evaluations_run: usize,
}

/// Durable, forge-agnostic speculative merge queue with `O(log N)` binary-search bisection.
pub struct SpeculativeMergeQueue {
    conn: Mutex<Connection>,
    /// Serializes concurrent speculative batch evaluators so two evaluators cannot race
    /// over the same `Speculating` PRs.
    eval_lock: Mutex<()>,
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
            eval_lock: Mutex::new(()),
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
    ///
    /// Re-enqueue semantics:
    /// - Already `ReadyToMerge` or `Speculating`: preserved untouched (never reset back to
    ///   `Queued`, FIFO position preserved).
    /// - Already `Queued`: updates `commit_sha`/`author`/`updated_at_utc` in place while
    ///   preserving original FIFO ordering (`seq` and `enqueued_at_utc`).
    /// - Previously `EvictedRegression`: moves the PR to the tail of the FIFO queue with a
    ///   fresh `seq` and `enqueued_at_utc` so evicted PRs cannot jump ahead of queued PRs.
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
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let existing: Option<(String, String, String, Option<String>)> = tx
            .query_row(
                "SELECT commit_sha, author, status, eviction_reason
                 FROM merge_queue_entries
                 WHERE pr_number = ?1",
                params![pr_number as i64],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;

        let item = match existing {
            Some((existing_sha, existing_author, existing_status_raw, existing_reason)) => {
                let existing_status = str_to_status(&existing_status_raw)?;
                match existing_status {
                    MergeQueueEntryStatus::ReadyToMerge | MergeQueueEntryStatus::Speculating => {
                        MergeQueueItem {
                            pr_number,
                            commit_sha: existing_sha,
                            author: existing_author,
                            status: existing_status,
                            eviction_reason: existing_reason,
                        }
                    }
                    MergeQueueEntryStatus::Queued => {
                        tx.execute(
                            "UPDATE merge_queue_entries
                             SET commit_sha = ?1, author = ?2, updated_at_utc = ?3
                             WHERE pr_number = ?4",
                            params![sha_trimmed, author_trimmed, now, pr_number as i64],
                        )?;
                        MergeQueueItem {
                            pr_number,
                            commit_sha: sha_trimmed.to_string(),
                            author: author_trimmed.to_string(),
                            status: MergeQueueEntryStatus::Queued,
                            eviction_reason: None,
                        }
                    }
                    MergeQueueEntryStatus::EvictedRegression => {
                        // Re-enqueuing an evicted PR places it at the tail of the FIFO queue.
                        tx.execute(
                            "DELETE FROM merge_queue_entries WHERE pr_number = ?1",
                            params![pr_number as i64],
                        )?;
                        tx.execute(
                            "INSERT INTO merge_queue_entries (
                                 pr_number, commit_sha, author, status, eviction_reason, enqueued_at_utc, updated_at_utc
                             ) VALUES (?1, ?2, ?3, ?4, NULL, ?5, ?5)",
                            params![
                                pr_number as i64,
                                sha_trimmed,
                                author_trimmed,
                                status_str,
                                now
                            ],
                        )?;
                        MergeQueueItem {
                            pr_number,
                            commit_sha: sha_trimmed.to_string(),
                            author: author_trimmed.to_string(),
                            status: MergeQueueEntryStatus::Queued,
                            eviction_reason: None,
                        }
                    }
                }
            }
            None => {
                tx.execute(
                    "INSERT INTO merge_queue_entries (
                         pr_number, commit_sha, author, status, eviction_reason, enqueued_at_utc, updated_at_utc
                     ) VALUES (?1, ?2, ?3, ?4, NULL, ?5, ?5)",
                    params![
                        pr_number as i64,
                        sha_trimmed,
                        author_trimmed,
                        status_str,
                        now
                    ],
                )?;
                MergeQueueItem {
                    pr_number,
                    commit_sha: sha_trimmed.to_string(),
                    author: author_trimmed.to_string(),
                    status: MergeQueueEntryStatus::Queued,
                    eviction_reason: None,
                }
            }
        };

        tx.commit()?;
        Ok(item)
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
        // Serialize batch evaluations so concurrent evaluators cannot race on `Speculating` PRs.
        let _eval_guard = self
            .eval_lock
            .lock()
            .map_err(|e| RolloutError::LockPoisoned(e.to_string()))?;

        // Atomically claim all active (`Queued` / `Speculating`) PRs and transition them to
        // `Speculating` inside a `BEGIN IMMEDIATE` transaction.
        let mut active: Vec<MergeQueueItem> = {
            let mut conn = self.lock_conn()?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

            let mut fetched = Vec::new();
            {
                let mut stmt = tx.prepare(
                    "SELECT pr_number, commit_sha, author, status, eviction_reason
                     FROM merge_queue_entries
                     WHERE status IN ('queued', 'speculating')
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

                for row in rows {
                    let (pr_i64, commit_sha, author, status_raw, eviction_reason) = row?;
                    let _ = str_to_status(&status_raw)?;
                    fetched.push(MergeQueueItem {
                        pr_number: pr_i64 as u64,
                        commit_sha,
                        author,
                        status: MergeQueueEntryStatus::Speculating,
                        eviction_reason,
                    });
                }
            }

            if fetched.is_empty() {
                tx.commit()?;
                return Ok(Vec::new());
            }

            let now = now_utc_rfc3339();
            let spec_str = status_to_str(MergeQueueEntryStatus::Speculating);
            for item in &mut fetched {
                item.eviction_reason = None;
                tx.execute(
                    "UPDATE merge_queue_entries
                     SET status = ?1, eviction_reason = NULL, updated_at_utc = ?2
                     WHERE pr_number = ?3",
                    params![spec_str, now, item.pr_number as i64],
                )?;
            }
            tx.commit()?;
            fetched
        };

        let original_order: Vec<u64> = active.iter().map(|i| i.pr_number).collect();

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

    /// Evaluates the active speculative batch with **2-way semantic conflict localization**:
    /// - Runs `O(log N)` cumulative prefix bisection first (`1` check on the happy path).
    /// - Whenever prefix bisection isolates `culprit` at `culprit_idx > 0` (`active[..culprit_idx]`
    ///   passed, `active[..=culprit_idx]` failed), tests `[culprit]` in isolation:
    ///   - If `[culprit]` fails alone, evicts `culprit` as a standalone regression.
    ///   - If `[culprit]` **passes** alone, performs a second `O(log culprit_idx)` binary search
    ///     over `active[..culprit_idx]` paired with `culprit` to pinpoint the exact earlier PR `#K`
    ///     that semantically conflicts with `culprit`, recording `#K` in `eviction_reason` and
    ///     [`PairwiseSemanticConflict`].
    pub fn evaluate_batch_with_pairwise_bisection_report<F>(
        &self,
        mut run_batch_proof: F,
    ) -> Result<PairwiseMergeQueueBisectionReport, RolloutError>
    where
        F: FnMut(&[MergeQueueItem]) -> bool,
    {
        let _eval_guard = self
            .eval_lock
            .lock()
            .map_err(|e| RolloutError::LockPoisoned(e.to_string()))?;

        let mut active: Vec<MergeQueueItem> = {
            let mut conn = self.lock_conn()?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut fetched = Vec::new();
            {
                let mut stmt = tx.prepare(
                    "SELECT pr_number, commit_sha, author, status, eviction_reason
                     FROM merge_queue_entries
                     WHERE status IN ('queued', 'speculating')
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
                for row in rows {
                    let (pr_i64, commit_sha, author, status_raw, eviction_reason) = row?;
                    let _ = str_to_status(&status_raw)?;
                    fetched.push(MergeQueueItem {
                        pr_number: pr_i64 as u64,
                        commit_sha,
                        author,
                        status: MergeQueueEntryStatus::Speculating,
                        eviction_reason,
                    });
                }
            }
            if fetched.is_empty() {
                tx.commit()?;
                return Ok(PairwiseMergeQueueBisectionReport {
                    items: Vec::new(),
                    merged_prs: Vec::new(),
                    evicted_prs: Vec::new(),
                    semantic_conflicts: Vec::new(),
                    evaluations_run: 0,
                });
            }
            let now = now_utc_rfc3339();
            let spec_str = status_to_str(MergeQueueEntryStatus::Speculating);
            for item in &mut fetched {
                item.eviction_reason = None;
                tx.execute(
                    "UPDATE merge_queue_entries
                     SET status = ?1, eviction_reason = NULL, updated_at_utc = ?2
                     WHERE pr_number = ?3",
                    params![spec_str, now, item.pr_number as i64],
                )?;
            }
            tx.commit()?;
            fetched
        };

        let original_order: Vec<u64> = active.iter().map(|i| i.pr_number).collect();
        let mut finalized: BTreeMap<u64, MergeQueueItem> = BTreeMap::new();
        let mut semantic_conflicts: Vec<PairwiseSemanticConflict> = Vec::new();
        let mut evaluations_run = 0usize;
        let mut eval = |slice: &[MergeQueueItem]| -> bool {
            evaluations_run += 1;
            run_batch_proof(slice)
        };

        let mut healthy_prefix_len: usize = 0;
        while healthy_prefix_len < active.len() {
            if eval(&active) {
                break;
            }
            let mut lo = healthy_prefix_len;
            let mut hi = active.len() - 1;
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                if eval(&active[..=mid]) {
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
            } else if !eval(std::slice::from_ref(&culprit)) {
                format!(
                    "isolated by speculative bisection: PR #{} ({}) failed standalone proof",
                    culprit.pr_number, culprit.commit_sha
                )
            } else {
                // `culprit` passed alone! Binary-search `active[..culprit_idx]` paired with `culprit`
                // to isolate the exact earlier PR `#K` causing the semantic merge interaction.
                let mut p_lo = 0usize;
                let mut p_hi = culprit_idx - 1;
                while p_lo < p_hi {
                    let p_mid = p_lo + (p_hi - p_lo) / 2;
                    let mut probe_batch: Vec<MergeQueueItem> = active[..=p_mid].to_vec();
                    probe_batch.push(culprit.clone());
                    if eval(&probe_batch) {
                        p_lo = p_mid + 1;
                    } else {
                        p_hi = p_mid;
                    }
                }
                let earlier_pr = active[p_lo].pr_number;
                semantic_conflicts.push(PairwiseSemanticConflict {
                    earlier_pr,
                    evicted_pr: culprit.pr_number,
                });
                format!(
                    "isolated by pairwise speculative bisection: 2-way semantic merge interaction between PR #{} and PR #{} ({}) — both pass individually",
                    earlier_pr, culprit.pr_number, culprit.commit_sha
                )
            };

            culprit.status = MergeQueueEntryStatus::EvictedRegression;
            culprit.eviction_reason = Some(reason.clone());
            self.update_entry_status(culprit.pr_number, culprit.status, Some(&reason))?;
            finalized.insert(culprit.pr_number, culprit);
            healthy_prefix_len = culprit_idx;
        }

        for mut healthy in active {
            healthy.status = MergeQueueEntryStatus::ReadyToMerge;
            healthy.eviction_reason = None;
            self.update_entry_status(healthy.pr_number, healthy.status, None)?;
            finalized.insert(healthy.pr_number, healthy);
        }

        let mut items = Vec::with_capacity(original_order.len());
        for pr_num in original_order {
            if let Some(item) = finalized.remove(&pr_num) {
                items.push(item);
            }
        }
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
        Ok(PairwiseMergeQueueBisectionReport {
            items,
            merged_prs,
            evicted_prs,
            semantic_conflicts,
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
