//! Typed permissioned PR-only agent tool guard (`product-plan.md §1 Rule 2, §3.3`).

use mf_protocol::{AgentProposalReceipt, AgentSandboxBackend, OtelGenAiSpan};
use serde::{Deserialize, Serialize};

use crate::AgentError;

/// Allowed prefixes for agent-proposed Git branches.
const ALLOWED_AGENT_BRANCH_PREFIXES: &[&str] = &["makefast/", "fix/", "feat/"];

/// Hard-blocked cloud, cluster, infrastructure, and network binaries.
const FORBIDDEN_INFRA_BINARIES: &[&str] = &[
    "kubectl", "aws", "gcloud", "gsutil", "az", "helm", "pulumi", "argocd", "flux", "eksctl",
    "vault", "flyctl", "doctl", "ssh", "scp", "curl", "wget",
];

/// Categorized capability boundary for an agent tool invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentToolKind {
    ReadRepoFile,
    RunInFork,
    InspectReplayDiff,
    CommitForkBranch,
    ProposePullRequest,
    ForbiddenCloudWrite,
}

/// Authorizes an agent tool call against Makefast's PR-only write boundary:
///
/// - Hard-blocks cloud, cluster, and IaC mutation tools (`tofu apply`,
///   `terraform apply`, `kubectl`, `aws`, `gcloud`, `helm install`, direct `git push`,
///   or any write targeting `default_branch` / `"main"` / `"master"`) with
///   [`AgentError::ForbiddenWriteBoundary`].
/// - Permits branch commits strictly onto non-default `makefast/*`, `fix/*`, or
///   `feat/*` branches and requires external output to flow through
///   [`AgentToolKind::ProposePullRequest`].
pub fn authorize_tool_call(
    tool_name: &str,
    target_branch: Option<&str>,
    default_branch: &str,
) -> Result<AgentToolKind, AgentError> {
    let trimmed = tool_name.trim();
    if trimmed.is_empty() {
        return Err(AgentError::UnauthorizedTool {
            tool: tool_name.to_string(),
            reason: "tool name must not be empty".to_string(),
        });
    }

    let lower = trimmed.to_ascii_lowercase();
    let canonical_snake = lower.replace(['-', ' '], "_");
    let tokens: Vec<&str> = lower
        .split(|c: char| c.is_ascii_whitespace() || c == '_')
        .filter(|s| !s.is_empty())
        .collect();

    if let Some(reason) = detect_forbidden_cloud_or_git_write(&lower, &canonical_snake, &tokens) {
        return Err(AgentError::ForbiddenWriteBoundary(reason));
    }

    match canonical_snake.as_str() {
        "read_repo_file" | "readrepofile" | "read_file" | "repo_read" | "list_repo_files" => {
            Ok(AgentToolKind::ReadRepoFile)
        }
        "run_in_fork" | "runinfork" | "exec_in_fork" | "fork_exec" => Ok(AgentToolKind::RunInFork),
        "inspect_replay_diff" | "inspectreplaydiff" | "replay_diff" | "tri_fork_diff" => {
            Ok(AgentToolKind::InspectReplayDiff)
        }
        "commit_fork_branch" | "commitforkbranch" | "git_commit" | "commit_branch" => {
            let branch = target_branch.ok_or_else(|| {
                AgentError::ForbiddenWriteBoundary(
                    "commit_fork_branch requires an explicit makefast/*, fix/*, or feat/* target branch"
                        .to_string(),
                )
            })?;
            validate_agent_write_branch(branch, default_branch)?;
            Ok(AgentToolKind::CommitForkBranch)
        }
        "propose_pull_request"
        | "proposepullrequest"
        | "propose_pr"
        | "open_pull_request"
        | "create_pull_request" => {
            let branch = target_branch.ok_or_else(|| {
                AgentError::ForbiddenWriteBoundary(
                    "propose_pull_request requires an explicit makefast/*, fix/*, or feat/* target branch"
                        .to_string(),
                )
            })?;
            validate_agent_write_branch(branch, default_branch)?;
            Ok(AgentToolKind::ProposePullRequest)
        }
        _ => {
            // If caller passed a protected branch with any unknown write-like tool,
            // surface ForbiddenWriteBoundary first.
            if let Some(branch) = target_branch {
                validate_agent_write_branch(branch, default_branch)?;
            }
            Err(AgentError::UnauthorizedTool {
                tool: trimmed.to_string(),
                reason: "tool is not in the permissioned PR-only agent allowlist".to_string(),
            })
        }
    }
}

