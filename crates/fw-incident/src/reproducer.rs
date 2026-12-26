//! Live deterministic incident reproduction and candidate fix-proof engine.

use std::io::{self, ErrorKind};
use std::net::IpAddr;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use fw_fork::{ForkCreateOptions, ForkManager};
use fw_gate::{evaluate_gate_with_primary_proof, sign_receipt, ReceiptSigner};
use fw_protocol::{
    sha256_hex, ExternalCheckSignal, ForgewayConfig, ForkSpec, GoldenSnapshotEntry, HttpMessage,
    IncidentAlert, IncidentReport, IncidentReproStatus, ProofBundleInput, ReplayCorpus, RiskLevel,
    SignedAuditReceipt,
};
use fw_replay::replay_corpus_against_target;
use rand::rngs::OsRng;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::Value;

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
    #[serde(default)]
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
    config: &ForgewayConfig,
    req: IncidentReproRequest,
) -> Result<(IncidentReport, Option<SignedAuditReceipt>), IncidentError> {
    validate_incident_replay_origin(&req.broken_origin, "broken_origin")?;
    if let Some(ref fix_origin) = req.candidate_fix_origin {
        validate_incident_replay_origin(fix_origin, "candidate_fix_origin")?;
    }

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
            if let Ok(root_meta) = std::fs::symlink_metadata(&req.fork_target_root) {
                if root_meta.file_type().is_symlink() {
                    return Err(IncidentError::Io(io::Error::new(
                        ErrorKind::InvalidInput,
                        format!(
                            "refusing symlinked fork_target_root `{}`",
                            req.fork_target_root.display()
                        ),
                    )));
                }
            }
            let stale_dir = req.fork_target_root.join(&fork_id);
            match std::fs::symlink_metadata(&stale_dir) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() {
                        return Err(IncidentError::Io(io::Error::new(
                            ErrorKind::InvalidInput,
                            format!(
                                "refusing to delete symlinked stale fork directory `{}`",
                                stale_dir.display()
                            ),
                        )));
                    }
                    std::fs::remove_dir_all(&stale_dir)?;
                }
                Err(err) if err.kind() == ErrorKind::NotFound => {}
                Err(err) => return Err(IncidentError::Io(err)),
            }
            std::fs::create_dir_all(&req.fork_target_root)?;

            let virtual_time_offset_sec = compute_virtual_time_offset(&req.alert.triggered_at_utc);
            let salt = if req.mask_salt.trim().is_empty() {
                generate_random_mask_salt()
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

            let handle = fork_mgr.create_fork_with_options(
                &spec,
                ForkCreateOptions {
                    allow_unsealed: false,
                    allow_copy_fallback: true,
                },
            )?;
            Some(handle.fork_id)
        } else {
            None
        }
    } else {
        None
    };

    let (broken_responses, broken_sql) =
        match replay_corpus_against_target(&req.corpus, &req.broken_origin).await {
            Ok(v) => v,
            Err(err) => {
                if let Some(ref fid) = repro_fork_id {
                    let _ = fork_mgr.destroy_fork(fid);
                }
                return Err(err.into());
            }
        };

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
    let (fix_responses, fix_sql) = match replay_corpus_against_target(&req.corpus, fix_url).await {
        Ok(v) => v,
        Err(err) => {
            if let Some(ref fid) = repro_fork_id {
                let _ = fork_mgr.destroy_fork(fid);
            }
            return Err(err.into());
        }
    };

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

    // Record incident replay verification as explicit external proof evidence instead of
    // fabricating a synthetic passing TriForkProofReport when Tri-Fork did not execute.
    let incident_replay_signal = ExternalCheckSignal {
        source: "incident-fix-replay".to_string(),
        passed: true,
        raised_risk: Some(RiskLevel::Low),
        summary: format!(
            "Incident {} fix replay verified: {} -> 0 HTTP 5xx across {} exchange(s) (sql queries {} -> {}) with zero status or body regressions",
            sanitize_markdown_inline(&req.alert.incident_id),
            before_5xx_count,
            total_exchanges,
            base_sql_total,
            cand_sql_total,
        ),
    };

    let primary_risk = if cand_sql_total > base_sql_total {
        RiskLevel::Medium
    } else {
        RiskLevel::Low
    };
    let primary_reason = format!(
        "Incident {} fix proven: {} -> 0 HTTP 5xx across {} replayed exchange(s) (sql queries {} -> {}) with zero regressions",
        req.alert.incident_id, before_5xx_count, total_exchanges, base_sql_total, cand_sql_total
    );

    let bundle = ProofBundleInput {
        repo: req.repo.clone(),
        pr_number: None,
        base_commit,
        candidate_commit: candidate_commit.clone(),
        change_category: Some("incident_fix".to_string()),
        environment: None,
        triggering_actor: "forgeway-incident-reproducer".to_string(),
        approving_actor: None,
        tri_fork: None,
        browser: None,
        iac: None,
        sql_lint: None,
        external_signals: vec![incident_replay_signal],
    };

    let decision =
        evaluate_gate_with_primary_proof(config, &bundle, true, primary_risk, vec![primary_reason]);

    let receipt = sign_receipt(signer, &bundle, decision)?;

    let safe_service = sanitize_markdown_inline(&req.alert.service);
    let safe_incident_id = sanitize_markdown_inline(&req.alert.incident_id);
    let pr_title = format!(
        "Fix({}): resolve {} ({} -> 0 5xx proven on replay)",
        safe_service, safe_incident_id, before_5xx_count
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
            // Fixed exchanges MUST recover to 2xx/3xx (not 400/404/etc.).
            if !(200..=399).contains(&after_status) {
                return false;
            }
        } else {
            // Previously passing (< 500) exchanges must preserve status, key headers, and body.
            if after_status >= 400 && before_status < 400 {
                return false;
            }
            if after_status != before_status {
                return false;
            }
            if !headers_compatible(before, after) || !bodies_equivalent(before, after) {
                return false;
            }
        }
    }

    true
}

