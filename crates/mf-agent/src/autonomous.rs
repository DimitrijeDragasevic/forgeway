//! Autonomous Fork-Fix-Prove-PR remediation agent loop (`product-plan.md §1, §3.3, §3.4`).
//!
//! Coordinates base-branch policy pinning, untrusted input quarantine (`GitInject` + PII),
//! isolated CoW fork creation, BYOK [`ModelGateway`] completion with OTel GenAI telemetry,
//! [`AgentToolGuard`] branch/path/symlink enforcement, OS-sandboxed fix verification, and
//! [`ApprovalMode`]-gated Pull Request opening via [`ForgeAdapter`].

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use mf_forge_mcp::ForgeAdapter;
use mf_fork::ForkManager;
use mf_protocol::{
    sha256_hex, AgentProposalReceipt, AgentSandboxBackend, ApprovalMode, ForkHandle, ForkSpec,
    StorageBackendPreference,
};
use serde::{Deserialize, Serialize};

use crate::executor::{execute_sandbox_command, SandboxExecutionResult};
use crate::gateway::{ModelGateway, ModelProvider, ModelRequest};
use crate::quarantine::{quarantine_untrusted_data, TrustedAgentPolicy};
use crate::sandbox::build_sandbox_command;
use crate::tools::{build_proposal_receipt, AgentToolGuard};
use crate::AgentError;

static EDIT_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Single repository file modification proposed by the remediation model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposedFileEdit {
    pub relative_path: String,
    pub updated_content: String,
    pub rationale: String,
}

/// Structured JSON remediation plan returned by the model through [`ModelGateway`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentRemediationPlan {
    pub branch_slug: String,
    pub pr_title: String,
    pub summary: String,
    pub edits: Vec<ProposedFileEdit>,
}

/// Request parameters driving a single [`run_autonomous_remediation`] execution.
pub struct AutonomousRemediationRequest<'a> {
    pub session_id: String,
    pub repo: String,
    /// Pinned base-branch policy (`load_pinned_base_policy` / `load_trusted_policy_from_base`).
    pub base_policy: TrustedAgentPolicy,
    pub change_category: Option<String>,
    pub environment: Option<String>,
    pub source_repo_dir: PathBuf,
    pub fork_state_dir: PathBuf,
    pub fork_target_root: PathBuf,
    pub incident_source_kind: String,
    pub incident_logs_or_diff: String,
    pub user_task: String,
    pub gateway: &'a ModelGateway,
    pub provider: ModelProvider,
    pub model: String,
    pub max_tokens: u32,
    pub sandbox_backend: AgentSandboxBackend,
    pub verification_command: Option<Vec<String>>,
    pub verification_env: BTreeMap<String, String>,
    pub verification_timeout: Duration,
    pub forge: Option<&'a dyn ForgeAdapter>,
}

/// Final external disposition after enforcing `makefast.toml` [`ApprovalMode`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AutonomousDisposition {
    /// `ApprovalMode::Propose` (or no forge supplied): reports full receipt and proven edits
    /// without opening a Pull Request on the remote forge.
    ProposedOnly,
    /// `Ask` / `Auto` / `Shadow` with a configured [`ForgeAdapter`]: opened a Pull Request
    /// on the non-default `makefast/*` / `fix/*` / `feat/*` branch.
    PullRequestOpened { pr_number: u64, pr_url: String },
}

/// Complete audit and execution outcome produced by [`run_autonomous_remediation`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutonomousRemediationOutcome {
    pub effective_approval_mode: ApprovalMode,
    pub disposition: AutonomousDisposition,
    pub fork: ForkHandle,
    pub plan: AgentRemediationPlan,
    pub verification: Option<SandboxExecutionResult>,
    pub receipt: AgentProposalReceipt,
}