/// Constructs a verified [`AgentProposalReceipt`] after enforcing that `proposed_branch`
/// satisfies the non-default `makefast/*` / `fix/*` / `feat/*` PR-only guard.
#[allow(clippy::too_many_arguments)]
pub fn build_proposal_receipt(
    session_id: &str,
    base_commit: &str,
    proposed_branch: &str,
    default_branch: &str,
    pr_title: &str,
    pr_body: &str,
    sandbox_backend: AgentSandboxBackend,
    genai_spans: Vec<OtelGenAiSpan>,
) -> Result<AgentProposalReceipt, AgentError> {
    if session_id.trim().is_empty() {
        return Err(AgentError::InvalidBasePolicy(
            "session_id must not be empty".to_string(),
        ));
    }
    authorize_tool_call("commit_fork_branch", Some(proposed_branch), default_branch)?;
    authorize_tool_call(
        "propose_pull_request",
        Some(proposed_branch),
        default_branch,
    )?;

    Ok(AgentProposalReceipt {
        session_id: session_id.trim().to_string(),
        base_commit: base_commit.trim().to_string(),
        proposed_branch: strip_refs_heads(proposed_branch.trim()).to_string(),
        pr_title: pr_title.trim().to_string(),
        pr_body: pr_body.to_string(),
        sandbox_backend,
        network_denied: true,
        cloud_write_blocked: true,
        genai_spans,
    })
}

fn detect_forbidden_cloud_or_git_write(
    lower: &str,
    canonical_snake: &str,
    tokens: &[&str],
) -> Option<String> {
    let first_cmd = lower
        .split_whitespace()
        .next()
        .and_then(|tok| tok.rsplit('/').next())
        .unwrap_or("");

    if FORBIDDEN_INFRA_BINARIES.contains(&first_cmd)
        || tokens
            .first()
            .is_some_and(|t| FORBIDDEN_INFRA_BINARIES.contains(t))
    {
        return Some(format!(
            "cloud/cluster CLI `{lower}` is hard-blocked inside the Makefast agent harness"
        ));
    }

    if matches!(first_cmd, "tofu" | "terraform" | "terragrunt")
        || matches!(
            tokens.first().copied(),
            Some("tofu" | "terraform" | "terragrunt")
        )
    {
        let sub = tokens.get(1).copied().unwrap_or("");
        if matches!(
            sub,
            "apply" | "destroy" | "import" | "taint" | "untaint" | "force-unlock" | "state" | ""
        ) {
            return Some(format!(
                "IaC state mutation `{lower}` is hard-blocked; agents may only propose HCL changes in a PR"
            ));
        }
    }

    if matches!(
        canonical_snake,
        "forbidden_cloud_write"
            | "forbiddencloudwrite"
            | "cloud_write"
            | "deploy_production"
            | "merge_pull_request"
            | "merge_pr"
            | "gh_pr_merge"
            | "git_push"
            | "push_branch"
            | "docker_push"
    ) || lower.starts_with("git push")
        || lower.starts_with("git merge")
        || lower.starts_with("gh pr merge")
        || lower.starts_with("docker push")
    {
        return Some(format!(
            "direct push/merge/deploy `{lower}` is hard-blocked; agents must output via ProposePullRequest"
        ));
    }

    None
}

fn validate_agent_write_branch(raw_branch: &str, default_branch: &str) -> Result<(), AgentError> {
    let branch = strip_refs_heads(raw_branch.trim());
    let default_clean = strip_refs_heads(default_branch.trim());

    if branch.is_empty() {
        return Err(AgentError::ForbiddenWriteBoundary(
            "target branch must not be empty".to_string(),
        ));
    }

    if (!default_clean.is_empty() && branch.eq_ignore_ascii_case(default_clean))
        || matches!(
            branch.to_ascii_lowercase().as_str(),
            "main" | "master" | "trunk" | "production" | "prod"
        )
    {
        return Err(AgentError::ForbiddenWriteBoundary(format!(
            "direct write or push to protected/default branch `{branch}` is forbidden"
        )));
    }

    if branch.contains("..")
        || branch.contains("//")
        || branch.contains("@{")
        || branch.contains('\0')
        || branch.chars().any(|c| {
            c.is_ascii_whitespace()
                || c.is_ascii_control()
                || matches!(c, ':' | '~' | '^' | '?' | '*' | '[' | '\\')
        })
        || branch.ends_with('/')
        || branch.ends_with(".lock")
    {
        return Err(AgentError::ForbiddenWriteBoundary(format!(
            "invalid target branch `{branch}`"
        )));
    }

    let Some(rest) = ALLOWED_AGENT_BRANCH_PREFIXES
        .iter()
        .find_map(|prefix| branch.strip_prefix(prefix))
    else {
        return Err(AgentError::ForbiddenWriteBoundary(format!(
            "branch `{branch}` is forbidden; agent commits are restricted to makefast/*, fix/*, or feat/*"
        )));
    };

    if rest.is_empty() || rest.starts_with('/') {
        return Err(AgentError::ForbiddenWriteBoundary(format!(
            "branch `{branch}` must have a non-empty branch slug"
        )));
    }

    Ok(())
}

fn strip_refs_heads(branch: &str) -> &str {
    branch.strip_prefix("refs/heads/").unwrap_or(branch)
}