fn find_header_ci<'a>(msg: &'a HttpMessage, target_name: &str) -> Option<&'a str> {
    msg.headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(target_name))
        .map(|(_, v)| v.trim())
}

fn headers_compatible(before: &HttpMessage, after: &HttpMessage) -> bool {
    for hdr in ["content-type", "location"] {
        let b = find_header_ci(before, hdr).map(|s| s.to_ascii_lowercase());
        let a = find_header_ci(after, hdr).map(|s| s.to_ascii_lowercase());
        if b != a {
            return false;
        }
    }
    true
}

fn bodies_equivalent(before: &HttpMessage, after: &HttpMessage) -> bool {
    let b = before.body_utf8.as_str();
    let a = after.body_utf8.as_str();
    if b == a {
        return true;
    }
    match (
        serde_json::from_str::<Value>(b),
        serde_json::from_str::<Value>(a),
    ) {
        (Ok(vb), Ok(va)) => vb == va,
        _ => false,
    }
}

fn sanitize_markdown_inline(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\r' | '\n' | '\t' => out.push(' '),
            c if c.is_control() => {}
            '`' | '[' | ']' | '<' | '>' | '#' | '*' | '~' | '|' => {
                out.push('\\');
                out.push(ch);
            }
            other => out.push(other),
        }
    }
    out.trim().to_string()
}

fn sanitize_markdown_code(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\r' | '\n' | '\t' => out.push(' '),
            '`' => out.push('\''),
            c if c.is_control() => {}
            other => out.push(other),
        }
    }
    out.trim().to_string()
}

fn generate_random_mask_salt() -> String {
    let mut bytes = [0u8; 16];
    OsRng.fill_bytes(&mut bytes);
    format!("fw-repro-{}", hex::encode(bytes))
}

