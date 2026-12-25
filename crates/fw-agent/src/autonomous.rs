//! Autonomous Fork-Fix-Prove-PR remediation agent loop (`product-plan.md §1, §3.3, §3.4`),
//! supporting both single-turn structured remediation (`run_autonomous_remediation`) and
//! multi-turn tool-calling sandboxed self-correction (`run_multiturn_autonomous_agent`).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use fw_forge_mcp::ForgeAdapter;
use fw_fork::{ForkManager, ShadowMasker};
use fw_protocol::{
    sha256_hex, AgentProposalReceipt, AgentSandboxBackend, ApprovalMode, ForkHandle, ForkSpec,
    OtelGenAiSpan, StorageBackendPreference,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::executor::{execute_sandbox_command, run_command_in_sandbox, SandboxExecutionResult};
use crate::gateway::{
    AgentToolSpec, ChatTurnMessage, ChatTurnRequest, ModelGateway, ModelProvider, ModelRequest,
    ModelToolCall, ModelTurnDecision,
};
use crate::git_driver::{strip_attribution_trailers, GitBranchDriver};
use crate::quarantine::{quarantine_untrusted_data, TrustedAgentPolicy};
use crate::sandbox::build_sandbox_command;
use crate::tools::{build_proposal_receipt, AgentToolGuard};
use crate::AgentError;

static EDIT_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Maximum allowed conversational tool-calling turns per multi-turn remediation session.
pub const MAX_MULTITURN_AGENT_TURNS: usize = 12;

/// Maximum bytes read from a repository file via the built-in `read_file` tool (1 MiB).
const MAX_READ_FILE_BYTES: usize = 1024 * 1024;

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

/// Final external disposition after enforcing `forgeway.toml` [`ApprovalMode`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AutonomousDisposition {
    /// `ApprovalMode::Propose` or `ApprovalMode::Shadow` (or no forge supplied): reports full
    /// receipt and proven edits without opening a Pull Request on the remote forge.
    ProposedOnly,
    /// `Ask` / `Auto` with a configured [`ForgeAdapter`]: opened a Pull Request
    /// on the non-default `forgeway/*` / `fix/*` / `feat/*` branch.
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

/// Request parameters driving a multi-turn tool-calling [`run_multiturn_autonomous_agent`] session.
pub struct MultiTurnAgentRequest<'a> {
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
    /// Maximum tool-calling turns (`1..=12`).
    pub max_turns: usize,
    pub sandbox_backend: AgentSandboxBackend,
    pub sandbox_env: BTreeMap<String, String>,
    pub sandbox_timeout: Duration,
    /// Optional mandatory verification command enforced before finishing if not already proven.
    pub required_verification_command: Option<Vec<String>>,
    /// When `true` (or when `git_remote.is_some()`), commits modified files onto `forgeway/<branch_slug>`
    /// inside the isolated fork via [`GitBranchDriver`].
    pub commit_in_git: bool,
    pub git_author_name: String,
    pub git_author_email: String,
    /// Optional git remote name or bare repository path to push the feature branch to.
    pub git_remote: Option<String>,
    pub forge: Option<&'a dyn ForgeAdapter>,
}

/// Audit record of one sandboxed tool invocation during [`run_multiturn_autonomous_agent`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MultiTurnToolTrace {
    pub turn_index: usize,
    pub call_id: String,
    pub tool_name: String,
    pub is_error: bool,
}

/// Complete audit and execution outcome produced by [`run_multiturn_autonomous_agent`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MultiTurnAgentOutcome {
    pub effective_approval_mode: ApprovalMode,
    pub disposition: AutonomousDisposition,
    pub fork: ForkHandle,
    pub turns_used: usize,
    pub proposed_branch: String,
    pub pr_title: String,
    pub summary: String,
    pub edited_files: Vec<String>,
    pub verification: Option<SandboxExecutionResult>,
    pub committed_sha: Option<String>,
    pub pushed_remote: Option<String>,
    pub git_diff: Option<String>,
    pub tool_traces: Vec<MultiTurnToolTrace>,
    pub receipt: AgentProposalReceipt,
}