/// Parses an [`AgentRemediationPlan`] from `assistant_text`, cleanly stripping optional
/// Markdown ` ```json ... ``` ` or ` ``` ... ``` ` code fences.
pub fn parse_remediation_plan_json(assistant_text: &str) -> Result<AgentRemediationPlan, AgentError> {
    let extracted = strip_markdown_json_fence(assistant_text);
    if extracted.is_empty() {
        return Err(AgentError::InvalidRemediationPlan(
            "model returned empty remediation plan output".to_string(),
        ));
    }

    let plan: AgentRemediationPlan = serde_json::from_str(extracted).map_err(|e| {
        AgentError::InvalidRemediationPlan(format!("failed parsing AgentRemediationPlan JSON: {e}"))
    })?;

    if plan.pr_title.trim().is_empty() {
        return Err(AgentError::InvalidRemediationPlan(
            "AgentRemediationPlan.pr_title must not be empty".to_string(),
        ));
    }
    if plan.summary.trim().is_empty() {
        return Err(AgentError::InvalidRemediationPlan(
            "AgentRemediationPlan.summary must not be empty".to_string(),
        ));
    }
    if plan.edits.is_empty() {
        return Err(AgentError::InvalidRemediationPlan(
            "AgentRemediationPlan.edits must contain at least one file edit".to_string(),
        ));
    }

    Ok(plan)
}

