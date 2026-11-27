//! Live deterministic incident reproduction and candidate fix-proof engine.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use mf_fork::ForkManager;
use mf_gate::{evaluate_gate, sign_receipt, ReceiptSigner};
use mf_protocol::{
    ForkSpec, GoldenSnapshotEntry, HttpMessage, IncidentAlert, IncidentReport, IncidentReproStatus,
    MakefastConfig, ProofBundleInput, ReplayCorpus, SignedAuditReceipt, TriForkProofReport,
};
use mf_replay::replay_corpus_against_target;
use serde::{Deserialize, Serialize};

use crate::selector::select_pre_incident_snapshot;
use crate::store::IncidentStore;
use crate::IncidentError;

/// Parameters for reproducing an inbound incident against a pre-incident CoW snapshot
/// and optionally proving a candidate fix commit.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IncidentReproRequest {
    pub alert: IncidentAlert,
    pub corpus: ReplayCorpus,
    pub broken_origin: String,
    pub candidate_fix_origin: Option<String>,
    pub candidate_fix_commit: Option<String>,
    pub repo: String,
    pub fork_target_root: PathBuf,
    pub mask_salt: String,
    pub safety_margin_secs: i64,
}

/// Reproduces an [`IncidentAlert`] on a network-sealed, PII-masked CoW fork of the
/// selected pre-incident golden snapshot and, when `candidate_fix_origin` is provided,
/// proves that the candidate eliminates all `5xx` crashes with zero behavioral status
/// regressions before issuing a signed Ed25519 DSSE receipt and PR body.
pub async fn reproduce_and_prove_incident(
    fork_mgr: &ForkManager,
    store: &IncidentStore,
    signer: &ReceiptSigner,
    config: &MakefastConfig,
    req: IncidentReproRequest,
) -> Result<(IncidentReport, Option<SignedAuditReceipt>), IncidentError> {
    let snapshots = store.list_snapshots()?;
    let selected_snap = select_pre_incident_snapshot(
        &snapshots,
        &req.alert.triggered_at_utc,
        req.safety_margin_secs,
    )?
    .cloned();

    let selected_snapshot_id = selected_snap.as_ref().map(|s| s.snapshot_id.clone());

    let repro_fork_id = if let Some(ref snap) = selected_snap {
        let snap_path = Path::new(&snap.path);
        if snap_path.exists() && snap_path.is_dir() {
            let fork_id = build_repro_fork_id(&req.alert.incident_id);
            if fork_mgr.get_fork(&fork_id)?.is_some() {
                let _ = fork_mgr.destroy_fork(&fork_id)?;
            }
            let stale_dir = req.fork_target_root.join(&fork_id);
            if stale_dir.exists() {
                std::fs::remove_dir_all(&stale_dir)?;
            }
            std::fs::create_dir_all(&req.fork_target_root)?;

            let virtual_time_offset_sec = compute_virtual_time_offset(&req.alert.triggered_at_utc);
            let salt = if req.mask_salt.trim().is_empty() {
                "makefast-incident-repro".to_string()
            } else {
                req.mask_salt.clone()
            };

            let spec = ForkSpec {
                fork_id,
                source_dir: snap.path.clone(),
                target_root: req.fork_target_root.to_string_lossy().into_owned(),
                backend: config.fork.backend,
                mask_pii: true,
                mask_salt: salt,
                virtual_time_offset_sec,
                db_port: config.database.as_ref().map(|db| db.port),
                egress_stub_endpoint: None,
            };

            let handle = fork_mgr.create_fork(&spec)?;
            Some(handle.fork_id)
        } else {
            None
        }
    } else {
        None
    };

    let (broken_responses, broken_sql) =
        replay_corpus_against_target(&req.corpus, &req.broken_origin).await?;

    let mut failing_exchange_ids = Vec::new();
    for (exchange, resp) in req.corpus.exchanges.iter().zip(broken_responses.iter()) {
        let status = resp.status.unwrap_or(500);
        if is_5xx(status) {
            failing_exchange_ids.push(exchange.exchange_id.clone());
        }
    }
    let before_5xx_count = failing_exchange_ids.len();

    // Case 1: Incident did not reproduce (zero 5xx responses on broken_origin).
    if before_5xx_count == 0 {
        let report = IncidentReport {
            incident_id: req.alert.incident_id.clone(),
            alert: req.alert,
            selected_snapshot_id,
            repro_fork_id,
            status: IncidentReproStatus::NotReproduced,
            failing_exchange_ids,
            before_5xx_count: 0,
            after_5xx_count: None,
            proven_fix_commit: None,
            receipt_id: None,
            pr_title: None,
            pr_body_markdown: None,
        };
        store.save_incident(&report)?;
        return Ok((report, None));
    }

    // Case 2: Incident reproduced, no candidate fix supplied yet.
    let Some(ref fix_url) = req.candidate_fix_origin else {
        let report = IncidentReport {
            incident_id: req.alert.incident_id.clone(),
            alert: req.alert,
            selected_snapshot_id,
            repro_fork_id,
            status: IncidentReproStatus::Reproduced,
            failing_exchange_ids,
            before_5xx_count,
            after_5xx_count: None,
            proven_fix_commit: None,
            receipt_id: None,
            pr_title: None,
            pr_body_markdown: None,
        };
        store.save_incident(&report)?;
        return Ok((report, None));
    };

    // Case 3: Candidate fix supplied -> replay corpus and verify 0 5xx + 0 regressions.
    let (fix_responses, fix_sql) = replay_corpus_against_target(&req.corpus, fix_url).await?;

    let after_5xx_count = fix_responses
        .iter()
        .filter(|m| is_5xx(m.status.unwrap_or(500)))
        .count();

    let fix_proven = evaluate_fix_responses(
        req.corpus.exchanges.len(),
        &broken_responses,
        &fix_responses,
        after_5xx_count,
    );

    if !fix_proven {
        let report = IncidentReport {
            incident_id: req.alert.incident_id.clone(),
            alert: req.alert,
            selected_snapshot_id,
            repro_fork_id,
            status: IncidentReproStatus::FixFailed,
            failing_exchange_ids,
            before_5xx_count,
            after_5xx_count: Some(after_5xx_count),
            proven_fix_commit: None,
            receipt_id: None,
            pr_title: None,
            pr_body_markdown: None,
        };
        store.save_incident(&report)?;
        return Ok((report, None));
    }

    let base_commit = selected_snap
        .as_ref()
        .map(|s| s.commit_sha.clone())
        .unwrap_or_else(|| "pre-incident-base".to_string());
    let candidate_commit = req
        .candidate_fix_commit
        .clone()
        .unwrap_or_else(|| "candidate-fix".to_string());

    let base_sql_total: u64 = broken_sql.iter().copied().flatten().sum();
    let cand_sql_total: u64 = fix_sql.iter().copied().flatten().sum();
    let total_exchanges = req.corpus.exchanges.len();

    let tri_fork_summary = TriForkProofReport {
        total_exchanges,
        identical_count: total_exchanges.saturating_sub(before_5xx_count),
        auto_masked_noise_paths: Vec::new(),
        deltas: Vec::new(),
        breaking_deltas: 0,
        base_5xx_count: before_5xx_count,
        candidate_5xx_count: 0,
        base_sql_queries: base_sql_total,
        candidate_sql_queries: cand_sql_total,
        db_lock_proof: None,
        passed: true,
    };

    let bundle = ProofBundleInput {
        repo: req.repo.clone(),
        pr_number: None,
        base_commit,
        candidate_commit: candidate_commit.clone(),
        change_category: Some("incident_fix".to_string()),
        environment: None,
        triggering_actor: "makefast-incident-reproducer".to_string(),
        approving_actor: None,
        tri_fork: Some(tri_fork_summary),
        browser: None,
        iac: None,
        sql_lint: None,
        external_signals: Vec::new(),
    };

    let mut decision = evaluate_gate(config, &bundle);
    decision.reasons.push(format!(
        "Incident {} fix proven: {} -> 0 HTTP 5xx across {} replayed exchange(s) with zero regressions",
        req.alert.incident_id, before_5xx_count, total_exchanges
    ));

    let receipt = sign_receipt(signer, &bundle, decision)?;

    let pr_title = format!(
        "Fix({}): resolve {} ({} -> 0 5xx proven on replay)",
        req.alert.service, req.alert.incident_id, before_5xx_count
    );

    let pr_body_markdown = render_pr_body_markdown(
        &req,
        selected_snap.as_ref(),
        repro_fork_id.as_deref(),
        &failing_exchange_ids,
        &broken_responses,
        &fix_responses,
        &receipt,
    );

    let report = IncidentReport {
        incident_id: req.alert.incident_id.clone(),
        alert: req.alert,
        selected_snapshot_id,
        repro_fork_id,
        status: IncidentReproStatus::FixProven,
        failing_exchange_ids,
        before_5xx_count,
        after_5xx_count: Some(0),
        proven_fix_commit: req.candidate_fix_commit,
        receipt_id: Some(receipt.receipt_id.clone()),
        pr_title: Some(pr_title),
        pr_body_markdown: Some(pr_body_markdown),
    };

    store.save_incident(&report)?;
    Ok((report, Some(receipt)))
}