/// Returns the 5 built-in sandboxed agent tool specifications advertised in
/// [`run_multiturn_autonomous_agent`]:
/// `list_files`, `read_file`, `write_file`, `run_sandbox_test`, and `finish_remediation`.
pub fn builtin_multiturn_tool_specs() -> Vec<AgentToolSpec> {
    vec![
        AgentToolSpec {
            name: "list_files".to_string(),
            description: "Lists non-hidden repository files inside the isolated CoW fork worktree."
                .to_string(),
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "prefix": {
                        "type": "string",
                        "description": "Optional relative directory prefix filter."
                    }
                },
                "additionalProperties": false
            }),
        },
        AgentToolSpec {
            name: "read_file".to_string(),
            description:
                "Reads a UTF-8 relative path inside the isolated CoW fork with PII/secret masking."
                    .to_string(),
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Repository-relative file path to inspect."
                    }
                },
                "required": ["path"],
                "additionalProperties": false
            }),
        },
        AgentToolSpec {
            name: "write_file".to_string(),
            description:
                "Atomically writes updated UTF-8 content to a permitted relative path inside the isolated CoW fork."
                    .to_string(),
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Repository-relative file path to modify."
                    },
                    "content": {
                        "type": "string",
                        "description": "Full updated UTF-8 file contents."
                    }
                },
                "required": ["path", "content"],
                "additionalProperties": false
            }),
        },
        AgentToolSpec {
            name: "run_sandbox_test".to_string(),
            description:
                "Executes a verification test command inside the network-denied OS sandbox (`(deny network*)` / `--unshare-all`) and returns exit_code, stdout, and stderr."
                    .to_string(),
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "command": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Executable and arguments to run inside the sandboxed fork."
                    }
                },
                "required": ["command"],
                "additionalProperties": false
            }),
        },
        AgentToolSpec {
            name: "finish_remediation".to_string(),
            description:
                "Completes the remediation loop once the fix is written and verified in the sandbox."
                    .to_string(),
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "branch_slug": {
                        "type": "string",
                        "description": "Feature branch slug (placed under forgeway/<branch_slug>)."
                    },
                    "pr_title": {
                        "type": "string",
                        "description": "Concise Pull Request title."
                    },
                    "summary": {
                        "type": "string",
                        "description": "Root-cause and verification summary."
                    }
                },
                "required": ["branch_slug", "pr_title", "summary"],
                "additionalProperties": false
            }),
        },
    ]
}