/// Runs the autonomous Fork-Fix-Prove-PR remediation loop:
///
/// 1. Pins `ApprovalMode` and `default_branch` strictly from `req.base_policy` (ignoring any
///    untrusted `makefast.toml` or instruction modifications inside `source_repo_dir`).
/// 2. Quarantines `req.incident_logs_or_diff` via [`quarantine_untrusted_data`].
/// 3. Creates an isolated Copy-on-Write fork of `req.source_repo_dir` via [`ForkManager`].
/// 4. Calls [`ModelGateway::complete`] and records [`mf_protocol::OtelGenAiSpan`].
/// 5. Validates the proposed branch and every [`ProposedFileEdit::relative_path`] through
///    [`AgentToolGuard`] (blocking `main`/`master`, refspec `:`, `..`, symlinks, and
///    `.claude`/`.cursor`/`.github/workflows`/`makefast.toml` tampering).
/// 6. Atomically writes the edits inside the isolated CoW fork and runs `req.verification_command`
///    inside the network-denied OS sandbox ([`execute_sandbox_command`]) when configured.
/// 7. Enforces `ApprovalMode`: `Propose` never opens a PR; `Ask`/`Auto`/`Shadow` opens a PR
///    via `req.forge` when supplied.
pub async fn run_autonomous_remediation(
    req: AutonomousRemediationRequest<'_>,
) -> Result<AutonomousRemediationOutcome, AgentError> {
    if req.session_id.trim().is_empty() {
        return Err(AgentError::InvalidBasePolicy(
            "session_id must not be empty".to_string(),
        ));
    }
    let commit = req.base_policy.base_commit.trim();
    if commit.len() < 7 || commit.len() > 64 || !commit.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(AgentError::InvalidBasePolicy(format!(
            "base_policy.base_commit `{commit}` must be an immutable 7..=64 hex commit SHA"
        )));
    }

    // 1. Resolve ApprovalMode and default_branch strictly from pinned base-branch MakefastConfig.
    let effective_approval_mode = req.base_policy.config.resolve_approval_mode(
        req.change_category.as_deref(),
        req.environment.as_deref(),
    );
    let default_branch = req.base_policy.config.project.default_branch.clone();
    let guard = AgentToolGuard::new(&default_branch);

    // 2. Quarantine untrusted diagnostic logs / PR diffs before LLM exposure.
    let quarantined_incident =
        quarantine_untrusted_data(&req.incident_source_kind, &req.incident_logs_or_diff);

    // 3. Create an isolated CoW fork of `source_repo_dir`.
    let fork_mgr = ForkManager::new(&req.fork_state_dir)?;
    let fork_id = derive_safe_fork_id(&req.session_id, commit);
    let fork_spec = ForkSpec {
        fork_id,
        source_dir: req.source_repo_dir.display().to_string(),
        target_root: req.fork_target_root.display().to_string(),
        backend: req.base_policy.config.fork.backend,
        mask_pii: req.base_policy.config.fork.mask_pii,
        mask_salt: format!("mf-autonomous:{}:{}", req.session_id.trim(), commit),
        virtual_time_offset_sec: 0,
        db_port: None,
        egress_stub_endpoint: None,
    };
    let fork = fork_mgr.create_fork(&fork_spec)?;
    let fork_dir = PathBuf::from(&fork.fork_dir);

    // 4. Invoke BYOK ModelGateway with pinned base instructions + quarantined context.
    let system_prompt = compose_remediation_system_prompt(&req.base_policy.system_instructions);
    let model_req = ModelRequest {
        provider: req.provider,
        model: req.model.clone(),
        trusted_system: system_prompt,
        quarantined_inputs: vec![quarantined_incident],
        user_task: req.user_task.clone(),
        max_tokens: req.max_tokens,
    };
    let model_resp = req.gateway.complete(&model_req).await?;
    let plan = parse_remediation_plan_json(&model_resp.assistant_text)?;

    // 5. Enforce PR-only branch & file write boundaries through `AgentToolGuard`.
    let proposed_branch = guard.validate_proposed_branch(&plan.branch_slug)?;
    let mut validated_targets = Vec::with_capacity(plan.edits.len());
    for edit in &plan.edits {
        let target_path = guard.validate_edit_path(&fork_dir, &edit.relative_path)?;
        validated_targets.push((target_path, edit));
    }

    // 6. Apply edits atomically inside the isolated CoW fork (never mutating parent hardlinks)
    //    and optionally prove the fix inside the OS sandbox.
    for (target_path, edit) in validated_targets {
        // Re-check ancestors created by earlier edits in the same batch against symlink tricks.
        let _ = guard.validate_edit_path(&fork_dir, &edit.relative_path)?;
        write_fork_edit_cow_safe(&target_path, edit.updated_content.as_bytes())?;
    }

    let verification = if let Some(cmd) = &req.verification_command {
        guard.validate_verification_command(cmd)?;
        let sandbox_plan = build_sandbox_command(
            req.sandbox_backend,
            &fork_dir,
            cmd,
            &req.verification_env,
        )?;
        let exec_res =
            execute_sandbox_command(&sandbox_plan, &fork_dir, req.verification_timeout).await?;
        if !exec_res.succeeded() {
            return Err(AgentError::VerificationFailed {
                exit_code: exec_res.exit_code,
                timed_out: exec_res.timed_out,
                stdout: exec_res.stdout_utf8,
                stderr: exec_res.stderr_utf8,
            });
        }
        Some(exec_res)
    } else {
        None
    };

    let pr_body = render_remediation_pr_body(
        &plan,
        &fork,
        effective_approval_mode,
        verification.as_ref(),
        &model_resp.span.trace_id,
    );

    let receipt = build_proposal_receipt(
        &req.session_id,
        commit,
        &proposed_branch,
        &default_branch,
        &plan.pr_title,
        &pr_body,
        req.sandbox_backend,
        vec![model_resp.span],
    )?;

    // 7. Enforce `ApprovalMode` before touching any external forge.
    let disposition = match effective_approval_mode {
        ApprovalMode::Propose => AutonomousDisposition::ProposedOnly,
        ApprovalMode::Ask | ApprovalMode::Auto | ApprovalMode::Shadow => match req.forge {
            Some(forge) => {
                let opened = forge
                    .open_pull_request(
                        &req.repo,
                        &proposed_branch,
                        &default_branch,
                        &plan.pr_title,
                        &pr_body,
                    )
                    .await?;
                AutonomousDisposition::PullRequestOpened {
                    pr_number: opened.number,
                    pr_url: opened.url,
                }
            }
            None => AutonomousDisposition::ProposedOnly,
        },
    };

    // Suppress unused-import warning when StorageBackendPreference is used via ForkPolicyConfig.
    let _ = StorageBackendPreference::Auto;

    Ok(AutonomousRemediationOutcome {
        effective_approval_mode,
        disposition,
        fork,
        plan,
        verification,
        receipt,
    })
}

