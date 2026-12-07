//! Single-comment idempotent GitHub PR proof renderer and Check-Run builder.

use std::fmt::Write as _;

use mf_gate::AiCouncilReview;
use mf_protocol::{
    ApprovalMode, BrowserProofReport, GateAction, GateDecision, IacBlastRadiusReport,
    ProofBundleInput, RiskLevel, SignedAuditReceipt, SqlMigrationLintReport, TriForkProofReport,
};
use serde_json::{json, Value};

/// Hidden HTML marker placed at the very start of every Makefast PR comment so
/// subsequent pushes update the single summary comment in place.
pub const PROOF_COMMENT_MARKER: &str = "<!-- makefast-proof-comment:v1 -->";

const GITHUB_CHECK_TEXT_MAX_BYTES: usize = 65_535;

/// Action plan for creating or updating the single Makefast PR summary comment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommentUpsertPlan {
    Create { body: String },
    Update { comment_id: u64, body: String },
}

/// Renders a deterministic, idempotent GitHub-Flavored Markdown proof summary
/// starting with [`PROOF_COMMENT_MARKER`].
pub fn render_pr_proof_comment(
    input: &ProofBundleInput,
    decision: &GateDecision,
    receipt: Option<&SignedAuditReceipt>,
) -> String {
    render_pr_proof_comment_with_council(input, decision, receipt, None)
}