fn validate_incident_replay_origin(raw: &str, label: &str) -> Result<(), IncidentError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(IncidentError::Io(io::Error::new(
            ErrorKind::InvalidInput,
            format!("{label} must not be empty"),
        )));
    }
    let (scheme, rest) = trimmed.split_once("://").ok_or_else(|| {
        IncidentError::Io(io::Error::new(
            ErrorKind::InvalidInput,
            format!("{label} `{raw}` must include explicit `http://` or `https://` scheme"),
        ))
    })?;
    if !matches!(scheme, "http" | "https") {
        return Err(IncidentError::Io(io::Error::new(
            ErrorKind::InvalidInput,
            format!("{label} `{raw}` uses unsupported scheme `{scheme}`"),
        )));
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return Err(IncidentError::Io(io::Error::new(
            ErrorKind::InvalidInput,
            format!("{label} `{raw}` has invalid authority or embedded credentials"),
        )));
    }
    let host = if let Some(after_open) = authority.strip_prefix('[') {
        after_open.split(']').next().unwrap_or("")
    } else {
        authority.split(':').next().unwrap_or("")
    };
    let lower = host.to_ascii_lowercase();
    let is_loopback = lower == "localhost"
        || lower.ends_with(".localhost")
        || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback());
    if !is_loopback {
        return Err(IncidentError::Io(io::Error::new(
            ErrorKind::InvalidInput,
            format!("{label} `{raw}` refuses non-loopback host `{host}` to prevent SSRF"),
        )));
    }
    Ok(())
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
        let method =
            sanitize_markdown_code(exchange.inbound_request.method.as_deref().unwrap_or("GET"));
        let path = sanitize_markdown_code(exchange.inbound_request.path.as_deref().unwrap_or("/"));
        let safe_ex_id = sanitize_markdown_code(&exchange.exchange_id);
        fixed_lines.push_str(&format!(
            "- `{}` (`{} {}`): HTTP `{}` -> `{}`\n",
            safe_ex_id, method, path, before_status, after_status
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
         - **HTTP 5xx Error Count**: `{before_5xx}` -> `0` across `{total}` replayed exchange(s) (`0` status/body regressions)\n\n\
         ### Failing Request IDs Fixed ({fixed_len})\n\
         {fixed_lines}\n\
         ### DSSE / in-toto v1 Audit Attestation\n\
         - **Receipt ID**: `{receipt_id}`\n\
         - **DSSE Statement SHA-256**: `{statement_sha256}`\n\
         - **Compliance Controls**: `{controls}`\n",
        incident_id = sanitize_markdown_code(&req.alert.incident_id),
        service = sanitize_markdown_code(&req.alert.service),
        source = req.alert.source,
        title = sanitize_markdown_inline(&req.alert.title),
        fix_commit = sanitize_markdown_code(fix_commit),
        snap_ts = sanitize_markdown_code(snap_ts),
        snap_id = sanitize_markdown_code(snap_id),
        snap_commit = sanitize_markdown_code(snap_commit),
        margin = req.safety_margin_secs,
        triggered_at = sanitize_markdown_code(&req.alert.triggered_at_utc),
        proven_at = sanitize_markdown_code(&receipt.created_at_utc),
        fork_id = sanitize_markdown_code(fork_id),
        before_5xx = failing_exchange_ids.len(),
        total = req.corpus.exchanges.len(),
        fixed_len = failing_exchange_ids.len(),
        fixed_lines = fixed_lines,
        receipt_id = sanitize_markdown_code(&receipt.receipt_id),
        statement_sha256 = sanitize_markdown_code(&receipt.statement_sha256),
        controls = sanitize_markdown_code(&receipt.compliance_controls.join(", ")),
    )
}

/// Builds a filesystem-safe, collision-resistant CoW fork identifier for `incident_id`
/// by appending an 8-character SHA-256 hash suffix of the original unsanitized ID.
pub fn build_repro_fork_id(incident_id: &str) -> String {
    let mut sanitized = String::with_capacity(incident_id.len());
    for ch in incident_id.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-') {
            sanitized.push(ch);
        } else {
            sanitized.push('-');
        }
    }
    let trimmed = sanitized.trim_matches('-');
    let prefix_raw = if trimmed.is_empty() {
        "incident"
    } else {
        trimmed
    };
    let hash_suffix = &sha256_hex(incident_id.as_bytes())[..8];
    let max_prefix_len = 120usize.saturating_sub("repro-".len() + 1 + hash_suffix.len());
    let prefix = if prefix_raw.len() > max_prefix_len {
        &prefix_raw[..max_prefix_len]
    } else {
        prefix_raw
    };
    format!("repro-{prefix}-{hash_suffix}")
}

fn compute_virtual_time_offset(triggered_at_utc: &str) -> i64 {
    DateTime::parse_from_rfc3339(triggered_at_utc.trim())
        .map(|dt| dt.with_timezone(&Utc).timestamp() - Utc::now().timestamp())
        .unwrap_or(0)
}

fn is_5xx(status: u16) -> bool {
    (500..=599).contains(&status)
}
