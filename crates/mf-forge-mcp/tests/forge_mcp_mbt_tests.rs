//! Model-Based Testing (MBT) suite for `mf-forge-mcp`:
//!
//! 1. **`StateStore` (SQLite WAL) Append-Only State Machine (`ForgeStoreOracle`)**:
//!    Generates randomized sequences of `SaveReceipt`, `SaveChangelog`, `RecordApproval`,
//!    `RecordProofRun`, `UpsertFork`, `RemoveFork`, `ReloadStore`, and `QueryLists` against
//!    a real on-disk SQLite WAL database, verifying exact state, append-only enforcement,
//!    ordering/limits, and durability across reloads.
//! 2. **Multi-Step `McpServer` Stdio vs Streamable HTTP Stateful Parity (`McpParityOracle`)**:
//!    Generates randomized sequences of JSON-RPC 2.0 calls (initialize, ping, notifications,
//!    tools/list, stateful tool calls, batches, invalid tools/args/methods, and HTTP Bearer /
//!    Origin auth checks) executed against both `serve_stdio` and live `start_http_server`,
//!    verifying exact response/error parity and `McpToolCallEvent` audit trail equivalence.
//! 3. **Slack `v0` HMAC-SHA256 & Replay-Window State Machine (`SlackReplayOracle`)**:
//!    Generates randomized sequences of clock ticks, valid, expired, future-skewed, tampered,
//!    malformed, and replayed (verbatim and uppercase-hex) Slack webhook payloads against
//!    `verify_slack_signature` and `SlackReplayGuard`.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap};
use std::io::Cursor;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use http::{header, Method, Request, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use mf_forge_mcp::{
    compute_slack_signature, verify_slack_signature, ForgeMcpError, MakefastPlatformExtensions,
    McpServer, McpToolCallEvent, PrApprovalRecord, SlackReplayGuard, StateStore,
    MCP_PROTOCOL_VERSION,
};
use mf_gate::{
    score_plan_json, sign_changelog_entry, sign_receipt, verify_receipt, ChangeLogRecordInput,
    ReceiptSigner, SignedChangeLogEntry,
};
use mf_protocol::{
    sha256_hex, AlertSource, ApprovalMode, CloudProvider, DashboardSnapshot, ForkHandle, ForkSpec,
    GateAction, GateDecision, IacBlastRadiusReport, IncidentAlert, IncidentReport,
    IncidentReproStatus, MakefastOperations, ProofBundleInput, ProofRunSummary, ProtocolError,
    RiskLevel, SignedAuditReceipt, StorageBackendKind,
};
use mf_telemetry::{ActiveAlarm, AlarmEngine, AlarmState, AlarmStore};
use proptest::prelude::*;
use serde_json::{json, Value};
use tempfile::tempdir;

// ============================================================================
// 1. StateStore (SQLite WAL) Append-Only State Machine MBT
// ============================================================================

const STORE_REPOS: [&str; 3] = ["acme/checkout", "acme/ledger", "acme/auth"];
const STORE_ACTORS: [&str; 3] = ["alice", "bob", "carol"];
const STORE_COMMITS: [&str; 4] = ["sha-1111", "sha-2222", "sha-3333", "sha-4444"];

fn format_utc_sec(sec: u32) -> String {
    let total = sec % 86_400;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    format!("2026-12-14T{h:02}:{m:02}:{s:02}Z")
}

#[derive(Debug, Clone)]
enum ForgeStoreAction {
    SaveReceipt {
        id_idx: usize,
        ts_sec: u32,
        variant: u8,
    },
    SaveChangelog {
        id_idx: usize,
        ts_sec: u32,
        variant: u8,
    },
    RecordApproval {
        repo_idx: usize,
        pr_number: u64,
        commit_idx: usize,
        actor_idx: usize,
        approved: bool,
        ts_sec: u32,
    },
    RecordProofRun {
        id_idx: usize,
        ts_sec: u32,
        checks_passed: bool,
        pr_number: Option<u64>,
    },
    UpsertFork {
        id_idx: usize,
        ts_sec: u32,
        db_port: Option<u16>,
        duration_ms: u64,
    },
    RemoveFork {
        id_idx: usize,
    },
    ReloadStore,
    QueryLists {
        limit: usize,
        repo_idx: usize,
        pr_number: u64,
    },
}

fn arb_forge_store_action() -> impl Strategy<Value = ForgeStoreAction> {
    prop_oneof![
        4 => (0usize..6, 0u32..300, 0u8..3).prop_map(|(id_idx, ts_sec, variant)| {
            ForgeStoreAction::SaveReceipt { id_idx, ts_sec, variant }
        }),
        4 => (0usize..6, 0u32..300, 0u8..3).prop_map(|(id_idx, ts_sec, variant)| {
            ForgeStoreAction::SaveChangelog { id_idx, ts_sec, variant }
        }),
        4 => (0usize..3, 1u64..=4, 0usize..4, 0usize..3, any::<bool>(), 0u32..300).prop_map(
            |(repo_idx, pr_number, commit_idx, actor_idx, approved, ts_sec)| {
                ForgeStoreAction::RecordApproval {
                    repo_idx,
                    pr_number,
                    commit_idx,
                    actor_idx,
                    approved,
                    ts_sec,
                }
            }
        ),
        3 => (0usize..6, 0u32..300, any::<bool>(), prop::option::of(1u64..=10)).prop_map(
            |(id_idx, ts_sec, checks_passed, pr_number)| {
                ForgeStoreAction::RecordProofRun {
                    id_idx,
                    ts_sec,
                    checks_passed,
                    pr_number,
                }
            }
        ),
        4 => (0usize..8, 0u32..300, prop::option::of(5432u16..5460), 1u64..500).prop_map(
            |(id_idx, ts_sec, db_port, duration_ms)| {
                ForgeStoreAction::UpsertFork {
                    id_idx,
                    ts_sec,
                    db_port,
                    duration_ms,
                }
            }
        ),
        3 => (0usize..8).prop_map(|id_idx| ForgeStoreAction::RemoveFork { id_idx }),
        2 => Just(ForgeStoreAction::ReloadStore),
        3 => (0usize..12, 0usize..3, 1u64..=4).prop_map(|(limit, repo_idx, pr_number)| {
            ForgeStoreAction::QueryLists {
                limit,
                repo_idx,
                pr_number,
            }
        }),
    ]
}

#[derive(Default)]
struct ForgeStoreOracle {
    receipts: BTreeMap<String, (SignedAuditReceipt, u64)>,
    next_receipt_rowid: u64,

    changelogs: BTreeMap<String, (SignedChangeLogEntry, u64)>,
    next_changelog_rowid: u64,

    approvals: BTreeMap<(String, u64, String), (PrApprovalRecord, u64)>,
    next_approval_rowid: u64,

    proof_runs: BTreeMap<String, (ProofRunSummary, u64)>,
    next_proof_run_rowid: u64,

    forks: BTreeMap<String, ForkHandle>,
}

impl ForgeStoreOracle {
    fn save_receipt(&mut self, receipt: SignedAuditReceipt) -> Result<(), ()> {
        if let Some((existing, _)) = self.receipts.get(&receipt.receipt_id) {
            let existing_json = serde_json::to_string(existing).unwrap();
            let incoming_json = serde_json::to_string(&receipt).unwrap();
            if existing_json == incoming_json {
                Ok(())
            } else {
                Err(())
            }
        } else {
            self.next_receipt_rowid += 1;
            self.receipts.insert(
                receipt.receipt_id.clone(),
                (receipt, self.next_receipt_rowid),
            );
            Ok(())
        }
    }

    fn save_changelog(&mut self, entry: SignedChangeLogEntry) -> Result<(), ()> {
        if let Some((existing, _)) = self.changelogs.get(&entry.entry_id) {
            let existing_json = serde_json::to_string(existing).unwrap();
            let incoming_json = serde_json::to_string(&entry).unwrap();
            if existing_json == incoming_json {
                Ok(())
            } else {
                Err(())
            }
        } else {
            self.next_changelog_rowid += 1;
            self.changelogs
                .insert(entry.entry_id.clone(), (entry, self.next_changelog_rowid));
            Ok(())
        }
    }

    fn record_approval(&mut self, approval: PrApprovalRecord) {
        let key = (
            approval.repo.clone(),
            approval.pr_number,
            approval.commit_sha.clone(),
        );
        if let Some((existing, _)) = self.approvals.get_mut(&key) {
            *existing = approval;
        } else {
            self.next_approval_rowid += 1;
            self.approvals
                .insert(key, (approval, self.next_approval_rowid));
        }
    }

    fn record_proof_run(&mut self, run: ProofRunSummary) {
        if let Some((existing, _)) = self.proof_runs.get_mut(&run.run_id) {
            *existing = run;
        } else {
            self.next_proof_run_rowid += 1;
            self.proof_runs
                .insert(run.run_id.clone(), (run, self.next_proof_run_rowid));
        }
    }

    fn upsert_fork(&mut self, handle: ForkHandle) {
        self.forks.insert(handle.fork_id.clone(), handle);
    }

    fn remove_fork(&mut self, fork_id: &str) -> bool {
        self.forks.remove(fork_id).is_some()
    }

    fn list_forks_with_limit(&self, limit: usize) -> Vec<ForkHandle> {
        let mut all: Vec<ForkHandle> = self.forks.values().cloned().collect();
        all.sort_by(|a, b| {
            a.created_at_utc
                .cmp(&b.created_at_utc)
                .then_with(|| a.fork_id.cmp(&b.fork_id))
        });
        all.truncate(limit);
        all
    }

    fn list_receipts(&self, limit: usize) -> Vec<SignedAuditReceipt> {
        let mut all: Vec<(&SignedAuditReceipt, u64)> = self
            .receipts
            .values()
            .map(|(r, rowid)| (r, *rowid))
            .collect();
        all.sort_by(|a, b| {
            b.0.created_at_utc
                .cmp(&a.0.created_at_utc)
                .then_with(|| b.1.cmp(&a.1))
        });
        all.into_iter()
            .take(limit)
            .map(|(r, _)| r.clone())
            .collect()
    }

    fn list_changelogs(&self, limit: usize) -> Vec<SignedChangeLogEntry> {
        let mut all: Vec<(&SignedChangeLogEntry, u64)> = self
            .changelogs
            .values()
            .map(|(e, rowid)| (e, *rowid))
            .collect();
        all.sort_by(|a, b| {
            b.0.created_at_utc
                .cmp(&a.0.created_at_utc)
                .then_with(|| b.1.cmp(&a.1))
        });
        all.into_iter()
            .take(limit)
            .map(|(e, _)| e.clone())
            .collect()
    }

    fn list_approvals(&self, limit: usize) -> Vec<PrApprovalRecord> {
        let mut all: Vec<(&PrApprovalRecord, u64)> = self
            .approvals
            .values()
            .map(|(a, rowid)| (a, *rowid))
            .collect();
        all.sort_by(|a, b| {
            b.0.recorded_at_utc
                .cmp(&a.0.recorded_at_utc)
                .then_with(|| b.1.cmp(&a.1))
        });
        all.into_iter()
            .take(limit)
            .map(|(a, _)| a.clone())
            .collect()
    }

    fn list_approvals_for_pr(&self, repo: &str, pr_number: u64) -> Vec<PrApprovalRecord> {
        let mut all: Vec<(&PrApprovalRecord, u64)> = self
            .approvals
            .values()
            .filter(|(a, _)| a.repo == repo && a.pr_number == pr_number)
            .map(|(a, rowid)| (a, *rowid))
            .collect();
        all.sort_by(|a, b| {
            b.0.recorded_at_utc
                .cmp(&a.0.recorded_at_utc)
                .then_with(|| b.1.cmp(&a.1))
        });
        all.into_iter().map(|(a, _)| a.clone()).collect()
    }

    fn list_proof_runs(&self, limit: usize) -> Vec<ProofRunSummary> {
        let mut all: Vec<(&ProofRunSummary, u64)> = self
            .proof_runs
            .values()
            .map(|(r, rowid)| (r, *rowid))
            .collect();
        all.sort_by(|a, b| {
            b.0.created_at_utc
                .cmp(&a.0.created_at_utc)
                .then_with(|| b.1.cmp(&a.1))
        });
        all.into_iter()
            .take(limit)
            .map(|(r, _)| r.clone())
            .collect()
    }
}

fn make_deterministic_receipt(
    signer: &ReceiptSigner,
    id_idx: usize,
    ts_sec: u32,
    variant: u8,
) -> SignedAuditReceipt {
    let bundle = ProofBundleInput {
        repo: STORE_REPOS[id_idx % STORE_REPOS.len()].to_string(),
        pr_number: Some((id_idx + 1) as u64),
        base_commit: "base000".to_string(),
        candidate_commit: format!("cand-{id_idx}-v{variant}"),
        change_category: Some("api".to_string()),
        environment: Some("prod".to_string()),
        triggering_actor: "ci-bot".to_string(),
        approving_actor: Some("alice".to_string()),
        tri_fork: None,
        browser: None,
        iac: None,
        sql_lint: None,
        external_signals: Vec::new(),
    };
    let decision = GateDecision {
        effective_mode: ApprovalMode::Ask,
        computed_risk: if variant == 0 {
            RiskLevel::Low
        } else {
            RiskLevel::Medium
        },
        checks_passed: true,
        distinct_approver_satisfied: true,
        action: GateAction::AutoMergeAllowed,
        reasons: vec![format!("variant-{variant}")],
    };
    let mut receipt = sign_receipt(signer, &bundle, decision).expect("sign receipt");
    // Pin receipt_id and created_at_utc deterministically so MBT exercises both
    // idempotent re-saves and append-only conflict rejections.
    receipt.receipt_id = format!("rcpt-{id_idx}");
    receipt.created_at_utc = format_utc_sec(ts_sec);
    receipt.statement_sha256 = sha256_hex(format!("stmt-{id_idx}-{ts_sec}-{variant}").as_bytes());
    receipt
}

fn make_deterministic_changelog(
    signer: &ReceiptSigner,
    id_idx: usize,
    ts_sec: u32,
    variant: u8,
) -> SignedChangeLogEntry {
    let mut entry = sign_changelog_entry(
        signer,
        ChangeLogRecordInput {
            repo: STORE_REPOS[id_idx % STORE_REPOS.len()].to_string(),
            pr_number: Some((id_idx + 10) as u64),
            commit_sha: format!("commit-{id_idx}-v{variant}"),
            what_changed: format!("change-{id_idx}-v{variant}"),
            why_changed: "mbt verification".to_string(),
            checks_ran: vec!["tri-fork".to_string()],
            ai_council_passed: variant.is_multiple_of(2),
            approved_by: STORE_ACTORS[id_idx % STORE_ACTORS.len()].to_string(),
            approval_source: "mcp".to_string(),
            gate_action: GateAction::AutoMergeAllowed,
            receipt_id: Some(format!("rcpt-{id_idx}")),
        },
    )
    .expect("sign changelog");
    entry.entry_id = format!("cl-{id_idx}");
    entry.created_at_utc = format_utc_sec(ts_sec);
    entry.payload_sha256 = sha256_hex(format!("cl-{id_idx}-{ts_sec}-{variant}").as_bytes());
    entry
}

fn make_fork_handle(
    id_idx: usize,
    ts_sec: u32,
    db_port: Option<u16>,
    duration_ms: u64,
) -> ForkHandle {
    let fork_id = format!("fork-{id_idx}");
    ForkHandle {
        fork_id: fork_id.clone(),
        created_at_utc: format_utc_sec(ts_sec),
        source_dir: "/golden/pg16".to_string(),
        fork_dir: format!("/forks/{fork_id}"),
        backend_used: StorageBackendKind::ApfsClone,
        duration_ms,
        physical_delta_bytes: duration_ms * 1024,
        logical_bytes: 1_048_576,
        db_port,
        virtual_time_offset_sec: 0,
        network_sealed: true,
        egress_stub_endpoint: None,
        masking: None,
    }
}

fn json_val<T: serde::Serialize>(v: &T) -> Value {
    serde_json::to_value(v).expect("serialize to JSON Value")
}

fn verify_full_store_equivalence(store: &StateStore, oracle: &ForgeStoreOracle) {
    assert_eq!(
        json_val(&store.list_forks().expect("list_forks")),
        json_val(&oracle.list_forks_with_limit(StateStore::DEFAULT_LIST_FORKS_LIMIT)),
        "list_forks diverged from oracle"
    );
    assert_eq!(
        json_val(&store.list_receipts(100).expect("list_receipts")),
        json_val(&oracle.list_receipts(100)),
        "list_receipts diverged from oracle"
    );
    assert_eq!(
        store
            .list_changelog_entries(100)
            .expect("list_changelog_entries"),
        oracle.list_changelogs(100),
        "list_changelog_entries diverged from oracle"
    );
    assert_eq!(
        store.list_pr_approvals(100).expect("list_pr_approvals"),
        oracle.list_approvals(100),
        "list_pr_approvals diverged from oracle"
    );
    assert_eq!(
        json_val(&store.list_proof_runs(100).expect("list_proof_runs")),
        json_val(&oracle.list_proof_runs(100)),
        "list_proof_runs diverged from oracle"
    );

    // Point lookups for every known receipt & changelog entry
    for (id, (expected, _)) in &oracle.receipts {
        let got = store.get_receipt(id).expect("get_receipt");
        assert_eq!(
            json_val(&got),
            json_val(&Some(expected)),
            "get_receipt mismatch for {id}"
        );
    }
    for (id, (expected, _)) in &oracle.changelogs {
        let got = store.get_changelog_entry(id).expect("get_changelog_entry");
        assert_eq!(
            got.as_ref(),
            Some(expected),
            "get_changelog_entry mismatch for {id}"
        );
    }
    for ((repo, pr, sha), (expected, _)) in &oracle.approvals {
        let got = store
            .get_pr_approval(repo, *pr, sha)
            .expect("get_pr_approval");
        assert_eq!(
            got.as_ref(),
            Some(expected),
            "get_pr_approval mismatch for ({repo}, {pr}, {sha})"
        );
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    #[test]
    fn mbt_forge_store_wal_state_machine(
        actions in prop::collection::vec(arb_forge_store_action(), 1..=60)
    ) {
        let dir = tempdir().expect("tempdir");
        let db_path = dir.path().join("forge_mbt.sqlite");
        let signer = ReceiptSigner::from_seed_bytes([0xA5u8; 32]);

        let mut store = StateStore::open(&db_path).expect("open WAL StateStore");
        prop_assert_eq!(store.journal_mode().expect("journal_mode"), "wal");
        let mut oracle = ForgeStoreOracle::default();

        for action in actions {
            match action {
                ForgeStoreAction::SaveReceipt { id_idx, ts_sec, variant } => {
                    let receipt = make_deterministic_receipt(&signer, id_idx, ts_sec, variant);
                    let expected_res = oracle.save_receipt(receipt.clone());
                    let actual_res = store.save_receipt(&receipt);
                    match (expected_res, actual_res) {
                        (Ok(()), Ok(())) => {}
                        (Err(()), Err(ForgeMcpError::InvalidInput(msg))) => {
                            prop_assert!(
                                msg.contains("append-only violation"),
                                "expected append-only violation message, got: {msg}"
                            );
                        }
                        (exp, act) => {
                            prop_assert!(
                                false,
                                "save_receipt outcome mismatch: expected={exp:?}, actual={act:?}"
                            );
                        }
                    }
                    // Verify original receipt is always preserved intact
                    let fetched = store
                        .get_receipt(&receipt.receipt_id)
                        .expect("get_receipt after save");
                    prop_assert_eq!(
                        json_val(&fetched),
                        json_val(&oracle.receipts.get(&receipt.receipt_id).map(|(r, _)| r))
                    );
                }
                ForgeStoreAction::SaveChangelog { id_idx, ts_sec, variant } => {
                    let entry = make_deterministic_changelog(&signer, id_idx, ts_sec, variant);
                    let expected_res = oracle.save_changelog(entry.clone());
                    let actual_res = store.save_changelog_entry(&entry);
                    match (expected_res, actual_res) {
                        (Ok(()), Ok(())) => {}
                        (Err(()), Err(ForgeMcpError::InvalidInput(msg))) => {
                            prop_assert!(
                                msg.contains("append-only violation"),
                                "expected append-only violation message, got: {msg}"
                            );
                        }
                        (exp, act) => {
                            prop_assert!(
                                false,
                                "save_changelog_entry outcome mismatch: expected={exp:?}, actual={act:?}"
                            );
                        }
                    }
                    let fetched = store
                        .get_changelog_entry(&entry.entry_id)
                        .expect("get_changelog_entry after save");
                    prop_assert_eq!(
                        fetched.as_ref(),
                        oracle.changelogs.get(&entry.entry_id).map(|(e, _)| e)
                    );
                }
                ForgeStoreAction::RecordApproval {
                    repo_idx,
                    pr_number,
                    commit_idx,
                    actor_idx,
                    approved,
                    ts_sec,
                } => {
                    let rec = PrApprovalRecord {
                        repo: STORE_REPOS[repo_idx].to_string(),
                        pr_number,
                        commit_sha: STORE_COMMITS[commit_idx].to_string(),
                        actor_handle: STORE_ACTORS[actor_idx].to_string(),
                        approved,
                        source: "slack".to_string(),
                        recorded_at_utc: format_utc_sec(ts_sec),
                    };
                    oracle.record_approval(rec.clone());
                    store.record_pr_approval(&rec).expect("record_pr_approval");
                    let got = store
                        .get_pr_approval(&rec.repo, rec.pr_number, &rec.commit_sha)
                        .expect("get_pr_approval");
                    prop_assert_eq!(got, Some(rec));
                }
                ForgeStoreAction::RecordProofRun {
                    id_idx,
                    ts_sec,
                    checks_passed,
                    pr_number,
                } => {
                    let run = ProofRunSummary {
                        run_id: format!("run-{id_idx}"),
                        created_at_utc: format_utc_sec(ts_sec),
                        repo: STORE_REPOS[id_idx % STORE_REPOS.len()].to_string(),
                        pr_number,
                        candidate_commit: format!("sha-run-{id_idx}"),
                        decision: GateDecision {
                            effective_mode: ApprovalMode::Ask,
                            computed_risk: if checks_passed {
                                RiskLevel::Low
                            } else {
                                RiskLevel::High
                            },
                            checks_passed,
                            distinct_approver_satisfied: checks_passed,
                            action: if checks_passed {
                                GateAction::AutoMergeAllowed
                            } else {
                                GateAction::BlockedFailedChecks
                            },
                            reasons: vec!["mbt-run".to_string()],
                        },
                        receipt_id: None,
                        tri_fork_p99_delta_ms: Some(1.5),
                        browser_diff_pixels: Some(0),
                    };
                    oracle.record_proof_run(run.clone());
                    store.record_proof_run(&run).expect("record_proof_run");
                }
                ForgeStoreAction::UpsertFork {
                    id_idx,
                    ts_sec,
                    db_port,
                    duration_ms,
                } => {
                    let handle = make_fork_handle(id_idx, ts_sec, db_port, duration_ms);
                    oracle.upsert_fork(handle.clone());
                    store.upsert_fork(&handle).expect("upsert_fork");
                }
                ForgeStoreAction::RemoveFork { id_idx } => {
                    let fork_id = format!("fork-{id_idx}");
                    let expected = oracle.remove_fork(&fork_id);
                    let actual = store.remove_fork(&fork_id).expect("remove_fork");
                    prop_assert_eq!(actual, expected, "remove_fork bool mismatch for {}", fork_id);
                }
                ForgeStoreAction::ReloadStore => {
                    drop(store);
                    store = StateStore::open(&db_path).expect("reopen WAL StateStore");
                    prop_assert_eq!(store.journal_mode().expect("journal_mode after reload"), "wal");
                    verify_full_store_equivalence(&store, &oracle);
                }
                ForgeStoreAction::QueryLists {
                    limit,
                    repo_idx,
                    pr_number,
                } => {
                    prop_assert_eq!(
                        json_val(&store.list_forks_with_limit(limit).expect("list_forks_with_limit")),
                        json_val(&oracle.list_forks_with_limit(limit))
                    );
                    prop_assert_eq!(
                        json_val(&store.list_receipts(limit).expect("list_receipts")),
                        json_val(&oracle.list_receipts(limit))
                    );
                    prop_assert_eq!(
                        store.list_changelog_entries(limit).expect("list_changelog_entries"),
                        oracle.list_changelogs(limit)
                    );
                    prop_assert_eq!(
                        store.list_pr_approvals(limit).expect("list_pr_approvals"),
                        oracle.list_approvals(limit)
                    );
                    prop_assert_eq!(
                        json_val(&store.list_proof_runs(limit).expect("list_proof_runs")),
                        json_val(&oracle.list_proof_runs(limit))
                    );
                    let repo = STORE_REPOS[repo_idx];
                    prop_assert_eq!(
                        store
                            .list_pr_approvals_for_pr(repo, pr_number)
                            .expect("list_pr_approvals_for_pr"),
                        oracle.list_approvals_for_pr(repo, pr_number)
                    );
                }
            }
        }

        // Final reload + full state verification
        drop(store);
        let reloaded = StateStore::open(&db_path).expect("final reload WAL StateStore");
        prop_assert_eq!(reloaded.journal_mode().expect("final journal_mode"), "wal");
        verify_full_store_equivalence(&reloaded, &oracle);
    }
}

#[test]
fn mbt_forge_store_append_only_and_reload_edge_cases() {
    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("edge.sqlite");
    let signer = ReceiptSigner::from_seed_bytes([0x11u8; 32]);

    let store = StateStore::open(&db_path).expect("open store");
    assert_eq!(store.journal_mode().expect("wal"), "wal");

    // Identical receipt re-insert is idempotent; differing payload is rejected.
    let r1 = make_deterministic_receipt(&signer, 0, 100, 0);
    let r1_diff = make_deterministic_receipt(&signer, 0, 100, 1);
    store.save_receipt(&r1).expect("first insert");
    store.save_receipt(&r1).expect("idempotent re-insert");
    let err = store
        .save_receipt(&r1_diff)
        .expect_err("mutating receipt must fail");
    assert!(matches!(err, ForgeMcpError::InvalidInput(_)));

    // Identical changelog re-insert is idempotent; differing payload is rejected.
    let c1 = make_deterministic_changelog(&signer, 0, 100, 0);
    let c1_diff = make_deterministic_changelog(&signer, 0, 100, 1);
    store.save_changelog_entry(&c1).expect("first changelog");
    store
        .save_changelog_entry(&c1)
        .expect("idempotent changelog");
    let err = store
        .save_changelog_entry(&c1_diff)
        .expect_err("mutating changelog must fail");
    assert!(matches!(err, ForgeMcpError::InvalidInput(_)));

    // Limit 0 returns empty across every list method.
    store
        .upsert_fork(&make_fork_handle(0, 50, Some(5432), 10))
        .expect("upsert fork");
    assert!(store.list_forks_with_limit(0).unwrap().is_empty());
    assert!(store.list_receipts(0).unwrap().is_empty());
    assert!(store.list_changelog_entries(0).unwrap().is_empty());
    assert!(store.list_pr_approvals(0).unwrap().is_empty());
    assert!(store.list_proof_runs(0).unwrap().is_empty());

    // Reload preserves exact original records and continues rejecting overwrites.
    drop(store);
    let reloaded = StateStore::open(&db_path).expect("reopen");
    assert_eq!(
        json_val(&reloaded.get_receipt("rcpt-0").unwrap()),
        json_val(&Some(r1))
    );
    assert_eq!(reloaded.get_changelog_entry("cl-0").unwrap(), Some(c1));
    assert!(reloaded.save_receipt(&r1_diff).is_err());
    assert!(reloaded.save_changelog_entry(&c1_diff).is_err());
}

// ============================================================================
// 2. Multi-Step McpServer Stdio vs Streamable HTTP Stateful Parity MBT
// ============================================================================

const MCP_BEARER_TOKEN: &str = "mbt-mcp-secret-bearer-token";
const MCP_ALARM_IDS: [&str; 3] = ["alm-mbt-1", "alm-mbt-2", "alm-mbt-missing"];

struct MbtPlatformHarness {
    state_store: Arc<StateStore>,
    alarm_engine: AlarmEngine,
    incidents: Mutex<Vec<IncidentReport>>,
    signer: ReceiptSigner,
    clock_seq: AtomicU64,
}

impl MbtPlatformHarness {
    fn new() -> Self {
        let state_store = Arc::new(StateStore::open_in_memory().expect("state store"));
        let alarm_store = Arc::new(AlarmStore::open_in_memory().expect("alarm store"));
        let signer = ReceiptSigner::from_seed_bytes([0x55u8; 32]);

        alarm_store
            .save_alarm(&ActiveAlarm {
                alarm_id: "alm-mbt-1".to_string(),
                rule_id: "checkout-p99".to_string(),
                service: "checkout-api".to_string(),
                severity: RiskLevel::High,
                state: AlarmState::Firing,
                title: "Checkout p99 spike".to_string(),
                summary: "p99=410ms".to_string(),
                error_rate: 0.02,
                p99_ms: 410.0,
                failing_route: Some("POST /checkout".to_string()),
                triggered_at_utc: "2026-12-14T10:00:00Z".to_string(),
                acknowledged_by: None,
                acknowledged_at_utc: None,
                escalation_level: 0,
                assigned_oncall: Some("sre-1".to_string()),
            })
            .expect("seed firing alarm");

        alarm_store
            .save_alarm(&ActiveAlarm {
                alarm_id: "alm-mbt-2".to_string(),
                rule_id: "ledger-5xx".to_string(),
                service: "ledger-api".to_string(),
                severity: RiskLevel::Medium,
                state: AlarmState::Resolved,
                title: "Ledger recovered".to_string(),
                summary: "Recovered".to_string(),
                error_rate: 0.0,
                p99_ms: 35.0,
                failing_route: None,
                triggered_at_utc: "2026-12-14T09:00:00Z".to_string(),
                acknowledged_by: Some("alice".to_string()),
                acknowledged_at_utc: Some("2026-12-14T09:05:00Z".to_string()),
                escalation_level: 0,
                assigned_oncall: Some("alice".to_string()),
            })
            .expect("seed resolved alarm");

        let incidents = vec![IncidentReport {
            incident_id: "inc-mbt-1".to_string(),
            alert: IncidentAlert {
                incident_id: "inc-mbt-1".to_string(),
                source: AlertSource::OpenTelemetry,
                service: "checkout-api".to_string(),
                title: "Pool saturation".to_string(),
                triggered_at_utc: "2026-12-14T09:50:00Z".to_string(),
                failing_route: Some("/checkout".to_string()),
                error_rate_pct: Some(2.0),
                metadata: BTreeMap::new(),
            },
            selected_snapshot_id: Some("snap-1".to_string()),
            repro_fork_id: None,
            status: IncidentReproStatus::FixProven,
            failing_exchange_ids: vec!["ex-1".to_string()],
            before_5xx_count: 4,
            after_5xx_count: Some(0),
            proven_fix_commit: Some("cafebabe".to_string()),
            receipt_id: None,
            pr_title: None,
            pr_body_markdown: None,
        }];

        Self {
            state_store,
            alarm_engine: AlarmEngine::new(alarm_store),
            incidents: Mutex::new(incidents),
            signer,
            clock_seq: AtomicU64::new(0),
        }
    }

    fn next_timestamp(&self) -> String {
        let seq = self.clock_seq.fetch_add(1, Ordering::SeqCst);
        format_utc_sec((seq % 86_400) as u32)
    }
}

impl MakefastOperations for MbtPlatformHarness {
    fn fork_create(&self, spec: ForkSpec) -> Result<ForkHandle, ProtocolError> {
        let handle = ForkHandle {
            fork_id: spec.fork_id.clone(),
            created_at_utc: self.next_timestamp(),
            source_dir: spec.source_dir,
            fork_dir: format!("{}/{}", spec.target_root, spec.fork_id),
            backend_used: StorageBackendKind::ApfsClone,
            duration_ms: 12,
            physical_delta_bytes: 0,
            logical_bytes: 524_288,
            db_port: spec.db_port,
            virtual_time_offset_sec: spec.virtual_time_offset_sec,
            network_sealed: true,
            egress_stub_endpoint: spec.egress_stub_endpoint,
            masking: None,
        };
        self.state_store
            .upsert_fork(&handle)
            .map_err(|e| ProtocolError::Operation(e.to_string()))?;
        Ok(handle)
    }

    fn fork_list(&self) -> Result<Vec<ForkHandle>, ProtocolError> {
        self.state_store
            .list_forks()
            .map_err(|e| ProtocolError::Operation(e.to_string()))
    }

    fn fork_destroy(&self, fork_id: &str) -> Result<bool, ProtocolError> {
        self.state_store
            .remove_fork(fork_id)
            .map_err(|e| ProtocolError::Operation(e.to_string()))
    }

    fn plan_score(&self, raw_plan_json: &str) -> Result<IacBlastRadiusReport, ProtocolError> {
        Ok(score_plan_json(raw_plan_json, None)?)
    }

    fn prove_evaluate(
        &self,
        bundle: ProofBundleInput,
    ) -> Result<(GateDecision, SignedAuditReceipt, String), ProtocolError> {
        let decision = GateDecision {
            effective_mode: ApprovalMode::Ask,
            computed_risk: RiskLevel::Low,
            checks_passed: true,
            distinct_approver_satisfied: true,
            action: GateAction::AutoMergeAllowed,
            reasons: vec!["ok".to_string()],
        };
        let receipt = sign_receipt(&self.signer, &bundle, decision.clone())?;
        self.state_store
            .save_receipt(&receipt)
            .map_err(|e| ProtocolError::Operation(e.to_string()))?;
        Ok((decision, receipt, "<!-- makefast-proof --> ok".to_string()))
    }

    fn receipt_verify(
        &self,
        receipt: &SignedAuditReceipt,
        public_key_hex: &str,
    ) -> Result<bool, ProtocolError> {
        Ok(verify_receipt(receipt, public_key_hex)?)
    }
}

impl MakefastPlatformExtensions for MbtPlatformHarness {
    fn status_snapshot(&self) -> Result<DashboardSnapshot, ProtocolError> {
        let active_forks = self.fork_list()?;
        let recent_incidents = self.incident_list(50)?;
        Ok(DashboardSnapshot {
            project_name: "mbt-platform".to_string(),
            approval_mode: ApprovalMode::Ask,
            cloud: Some(CloudProvider::Aws),
            public_key_hex: self.signer.public_key_hex(),
            active_forks,
            recent_runs: Vec::new(),
            recent_receipts: Vec::new(),
            recent_incidents,
            queued_jobs: Vec::new(),
        })
    }

    fn alarm_list(&self, active_only: bool) -> Result<Vec<ActiveAlarm>, ProtocolError> {
        if active_only {
            Ok(self.alarm_engine.store().list_active_alarms()?)
        } else {
            Ok(self.alarm_engine.store().list_alarms(None)?)
        }
    }

    fn alarm_ack(&self, alarm_id: &str, actor: &str) -> Result<ActiveAlarm, ProtocolError> {
        let mut alarm = self.alarm_engine.acknowledge_alarm(alarm_id, actor)?;
        // Normalize ack timestamp with deterministic clock so stdio & HTTP match bit-for-bit.
        alarm.acknowledged_at_utc = Some(self.next_timestamp());
        self.alarm_engine.store().save_alarm(&alarm)?;
        Ok(alarm)
    }

    fn incident_list(&self, limit: usize) -> Result<Vec<IncidentReport>, ProtocolError> {
        let guard = self.incidents.lock().unwrap();
        Ok(guard.iter().take(limit).cloned().collect())
    }

    fn changelog_list(&self, limit: usize) -> Result<Vec<SignedChangeLogEntry>, ProtocolError> {
        self.state_store
            .list_changelog_entries(limit)
            .map_err(|e| ProtocolError::Operation(e.to_string()))
    }

    fn pr_approve(
        &self,
        repo: &str,
        pr_number: u64,
        commit_sha: &str,
        actor: &str,
        approved: bool,
    ) -> Result<PrApprovalRecord, ProtocolError> {
        let rec = PrApprovalRecord {
            repo: repo.to_string(),
            pr_number,
            commit_sha: commit_sha.to_string(),
            actor_handle: actor.to_string(),
            approved,
            source: "mcp".to_string(),
            recorded_at_utc: self.next_timestamp(),
        };
        self.state_store
            .record_pr_approval(&rec)
            .map_err(|e| ProtocolError::Operation(e.to_string()))?;
        Ok(rec)
    }
}

#[derive(Debug, Clone, Copy)]
enum AuthCheckKind {
    MissingAuth,
    WrongBearer,
    NonBearerScheme,
    ForbiddenOrigin,
    AllowedLoopbackOrigin,
}

#[derive(Debug, Clone)]
enum McpAction {
    Initialize,
    Ping,
    NotificationInitialized,
    ToolsList,
    ForkCreate {
        fork_idx: usize,
        port: Option<u16>,
    },
    ForkList,
    ForkDestroy {
        fork_idx: usize,
    },
    AlarmList {
        active_only: bool,
    },
    AlarmAck {
        alarm_idx: usize,
        actor_idx: usize,
    },
    PrApprove {
        repo_idx: usize,
        pr_number: u64,
        commit_idx: usize,
        approved: bool,
    },
    PolicyEval {
        delete_count: u32,
        malformed_json: bool,
    },
    CanaryEval {
        sample_count: u64,
        canary_err_bps: u32,
    },
    InvalidToolName {
        name_idx: usize,
    },
    InvalidToolArgs {
        tool_idx: usize,
    },
    UnknownMethod,
    JsonRpcBatch {
        include_notification: bool,
    },
    HttpAuthCheck {
        kind: AuthCheckKind,
    },
}

fn arb_auth_check_kind() -> impl Strategy<Value = AuthCheckKind> {
    prop_oneof![
        Just(AuthCheckKind::MissingAuth),
        Just(AuthCheckKind::WrongBearer),
        Just(AuthCheckKind::NonBearerScheme),
        Just(AuthCheckKind::ForbiddenOrigin),
        Just(AuthCheckKind::AllowedLoopbackOrigin),
    ]
}

fn arb_mcp_action() -> impl Strategy<Value = McpAction> {
    prop_oneof![
        2 => Just(McpAction::Initialize),
        1 => Just(McpAction::Ping),
        2 => Just(McpAction::NotificationInitialized),
        2 => Just(McpAction::ToolsList),
        4 => (0usize..5, prop::option::of(5432u16..5450))
            .prop_map(|(fork_idx, port)| McpAction::ForkCreate { fork_idx, port }),
        3 => Just(McpAction::ForkList),
        3 => (0usize..5).prop_map(|fork_idx| McpAction::ForkDestroy { fork_idx }),
        2 => any::<bool>().prop_map(|active_only| McpAction::AlarmList { active_only }),
        3 => (0usize..3, 0usize..3)
            .prop_map(|(alarm_idx, actor_idx)| McpAction::AlarmAck { alarm_idx, actor_idx }),
        3 => (0usize..3, 1u64..=5, 0usize..4, any::<bool>()).prop_map(
            |(repo_idx, pr_number, commit_idx, approved)| McpAction::PrApprove {
                repo_idx,
                pr_number,
                commit_idx,
                approved,
            }
        ),
        2 => (0u32..=3, any::<bool>()).prop_map(|(delete_count, malformed_json)| {
            McpAction::PolicyEval {
                delete_count,
                malformed_json,
            }
        }),
        2 => (0u64..=200, 0u32..=1_500).prop_map(|(sample_count, canary_err_bps)| {
            McpAction::CanaryEval {
                sample_count,
                canary_err_bps,
            }
        }),
        2 => (0usize..3).prop_map(|name_idx| McpAction::InvalidToolName { name_idx }),
        2 => (0usize..3).prop_map(|tool_idx| McpAction::InvalidToolArgs { tool_idx }),
        1 => Just(McpAction::UnknownMethod),
        2 => any::<bool>()
            .prop_map(|include_notification| McpAction::JsonRpcBatch { include_notification }),
        3 => arb_auth_check_kind().prop_map(|kind| McpAction::HttpAuthCheck { kind }),
    ]
}

struct McpParityOracle {
    active_forks: BTreeSet<String>,
    alarm_states: BTreeMap<String, AlarmState>,
    expected_audit: Vec<(String, bool)>,
}

impl McpParityOracle {
    fn new() -> Self {
        let mut alarm_states = BTreeMap::new();
        alarm_states.insert("alm-mbt-1".to_string(), AlarmState::Firing);
        alarm_states.insert("alm-mbt-2".to_string(), AlarmState::Resolved);
        Self {
            active_forks: BTreeSet::new(),
            alarm_states,
            expected_audit: Vec::new(),
        }
    }

    fn record_tool(&mut self, tool: &str, succeeded: bool) {
        self.expected_audit.push((tool.to_string(), succeeded));
    }
}

fn send_stdio_one(server: &McpServer<MbtPlatformHarness>, payload: &Value) -> Option<Value> {
    let mut input = payload.to_string();
    input.push('\n');
    let mut out = Vec::new();
    server
        .serve_stdio(Cursor::new(input.into_bytes()), &mut out)
        .expect("serve_stdio");
    let text = String::from_utf8(out).expect("utf8 stdio output");
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(serde_json::from_str(trimmed).expect("valid JSON-RPC stdio response"))
    }
}

async fn send_http_mcp_raw(
    client: &Client<hyper_util::client::legacy::connect::HttpConnector, Full<Bytes>>,
    addr: SocketAddr,
    auth_header: Option<&str>,
    origin_header: Option<&str>,
    payload: &Value,
) -> (StatusCode, Option<Value>) {
    let mut builder = Request::builder()
        .method(Method::POST)
        .uri(format!("http://{addr}/mcp"))
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(auth) = auth_header {
        builder = builder.header(header::AUTHORIZATION, auth);
    }
    if let Some(origin) = origin_header {
        builder = builder.header("origin", origin);
    }
    let req = builder
        .body(Full::new(Bytes::from(payload.to_string())))
        .expect("build HTTP MCP request");
    let resp = client.request(req).await.expect("send HTTP MCP request");
    let status = resp.status();
    let bytes = resp
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let parsed = if bytes.is_empty() {
        None
    } else {
        Some(serde_json::from_slice(&bytes).expect("parse HTTP JSON response"))
    };
    (status, parsed)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(16))]

    #[test]
    fn mbt_mcp_stdio_vs_http_stateful_parity(
        actions in prop::collection::vec(arb_mcp_action(), 1..=28)
    ) {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build tokio runtime");

        rt.block_on(async {
            let stdio_harness = Arc::new(MbtPlatformHarness::new());
            let http_harness = Arc::new(MbtPlatformHarness::new());

            let stdio_audit: Arc<Mutex<Vec<McpToolCallEvent>>> = Arc::new(Mutex::new(Vec::new()));
            let http_audit: Arc<Mutex<Vec<McpToolCallEvent>>> = Arc::new(Mutex::new(Vec::new()));

            let stdio_audit_cb = Arc::clone(&stdio_audit);
            let stdio_server = McpServer::new(Arc::clone(&stdio_harness))
                .with_platform_extensions(stdio_harness.clone())
                .with_tool_observer(move |ev| {
                    stdio_audit_cb.lock().unwrap().push(ev.clone());
                });

            let http_audit_cb = Arc::clone(&http_audit);
            let http_server = Arc::new(
                McpServer::new(Arc::clone(&http_harness))
                    .with_bearer_token(MCP_BEARER_TOKEN)
                    .with_platform_extensions(http_harness.clone())
                    .with_tool_observer(move |ev| {
                        http_audit_cb.lock().unwrap().push(ev.clone());
                    }),
            );

            let handle = Arc::clone(&http_server)
                .start_http_server("127.0.0.1:0".parse().unwrap())
                .await
                .expect("start Streamable HTTP MCP server");
            let addr = handle.local_addr();
            let client: Client<_, Full<Bytes>> =
                Client::builder(TokioExecutor::new()).build_http();
            let valid_auth = format!("Bearer {MCP_BEARER_TOKEN}");

            let mut oracle = McpParityOracle::new();
            let mut next_id = 1i64;

            for action in actions {
                match action {
                    McpAction::HttpAuthCheck { kind } => {
                        let req = json!({
                            "jsonrpc": "2.0",
                            "id": next_id,
                            "method": "tools/call",
                            "params": { "name": "fork_list", "arguments": {} }
                        });
                        next_id += 1;

                        let audit_len_before = http_audit.lock().unwrap().len();
                        match kind {
                            AuthCheckKind::MissingAuth => {
                                let (status, body) =
                                    send_http_mcp_raw(&client, addr, None, None, &req).await;
                                assert_eq!(status, StatusCode::UNAUTHORIZED);
                                assert_eq!(body.unwrap()["error"]["code"], -32000);
                                assert_eq!(
                                    http_audit.lock().unwrap().len(),
                                    audit_len_before,
                                    "unauthorized call must not trigger tool_observer"
                                );
                            }
                            AuthCheckKind::WrongBearer => {
                                let (status, body) = send_http_mcp_raw(
                                    &client,
                                    addr,
                                    Some("Bearer wrong-token"),
                                    None,
                                    &req,
                                )
                                .await;
                                assert_eq!(status, StatusCode::UNAUTHORIZED);
                                assert_eq!(body.unwrap()["error"]["code"], -32000);
                                assert_eq!(http_audit.lock().unwrap().len(), audit_len_before);
                            }
                            AuthCheckKind::NonBearerScheme => {
                                let (status, body) = send_http_mcp_raw(
                                    &client,
                                    addr,
                                    Some("Basic dXNlcjpwYXNz"),
                                    None,
                                    &req,
                                )
                                .await;
                                assert_eq!(status, StatusCode::UNAUTHORIZED);
                                assert_eq!(body.unwrap()["error"]["code"], -32000);
                                assert_eq!(http_audit.lock().unwrap().len(), audit_len_before);
                            }
                            AuthCheckKind::ForbiddenOrigin => {
                                let (status, body) = send_http_mcp_raw(
                                    &client,
                                    addr,
                                    Some(&valid_auth),
                                    Some("https://evil.example.com"),
                                    &req,
                                )
                                .await;
                                assert_eq!(status, StatusCode::FORBIDDEN);
                                assert_eq!(body.unwrap()["error"]["code"], -32001);
                                assert_eq!(http_audit.lock().unwrap().len(), audit_len_before);
                            }
                            AuthCheckKind::AllowedLoopbackOrigin => {
                                // Valid loopback origin + valid bearer: execute on stdio too so
                                // both servers & audit logs stay in lockstep.
                                let stdio_resp = send_stdio_one(&stdio_server, &req);
                                let (status, http_resp) = send_http_mcp_raw(
                                    &client,
                                    addr,
                                    Some(&valid_auth),
                                    Some("http://127.0.0.1:3000"),
                                    &req,
                                )
                                .await;
                                assert_eq!(status, StatusCode::OK);
                                assert_eq!(stdio_resp, http_resp);
                                oracle.record_tool("fork_list", true);
                            }
                        }
                    }
                    McpAction::NotificationInitialized => {
                        let req = json!({
                            "jsonrpc": "2.0",
                            "method": "notifications/initialized"
                        });
                        let stdio_resp = send_stdio_one(&stdio_server, &req);
                        let (status, http_resp) =
                            send_http_mcp_raw(&client, addr, Some(&valid_auth), None, &req).await;
                        assert_eq!(stdio_resp, None);
                        assert_eq!(status, StatusCode::ACCEPTED);
                        assert_eq!(http_resp, None);
                    }
                    McpAction::JsonRpcBatch {
                        include_notification,
                    } => {
                        let id1 = next_id;
                        let id2 = next_id + 1;
                        next_id += 2;
                        let mut batch = vec![
                            json!({ "jsonrpc": "2.0", "id": id1, "method": "ping" }),
                            json!({
                                "jsonrpc": "2.0",
                                "id": id2,
                                "method": "tools/call",
                                "params": { "name": "fork_list", "arguments": {} }
                            }),
                        ];
                        if include_notification {
                            batch.push(json!({
                                "jsonrpc": "2.0",
                                "method": "notifications/initialized"
                            }));
                        }
                        let payload = Value::Array(batch);
                        let stdio_resp = send_stdio_one(&stdio_server, &payload);
                        let (status, http_resp) =
                            send_http_mcp_raw(&client, addr, Some(&valid_auth), None, &payload)
                                .await;
                        assert_eq!(status, StatusCode::OK);
                        assert_eq!(stdio_resp, http_resp);
                        // Notification omitted from batch response array
                        assert_eq!(stdio_resp.unwrap().as_array().unwrap().len(), 2);
                        oracle.record_tool("fork_list", true);
                    }
                    other => {
                        let id = next_id;
                        next_id += 1;

                        let req = match other {
                            McpAction::Initialize => json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "method": "initialize",
                                "params": { "protocolVersion": MCP_PROTOCOL_VERSION }
                            }),
                            McpAction::Ping => json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "method": "ping"
                            }),
                            McpAction::ToolsList => json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "method": "tools/list"
                            }),
                            McpAction::ForkCreate { fork_idx, port } => {
                                let fork_id = format!("mbt-fork-{fork_idx}");
                                oracle.active_forks.insert(fork_id.clone());
                                oracle.record_tool("fork_create", true);
                                json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "method": "tools/call",
                                    "params": {
                                        "name": "fork_create",
                                        "arguments": {
                                            "fork_id": fork_id,
                                            "source_dir": "/golden/pg16",
                                            "target_root": "/tmp/forks",
                                            "backend": "apfs",
                                            "mask_pii": true,
                                            "mask_salt": "salt",
                                            "virtual_time_offset_sec": 0,
                                            "db_port": port,
                                            "egress_stub_endpoint": null
                                        }
                                    }
                                })
                            }
                            McpAction::ForkList => {
                                oracle.record_tool("fork_list", true);
                                json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "method": "tools/call",
                                    "params": { "name": "fork_list", "arguments": {} }
                                })
                            }
                            McpAction::ForkDestroy { fork_idx } => {
                                let fork_id = format!("mbt-fork-{fork_idx}");
                                oracle.active_forks.remove(&fork_id);
                                oracle.record_tool("fork_destroy", true);
                                json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "method": "tools/call",
                                    "params": {
                                        "name": "fork_destroy",
                                        "arguments": { "fork_id": fork_id }
                                    }
                                })
                            }
                            McpAction::AlarmList { active_only } => {
                                oracle.record_tool("alarm_list", true);
                                json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "method": "tools/call",
                                    "params": {
                                        "name": "alarm_list",
                                        "arguments": { "active_only": active_only }
                                    }
                                })
                            }
                            McpAction::AlarmAck {
                                alarm_idx,
                                actor_idx,
                            } => {
                                let alarm_id = MCP_ALARM_IDS[alarm_idx];
                                let actor = STORE_ACTORS[actor_idx];
                                // AlarmEngine::acknowledge_alarm succeeds if the alarm exists in AlarmStore.
                                let exists = oracle.alarm_states.contains_key(alarm_id);
                                if exists {
                                    if let Some(st) = oracle.alarm_states.get_mut(alarm_id) {
                                        if *st == AlarmState::Firing {
                                            *st = AlarmState::Acknowledged;
                                        }
                                    }
                                }
                                oracle.record_tool("alarm_ack", exists);
                                json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "method": "tools/call",
                                    "params": {
                                        "name": "alarm_ack",
                                        "arguments": { "alarm_id": alarm_id, "actor": actor }
                                    }
                                })
                            }
                            McpAction::PrApprove {
                                repo_idx,
                                pr_number,
                                commit_idx,
                                approved,
                            } => {
                                oracle.record_tool("pr_approve", true);
                                json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "method": "tools/call",
                                    "params": {
                                        "name": "pr_approve",
                                        "arguments": {
                                            "repo": STORE_REPOS[repo_idx],
                                            "pr_number": pr_number,
                                            "commit_sha": STORE_COMMITS[commit_idx],
                                            "actor": "alice",
                                            "approved": approved
                                        }
                                    }
                                })
                            }
                            McpAction::PolicyEval {
                                delete_count,
                                malformed_json,
                            } => {
                                oracle.record_tool("policy_eval", !malformed_json);
                                let rules_json = if malformed_json {
                                    "{not-valid-json".to_string()
                                } else {
                                    json!([{
                                        "id": "no-deletes",
                                        "description": "No deletes",
                                        "expression": "iac.actions.delete == 0",
                                        "severity": "high"
                                    }])
                                    .to_string()
                                };
                                let input_json = json!({
                                    "iac": { "actions": { "delete": delete_count } }
                                })
                                .to_string();
                                json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "method": "tools/call",
                                    "params": {
                                        "name": "policy_eval",
                                        "arguments": {
                                            "rules_json": rules_json,
                                            "input_json": input_json
                                        }
                                    }
                                })
                            }
                            McpAction::CanaryEval {
                                sample_count,
                                canary_err_bps,
                            } => {
                                oracle.record_tool("canary_eval", true);
                                let window_json = json!({
                                    "service": "checkout-api",
                                    "step_weight_pct": 25,
                                    "sample_count": sample_count,
                                    "min_required_samples": 100,
                                    "baseline_error_rate": 0.005,
                                    "canary_error_rate": (canary_err_bps as f64) / 10_000.0,
                                    "max_error_rate_delta": 0.02,
                                    "baseline_p99_ms": 100.0,
                                    "canary_p99_ms": 110.0,
                                    "max_p99_ratio": 1.3
                                })
                                .to_string();
                                json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "method": "tools/call",
                                    "params": {
                                        "name": "canary_eval",
                                        "arguments": { "window_json": window_json }
                                    }
                                })
                            }
                            McpAction::InvalidToolName { name_idx } => {
                                let name = format!("nonexistent_tool_{name_idx}");
                                oracle.record_tool(&name, false);
                                json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "method": "tools/call",
                                    "params": { "name": name, "arguments": {} }
                                })
                            }
                            McpAction::InvalidToolArgs { tool_idx } => {
                                let (name, bad_args) = match tool_idx {
                                    0 => ("fork_destroy", json!({ "wrong_field": 123 })),
                                    1 => ("pr_approve", json!({ "repo": "acme/x" })),
                                    _ => ("fork_list", json!("not-an-object")),
                                };
                                oracle.record_tool(name, false);
                                json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "method": "tools/call",
                                    "params": { "name": name, "arguments": bad_args }
                                })
                            }
                            McpAction::UnknownMethod => json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "method": "makefast/does_not_exist"
                            }),
                            McpAction::NotificationInitialized
                            | McpAction::JsonRpcBatch { .. }
                            | McpAction::HttpAuthCheck { .. } => unreachable!(),
                        };

                        let stdio_resp = send_stdio_one(&stdio_server, &req);
                        let (status, http_resp) =
                            send_http_mcp_raw(&client, addr, Some(&valid_auth), None, &req).await;
                        assert_eq!(status, StatusCode::OK);
                        assert_eq!(
                            stdio_resp, http_resp,
                            "stdio vs HTTP response mismatch for request: {req}"
                        );
                    }
                }
            }

            // Verify exact audit trail parity between stdio, HTTP, and oracle.
            let stdio_events = stdio_audit.lock().unwrap().clone();
            let http_events = http_audit.lock().unwrap().clone();
            assert_eq!(
                stdio_events, http_events,
                "stdio vs HTTP McpToolCallEvent audit trails diverged"
            );
            let observed_summary: Vec<(String, bool)> = stdio_events
                .iter()
                .map(|e| (e.tool_name.clone(), e.succeeded))
                .collect();
            assert_eq!(
                observed_summary, oracle.expected_audit,
                "audit trail summary diverged from oracle"
            );

            // Verify final active forks in both harnesses match oracle.
            let stdio_forks: BTreeSet<String> = stdio_harness
                .fork_list()
                .unwrap()
                .into_iter()
                .map(|f| f.fork_id)
                .collect();
            let http_forks: BTreeSet<String> = http_harness
                .fork_list()
                .unwrap()
                .into_iter()
                .map(|f| f.fork_id)
                .collect();
            assert_eq!(stdio_forks, oracle.active_forks);
            assert_eq!(http_forks, oracle.active_forks);

            handle.shutdown().await;
        });
    }
}