/// Renders a deterministic, idempotent GitHub/GitLab-Flavored Markdown proof summary
/// starting with [`PROOF_COMMENT_MARKER`], optionally embedding a Multi-Role
/// [`AiCouncilReview`] section.
pub fn render_pr_proof_comment_with_council(
    input: &ProofBundleInput,
    decision: &GateDecision,
    receipt: Option<&SignedAuditReceipt>,
    council: Option<&AiCouncilReview>,
) -> String {
    let mut md = String::with_capacity(2560);
    let badge = verdict_badge(decision);
    let mode = approval_mode_label(decision.effective_mode);
    let risk = risk_level_label(decision.computed_risk);
    let action = gate_action_label(decision.action);

    let _ = writeln!(md, "{PROOF_COMMENT_MARKER}");
    let _ = writeln!(md, "## Makefast Proof Bundle — **[{badge}]**\n");

    let pr_label = match input.pr_number {
        Some(pr) => format!(" (PR #{pr})"),
        None => String::new(),
    };
    let _ = writeln!(
        md,
        "**Repo:** `{repo}`{pr_label} | **Commits:** `{base}..{cand}` | **Mode:** `{mode}` | **Risk:** `{risk}` | **Action:** `{action}`\n",
        repo = escape_code_span(&input.repo),
        base = escape_code_span(&input.base_commit),
        cand = escape_code_span(&input.candidate_commit),
    );

    let _ = writeln!(md, "| Subsystem | Status | Proof Summary |");
    let _ = writeln!(md, "| :--- | :--- | :--- |");

    let (tf_status, tf_summary) = format_tri_fork_row(input.tri_fork.as_ref());
    let _ = writeln!(md, "| **Tri-Fork Replay** | `{tf_status}` | {tf_summary} |");

    let (br_status, br_summary) = format_browser_row(input.browser.as_ref());
    let _ = writeln!(
        md,
        "| **Deterministic Browser** | `{br_status}` | {br_summary} |"
    );

    let (iac_status, iac_summary) = format_iac_row(input.iac.as_ref());
    let _ = writeln!(
        md,
        "| **IaC Blast Radius** | `{iac_status}` | {iac_summary} |"
    );

    let (sql_status, sql_summary) = format_sql_lint_row(input.sql_lint.as_ref());
    let _ = writeln!(
        md,
        "| **SQL Migration Lint** | `{sql_status}` | {sql_summary} |"
    );

    if let Some(c) = council {
        let c_status = if c.passed { "PASS" } else { "FAIL" };
        let _ = writeln!(
            md,
            "| **AI Review Council** | `{c_status}` | `{}` role(s) evaluated, `{}` finding(s), max severity `{}` |",
            c.role_verdicts.len(),
            c.findings.len(),
            risk_level_label(c.max_severity),
        );
    }

    if !input.external_signals.is_empty() {
        let all_passed = input.external_signals.iter().all(|s| s.passed);
        let status = if all_passed { "PASS" } else { "FAIL" };
        let sources: Vec<String> = input
            .external_signals
            .iter()
            .map(|s| {
                let state = if s.passed { "ok" } else { "fail" };
                format!("`{}` ({state})", escape_code_span(&s.source))
            })
            .collect();
        let _ = writeln!(
            md,
            "| **External Signals** | `{status}` | {} |",
            sources.join(", ")
        );
    }

    let _ = writeln!(md, "\n### Gate Reasons");
    if decision.reasons.is_empty() {
        let _ = writeln!(md, "- All configured checks and policy gates satisfied.");
    } else {
        for reason in &decision.reasons {
            let _ = writeln!(md, "- {}", escape_markdown_text(reason));
        }
    }

    if let Some(c) = council {
        let _ = write!(md, "\n{}", c.render_markdown_section());
    }

    let _ = writeln!(md, "\n### Signed DSSE Audit Receipt");
    match receipt {
        Some(r) => {
            let controls = if r.compliance_controls.is_empty() {
                "`SOC2-CC8.1`, `ISO27001-A.8.32`".to_string()
            } else {
                r.compliance_controls
                    .iter()
                    .map(|c| format!("`{c}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let key_ids = if r.envelope.signatures.is_empty() {
                "unsigned".to_string()
            } else {
                r.envelope
                    .signatures
                    .iter()
                    .map(|s| format!("`{}`", s.keyid))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let _ = writeln!(md, "- **Receipt ID (`receipt_id`):** `{}`", r.receipt_id);
            let _ = writeln!(
                md,
                "- **Statement SHA-256 (`statement_sha256`):** `{}`",
                r.statement_sha256
            );
            let _ = writeln!(md, "- **Compliance Controls:** {controls}");
            let _ = writeln!(
                md,
                "- **DSSE Envelope:** `{}` (key(s): {key_ids})",
                r.envelope.payload_type
            );
        }
        None => {
            let _ = writeln!(
                md,
                "- _No signed receipt attached (target controls: `SOC2-CC8.1`, `ISO27001-A.8.32`)._"
            );
        }
    }

    md
}

/// Picks the comment to update for a marked comment: the first existing comment `(id, body)`
/// whose body starts with `marker` (an HTML comment, invisible when rendered). A comment that
/// only quotes the marker further down, such as a reply by someone else, is not matched.
/// With no match a new comment is created.
pub fn plan_marked_comment_upsert(
    existing_comments: &[(u64, String)],
    marker: &str,
    rendered_body: &str,
) -> CommentUpsertPlan {
    let with_authors: Vec<(u64, Option<String>, String)> = existing_comments
        .iter()
        .map(|(id, body)| (*id, None, body.clone()))
        .collect();
    plan_marked_comment_upsert_for_author(&with_authors, marker, None, rendered_body)
}

/// Picks the comment to update for a marked comment while optionally verifying the comment's
/// `author_login` against `expected_author` (case-insensitive) so untrusted users cannot hijack
/// Makefast's single comment by posting a comment prefixed with `marker`.
pub fn plan_marked_comment_upsert_for_author(
    existing_comments: &[(u64, Option<String>, String)],
    marker: &str,
    expected_author: Option<&str>,
    rendered_body: &str,
) -> CommentUpsertPlan {
    let expected_norm = expected_author
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase());
    let found = existing_comments.iter().find(|(_, author, body)| {
        if !body.trim_start().starts_with(marker) {
            return false;
        }
        match expected_norm.as_deref() {
            Some(req_author) => author
                .as_deref()
                .map(|a| a.trim().to_ascii_lowercase())
                .is_some_and(|a| a == req_author),
            None => true,
        }
    });
    match found {
        Some((comment_id, _, _)) => CommentUpsertPlan::Update {
            comment_id: *comment_id,
            body: rendered_body.to_string(),
        },
        None => CommentUpsertPlan::Create {
            body: rendered_body.to_string(),
        },
    }
}

/// [`plan_marked_comment_upsert`] for the proof comment ([`PROOF_COMMENT_MARKER`]).
pub fn plan_pr_comment_upsert(
    existing_comments: &[(u64, String)],
    rendered_body: &str,
) -> CommentUpsertPlan {
    plan_marked_comment_upsert(existing_comments, PROOF_COMMENT_MARKER, rendered_body)
}

/// Builds a GitHub REST API Check-Run JSON payload (`POST /repos/{owner}/{repo}/check-runs`).
pub fn build_check_run_payload(
    input: &ProofBundleInput,
    decision: &GateDecision,
    rendered_body: &str,
) -> Value {
    let conclusion = match decision.action {
        GateAction::ShadowReportOnly => "neutral",
        GateAction::BlockedFailedChecks | GateAction::BlockedSelfApproval => "failure",
        GateAction::AutoMergeAllowed => "success",
        GateAction::AwaitHumanApproval | GateAction::ProposeOnly => {
            if decision.checks_passed {
                "success"
            } else {
                "failure"
            }
        }
    };

    let risk = risk_level_label(decision.computed_risk);
    let title = match decision.action {
        GateAction::ShadowReportOnly => {
            format!("SHADOW: calibration proof recorded (risk: {risk})")
        }
        GateAction::AutoMergeAllowed => {
            format!("PASS: all proof checks passed — auto-merge allowed (risk: {risk})")
        }
        GateAction::AwaitHumanApproval => {
            if decision.checks_passed {
                format!("AWAITING HUMAN APPROVAL: proof passed (risk: {risk})")
            } else {
                format!("BLOCKED: proof checks failed (risk: {risk})")
            }
        }
        GateAction::ProposeOnly => {
            if decision.checks_passed {
                format!("PASS (propose-only): proof checks passed (risk: {risk})")
            } else {
                format!("BLOCKED (propose-only): proof checks failed (risk: {risk})")
            }
        }
        GateAction::BlockedFailedChecks => {
            format!("BLOCKED: proof checks failed (risk: {risk})")
        }
        GateAction::BlockedSelfApproval => {
            format!("BLOCKED: distinct human approver required (risk: {risk})")
        }
    };

    let capped_body = truncate_utf8_bytes(rendered_body, GITHUB_CHECK_TEXT_MAX_BYTES);

    json!({
        "name": "makefast/proof",
        "head_sha": input.candidate_commit,
        "status": "completed",
        "conclusion": conclusion,
        "output": {
            "title": title,
            "summary": capped_body,
            "text": capped_body,
        }
    })
}

fn verdict_badge(decision: &GateDecision) -> &'static str {
    match decision.action {
        GateAction::AutoMergeAllowed => "PASS",
        GateAction::ProposeOnly => {
            if decision.checks_passed {
                "PASS"
            } else {
                "BLOCKED"
            }
        }
        GateAction::ShadowReportOnly => "SHADOW",
        GateAction::AwaitHumanApproval => "AWAITING HUMAN APPROVAL",
        GateAction::BlockedFailedChecks | GateAction::BlockedSelfApproval => "BLOCKED",
    }
}

fn approval_mode_label(mode: ApprovalMode) -> &'static str {
    match mode {
        ApprovalMode::Shadow => "shadow",
        ApprovalMode::Ask => "ask",
        ApprovalMode::Auto => "auto",
        ApprovalMode::Propose => "propose",
    }
}