/// Parses an [`AgentRemediationPlan`] from `assistant_text`, cleanly stripping optional
/// Markdown ` ```json ... ``` ` or ` ``` ... ``` ` code fences.
pub fn parse_remediation_plan_json(
    assistant_text: &str,
) -> Result<AgentRemediationPlan, AgentError> {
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

/// Runs the single-turn autonomous Fork-Fix-Prove-PR remediation loop.
pub async fn run_autonomous_remediation(
    req: AutonomousRemediationRequest<'_>,
) -> Result<AutonomousRemediationOutcome, AgentError> {
    if req.session_id.trim().is_empty() {
        return Err(AgentError::InvalidBasePolicy(
            "session_id must not be empty".to_string(),
        ));
    }
    let commit = validate_base_commit(&req.base_policy.base_commit)?;

    // 1. Resolve ApprovalMode and default_branch strictly from pinned base-branch ForgewayConfig.
    let effective_approval_mode = req
        .base_policy
        .config
        .resolve_approval_mode(req.change_category.as_deref(), req.environment.as_deref());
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
        mask_salt: format!("fw-autonomous:{}:{}", req.session_id.trim(), commit),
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
        let _ = guard.validate_edit_path(&fork_dir, &edit.relative_path)?;
        write_fork_edit_cow_safe(&target_path, edit.updated_content.as_bytes())?;
    }

    let verification = if let Some(cmd) = &req.verification_command {
        guard.validate_verification_command(cmd)?;
        let sandbox_plan =
            build_sandbox_command(req.sandbox_backend, &fork_dir, cmd, &req.verification_env)?;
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
    let disposition = open_pr_for_approval_mode(
        effective_approval_mode,
        req.forge,
        &req.repo,
        &proposed_branch,
        &default_branch,
        &plan.pr_title,
        &pr_body,
    )
    .await?;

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

#[derive(Debug, Deserialize)]
struct FinishRemediationArgs {
    branch_slug: String,
    pr_title: String,
    summary: String,
}

/// Runs the multi-turn tool-calling Fork-Fix-Prove-PR remediation agent loop (`1..=12` turns):
///
/// 1. Pins `ApprovalMode` and `default_branch` strictly from `req.base_policy`.
/// 2. Quarantines `req.incident_logs_or_diff` (`quarantine_untrusted_data` + `ShadowMasker`).
/// 3. Clones an isolated CoW fork worktree via [`ForkManager`].
/// 4. Iteratively calls [`ModelGateway::chat_turn_with_tools`] up to `req.max_turns`,
///    dispatching `list_files`, `read_file` (with `ShadowMasker` PII scrubbing),
///    `write_file` (enforcing [`AgentToolGuard::validate_edit_path`]), `run_sandbox_test`
///    (inside real OS Seatbelt / Bubblewrap `(deny network*)` so the model can self-correct
///    failed test runs), and `finish_remediation`.
/// 5. Optionally commits onto `forgeway/<branch_slug>` via [`GitBranchDriver`], pushes to
///    `req.git_remote` when configured, and enforces `ApprovalMode` (`Propose` -> no PR;
///    `Ask` / `Auto` / `Shadow` -> opens PR via [`ForgeAdapter`]).
pub async fn run_multiturn_autonomous_agent(
    req: MultiTurnAgentRequest<'_>,
) -> Result<MultiTurnAgentOutcome, AgentError> {
    if req.session_id.trim().is_empty() {
        return Err(AgentError::InvalidBasePolicy(
            "session_id must not be empty".to_string(),
        ));
    }
    if req.max_turns == 0 || req.max_turns > MAX_MULTITURN_AGENT_TURNS {
        return Err(AgentError::InvalidRemediationPlan(format!(
            "max_turns must be within 1..={MAX_MULTITURN_AGENT_TURNS}, got {}",
            req.max_turns
        )));
    }
    let commit = validate_base_commit(&req.base_policy.base_commit)?;

    let effective_approval_mode = req
        .base_policy
        .config
        .resolve_approval_mode(req.change_category.as_deref(), req.environment.as_deref());
    let default_branch = req.base_policy.config.project.default_branch.clone();
    let guard = AgentToolGuard::new(&default_branch);

    let quarantined_incident =
        quarantine_untrusted_data(&req.incident_source_kind, &req.incident_logs_or_diff);

    let fork_mgr = ForkManager::new(&req.fork_state_dir)?;
    let fork_id = derive_safe_fork_id(&req.session_id, commit);
    let mask_salt = format!("fw-multiturn:{}:{}", req.session_id.trim(), commit);
    let fork_spec = ForkSpec {
        fork_id,
        source_dir: req.source_repo_dir.display().to_string(),
        target_root: req.fork_target_root.display().to_string(),
        backend: req.base_policy.config.fork.backend,
        mask_pii: req.base_policy.config.fork.mask_pii,
        mask_salt: mask_salt.clone(),
        virtual_time_offset_sec: 0,
        db_port: None,
        egress_stub_endpoint: None,
    };
    let fork = fork_mgr.create_fork(&fork_spec)?;
    let fork_dir = PathBuf::from(&fork.fork_dir);

    let file_masker = ShadowMasker::new(&mask_salt);
    let tools = builtin_multiturn_tool_specs();
    let system_prompt = compose_multiturn_system_prompt(&req.base_policy.system_instructions);

    let mut messages = vec![ChatTurnMessage::User(req.user_task.clone())];
    let mut recorded_spans: Vec<OtelGenAiSpan> = Vec::new();
    let mut tool_traces: Vec<MultiTurnToolTrace> = Vec::new();
    let mut edited_set: BTreeSet<String> = BTreeSet::new();
    let mut last_sandbox_result: Option<SandboxExecutionResult> = None;
    let mut verified_since_last_edit = false;
    let mut finished_args: Option<FinishRemediationArgs> = None;
    let mut turns_used = 0usize;

    for turn_idx in 1..=req.max_turns {
        turns_used = turn_idx;
        let turn_quarantine = if turn_idx == 1 {
            vec![quarantined_incident.clone()]
        } else {
            Vec::new()
        };

        let turn_req = ChatTurnRequest {
            provider: req.provider,
            model: req.model.clone(),
            trusted_system: system_prompt.clone(),
            quarantined_inputs: turn_quarantine,
            messages: messages.clone(),
            tools: tools.clone(),
            max_tokens: req.max_tokens,
        };

        let turn_out = req.gateway.chat_turn_with_tools(&turn_req).await?;
        recorded_spans.push(turn_out.span.clone());

        match turn_out.decision {
            ModelTurnDecision::FinalAnswer(text) => {
                let extracted = strip_markdown_json_fence(&text);
                if let Ok(parsed) = serde_json::from_str::<FinishRemediationArgs>(extracted) {
                    finished_args = Some(parsed);
                    break;
                }
                return Err(AgentError::InvalidRemediationPlan(
                    "model ended multi-turn session without calling `finish_remediation`"
                        .to_string(),
                ));
            }
            ModelTurnDecision::ToolCalls(calls) => {
                messages.push(ChatTurnMessage::AssistantToolCalls(calls.clone()));

                for call in calls {
                    let (result_msg, finish_maybe) = dispatch_builtin_tool_call(
                        turn_idx,
                        &call,
                        &fork_dir,
                        &guard,
                        &file_masker,
                        req.sandbox_backend,
                        &req.sandbox_env,
                        req.sandbox_timeout,
                        &mut edited_set,
                        &mut last_sandbox_result,
                        &mut verified_since_last_edit,
                    )
                    .await?;

                    let is_err = match &result_msg {
                        ChatTurnMessage::ToolResult { is_error, .. } => *is_error,
                        _ => false,
                    };
                    tool_traces.push(MultiTurnToolTrace {
                        turn_index: turn_idx,
                        call_id: call.call_id.clone(),
                        tool_name: call.tool_name.clone(),
                        is_error: is_err,
                    });
                    messages.push(result_msg);

                    if let Some(fin) = finish_maybe {
                        finished_args = Some(fin);
                        break;
                    }
                }

                if finished_args.is_some() {
                    break;
                }
            }
        }
    }

    let fin = finished_args.ok_or_else(|| {
        AgentError::InvalidRemediationPlan(format!(
            "multi-turn agent exhausted max_turns={} without calling `finish_remediation`",
            req.max_turns
        ))
    })?;

    if edited_set.is_empty() {
        return Err(AgentError::InvalidRemediationPlan(
            "multi-turn agent called `finish_remediation` without modifying any files".to_string(),
        ));
    }

    let raw_slug = fin.branch_slug.trim();
    if raw_slug.is_empty() {
        return Err(AgentError::ForbiddenWriteBoundary(
            "finish_remediation.branch_slug must not be empty".to_string(),
        ));
    }
    // Validate branch via `AgentToolGuard` and ensure `forgeway/<slug>` prefix when bare slug is given.
    let proposed_branch = guard.validate_proposed_branch(raw_slug)?;

    let pr_title = strip_attribution_trailers(&fin.pr_title);
    let summary = strip_attribution_trailers(&fin.summary);
    if pr_title.is_empty() || summary.is_empty() {
        return Err(AgentError::InvalidRemediationPlan(
            "finish_remediation pr_title and summary must not be empty".to_string(),
        ));
    }

    // Enforce sandbox verification before committing or opening a PR!
    // ALWAYS run `req.required_verification_command` after the final edit so a
    // trivial `run_sandbox_test` invocation can never bypass mandatory verification.
    if let Some(cmd) = &req.required_verification_command {
        guard.validate_verification_command(cmd)?;
        let exec_res = run_command_in_sandbox(
            req.sandbox_backend,
            &fork_dir,
            cmd,
            &req.sandbox_env,
            req.sandbox_timeout,
        )
        .await?;
        if !exec_res.succeeded() {
            return Err(AgentError::VerificationFailed {
                exit_code: exec_res.exit_code,
                timed_out: exec_res.timed_out,
                stdout: exec_res.stdout_utf8,
                stderr: exec_res.stderr_utf8,
            });
        }
        last_sandbox_result = Some(exec_res);
    } else if !verified_since_last_edit {
        if let Some(failed) = &last_sandbox_result {
            if !failed.succeeded() {
                return Err(AgentError::VerificationFailed {
                    exit_code: failed.exit_code,
                    timed_out: failed.timed_out,
                    stdout: failed.stdout_utf8.clone(),
                    stderr: failed.stderr_utf8.clone(),
                });
            }
        }
    }

    let edited_files: Vec<String> = edited_set.into_iter().collect();

    // Optionally commit onto `forgeway/<branch_slug>` via `GitBranchDriver`.
    // Enforce `ApprovalMode::Propose` and `ApprovalMode::Shadow`: NEVER push branches to remote!
    let allow_remote_push = matches!(
        effective_approval_mode,
        ApprovalMode::Ask | ApprovalMode::Auto
    );
    let should_use_git = req.commit_in_git || (allow_remote_push && req.git_remote.is_some());
    let mut committed_sha = None;
    let mut pushed_remote = None;
    let mut git_diff = None;

    if should_use_git {
        let git = GitBranchDriver::from_guard(guard.clone());
        let checked_out_branch = git
            .prepare_feature_branch(&fork_dir, &proposed_branch)
            .await?;
        let commit_message = format!("{pr_title}\n\n{summary}");
        let author_name = if req.git_author_name.trim().is_empty() {
            "Forgeway Remediation Agent"
        } else {
            req.git_author_name.trim()
        };
        let author_email = if req.git_author_email.trim().is_empty() {
            "agent@forgeway.local"
        } else {
            req.git_author_email.trim()
        };
        let sha = git
            .stage_and_commit(
                &fork_dir,
                &edited_files,
                author_name,
                author_email,
                &commit_message,
            )
            .await?;
        committed_sha = Some(sha);
        git_diff = git.diff_from_base(&fork_dir, commit).await.ok();

        if allow_remote_push {
            if let Some(remote) = &req.git_remote {
                git.push_feature_branch(&fork_dir, remote, &checked_out_branch)
                    .await?;
                pushed_remote = Some(remote.clone());
            }
        }
    }

    let last_trace = recorded_spans
        .last()
        .map(|s| s.trace_id.as_str())
        .unwrap_or("none");
    let pr_body = render_multiturn_pr_body(
        &summary,
        &edited_files,
        &fork,
        effective_approval_mode,
        turns_used,
        last_sandbox_result.as_ref(),
        committed_sha.as_deref(),
        last_trace,
    );

    let receipt = build_proposal_receipt(
        &req.session_id,
        commit,
        &proposed_branch,
        &default_branch,
        &pr_title,
        &pr_body,
        req.sandbox_backend,
        recorded_spans,
    )?;

    let disposition = open_pr_for_approval_mode(
        effective_approval_mode,
        req.forge,
        &req.repo,
        &proposed_branch,
        &default_branch,
        &pr_title,
        &pr_body,
    )
    .await?;

    Ok(MultiTurnAgentOutcome {
        effective_approval_mode,
        disposition,
        fork,
        turns_used,
        proposed_branch,
        pr_title,
        summary,
        edited_files,
        verification: last_sandbox_result,
        committed_sha,
        pushed_remote,
        git_diff,
        tool_traces,
        receipt,
    })
}

#[allow(clippy::too_many_arguments)]
async fn dispatch_builtin_tool_call(
    _turn_idx: usize,
    call: &ModelToolCall,
    fork_dir: &Path,
    guard: &AgentToolGuard,
    masker: &ShadowMasker,
    sandbox_backend: AgentSandboxBackend,
    sandbox_env: &BTreeMap<String, String>,
    sandbox_timeout: Duration,
    edited_set: &mut BTreeSet<String>,
    last_sandbox_result: &mut Option<SandboxExecutionResult>,
    verified_since_last_edit: &mut bool,
) -> Result<(ChatTurnMessage, Option<FinishRemediationArgs>), AgentError> {
    match call.tool_name.as_str() {
        "list_files" => {
            guard.authorize_tool("list_repo_files", None)?;
            let prefix = call
                .arguments
                .get("prefix")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .trim_matches('/');
            let files = list_non_hidden_fork_files(fork_dir, prefix)?;
            let content_json = serde_json::to_string(&json!({ "files": files }))?;
            Ok((
                ChatTurnMessage::ToolResult {
                    call_id: call.call_id.clone(),
                    tool_name: call.tool_name.clone(),
                    content_json,
                    is_error: false,
                },
                None,
            ))
        }
        "read_file" => {
            guard.authorize_tool("read_file", None)?;
            let raw_path = call
                .arguments
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or("");
            match read_fork_file_masked(fork_dir, raw_path, masker) {
                Ok((rel_path, masked_content, redacted)) => {
                    let content_json = serde_json::to_string(&json!({
                        "path": rel_path,
                        "content": masked_content,
                        "pii_redacted_count": redacted,
                    }))?;
                    Ok((
                        ChatTurnMessage::ToolResult {
                            call_id: call.call_id.clone(),
                            tool_name: call.tool_name.clone(),
                            content_json,
                            is_error: false,
                        },
                        None,
                    ))
                }
                Err(AgentError::ForbiddenWriteBoundary(reason)) => {
                    Err(AgentError::ForbiddenWriteBoundary(reason))
                }
                Err(err) => {
                    let content_json = serde_json::to_string(&json!({ "error": err.to_string() }))?;
                    Ok((
                        ChatTurnMessage::ToolResult {
                            call_id: call.call_id.clone(),
                            tool_name: call.tool_name.clone(),
                            content_json,
                            is_error: true,
                        },
                        None,
                    ))
                }
            }
        }
        "write_file" => {
            let rel_path = call
                .arguments
                .get("path")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    AgentError::InvalidRemediationPlan(
                        "write_file requires string `path` argument".to_string(),
                    )
                })?;
            let content = call
                .arguments
                .get("content")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    AgentError::InvalidRemediationPlan(
                        "write_file requires string `content` argument".to_string(),
                    )
                })?;

            let target_path = guard.validate_edit_path(fork_dir, rel_path)?;
            let normalized_rel = target_path
                .strip_prefix(fork_dir)
                .unwrap_or(&target_path)
                .to_string_lossy()
                .replace('\\', "/");

            write_fork_edit_cow_safe(&target_path, content.as_bytes())?;
            edited_set.insert(normalized_rel.clone());
            *verified_since_last_edit = false;

            let content_json = serde_json::to_string(&json!({
                "status": "written",
                "path": normalized_rel,
                "bytes": content.len(),
            }))?;
            Ok((
                ChatTurnMessage::ToolResult {
                    call_id: call.call_id.clone(),
                    tool_name: call.tool_name.clone(),
                    content_json,
                    is_error: false,
                },
                None,
            ))
        }
        "run_sandbox_test" => {
            let cmd = extract_command_argv(&call.arguments)?;
            guard.validate_verification_command(&cmd)?;

            let exec_res = run_command_in_sandbox(
                sandbox_backend,
                fork_dir,
                &cmd,
                sandbox_env,
                sandbox_timeout,
            )
            .await?;

            let passed = exec_res.succeeded();
            *verified_since_last_edit = passed;
            let (masked_stdout, _, _) = masker.mask_str(&exec_res.stdout_utf8);
            let (masked_stderr, _, _) = masker.mask_str(&exec_res.stderr_utf8);

            let content_json = serde_json::to_string(&json!({
                "succeeded": passed,
                "exit_code": exec_res.exit_code,
                "timed_out": exec_res.timed_out,
                "duration_ms": exec_res.duration_ms,
                "network_denied": exec_res.network_denied,
                "stdout": masked_stdout,
                "stderr": masked_stderr,
            }))?;

            *last_sandbox_result = Some(exec_res);

            Ok((
                ChatTurnMessage::ToolResult {
                    call_id: call.call_id.clone(),
                    tool_name: call.tool_name.clone(),
                    content_json,
                    is_error: !passed,
                },
                None,
            ))
        }
        "finish_remediation" => {
            let fin: FinishRemediationArgs = serde_json::from_value(call.arguments.clone())
                .map_err(|e| {
                    AgentError::InvalidRemediationPlan(format!(
                        "invalid `finish_remediation` arguments: {e}"
                    ))
                })?;
            let content_json = serde_json::to_string(&json!({ "status": "completed" }))?;
            Ok((
                ChatTurnMessage::ToolResult {
                    call_id: call.call_id.clone(),
                    tool_name: call.tool_name.clone(),
                    content_json,
                    is_error: false,
                },
                Some(fin),
            ))
        }
        other => {
            // Surface ForbiddenWriteBoundary for known cloud/git-push tools, else UnauthorizedTool.
            guard.authorize_tool(other, None)?;
            Err(AgentError::UnauthorizedTool {
                tool: other.to_string(),
                reason: "tool is not in the built-in sandboxed multi-turn allowlist".to_string(),
            })
        }
    }
}