// ============================================================================
// 3. Slack v0 HMAC-SHA256 & Replay-Window State Machine MBT
// ============================================================================

const SLACK_SECRET: &[u8] = b"mbt-slack-signing-secret-v0";
const SLACK_WRONG_SECRET: &[u8] = b"wrong-signing-secret-v0";
const SLACK_BODIES: [&[u8]; 6] = [
    br#"payload={"user":{"username":"alice"},"actions":[{"action_id":"approve_pr","value":"{\"repo\":\"acme/a\",\"pr_number\":1,\"commit_sha\":\"aaa\"}"}]}"#,
    br#"payload={"user":{"username":"bob"},"actions":[{"action_id":"reject_pr","value":"{\"repo\":\"acme/a\",\"pr_number\":2,\"commit_sha\":\"bbb\"}"}]}"#,
    br#"{"actor_handle":"carol","repo":"acme/b","pr_number":3,"commit_sha":"ccc","approved":true}"#,
    br#"{"actor_handle":"dave","repo":"acme/b","pr_number":4,"commit_sha":"ddd","approved":false}"#,
    br#"{"actor_handle":"erin","repo":"acme/c","pr_number":5,"commit_sha":"eee","approved":true}"#,
    br#""#,
];

#[derive(Debug, Clone, Copy)]
enum MalformedHeaderKind {
    MissingPrefix,
    InvalidHex,
    TruncatedDigest,
    EmptyTimestamp,
    WhitespaceTimestamp,
}