fn risk_level_label(risk: RiskLevel) -> &'static str {
    match risk {
        RiskLevel::Low => "low",
        RiskLevel::Medium => "medium",
        RiskLevel::High => "high",
        RiskLevel::Critical => "critical",
    }
}

fn gate_action_label(action: GateAction) -> &'static str {
    match action {
        GateAction::ShadowReportOnly => "shadow_report_only",
        GateAction::ProposeOnly => "propose_only",
        GateAction::AwaitHumanApproval => "await_human_approval",
        GateAction::AutoMergeAllowed => "auto_merge_allowed",
        GateAction::BlockedFailedChecks => "blocked_failed_checks",
        GateAction::BlockedSelfApproval => "blocked_self_approval",
    }
}

fn format_tri_fork_row(report: Option<&TriForkProofReport>) -> (&'static str, String) {
    let Some(tf) = report else {
        return ("SKIPPED", "not executed".to_string());
    };
    let status = if tf.passed { "PASS" } else { "FAIL" };
    let lock_part = match &tf.db_lock_proof {
        Some(lock) => format!(
            "`pg_locks` max `ACCESS EXCLUSIVE` `{}ms` (limit `{}ms`, blocked `{}`)",
            lock.max_access_exclusive_ms, lock.max_allowed_lock_ms, lock.blocked_queries_observed
        ),
        None => "`pg_locks` max `ACCESS EXCLUSIVE`: `n/a`".to_string(),
    };
    let noise_part = if tf.auto_masked_noise_paths.is_empty() {
        "auto-masked noise: `none`".to_string()
    } else {
        let joined = tf
            .auto_masked_noise_paths
            .iter()
            .map(|p| format!("`{}`", escape_code_span(p)))
            .collect::<Vec<_>>()
            .join(", ");
        format!("auto-masked noise: {joined}")
    };

    let summary = format!(
        "`{}/{}` identical, `{}` deltas (`{}` breaking), 5xx `{} -> {}`, SQL queries `{} -> {}`, {}, {}",
        tf.identical_count,
        tf.total_exchanges,
        tf.deltas.len(),
        tf.breaking_deltas,
        tf.base_5xx_count,
        tf.candidate_5xx_count,
        tf.base_sql_queries,
        tf.candidate_sql_queries,
        lock_part,
        noise_part,
    );
    (status, summary)
}

