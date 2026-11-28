//! Multi-role AI Review Council (`product-plan.md §3.4`).
//!
//! Evaluates pull requests—both Makefast's own proposals and human PRs—across
//! three specialist reviewer roles (`Security`, `ReliabilityAndData`, and
//! `CostAndInfra`), combining deterministic proof/diff analysis with optional
//! external BYOK LLM/Gateway reviewer findings under Makefast's asymmetric risk model.

use std::collections::BTreeSet;
use std::fmt;
use std::fmt::Write as _;
use std::sync::OnceLock;

use mf_protocol::{ExternalCheckSignal, ProofBundleInput, RiskLevel};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::GateError;

/// Specialist reviewer persona within the Makefast AI Review Council.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewerRole {
    Security,
    ReliabilityAndData,
    CostAndInfra,
}

impl ReviewerRole {
    /// Returns all council roles in canonical evaluation and display order.
    pub const fn all() -> [ReviewerRole; 3] {
        [
            ReviewerRole::Security,
            ReviewerRole::ReliabilityAndData,
            ReviewerRole::CostAndInfra,
        ]
    }

    /// Human-readable label used in PR Markdown tables and summaries.
    pub const fn label(self) -> &'static str {
        match self {
            ReviewerRole::Security => "Security",
            ReviewerRole::ReliabilityAndData => "Reliability & Data",
            ReviewerRole::CostAndInfra => "Cost & Infra",
        }
    }

    /// Stable machine identifier for logs and external check signals.
    pub const fn slug(self) -> &'static str {
        match self {
            ReviewerRole::Security => "security",
            ReviewerRole::ReliabilityAndData => "reliability_and_data",
            ReviewerRole::CostAndInfra => "cost_and_infra",
        }
    }
}

impl fmt::Display for ReviewerRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// Input context provided to the Multi-Role AI Review Council.
#[derive(Debug, Clone, Copy)]
pub struct AiReviewInput<'a> {
    pub bundle: &'a ProofBundleInput,
    pub diff_patch: Option<&'a str>,
    pub prior_rollback_prs: &'a [u64],
    pub high_risk_paths: &'a [String],
}

impl<'a> AiReviewInput<'a> {
    /// Creates a minimal council review input for `bundle` without diff or rollback metadata.
    pub fn new(bundle: &'a ProofBundleInput) -> Self {
        Self {
            bundle,
            diff_patch: None,
            prior_rollback_prs: &[],
            high_risk_paths: &[],
        }
    }

    /// Attaches a unified git diff patch for credential, unsafe-code, and path inspection.
    pub fn with_diff_patch(mut self, diff_patch: &'a str) -> Self {
        self.diff_patch = Some(diff_patch);
        self
    }

    /// Attaches prior PR numbers linked to rollbacks on this service/repository.
    pub fn with_prior_rollback_prs(mut self, prs: &'a [u64]) -> Self {
        self.prior_rollback_prs = prs;
        self
    }

    /// Attaches repository path prefixes designated high-risk or rollback-sensitive.
    pub fn with_high_risk_paths(mut self, paths: &'a [String]) -> Self {
        self.high_risk_paths = paths;
        self
    }
}

/// Individual finding emitted by a specialist council role (deterministic or external LLM).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiReviewFinding {
    pub role: ReviewerRole,
    pub rule_id: String,
    pub severity: RiskLevel,
    pub blocking: bool,
    pub title: String,
    pub detail: String,
    #[serde(default)]
    pub file_or_resource: Option<String>,
    #[serde(default = "default_finding_source")]
    pub source: String,
}

fn default_finding_source() -> String {
    "council-deterministic".to_string()
}

/// Aggregated verdict for one [`ReviewerRole`] in the council.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleReviewVerdict {
    pub role: ReviewerRole,
    pub passed: bool,
    pub max_severity: RiskLevel,
    pub finding_count: usize,
    pub summary: String,
}

/// Complete Multi-Role AI Review Council outcome ready for PR rendering and gate escalation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiCouncilReview {
    pub passed: bool,
    pub max_severity: RiskLevel,
    pub role_verdicts: Vec<RoleReviewVerdict>,
    pub findings: Vec<AiReviewFinding>,
}