#[derive(Debug, Clone)]
enum SlackAction {
    AdvanceClock {
        delta_secs: i64,
    },
    SendValid {
        skew_pct: i64, // -100..=100 mapped into [-max_skew, +max_skew]
        body_idx: usize,
    },
    SendExpired {
        extra_past_secs: i64,
        body_idx: usize,
    },
    SendFutureSkewed {
        extra_future_secs: i64,
        body_idx: usize,
    },
    SendTamperedBody {
        skew_pct: i64,
        body_idx: usize,
    },
    SendWrongSecret {
        skew_pct: i64,
        body_idx: usize,
    },
    SendMalformed {
        kind: MalformedHeaderKind,
        body_idx: usize,
    },
    ReplayPrevious {
        history_idx: usize,
        uppercase_sig: bool,
    },
}

fn arb_malformed_kind() -> impl Strategy<Value = MalformedHeaderKind> {
    prop_oneof![
        Just(MalformedHeaderKind::MissingPrefix),
        Just(MalformedHeaderKind::InvalidHex),
        Just(MalformedHeaderKind::TruncatedDigest),
        Just(MalformedHeaderKind::EmptyTimestamp),
        Just(MalformedHeaderKind::WhitespaceTimestamp),
    ]
}

fn arb_slack_action() -> impl Strategy<Value = SlackAction> {
    prop_oneof![
        3 => (0i64..=180).prop_map(|delta_secs| SlackAction::AdvanceClock { delta_secs }),
        5 => (-100i64..=100, 0usize..SLACK_BODIES.len())
            .prop_map(|(skew_pct, body_idx)| SlackAction::SendValid { skew_pct, body_idx }),
        2 => (1i64..=600, 0usize..SLACK_BODIES.len()).prop_map(|(extra_past_secs, body_idx)| {
            SlackAction::SendExpired {
                extra_past_secs,
                body_idx,
            }
        }),
        2 => (1i64..=600, 0usize..SLACK_BODIES.len()).prop_map(|(extra_future_secs, body_idx)| {
            SlackAction::SendFutureSkewed {
                extra_future_secs,
                body_idx,
            }
        }),
        2 => (-100i64..=100, 0usize..SLACK_BODIES.len())
            .prop_map(|(skew_pct, body_idx)| SlackAction::SendTamperedBody { skew_pct, body_idx }),
        2 => (-100i64..=100, 0usize..SLACK_BODIES.len())
            .prop_map(|(skew_pct, body_idx)| SlackAction::SendWrongSecret { skew_pct, body_idx }),
        2 => (arb_malformed_kind(), 0usize..SLACK_BODIES.len())
            .prop_map(|(kind, body_idx)| SlackAction::SendMalformed { kind, body_idx }),
        4 => (0usize..32, any::<bool>()).prop_map(|(history_idx, uppercase_sig)| {
            SlackAction::ReplayPrevious {
                history_idx,
                uppercase_sig,
            }
        }),
    ]
}