fn extract_command_argv(arguments: &Value) -> Result<Vec<String>, AgentError> {
    match arguments.get("command") {
        Some(Value::Array(items)) => {
            let mut argv = Vec::with_capacity(items.len());
            for item in items {
                let s = item.as_str().ok_or_else(|| {
                    AgentError::InvalidSandboxCommand(
                        "`run_sandbox_test.command` elements must be strings".to_string(),
                    )
                })?;
                argv.push(s.to_string());
            }
            if argv.is_empty() {
                return Err(AgentError::InvalidSandboxCommand(
                    "`run_sandbox_test.command` must not be empty".to_string(),
                ));
            }
            Ok(argv)
        }
        Some(Value::String(raw)) => {
            let parts: Vec<String> = raw.split_whitespace().map(str::to_owned).collect();
            if parts.is_empty() {
                return Err(AgentError::InvalidSandboxCommand(
                    "`run_sandbox_test.command` must not be empty".to_string(),
                ));
            }
            Ok(parts)
        }
        _ => Err(AgentError::InvalidSandboxCommand(
            "`run_sandbox_test` requires `command` array of strings".to_string(),
        )),
    }
}

fn list_non_hidden_fork_files(fork_dir: &Path, prefix: &str) -> Result<Vec<String>, AgentError> {
    let mut out = Vec::new();
    let mut stack = vec![fork_dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = fs::read_dir(&dir)?;
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            // Skip all hidden files and directories (`.git`, `.forgeway`, `.env`, `.claude`, etc.).
            if name_str.starts_with('.') {
                continue;
            }
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)?;
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.file_type().is_dir() {
                stack.push(path);
            } else if meta.file_type().is_file() {
                if let Ok(rel) = path.strip_prefix(fork_dir) {
                    let rel_str = rel.to_string_lossy().replace('\\', "/");
                    if prefix.is_empty()
                        || rel_str == prefix
                        || rel_str.starts_with(&format!("{prefix}/"))
                    {
                        out.push(rel_str);
                    }
                }
            }
        }
    }
    out.sort();
    Ok(out)
}