fn format_browser_row(report: Option<&BrowserProofReport>) -> (&'static str, String) {
    let Some(br) = report else {
        return ("SKIPPED", "not executed".to_string());
    };
    let status = if br.passed { "PASS" } else { "FAIL" };
    let summary = format!(
        "`{}/{}` pixel-identical, `true_regressions`: `{}`, `flakes_quarantined`: `{}` (viewport `{}x{}`, seed `0x{:x}`)",
        br.pixel_identical_routes,
        br.routes_checked,
        br.true_regressions,
        br.flakes_quarantined,
        br.viewport.0,
        br.viewport.1,
        br.seed,
    );
    (status, summary)
}

fn format_iac_row(report: Option<&IacBlastRadiusReport>) -> (&'static str, String) {
    let Some(iac) = report else {
        return ("SKIPPED", "not executed".to_string());
    };
    let status = if iac.passed_policy { "PASS" } else { "FAIL" };
    let usd = format_usd_delta(iac.estimated_monthly_delta_usd);
    let summary = format!(
        "engine `{}`: create `{}`, update `{}`, replace `{}`, delete `{}`, monthly delta `{usd}` (risk floor: `{}`)",
        escape_code_span(&iac.engine),
        iac.actions.create,
        iac.actions.update,
        iac.actions.replace,
        iac.actions.delete,
        risk_level_label(iac.risk_floor),
    );
    (status, summary)
}

fn format_sql_lint_row(report: Option<&SqlMigrationLintReport>) -> (&'static str, String) {
    let Some(sql) = report else {
        return ("SKIPPED", "not executed".to_string());
    };
    let status = if sql.passed { "PASS" } else { "FAIL" };
    let findings_detail = if sql.findings.is_empty() {
        String::new()
    } else {
        let rules = sql
            .findings
            .iter()
            .map(|f| format!("`{}`", escape_code_span(&f.rule_id)))
            .collect::<Vec<_>>()
            .join(", ");
        format!(" [{rules}]")
    };
    let summary = format!(
        "`{}` files, `{}` statements, `{}` findings{findings_detail} (risk floor: `{}`)",
        sql.files_checked,
        sql.statements_checked,
        sql.findings.len(),
        risk_level_label(sql.risk_floor),
    );
    (status, summary)
}

fn format_usd_delta(delta: f64) -> String {
    if delta >= 0.0 {
        format!("+${delta:.2}/mo")
    } else {
        format!("-${:.2}/mo", delta.abs())
    }
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn escape_code_span(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        match c {
            '\r' | '\n' | '`' | '|' => out.push(' '),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            other if other.is_control() => {}
            other => out.push(other),
        }
    }
    out
}

fn escape_markdown_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\r' | '\n' => out.push(' '),
            '|' => out.push_str("\\|"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}