/// Independent reference model of Slack `v0` HMAC + replay-window cache.
struct SlackReplayOracle {
    max_entries: usize,
    seen: HashMap<String, i64>,
    heap: BinaryHeap<Reverse<(i64, u64, String)>>,
    next_seq: u64,
}

impl SlackReplayOracle {
    fn new(max_entries: usize) -> Self {
        Self {
            max_entries: max_entries.max(1),
            seen: HashMap::new(),
            heap: BinaryHeap::new(),
            next_seq: 0,
        }
    }

    fn verify_stateless(
        secret: &[u8],
        timestamp: &str,
        signature_header: &str,
        raw_body: &[u8],
        now_epoch_secs: i64,
        max_skew_secs: i64,
    ) -> bool {
        if secret.is_empty() || max_skew_secs < 0 {
            return false;
        }
        if timestamp.is_empty() || timestamp != timestamp.trim() {
            return false;
        }
        let Ok(ts) = timestamp.parse::<i64>() else {
            return false;
        };
        if (i128::from(now_epoch_secs) - i128::from(ts)).abs() > i128::from(max_skew_secs) {
            return false;
        }
        let Some(hex_part) = signature_header.trim().strip_prefix("v0=") else {
            return false;
        };
        let Ok(decoded) = hex::decode(hex_part) else {
            return false;
        };
        if decoded.len() != 32 {
            return false;
        }
        let expected = compute_slack_signature(secret, timestamp, raw_body);
        expected == format!("v0={}", hex_part.to_ascii_lowercase())
    }