fn read_fork_file_masked(
    fork_dir: &Path,
    relative_path: &str,
    masker: &ShadowMasker,
) -> Result<(String, String, usize), AgentError> {
    let trimmed = relative_path.trim();
    if trimmed.is_empty() || trimmed.contains('\0') || trimmed.contains('\\') {
        return Err(AgentError::ForbiddenWriteBoundary(format!(
            "invalid read_file path `{relative_path}`"
        )));
    }
    let rel = Path::new(trimmed);
    if rel.is_absolute() {
        return Err(AgentError::ForbiddenWriteBoundary(format!(
            "read_file path `{relative_path}` must be relative to the fork worktree"
        )));
    }

    let mut clean_parts = Vec::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(os) => {
                let seg = os.to_str().ok_or_else(|| {
                    AgentError::ForbiddenWriteBoundary(
                        "read_file path is not valid UTF-8".to_string(),
                    )
                })?;
                if seg.is_empty() || seg == "." || seg == ".." {
                    return Err(AgentError::ForbiddenWriteBoundary(format!(
                        "invalid path segment in `{relative_path}`"
                    )));
                }
                clean_parts.push(seg.to_string());
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(AgentError::ForbiddenWriteBoundary(format!(
                    "path traversal is forbidden in `{relative_path}`"
                )));
            }
        }
    }

    if clean_parts.is_empty() {
        return Err(AgentError::ForbiddenWriteBoundary(
            "read_file path must not be empty".to_string(),
        ));
    }
    if matches!(
        clean_parts[0].to_ascii_lowercase().as_str(),
        ".git" | ".forgeway"
    ) {
        return Err(AgentError::ForbiddenWriteBoundary(format!(
            "reading internal directory `{}` is forbidden",
            clean_parts[0]
        )));
    }

    let mut cursor = fork_dir.to_path_buf();
    for part in &clean_parts {
        cursor.push(part);
        let meta = fs::symlink_metadata(&cursor)?;
        if meta.file_type().is_symlink() {
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "symlink read traversal via `{}` is forbidden",
                cursor.display()
            )));
        }
    }

    let meta = fs::symlink_metadata(&cursor)?;
    if !meta.file_type().is_file() {
        return Err(AgentError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("`{relative_path}` is not a regular file"),
        )));
    }
    if meta.len() > MAX_READ_FILE_BYTES as u64 {
        return Err(AgentError::ResponseTooLarge {
            limit_bytes: MAX_READ_FILE_BYTES,
        });
    }

    let raw = fs::read_to_string(&cursor)?;
    let normalized_rel = clean_parts.join("/");
    let (masked, fields, secrets) = masker.mask_str(&raw);
    let total_redacted = fields + secrets;

    // Wrap ALL repository file reads in random per-call `<untrusted_data>` nonce fences
    // and neutralize any embedded fence tags or prompt-injection directives.
    let q = quarantine_untrusted_data(&format!("fork_file:{normalized_rel}"), &masked);
    Ok((
        normalized_rel,
        q.tagged_block,
        total_redacted + q.pii_redacted_count,
    ))
}