impl AiCouncilReview {
    /// Merges external LLM/Gateway role findings into this review asymmetrically.
    pub fn with_external_findings(&self, external_findings: &[AiReviewFinding]) -> Self {
        merge_external_role_findings(self, external_findings)
    }

    /// Converts this council review into an asymmetric [`ExternalCheckSignal`] for [`crate::evaluate_gate`].
    pub fn to_external_check_signal(&self) -> ExternalCheckSignal {
        let status_word = if self.passed { "passed" } else { "blocked" };
        ExternalCheckSignal {
            source: "ai-review-council".to_string(),
            passed: self.passed,
            raised_risk: Some(self.max_severity),
            summary: format!(
                "AI Review Council {status_word} ({} finding(s), max_severity={:?})",
                self.findings.len(),
                self.max_severity
            ),
        }
    }

    /// Renders a GitHub/GitLab-Flavored Markdown section suitable for embedding inside
    /// the single idempotent PR Proof Comment.
    pub fn render_markdown_section(&self) -> String {
        let mut md = String::with_capacity(1024);
        let overall = if self.passed { "PASS" } else { "FAIL" };
        let max_sev = risk_label(self.max_severity);

        let _ = writeln!(md, "### AI Review Council");
        let _ = writeln!(
            md,
            "**Council Verdict:** `{overall}` | **Max Severity:** `{max_sev}` | **Findings:** `{}`\n",
            self.findings.len()
        );
        let _ = writeln!(md, "| Role | Status | Max Severity | Findings | Summary |");
        let _ = writeln!(md, "| :--- | :--- | :--- | :--- | :--- |");

        for rv in &self.role_verdicts {
            let role_status = if rv.passed { "PASS" } else { "FAIL" };
            let sev = risk_label(rv.max_severity);
            let _ = writeln!(
                md,
                "| **{}** | `{role_status}` | `{sev}` | `{}` | {} |",
                rv.role.label(),
                rv.finding_count,
                rv.summary
            );
        }

        if !self.findings.is_empty() {
            let _ = writeln!(md, "\n#### Council Findings");
            for f in &self.findings {
                let sev = risk_label(f.severity);
                let block_tag = if f.blocking { " · BLOCKING" } else { "" };
                let target = match &f.file_or_resource {
                    Some(loc) if !loc.is_empty() => format!(" (`{loc}`)"),
                    _ => String::new(),
                };
                let _ = writeln!(
                    md,
                    "- **[{} · `{sev}`{block_tag}]** `{}`{target} — **{}**: {}",
                    f.role.label(),
                    f.rule_id,
                    f.title,
                    f.detail
                );
            }
        }

        md
    }
}

/// Evaluates all three roles of the Makefast AI Review Council (`Security`,
/// `ReliabilityAndData`, and `CostAndInfra`) over `input`.
pub fn evaluate_ai_council(input: &AiReviewInput<'_>) -> AiCouncilReview {
    let mut findings = Vec::new();
    let parsed_diff = input.diff_patch.map(parse_unified_diff);

    evaluate_security_role(input, parsed_diff.as_ref(), &mut findings);
    evaluate_reliability_role(input, parsed_diff.as_ref(), &mut findings);
    evaluate_cost_infra_role(input, parsed_diff.as_ref(), &mut findings);

    build_council_review_from_findings(findings, None)
}

/// Merges external LLM / `ModelGateway` reviewer findings into an existing [`AiCouncilReview`].
///
/// Follows Makefast's strict asymmetric risk rule: external model findings can raise role
/// severity or fail a role (`blocking = true` or `severity >= RiskLevel::Critical`), but can
/// never clear existing findings, downgrade `max_severity`, or turn a failed council review green.
pub fn merge_external_role_findings(
    base_review: &AiCouncilReview,
    external_findings: &[AiReviewFinding],
) -> AiCouncilReview {
    let mut combined = Vec::with_capacity(base_review.findings.len() + external_findings.len());
    combined.extend(base_review.findings.iter().cloned());
    for ext in external_findings {
        let mut normalized = ext.clone();
        if normalized.source.trim().is_empty() {
            normalized.source = "external-llm-council".to_string();
        }
        if normalized.severity == RiskLevel::Critical {
            normalized.blocking = true;
        }
        combined.push(normalized);
    }

    build_council_review_from_findings(combined, Some(base_review))
}