    fn verify_and_record(
        &mut self,
        secret: &[u8],
        timestamp: &str,
        signature_header: &str,
        raw_body: &[u8],
        now_epoch_secs: i64,
        max_skew_secs: i64,
    ) -> bool {
        if !Self::verify_stateless(
            secret,
            timestamp,
            signature_header,
            raw_body,
            now_epoch_secs,
            max_skew_secs,
        ) {
            return false;
        }
        let ts = timestamp.parse::<i64>().unwrap();
        let canonical_key = format!(
            "{timestamp}:{}",
            signature_header.trim().to_ascii_lowercase()
        );

        let cutoff = now_epoch_secs.saturating_sub(max_skew_secs);
        while let Some(Reverse((oldest_ts, _, _))) = self.heap.peek() {
            if *oldest_ts < cutoff {
                if let Some(Reverse((exp_ts, _, exp_key))) = self.heap.pop() {
                    if self.seen.get(&exp_key).copied() == Some(exp_ts) {
                        self.seen.remove(&exp_key);
                    }
                }
            } else {
                break;
            }
        }

        if self.seen.contains_key(&canonical_key) {
            return false;
        }

        while self.seen.len() >= self.max_entries {
            if let Some(Reverse((ev_ts, _, ev_key))) = self.heap.pop() {
                if self.seen.get(&ev_key).copied() == Some(ev_ts) {
                    self.seen.remove(&ev_key);
                }
            } else {
                break;
            }
        }

        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        self.seen.insert(canonical_key.clone(), ts);
        self.heap.push(Reverse((ts, seq, canonical_key)));
        true
    }
}