fn validate_base_commit(raw_commit: &str) -> Result<&str, AgentError> {
    let commit = raw_commit.trim();
    if commit.len() < 7 || commit.len() > 64 || !commit.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(AgentError::InvalidBasePolicy(format!(
            "base_policy.base_commit `{commit}` must be an immutable 7..=64 hex commit SHA"
        )));
    }
    Ok(commit)
}

async fn open_pr_for_approval_mode(
    mode: ApprovalMode,
    forge: Option<&dyn ForgeAdapter>,
    repo: &str,
    proposed_branch: &str,
    default_branch: &str,
    pr_title: &str,
    pr_body: &str,
) -> Result<AutonomousDisposition, AgentError> {
    match mode {
        ApprovalMode::Propose | ApprovalMode::Shadow => Ok(AutonomousDisposition::ProposedOnly),
        ApprovalMode::Ask | ApprovalMode::Auto => match forge {
            Some(adapter) => {
                let opened = adapter
                    .open_pull_request(repo, proposed_branch, default_branch, pr_title, pr_body)
                    .await?;
                Ok(AutonomousDisposition::PullRequestOpened {
                    pr_number: opened.number,
                    pr_url: opened.url,
                })
            }
            None => Ok(AutonomousDisposition::ProposedOnly),
        },
    }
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
         `forgeway.toml`, `.github/workflows/*`, `.claude/*`, or `.cursor/*`."
    )
}