fn strip_markdown_json_fence(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(after_open) = trimmed.strip_prefix("```") {
        let body_start = match after_open.find('\n') {
            Some(nl) => &after_open[nl + 1..],
            None => after_open,
        };
        if let Some(stripped_close) = body_start.trim_end().strip_suffix("```") {
            return stripped_close.trim();
        }
    }

    if !trimmed.starts_with('{') {
        if let Some(fence_idx) = trimmed.find("```") {
            let after_open = &trimmed[fence_idx + 3..];
            if let Some(nl) = after_open.find('\n') {
                let body = &after_open[nl + 1..];
                if let Some(end_fence) = body.find("```") {
                    return body[..end_fence].trim();
                }
            }
        }
    }

    trimmed
}

fn derive_safe_fork_id(session_id: &str, base_commit: &str) -> String {
    let sanitized: String = session_id
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        .take(32)
        .collect();
    let prefix = if sanitized.is_empty() {
        "agent"
    } else {
        sanitized.as_str()
    };
    let digest = &sha256_hex(format!("{session_id}:{base_commit}").as_bytes())[..10];
    format!("agent-{prefix}-{digest}")
}

fn compose_remediation_system_prompt(base_instructions: &str) -> String {
    format!(
        "{base_instructions}\n\n\
         OUTPUT CONTRACT: Respond strictly with a JSON object matching \
         `{{\"branch_slug\":\"<slug>\",\"pr_title\":\"<title>\",\"summary\":\"<summary>\",\
         \"edits\":[{{\"relative_path\":\"<repo-relative-path>\",\"updated_content\":\"<full-file-content>\",\
         \"rationale\":\"<why>\"}}]}}`. Never target protected branches (`main`/`master`) or modify \
         `makefast.toml`, `.github/workflows/*`, `.claude/*`, or `.cursor/*`."
    )
}

fn write_fork_edit_cow_safe(target_path: &Path, content: &[u8]) -> Result<(), AgentError> {
    let parent = target_path.parent().ok_or_else(|| {
        AgentError::ForbiddenWriteBoundary(format!(
            "target edit path `{}` has no parent directory",
            target_path.display()
        ))
    })?;
    fs::create_dir_all(parent)?;

    let existing_perms = match fs::symlink_metadata(target_path) {
        Ok(meta) if meta.file_type().is_file() => Some(meta.permissions()),
        _ => None,
    };

    let seq = EDIT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = target_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("edit");
    let tmp_path = parent.join(format!(
        ".mf_agent_edit_tmp_{}_{}_{}",
        std::process::id(),
        seq,
        file_name
    ));

    let write_res = (|| -> std::io::Result<()> {
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        f.write_all(content)?;
        f.flush()?;
        if let Some(perms) = existing_perms {
            fs::set_permissions(&tmp_path, perms)?;
        }
        fs::rename(&tmp_path, target_path)?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(AgentError::Io(err));
    }

    Ok(())
}

fn render_remediation_pr_body(
    plan: &AgentRemediationPlan,
    fork: &ForkHandle,
    mode: ApprovalMode,
    verification: Option<&SandboxExecutionResult>,
    trace_id: &str,
) -> String {
    let mut out = String::new();
    out.push_str("## Makefast Autonomous Remediation Proof\n\n");
    out.push_str(&format!("{}\n\n", plan.summary.trim()));
    out.push_str(&format!("- **Isolated Fork**: `{}` (`{:?}`)\n", fork.fork_id, fork.backend_used));
    out.push_str(&format!("- **Approval Mode**: `{mode:?}`\n"));
    out.push_str(&format!("- **OTel GenAI Trace**: `{trace_id}`\n"));
    if let Some(v) = verification {
        out.push_str(&format!(
            "- **Sandbox Verification**: PASS (`{:?}`, `network_denied={}`, `{} ms`)\n",
            v.backend, v.network_denied, v.duration_ms
        ));
    }
    out.push_str("\n### Proposed Edits\n");
    for edit in &plan.edits {
        out.push_str(&format!(
            "- `{}` — {}\n",
            edit.relative_path,
            edit.rationale.trim()
        ));
    }
    out
}