#[derive(Debug, Deserialize)]
struct RawExternalFinding {
    #[serde(default)]
    rule_id: Option<String>,
    severity: RiskLevel,
    #[serde(default)]
    blocking: Option<bool>,
    title: String,
    detail: String,
    #[serde(default)]
    file_or_resource: Option<String>,
}

/// Parses structured JSON findings emitted by an external `ModelGateway` role reviewer
/// (either a top-level JSON array `[...]` or `{"findings": [...]}`) into [`AiReviewFinding`]s.
pub fn parse_external_role_findings_json(
    role: ReviewerRole,
    source: &str,
    raw_json: &str,
) -> Result<Vec<AiReviewFinding>, GateError> {
    let parsed: Value =
        serde_json::from_str(raw_json.trim()).map_err(|e| GateError::Json(e.to_string()))?;

    let arr = match parsed {
        Value::Array(items) => items,
        Value::Object(mut map) => match map.remove("findings") {
            Some(Value::Array(items)) => items,
            _ => {
                return Err(GateError::InvalidInput(
                    "external LLM review JSON object must contain a `findings` array".to_string(),
                ));
            }
        },
        _ => {
            return Err(GateError::InvalidInput(
                "external LLM review JSON must be an array or object".to_string(),
            ));
        }
    };

    let clean_source = if source.trim().is_empty() {
        "external-llm-council"
    } else {
        source.trim()
    };

    let mut out = Vec::with_capacity(arr.len());
    for (idx, item) in arr.into_iter().enumerate() {
        let raw: RawExternalFinding =
            serde_json::from_value(item).map_err(|e| GateError::Json(e.to_string()))?;
        let blocking = raw.blocking.unwrap_or(matches!(
            raw.severity,
            RiskLevel::High | RiskLevel::Critical
        ));
        let rule_id = raw
            .rule_id
            .filter(|r| !r.trim().is_empty())
            .unwrap_or_else(|| {
                format!("MF-LLM-{}-{:03}", role.slug().to_ascii_uppercase(), idx + 1)
            });

        out.push(AiReviewFinding {
            role,
            rule_id,
            severity: raw.severity,
            blocking,
            title: raw.title,
            detail: raw.detail,
            file_or_resource: raw.file_or_resource,
            source: clean_source.to_string(),
        });
    }

    Ok(out)
}

#[derive(Debug, Default)]
struct ParsedDiff {
    touched_files: Vec<String>,
    added_lines: Vec<(Option<String>, String)>,
}

fn parse_unified_diff(diff: &str) -> ParsedDiff {
    let mut touched_set = BTreeSet::new();
    let mut current_file: Option<String> = None;
    let mut added_lines = Vec::new();

    for raw_line in diff.lines() {
        if let Some(rest) = raw_line.strip_prefix("diff --git ") {
            if let Some((_, b_part)) = rest.rsplit_once(" b/") {
                let clean = b_part.trim().to_string();
                if !clean.is_empty() && clean != "/dev/null" {
                    touched_set.insert(clean.clone());
                    current_file = Some(clean);
                }
            }
            continue;
        }
        if let Some(b_path) = raw_line.strip_prefix("+++ b/") {
            let clean = b_path.trim().to_string();
            if !clean.is_empty() && clean != "/dev/null" {
                touched_set.insert(clean.clone());
                current_file = Some(clean);
            }
            continue;
        }
        if raw_line.starts_with("+++ ") || raw_line.starts_with("--- ") {
            continue;
        }
        if let Some(added) = raw_line.strip_prefix('+') {
            added_lines.push((current_file.clone(), added.to_string()));
        }
    }

    ParsedDiff {
        touched_files: touched_set.into_iter().collect(),
        added_lines,
    }
}

struct SecurityRegexes {
    aws_access_key: Regex,
    private_key_pem: Regex,
    forge_or_ai_token: Regex,
    hardcoded_secret_assign: Regex,
    wildcard_iam: Regex,
    shell_pipe_exec: Regex,
}