fn compose_multiturn_system_prompt(base_instructions: &str) -> String {
    format!(
        "{base_instructions}\n\n\
         MULTI-TURN SANDBOXED REMEDIATION PROTOCOL:\n\
         1. Inspect relevant files using `list_files` and `read_file`.\n\
         2. Apply minimal targeted fixes using `write_file` (never modify `forgeway.toml`, \
            `.github/workflows/*`, `.claude/*`, or `.cursor/*`).\n\
         3. Verify every edit using `run_sandbox_test` inside the network-denied OS sandbox \
            and self-correct if any test fails (`exit_code != 0`).\n\
         4. Once verification passes, invoke `finish_remediation` with `branch_slug`, `pr_title`, and `summary`."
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
        ".fw_agent_edit_tmp_{}_{}_{}",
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
    out.push_str("## Forgeway Autonomous Remediation Proof\n\n");
    out.push_str(&format!("{}\n\n", plan.summary.trim()));
    out.push_str(&format!(
        "- **Isolated Fork**: `{}` (`{:?}`)\n",
        fork.fork_id, fork.backend_used
    ));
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

#[allow(clippy::too_many_arguments)]
fn render_multiturn_pr_body(
    summary: &str,
    edited_files: &[String],
    fork: &ForkHandle,
    mode: ApprovalMode,
    turns_used: usize,
    verification: Option<&SandboxExecutionResult>,
    committed_sha: Option<&str>,
    trace_id: &str,
) -> String {
    let mut out = String::new();
    out.push_str("## Forgeway Multi-Turn Autonomous Remediation Proof\n\n");
    out.push_str(&format!("{}\n\n", summary.trim()));
    out.push_str(&format!(
        "- **Isolated Fork**: `{}` (`{:?}`)\n",
        fork.fork_id, fork.backend_used
    ));
    out.push_str(&format!("- **Turns Used**: `{turns_used}`\n"));
    out.push_str(&format!("- **Approval Mode**: `{mode:?}`\n"));
    if let Some(sha) = committed_sha {
        out.push_str(&format!("- **Verified Commit SHA**: `{sha}`\n"));
    }
    out.push_str(&format!("- **OTel GenAI Trace**: `{trace_id}`\n"));
    if let Some(v) = verification {
        out.push_str(&format!(
            "- **Sandbox Verification**: PASS (`{:?}`, `network_denied={}`, `{} ms`)\n",
            v.backend, v.network_denied, v.duration_ms
        ));
    }
    out.push_str("\n### Modified Files\n");
    for file in edited_files {
        out.push_str(&format!("- `{file}`\n"));
    }
    out
}