fn uppercase_v0_hex(sig: &str) -> String {
    if let Some(hex_part) = sig.strip_prefix("v0=") {
        format!("v0={}", hex_part.to_ascii_uppercase())
    } else {
        sig.to_string()
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    #[test]
    fn mbt_slack_hmac_and_replay_window_state_machine(
        capacity in 2usize..=12,
        max_skew_secs in 60i64..=300,
        actions in prop::collection::vec(arb_slack_action(), 1..=60),
    ) {
        let guard = SlackReplayGuard::new(capacity);
        let mut oracle = SlackReplayOracle::new(capacity);
        let mut now: i64 = 1_750_000_000;
        let mut accepted_history: Vec<(String, String, Vec<u8>)> = Vec::new();

        for action in actions {
            match action {
                SlackAction::AdvanceClock { delta_secs } => {
                    now += delta_secs;
                }
                SlackAction::SendValid { skew_pct, body_idx } => {
                    let offset = (skew_pct * max_skew_secs) / 100;
                    let ts_str = (now + offset).to_string();
                    let body = SLACK_BODIES[body_idx];
                    let sig = compute_slack_signature(SLACK_SECRET, &ts_str, body);

                    // Stateless verification must always accept valid in-window signatures.
                    prop_assert!(verify_slack_signature(
                        SLACK_SECRET,
                        &ts_str,
                        &sig,
                        body,
                        now,
                        max_skew_secs
                    ));

                    let expected = oracle.verify_and_record(
                        SLACK_SECRET,
                        &ts_str,
                        &sig,
                        body,
                        now,
                        max_skew_secs,
                    );
                    let actual = guard.verify_and_record(
                        SLACK_SECRET,
                        &ts_str,
                        &sig,
                        body,
                        now,
                        max_skew_secs,
                    );
                    prop_assert_eq!(
                        actual,
                        expected,
                        "SendValid mismatch at now={}, ts={}",
                        now,
                        ts_str
                    );
                    if actual {
                        accepted_history.push((ts_str, sig, body.to_vec()));
                    }
                }
                SlackAction::SendExpired {
                    extra_past_secs,
                    body_idx,
                } => {
                    let ts_str = (now - max_skew_secs - extra_past_secs).to_string();
                    let body = SLACK_BODIES[body_idx];
                    let sig = compute_slack_signature(SLACK_SECRET, &ts_str, body);

                    prop_assert!(!verify_slack_signature(
                        SLACK_SECRET,
                        &ts_str,
                        &sig,
                        body,
                        now,
                        max_skew_secs
                    ));
                    prop_assert!(!oracle.verify_and_record(
                        SLACK_SECRET,
                        &ts_str,
                        &sig,
                        body,
                        now,
                        max_skew_secs
                    ));
                    prop_assert!(!guard.verify_and_record(
                        SLACK_SECRET,
                        &ts_str,
                        &sig,
                        body,
                        now,
                        max_skew_secs
                    ));
                }
                SlackAction::SendFutureSkewed {
                    extra_future_secs,
                    body_idx,
                } => {
                    let ts_str = (now + max_skew_secs + extra_future_secs).to_string();
                    let body = SLACK_BODIES[body_idx];
                    let sig = compute_slack_signature(SLACK_SECRET, &ts_str, body);

                    prop_assert!(!verify_slack_signature(
                        SLACK_SECRET,
                        &ts_str,
                        &sig,
                        body,
                        now,
                        max_skew_secs
                    ));
                    prop_assert!(!oracle.verify_and_record(
                        SLACK_SECRET,
                        &ts_str,
                        &sig,
                        body,
                        now,
                        max_skew_secs
                    ));
                    prop_assert!(!guard.verify_and_record(
                        SLACK_SECRET,
                        &ts_str,
                        &sig,
                        body,
                        now,
                        max_skew_secs
                    ));
                }
                SlackAction::SendTamperedBody { skew_pct, body_idx } => {
                    let offset = (skew_pct * max_skew_secs) / 100;
                    let ts_str = (now + offset).to_string();
                    let orig_body = SLACK_BODIES[body_idx];
                    let mut tampered = orig_body.to_vec();
                    tampered.push(b'!');
                    let sig = compute_slack_signature(SLACK_SECRET, &ts_str, orig_body);

                    prop_assert!(!verify_slack_signature(
                        SLACK_SECRET,
                        &ts_str,
                        &sig,
                        &tampered,
                        now,
                        max_skew_secs
                    ));
                    prop_assert!(!guard.verify_and_record(
                        SLACK_SECRET,
                        &ts_str,
                        &sig,
                        &tampered,
                        now,
                        max_skew_secs
                    ));
                }
                SlackAction::SendWrongSecret { skew_pct, body_idx } => {
                    let offset = (skew_pct * max_skew_secs) / 100;
                    let ts_str = (now + offset).to_string();
                    let body = SLACK_BODIES[body_idx];
                    let sig = compute_slack_signature(SLACK_WRONG_SECRET, &ts_str, body);

                    prop_assert!(!verify_slack_signature(
                        SLACK_SECRET,
                        &ts_str,
                        &sig,
                        body,
                        now,
                        max_skew_secs
                    ));
                    prop_assert!(!guard.verify_and_record(
                        SLACK_SECRET,
                        &ts_str,
                        &sig,
                        body,
                        now,
                        max_skew_secs
                    ));
                }
                SlackAction::SendMalformed { kind, body_idx } => {
                    let body = SLACK_BODIES[body_idx];
                    let ts_normal = now.to_string();
                    let valid_sig = compute_slack_signature(SLACK_SECRET, &ts_normal, body);
                    let (ts, sig) = match kind {
                        MalformedHeaderKind::MissingPrefix => {
                            (ts_normal, valid_sig.trim_start_matches("v0=").to_string())
                        }
                        MalformedHeaderKind::InvalidHex => {
                            (ts_normal, format!("v0={}", "zz".repeat(32)))
                        }
                        MalformedHeaderKind::TruncatedDigest => {
                            (ts_normal, valid_sig[..20].to_string())
                        }
                        MalformedHeaderKind::EmptyTimestamp => (String::new(), valid_sig),
                        MalformedHeaderKind::WhitespaceTimestamp => {
                            (format!(" {ts_normal} "), valid_sig)
                        }
                    };
                    prop_assert!(!verify_slack_signature(
                        SLACK_SECRET,
                        &ts,
                        &sig,
                        body,
                        now,
                        max_skew_secs
                    ));
                    prop_assert!(!guard.verify_and_record(
                        SLACK_SECRET,
                        &ts,
                        &sig,
                        body,
                        now,
                        max_skew_secs
                    ));
                }
                SlackAction::ReplayPrevious {
                    history_idx,
                    uppercase_sig,
                } => {
                    if accepted_history.is_empty() {
                        continue;
                    }
                    let (ts_str, sig, body) =
                        &accepted_history[history_idx % accepted_history.len()];
                    let replay_sig = if uppercase_sig {
                        uppercase_v0_hex(sig)
                    } else {
                        sig.clone()
                    };

                    let expected = oracle.verify_and_record(
                        SLACK_SECRET,
                        ts_str,
                        &replay_sig,
                        body,
                        now,
                        max_skew_secs,
                    );
                    let actual = guard.verify_and_record(
                        SLACK_SECRET,
                        ts_str,
                        &replay_sig,
                        body,
                        now,
                        max_skew_secs,
                    );
                    prop_assert_eq!(
                        actual,
                        expected,
                        "ReplayPrevious mismatch (uppercase={}, now={}, ts={})",
                        uppercase_sig,
                        now,
                        ts_str
                    );
                }
            }
        }
    }
}

#[test]
fn mbt_slack_replay_guard_out_of_order_expiry_and_case_malleability() {
    let guard = SlackReplayGuard::new(2);
    let max_skew = 300;

    // 1. Hex-case malleability must NOT bypass replay protection.
    let ts_a = "1050";
    let body_a = b"action=approve&pr=1";
    let sig_a = compute_slack_signature(SLACK_SECRET, ts_a, body_a);
    let sig_a_upper = uppercase_v0_hex(&sig_a);
    assert!(guard.verify_and_record(SLACK_SECRET, ts_a, &sig_a, body_a, 1000, max_skew));
    assert!(
        !guard.verify_and_record(SLACK_SECRET, ts_a, &sig_a_upper, body_a, 1000, max_skew),
        "uppercased hex signature must be rejected as a replay"
    );

    // 2. Out-of-order timestamp arrival followed by clock advance must evict expired
    //    entry B (ts=900) BEFORE live entry A (ts=1050) when entry C arrives at now=1250.
    let ts_b = "900";
    let body_b = b"action=approve&pr=2";
    let sig_b = compute_slack_signature(SLACK_SECRET, ts_b, body_b);
    assert!(guard.verify_and_record(SLACK_SECRET, ts_b, &sig_b, body_b, 1000, max_skew));

    let ts_c = "1250";
    let body_c = b"action=approve&pr=3";
    let sig_c = compute_slack_signature(SLACK_SECRET, ts_c, body_c);
    assert!(guard.verify_and_record(SLACK_SECRET, ts_c, &sig_c, body_c, 1250, max_skew));

    // Entry A (ts=1050) is still within 300s of now=1250 and must STILL be blocked from replay.
    assert!(
        !guard.verify_and_record(SLACK_SECRET, ts_a, &sig_a, body_a, 1250, max_skew),
        "live entry A must not have been evicted ahead of expired entry B"
    );
}