fn security_regexes() -> &'static SecurityRegexes {
    static REGEXES: OnceLock<SecurityRegexes> = OnceLock::new();
    REGEXES.get_or_init(|| SecurityRegexes {
        aws_access_key: Regex::new(r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b").expect("valid regex"),
        private_key_pem: Regex::new(
            r"-----BEGIN (?:RSA |EC |OPENSSH |DSA |ENCRYPTED )?PRIVATE KEY-----",
        )
        .expect("valid regex"),
        forge_or_ai_token: Regex::new(
            r"\b(?:ghp_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|glpat-[A-Za-z0-9_-]{16,}|xox[baprs]-[A-Za-z0-9-]{10,}|sk-(?:live|proj|ant)-[A-Za-z0-9_-]{12,})\b",
        )
        .expect("valid regex"),
        hardcoded_secret_assign: Regex::new(
            r#"(?i)\b(?:password|passwd|api_key|apikey|secret_key|client_secret|private_token|signing_secret)\b\s*[:=]\s*["']([^"'\$\{\}\s]{8,})["']"#,
        )
        .expect("valid regex"),
        wildcard_iam: Regex::new(r#"(?i)["']?action["']?\s*[:=]\s*(?:\[\s*)?["']\*["']"#)
            .expect("valid regex"),
        shell_pipe_exec: Regex::new(r"\b(?:curl|wget)\b[^\n|]*\|\s*(?:ba)?sh\b")
            .expect("valid regex"),
    })
}

fn is_benign_placeholder_secret(val: &str) -> bool {
    let lower = val.to_ascii_lowercase();
    lower.contains("redacted")
        || lower.contains("example")
        || lower.contains("placeholder")
        || lower.contains("changeme")
        || lower.contains("dummy")
        || lower.contains("shadow.invalid")
        || lower.starts_with("env(")
        || lower.starts_with("var.")
}

fn evaluate_security_role(
    input: &AiReviewInput<'_>,
    parsed_diff: Option<&ParsedDiff>,
    findings: &mut Vec<AiReviewFinding>,
) {
    let bundle = input.bundle;

    // 1. SOC 2 separation-of-duties / self-approval check
    if let Some(approver) = bundle.approving_actor.as_deref() {
        let trig_norm = bundle
            .triggering_actor
            .trim()
            .trim_start_matches('@')
            .to_ascii_lowercase();
        let app_norm = approver.trim().trim_start_matches('@').to_ascii_lowercase();
        if app_norm.is_empty() || (!trig_norm.is_empty() && app_norm == trig_norm) {
            findings.push(AiReviewFinding {
                role: ReviewerRole::Security,
                rule_id: "MF-SEC-001".to_string(),
                severity: RiskLevel::High,
                blocking: true,
                title: "Self-approval / separation-of-duties violation".to_string(),
                detail: format!(
                    "Approving actor {:?} must be distinct from triggering actor '{}'",
                    approver, bundle.triggering_actor
                ),
                file_or_resource: None,
                source: default_finding_source(),
            });
        }
    }

    // 2. Cloud IAM or network security boundary blast radius from IaC plan
    if let Some(iac) = &bundle.iac {
        if !iac.iam_or_network_changes.is_empty() {
            findings.push(AiReviewFinding {
                role: ReviewerRole::Security,
                rule_id: "MF-SEC-002".to_string(),
                severity: RiskLevel::High,
                blocking: !iac.passed_policy,
                title: "IAM or network security boundary modified".to_string(),
                detail: format!(
                    "IaC plan modifies {} IAM/network resource(s): {}",
                    iac.iam_or_network_changes.len(),
                    iac.iam_or_network_changes.join(", ")
                ),
                file_or_resource: iac.iam_or_network_changes.first().cloned(),
                source: default_finding_source(),
            });
        }
    }

    // 3. Diff patch inspection: hardcoded credentials, wildcard IAM, wide-open ingress, unsafe patterns
    if let Some(diff) = parsed_diff {
        let rx = security_regexes();
        let mut reported_secret = false;
        let mut reported_wildcard_or_cidr = false;
        let mut reported_unsafe_code = false;

        for (file, line) in &diff.added_lines {
            if !reported_secret {
                let has_key = rx.aws_access_key.is_match(line)
                    || rx.private_key_pem.is_match(line)
                    || rx.forge_or_ai_token.is_match(line)
                    || rx
                        .hardcoded_secret_assign
                        .captures(line)
                        .and_then(|c| c.get(1))
                        .is_some_and(|m| !is_benign_placeholder_secret(m.as_str()));

                if has_key {
                    reported_secret = true;
                    findings.push(AiReviewFinding {
                        role: ReviewerRole::Security,
                        rule_id: "MF-SEC-003".to_string(),
                        severity: RiskLevel::Critical,
                        blocking: true,
                        title: "Hardcoded credential or secret material in diff".to_string(),
                        detail:
                            "Added diff line contains a hardcoded key, token, or secret literal; move secrets to OpenBao/ESO/SOPS."
                                .to_string(),
                        file_or_resource: file.clone(),
                        source: default_finding_source(),
                    });
                }
            }

            if !reported_wildcard_or_cidr
                && (rx.wildcard_iam.is_match(line)
                    || (line.contains("0.0.0.0/0")
                        && (line.contains("22")
                            || line.contains("5432")
                            || line.contains("3306")
                            || line.to_ascii_lowercase().contains("ingress")
                            || line.to_ascii_lowercase().contains("cidr"))))
            {
                reported_wildcard_or_cidr = true;
                findings.push(AiReviewFinding {
                    role: ReviewerRole::Security,
                    rule_id: "MF-SEC-004".to_string(),
                    severity: RiskLevel::High,
                    blocking: true,
                    title: "Overly permissive wildcard IAM or 0.0.0.0/0 network rule".to_string(),
                    detail:
                        "Added diff line introduces unrestricted wildcard privileges or public 0.0.0.0/0 network exposure."
                            .to_string(),
                    file_or_resource: file.clone(),
                    source: default_finding_source(),
                });
            }

            if !reported_unsafe_code
                && (line.contains("unsafe {")
                    || line.contains("unsafe fn ")
                    || rx.shell_pipe_exec.is_match(line))
            {
                reported_unsafe_code = true;
                findings.push(AiReviewFinding {
                    role: ReviewerRole::Security,
                    rule_id: "MF-SEC-005".to_string(),
                    severity: RiskLevel::High,
                    blocking: true,
                    title: "Unsafe execution or unverified remote shell pattern in diff"
                        .to_string(),
                    detail:
                        "Added diff line introduces an `unsafe` block or piped remote shell execution."
                            .to_string(),
                    file_or_resource: file.clone(),
                    source: default_finding_source(),
                });
            }
        }
    }

    // 4. External security scanner signals
    for sig in &bundle.external_signals {
        let lower_src = sig.source.to_ascii_lowercase();
        let is_security_scanner = lower_src.contains("semgrep")
            || lower_src.contains("trivy")
            || lower_src.contains("grype")
            || lower_src.contains("sast")
            || lower_src.contains("sec")
            || lower_src.contains("gitleaks");
        let sev = sig.raised_risk.unwrap_or(if sig.passed {
            RiskLevel::Low
        } else {
            RiskLevel::High
        });
        if (!sig.passed || sev >= RiskLevel::High) && is_security_scanner {
            findings.push(AiReviewFinding {
                role: ReviewerRole::Security,
                rule_id: "MF-SEC-006".to_string(),
                severity: sev,
                blocking: !sig.passed || sev == RiskLevel::Critical,
                title: format!("External security signal `{}` flagged change", sig.source),
                detail: sig.summary.clone(),
                file_or_resource: None,
                source: sig.source.clone(),
            });
        }
    }
}

fn evaluate_reliability_role(
    input: &AiReviewInput<'_>,
    parsed_diff: Option<&ParsedDiff>,
    findings: &mut Vec<AiReviewFinding>,
) {
    let bundle = input.bundle;

    // 1. Tri-Fork L7 behavioral & database lock proof
    if let Some(tf) = &bundle.tri_fork {
        if tf.candidate_5xx_count > tf.base_5xx_count {
            findings.push(AiReviewFinding {
                role: ReviewerRole::ReliabilityAndData,
                rule_id: "MF-REL-001".to_string(),
                severity: RiskLevel::Critical,
                blocking: true,
                title: "HTTP 5xx error regression under replayed production traffic".to_string(),
                detail: format!(
                    "Candidate increased 5xx responses from {} to {} across {} replayed exchange(s)",
                    tf.base_5xx_count, tf.candidate_5xx_count, tf.total_exchanges
                ),
                file_or_resource: None,
                source: default_finding_source(),
            });
        }

        if tf.breaking_deltas > 0 || (!tf.passed && tf.candidate_5xx_count <= tf.base_5xx_count) {
            findings.push(AiReviewFinding {
                role: ReviewerRole::ReliabilityAndData,
                rule_id: "MF-REL-002".to_string(),
                severity: RiskLevel::High,
                blocking: true,
                title: "Breaking API response or JSON contract delta".to_string(),
                detail: format!(
                    "Tri-fork replay detected {} breaking delta(s) ({} total behavioral delta(s))",
                    tf.breaking_deltas,
                    tf.deltas.len()
                ),
                file_or_resource: tf.deltas.first().map(|d| d.path.clone()),
                source: default_finding_source(),
            });
        }

        if let Some(lock_proof) = &tf.db_lock_proof {
            if !lock_proof.passed {
                findings.push(AiReviewFinding {
                    role: ReviewerRole::ReliabilityAndData,
                    rule_id: "MF-REL-003".to_string(),
                    severity: RiskLevel::Critical,
                    blocking: true,
                    title: "Database ACCESS EXCLUSIVE lock budget exceeded".to_string(),
                    detail: format!(
                        "Migration held ACCESS EXCLUSIVE lock for {}ms (max allowed {}ms, blocked queries: {})",
                        lock_proof.max_access_exclusive_ms,
                        lock_proof.max_allowed_lock_ms,
                        lock_proof.blocked_queries_observed
                    ),
                    file_or_resource: None,
                    source: default_finding_source(),
                });
            }
        }

        if tf.candidate_sql_queries > tf.base_sql_queries {
            findings.push(AiReviewFinding {
                role: ReviewerRole::ReliabilityAndData,
                rule_id: "MF-REL-004".to_string(),
                severity: RiskLevel::Medium,
                blocking: false,
                title: "SQL query count growth observed during replay".to_string(),
                detail: format!(
                    "SQL queries increased from {} to {} across replayed exchanges",
                    tf.base_sql_queries, tf.candidate_sql_queries
                ),
                file_or_resource: None,
                source: default_finding_source(),
            });
        }
    }

    // 2. SQL migration lint hazards
    if let Some(sql) = &bundle.sql_lint {
        if !sql.passed || sql.risk_floor >= RiskLevel::Medium {
            let rule_list = sql
                .findings
                .iter()
                .map(|f| f.rule_id.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            findings.push(AiReviewFinding {
                role: ReviewerRole::ReliabilityAndData,
                rule_id: "MF-REL-005".to_string(),
                severity: sql.risk_floor.max(RiskLevel::Medium),
                blocking: !sql.passed,
                title: "PostgreSQL zero-downtime migration hazard".to_string(),
                detail: format!(
                    "SQL migration linter reported {} finding(s) [{}] across {} statement(s)",
                    sql.findings.len(),
                    rule_list,
                    sql.statements_checked
                ),
                file_or_resource: sql.findings.first().map(|f| f.file.clone()),
                source: default_finding_source(),
            });
        }
    }

    // 3. Deterministic browser visual/DOM regressions
    if let Some(br) = &bundle.browser {
        if br.true_regressions > 0 || !br.passed {
            let regressed_route = br
                .route_proofs
                .iter()
                .find(|r| r.diff_pixels > 0 || r.console_errors_added > 0)
                .map(|r| r.route.clone());
            findings.push(AiReviewFinding {
                role: ReviewerRole::ReliabilityAndData,
                rule_id: "MF-REL-006".to_string(),
                severity: RiskLevel::High,
                blocking: true,
                title: "Deterministic browser visual or DOM regression".to_string(),
                detail: format!(
                    "Browser DeFlaker isolated {} true candidate regression(s) across {} route(s)",
                    br.true_regressions, br.routes_checked
                ),
                file_or_resource: regressed_route,
                source: default_finding_source(),
            });
        }
    }

    // 4. Release feedback: prior rollback PR history & high-risk path correlation
    let matched_high_risk_paths: Vec<String> = match parsed_diff {
        Some(diff) if !diff.touched_files.is_empty() => input
            .high_risk_paths
            .iter()
            .filter(|hrp| {
                let norm_hrp = hrp.trim().trim_start_matches("./");
                !norm_hrp.is_empty()
                    && diff.touched_files.iter().any(|tf| {
                        let norm_tf = tf.trim_start_matches("./");
                        norm_tf == norm_hrp
                            || norm_tf.starts_with(norm_hrp)
                            || norm_tf.contains(norm_hrp)
                    })
            })
            .cloned()
            .collect(),
        _ => input
            .high_risk_paths
            .iter()
            .filter(|p| !p.trim().is_empty())
            .cloned()
            .collect(),
    };

    if !input.prior_rollback_prs.is_empty() {
        let prs_formatted = input
            .prior_rollback_prs
            .iter()
            .map(|pr| format!("#{pr}"))
            .collect::<Vec<_>>()
            .join(", ");

        let touches_hotspot = !matched_high_risk_paths.is_empty();
        let severity = if touches_hotspot || input.prior_rollback_prs.len() >= 2 {
            RiskLevel::High
        } else {
            RiskLevel::Medium
        };
        // Correlated rollback hotspot blocks unattended auto-merge / fails council unless reviewed.
        let blocking = touches_hotspot;

        let path_note = if touches_hotspot {
            format!(
                " while touching high-risk path(s): {}",
                matched_high_risk_paths.join(", ")
            )
        } else {
            String::new()
        };

        findings.push(AiReviewFinding {
            role: ReviewerRole::ReliabilityAndData,
            rule_id: "MF-REL-007".to_string(),
            severity,
            blocking,
            title: "Prior production rollback history on target scope".to_string(),
            detail: format!(
                "Release feedback linked {} prior rollback PR(s) ({prs_formatted}){path_note}",
                input.prior_rollback_prs.len()
            ),
            file_or_resource: matched_high_risk_paths.first().cloned(),
            source: default_finding_source(),
        });
    } else if !matched_high_risk_paths.is_empty() {
        findings.push(AiReviewFinding {
            role: ReviewerRole::ReliabilityAndData,
            rule_id: "MF-REL-008".to_string(),
            severity: RiskLevel::Medium,
            blocking: false,
            title: "High-risk repository path modified".to_string(),
            detail: format!(
                "Change modifies designated high-risk path(s): {}",
                matched_high_risk_paths.join(", ")
            ),
            file_or_resource: matched_high_risk_paths.first().cloned(),
            source: default_finding_source(),
        });
    }
}

fn evaluate_cost_infra_role(
    input: &AiReviewInput<'_>,
    parsed_diff: Option<&ParsedDiff>,
    findings: &mut Vec<AiReviewFinding>,
) {
    let bundle = input.bundle;

    if let Some(iac) = &bundle.iac {
        // 1. Resource deletes / replacements
        if !iac.destructive_resources.is_empty()
            || iac.actions.delete > 0
            || iac.actions.replace > 0
        {
            let severity = if !iac.passed_policy {
                RiskLevel::Critical
            } else {
                RiskLevel::High
            };
            let res_summary = if iac.destructive_resources.is_empty() {
                format!(
                    "replace={}, delete={}",
                    iac.actions.replace, iac.actions.delete
                )
            } else {
                iac.destructive_resources.join(", ")
            };
            findings.push(AiReviewFinding {
                role: ReviewerRole::CostAndInfra,
                rule_id: "MF-COST-001".to_string(),
                severity,
                blocking: !iac.passed_policy,
                title: "Destructive infrastructure replace/delete actions".to_string(),
                detail: format!(
                    "IaC ({}) plan includes replace={} delete={} ({res_summary})",
                    iac.engine, iac.actions.replace, iac.actions.delete
                ),
                file_or_resource: iac.destructive_resources.first().cloned(),
                source: default_finding_source(),
            });
        }

        // 2. Monthly cloud spend delta spikes
        let delta = iac.estimated_monthly_delta_usd;
        if delta >= 500.0 {
            let severity = if delta >= 2_000.0 {
                RiskLevel::Critical
            } else {
                RiskLevel::High
            };
            findings.push(AiReviewFinding {
                role: ReviewerRole::CostAndInfra,
                rule_id: "MF-COST-002".to_string(),
                severity,
                blocking: true,
                title: "Significant monthly cloud cost spike".to_string(),
                detail: format!(
                    "IaC ({}) plan increases estimated recurring cloud spend by +${delta:.2}/mo",
                    iac.engine
                ),
                file_or_resource: None,
                source: default_finding_source(),
            });
        } else if delta > 100.0 {
            findings.push(AiReviewFinding {
                role: ReviewerRole::CostAndInfra,
                rule_id: "MF-COST-002".to_string(),
                severity: RiskLevel::Medium,
                blocking: false,
                title: "Moderate monthly cloud cost increase".to_string(),
                detail: format!(
                    "IaC ({}) plan increases estimated recurring cloud spend by +${delta:.2}/mo",
                    iac.engine
                ),
                file_or_resource: None,
                source: default_finding_source(),
            });
        }
    }

    // 3. Heuristic SKU spike inspection on raw HCL/YAML diffs
    if let Some(diff) = parsed_diff {
        for (file, line) in &diff.added_lines {
            let lower = line.to_ascii_lowercase();
            let expensive_sku = lower.contains(".metal")
                || lower.contains("24xlarge")
                || lower.contains("16xlarge")
                || lower.contains("p4d.")
                || lower.contains("p5.")
                || lower.contains("a2-megagpu");
            if expensive_sku {
                findings.push(AiReviewFinding {
                    role: ReviewerRole::CostAndInfra,
                    rule_id: "MF-COST-003".to_string(),
                    severity: RiskLevel::High,
                    blocking: true,
                    title: "High-cost bare-metal or GPU SKU introduced in diff".to_string(),
                    detail: "Added configuration provisions a high-cost bare-metal, GPU, or >=16xlarge instance SKU.".to_string(),
                    file_or_resource: file.clone(),
                    source: default_finding_source(),
                });
                break;
            }
        }
    }
}

fn build_council_review_from_findings(
    findings: Vec<AiReviewFinding>,
    prior: Option<&AiCouncilReview>,
) -> AiCouncilReview {
    let mut role_verdicts = Vec::with_capacity(3);
    let mut overall_max = prior.map(|p| p.max_severity).unwrap_or(RiskLevel::Low);
    let mut overall_passed = prior.map(|p| p.passed).unwrap_or(true);

    for role in ReviewerRole::all() {
        let prior_role = prior.and_then(|p| p.role_verdicts.iter().find(|rv| rv.role == role));

        let role_findings: Vec<&AiReviewFinding> =
            findings.iter().filter(|f| f.role == role).collect();

        let mut role_max = prior_role.map(|r| r.max_severity).unwrap_or(RiskLevel::Low);
        let mut role_passed = prior_role.map(|r| r.passed).unwrap_or(true);

        for f in &role_findings {
            role_max = role_max.max(f.severity);
            if f.blocking {
                role_passed = false;
            }
        }

        let summary = if role_findings.is_empty() && role_passed && role_max == RiskLevel::Low {
            match role {
                ReviewerRole::Security => {
                    "No credential, IAM, or unsafe-code risks detected".to_string()
                }
                ReviewerRole::ReliabilityAndData => {
                    "No behavioral, migration, UI, or rollback hazards detected".to_string()
                }
                ReviewerRole::CostAndInfra => {
                    "No destructive resource actions or cloud spend spikes detected".to_string()
                }
            }
        } else {
            let titles: Vec<&str> = role_findings
                .iter()
                .take(2)
                .map(|f| f.title.as_str())
                .collect();
            if titles.is_empty() {
                format!("Escalated to {:?} from prior council state", role_max)
            } else if role_findings.len() > 2 {
                format!("{} (+{} more)", titles.join("; "), role_findings.len() - 2)
            } else {
                titles.join("; ")
            }
        };

        overall_max = overall_max.max(role_max);
        if !role_passed {
            overall_passed = false;
        }

        role_verdicts.push(RoleReviewVerdict {
            role,
            passed: role_passed,
            max_severity: role_max,
            finding_count: role_findings.len(),
            summary,
        });
    }

    AiCouncilReview {
        passed: overall_passed,
        max_severity: overall_max,
        role_verdicts,
        findings,
    }
}

fn risk_label(risk: RiskLevel) -> &'static str {
    match risk {
        RiskLevel::Low => "low",
        RiskLevel::Medium => "medium",
        RiskLevel::High => "high",
        RiskLevel::Critical => "critical",
    }
}