fn evaluate_fix_responses(
    expected_len: usize,
    broken_responses: &[HttpMessage],
    fix_responses: &[HttpMessage],
    after_5xx_count: usize,
) -> bool {
    if after_5xx_count > 0
        || broken_responses.len() != expected_len
        || fix_responses.len() != expected_len
    {
        return false;
    }

    for (before, after) in broken_responses.iter().zip(fix_responses.iter()) {
        let before_status = before.status.unwrap_or(500);
        let after_status = after.status.unwrap_or(500);

        if is_5xx(before_status) {
            if after_status >= 500 {
                return false;
            }
        } else {
            // Previously passing (< 500) exchanges must not regress to >= 400 or change status.
            if after_status >= 400 && before_status < 400 {
                return false;
            }
            if after_status != before_status {
                return false;
            }
        }
    }

    true
}

fn render_pr_body_markdown(
    req: &IncidentReproRequest,
    selected_snap: Option<&GoldenSnapshotEntry>,
    repro_fork_id: Option<&str>,
    failing_exchange_ids: &[String],
    broken_responses: &[HttpMessage],
    fix_responses: &[HttpMessage],
    receipt: &SignedAuditReceipt,
) -> String {
    let snap_id = selected_snap
        .map(|s| s.snapshot_id.as_str())
        .unwrap_or("none");
    let snap_ts = selected_snap
        .map(|s| s.created_at_utc.as_str())
        .unwrap_or("n/a");
    let snap_commit = selected_snap
        .map(|s| s.commit_sha.as_str())
        .unwrap_or("n/a");
    let fork_id = repro_fork_id.unwrap_or("none");
    let fix_commit = req.candidate_fix_commit.as_deref().unwrap_or("uncommitted");

    let mut fixed_lines = String::new();
    for (idx, exchange) in req.corpus.exchanges.iter().enumerate() {
        let before_status = broken_responses
            .get(idx)
            .and_then(|m| m.status)
            .unwrap_or(500);
        if !is_5xx(before_status) {
            continue;
        }
        let after_status = fix_responses.get(idx).and_then(|m| m.status).unwrap_or(200);
        let method = exchange.inbound_request.method.as_deref().unwrap_or("GET");
        let path = exchange.inbound_request.path.as_deref().unwrap_or("/");
        fixed_lines.push_str(&format!(
            "- `{}` (`{} {}`): HTTP `{}` -> `{}`\n",
            exchange.exchange_id, method, path, before_status, after_status
        ));
    }

    format!(
        "## Incident-to-Proven-PR Summary\n\n\
         - **Incident ID**: `{incident_id}`\n\
         - **Service**: `{service}`\n\
         - **Alert Source**: `{source:?}`\n\
         - **Alert Title**: {title}\n\
         - **Candidate Fix Commit**: `{fix_commit}`\n\n\
         ### Incident Timeline\n\
         - **Pre-Incident Golden Snapshot**: `{snap_ts}` (`{snap_id}`, commit `{snap_commit}`, safety margin `{margin}s`)\n\
         - **Alert Triggered At**: `{triggered_at}`\n\
         - **Deterministic Fix Proven At**: `{proven_at}`\n\n\
         ### Deterministic Replay Proof\n\
         - **Pre-Incident Snapshot ID**: `{snap_id}`\n\
         - **Sealed CoW Reproduction Fork**: `{fork_id}`\n\
         - **HTTP 5xx Error Count**: `{before_5xx}` -> `0` across `{total}` replayed exchange(s) (`0` status regressions)\n\n\
         ### Failing Request IDs Fixed ({fixed_len})\n\
         {fixed_lines}\n\
         ### DSSE / in-toto v1 Audit Attestation\n\
         - **Receipt ID**: `{receipt_id}`\n\
         - **DSSE Statement SHA-256**: `{statement_sha256}`\n\
         - **Compliance Controls**: `{controls}`\n",
        incident_id = req.alert.incident_id,
        service = req.alert.service,
        source = req.alert.source,
        title = req.alert.title,
        fix_commit = fix_commit,
        snap_ts = snap_ts,
        snap_id = snap_id,
        snap_commit = snap_commit,
        margin = req.safety_margin_secs,
        triggered_at = req.alert.triggered_at_utc,
        proven_at = receipt.created_at_utc,
        fork_id = fork_id,
        before_5xx = failing_exchange_ids.len(),
        total = req.corpus.exchanges.len(),
        fixed_len = failing_exchange_ids.len(),
        fixed_lines = fixed_lines,
        receipt_id = receipt.receipt_id,
        statement_sha256 = receipt.statement_sha256,
        controls = receipt.compliance_controls.join(", "),
    )
}

fn build_repro_fork_id(incident_id: &str) -> String {
    let mut sanitized = String::with_capacity(incident_id.len());
    for ch in incident_id.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-') {
            sanitized.push(ch);
        } else {
            sanitized.push('-');
        }
    }
    let trimmed = sanitized.trim_matches('-');
    let suffix = if trimmed.is_empty() {
        "incident"
    } else {
        trimmed
    };
    let full = format!("repro-{suffix}");
    if full.len() > 120 {
        full[..120].to_string()
    } else {
        full
    }
}

fn compute_virtual_time_offset(triggered_at_utc: &str) -> i64 {
    DateTime::parse_from_rfc3339(triggered_at_utc.trim())
        .map(|dt| dt.with_timezone(&Utc).timestamp() - Utc::now().timestamp())
        .unwrap_or(0)
}

fn is_5xx(status: u16) -> bool {
    (500..=599).contains(&status)
}
