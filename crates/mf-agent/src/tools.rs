//! Typed permissioned PR-only agent tool guard (`product-plan.md §1 Rule 2, §3.3`).

use std::fs;
use std::path::{Component, Path, PathBuf};

use mf_protocol::{AgentProposalReceipt, AgentSandboxBackend, OtelGenAiSpan};
use serde::{Deserialize, Serialize};

use crate::quarantine::is_instruction_or_policy_path;
use crate::AgentError;

/// Allowed prefixes for agent-proposed Git branches.
const ALLOWED_AGENT_BRANCH_PREFIXES: &[&str] = &["makefast/", "fix/", "feat/"];

/// Hard-blocked cloud, cluster, infrastructure, database, escalation, and network binaries.
const FORBIDDEN_INFRA_BINARIES: &[&str] = &[
    "kubectl",
    "aws",
    "gcloud",
    "gsutil",
    "az",
    "helm",
    "pulumi",
    "argocd",
    "flux",
    "eksctl",
    "vault",
    "flyctl",
    "doctl",
    "ssh",
    "scp",
    "curl",
    "wget",
    "psql",
    "mysql",
    "redis-cli",
    "rsync",
    "sftp",
    "ftp",
    "nc",
    "ncat",
    "netcat",
    "socat",
    "telnet",
    "gh",
    "glab",
    "sandbox-exec",
    "bwrap",
    "launchctl",
    "chroot",
    "nsenter",
    "unshare",
    "pkexec",
    "run0",
    "dzdo",
    "pfexec",
];

/// Hard-blocked shell, interpreter, and execution wrapper binaries that must never
/// be invoked as verification commands (including path-prefixed forms like `/bin/sh`
/// or `/usr/bin/env`).
const FORBIDDEN_SHELL_AND_WRAPPER_BINARIES: &[&str] = &[
    "sh", "bash", "zsh", "dash", "fish", "csh", "tcsh", "ksh", "ash", "python", "python2",
    "python3", "perl", "ruby", "node", "deno", "env", "awk", "gawk", "mawk", "nawk", "xargs",
    "find", "git", "sudo", "su", "doas", "nohup", "timeout", "nice", "make", "gmake",
];

/// Strict allowlist of permitted test/build/lint verification executables for `run_in_fork`.
const ALLOWED_VERIFICATION_BINARIES: &[&str] = &[
    "cargo", "rustc", "rustfmt", "go", "pytest", "mypy", "ruff", "flake8", "pylint", "tox", "nox",
    "npm", "pnpm", "yarn", "bun", "jest", "vitest", "mocha", "tsc", "eslint", "prettier", "rspec",
    "rubocop", "mvn", "gradle", "dotnet", "ctest", "bazel", "buck2", "swift", "zig", "mix",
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

/// Stateful PR-only agent capability guard enforcing branch, path, symlink, and command
/// write boundaries rooted at a repository's `default_branch` (`product-plan.md §1, §3.3`).
#[derive(Debug, Clone)]
pub struct AgentToolGuard {
    default_branch: String,
}

impl AgentToolGuard {
    /// Creates a new [`AgentToolGuard`] protecting `default_branch` (as well as `main`/`master`).
    pub fn new(default_branch: impl Into<String>) -> Self {
        let raw = default_branch.into();
        let cleaned = strip_refs_heads(raw.trim());
        Self {
            default_branch: if cleaned.is_empty() {
                "main".to_string()
            } else {
                cleaned.to_string()
            },
        }
    }

    /// Configured protected default branch name.
    pub fn default_branch(&self) -> &str {
        &self.default_branch
    }

    /// Authorizes an agent tool invocation under this guard's protected `default_branch`.
    pub fn authorize_tool(
        &self,
        tool_name: &str,
        target_branch: Option<&str>,
    ) -> Result<AgentToolKind, AgentError> {
        authorize_tool_call(tool_name, target_branch, &self.default_branch)
    }

    /// Normalizes and validates an agent-proposed branch or slug into a safe non-default
    /// branch (`makefast/<slug>`, `fix/<slug>`, or `feat/<slug>`), rejecting protected
    /// branch names (`main`, `master`, `default_branch`), refspec colons (`:`), `..`
    /// traversal, and malformed Git refs.
    pub fn validate_proposed_branch(&self, branch_or_slug: &str) -> Result<String, AgentError> {
        let trimmed = branch_or_slug.trim();
        if trimmed.is_empty() {
            return Err(AgentError::ForbiddenWriteBoundary(
                "proposed branch slug must not be empty".to_string(),
            ));
        }

        let stripped = strip_refs_heads(trimmed);
        if stripped.eq_ignore_ascii_case(&self.default_branch)
            || matches!(
                stripped.to_ascii_lowercase().as_str(),
                "main" | "master" | "trunk" | "production" | "prod" | "head"
            )
        {
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "direct write or push to protected/default branch `{stripped}` is forbidden"
            )));
        }

        let candidate = if ALLOWED_AGENT_BRANCH_PREFIXES
            .iter()
            .any(|prefix| stripped.starts_with(prefix))
        {
            stripped.to_string()
        } else if stripped.contains('/') || trimmed.starts_with("refs/") {
            // Do not mask arbitrary non-allowlisted namespaces such as `refs/heads/main`,
            // `origin/main`, or `release/1.0` behind `makefast/`.
            stripped.to_string()
        } else {
            format!("makefast/{stripped}")
        };

        // Also reject `makefast/main`, `fix/main`, etc. if the leaf mimics a refspec or traversal.
        validate_agent_write_branch(&candidate, &self.default_branch)?;
        self.authorize_tool("commit_fork_branch", Some(&candidate))?;
        self.authorize_tool("propose_pull_request", Some(&candidate))?;
        Ok(candidate)
    }

    /// Validates that `relative_path` is a safe repository-relative file path inside
    /// `worktree_root`, blocking:
    /// - empty, absolute, NUL-containing, backslash-containing, or `..` traversal paths,
    /// - `.git/*` and `.makefast/*` internal directories,
    /// - `.claude/*`, `.cursor/*`, `.github/workflows/*`, `makefast.toml`, `AGENTS.md`,
    ///   `CLAUDE.md`, `GEMINI.md`, `.cursorrules`, and `copilot-instructions.md` tampering,
    /// - symlinked ancestor directories or symlinked/directory target entries inside `worktree_root`.
    pub fn validate_edit_path(
        &self,
        worktree_root: &Path,
        relative_path: &str,
    ) -> Result<PathBuf, AgentError> {
        let trimmed = relative_path.trim();
        if trimmed.is_empty() {
            return Err(AgentError::ForbiddenWriteBoundary(
                "proposed edit path must not be empty".to_string(),
            ));
        }
        if trimmed.contains('\0') || trimmed.contains('\\') {
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "proposed edit path `{relative_path}` contains forbidden path characters"
            )));
        }

        let rel = Path::new(trimmed);
        if rel.is_absolute() {
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "proposed edit path `{relative_path}` must be relative to the fork worktree"
            )));
        }

        let mut clean_parts: Vec<String> = Vec::new();
        for comp in rel.components() {
            match comp {
                Component::Normal(os) => {
                    let seg = os.to_str().ok_or_else(|| {
                        AgentError::ForbiddenWriteBoundary(format!(
                            "proposed edit path `{relative_path}` is not valid UTF-8"
                        ))
                    })?;
                    if seg.is_empty() || seg == "." || seg == ".." {
                        return Err(AgentError::ForbiddenWriteBoundary(format!(
                            "invalid path segment `{seg}` in `{relative_path}`"
                        )));
                    }
                    clean_parts.push(seg.to_string());
                }
                Component::CurDir => {
                    return Err(AgentError::ForbiddenWriteBoundary(format!(
                        "dot path segment `.` is disallowed in `{relative_path}`"
                    )));
                }
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(AgentError::ForbiddenWriteBoundary(format!(
                        "path traversal is forbidden in `{relative_path}`"
                    )));
                }
            }
        }

        if clean_parts.is_empty() {
            return Err(AgentError::ForbiddenWriteBoundary(
                "proposed edit path resolved to empty path".to_string(),
            ));
        }

        let first_lower = clean_parts[0].to_ascii_lowercase();
        if matches!(first_lower.as_str(), ".git" | ".makefast") {
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "agent edits targeting `{}` are forbidden",
                clean_parts[0]
            )));
        }

        let normalized_rel = clean_parts.join("/");
        if is_instruction_or_policy_path(&normalized_rel) {
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "tampering with protected policy, workflow, or agent instruction path `{normalized_rel}` is forbidden"
            )));
        }

        // Walk each component from `worktree_root` and reject any symlink along the path.
        let mut cursor = worktree_root.to_path_buf();
        for (idx, part) in clean_parts.iter().enumerate() {
            cursor.push(part);
            let is_last = idx + 1 == clean_parts.len();
            match fs::symlink_metadata(&cursor) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() {
                        return Err(AgentError::ForbiddenWriteBoundary(format!(
                            "symlink traversal via `{}` is forbidden inside agent worktree",
                            cursor.display()
                        )));
                    }
                    if is_last && meta.file_type().is_dir() {
                        return Err(AgentError::ForbiddenWriteBoundary(format!(
                            "cannot overwrite directory `{normalized_rel}` with file edit"
                        )));
                    }
                    if !is_last && !meta.file_type().is_dir() {
                        return Err(AgentError::ForbiddenWriteBoundary(format!(
                            "non-directory ancestor `{}` blocks edit to `{normalized_rel}`",
                            cursor.display()
                        )));
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(AgentError::Io(e));
                }
            }
        }

        Ok(cursor)
    }

    /// Verifies that an in-fork verification command is authorized under `run_in_fork`
    /// using a strict executable allowlist while explicitly blocking shell/interpreter
    /// wrappers (`sh`, `bash`, `zsh`, `dash`, `fish`, `python`, `python3`, `perl`, `ruby`,
    /// `node`, `env`, `awk`, `xargs`, `find`, `git`, including path-prefixed forms) and
    /// cloud/cluster/network/direct-push CLIs.
    pub fn validate_verification_command(&self, cmd: &[String]) -> Result<(), AgentError> {
        self.authorize_tool("run_in_fork", None)?;
        if cmd.is_empty() || cmd[0].trim().is_empty() {
            return Err(AgentError::InvalidSandboxCommand(
                "verification command must contain at least one executable".to_string(),
            ));
        }
        if cmd
            .iter()
            .any(|arg| arg.contains('\0') || arg.contains('\r') || arg.contains('\n'))
        {
            return Err(AgentError::InvalidSandboxCommand(
                "verification command arguments must not contain NUL or newline characters"
                    .to_string(),
            ));
        }

        let raw_exe = cmd[0].trim();
        if raw_exe != cmd[0] || raw_exe.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "verification executable `{}` contains disallowed whitespace or control characters",
                cmd[0]
            )));
        }

        // Reject any path traversal or relative-path executable (e.g. `./evil`, `../bin/cargo`)
        // so an agent cannot plant a binary inside the worktree and invoke it.
        let has_sep = raw_exe.contains('/') || raw_exe.contains('\\');
        if raw_exe.contains("..") || (has_sep && !raw_exe.starts_with('/')) {
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "relative or traversal executable path `{raw_exe}` is forbidden in verification commands"
            )));
        }

        let exe_basename = raw_exe
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        if exe_basename.is_empty() {
            return Err(AgentError::InvalidSandboxCommand(
                "verification command executable basename must not be empty".to_string(),
            ));
        }

        // Explicitly block shell, interpreter, and command wrapper binaries (including path-prefixed forms).
        if FORBIDDEN_SHELL_AND_WRAPPER_BINARIES.contains(&exe_basename.as_str()) {
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "shell or interpreter wrapper `{raw_exe}` is hard-blocked in verification commands"
            )));
        }

        let joined_lower = cmd.join(" ").to_ascii_lowercase();
        let canonical_snake = joined_lower.replace(['-', ' '], "_");
        let tokens: Vec<&str> = joined_lower
            .split(|c: char| c.is_ascii_whitespace() || c == '_')
            .filter(|s| !s.is_empty())
            .collect();
        if let Some(reason) =
            detect_forbidden_cloud_or_git_write(&joined_lower, &canonical_snake, &tokens)
        {
            return Err(AgentError::ForbiddenWriteBoundary(reason));
        }

        // Strict allowlist check: only explicitly permitted test/build/lint runners may execute.
        if !ALLOWED_VERIFICATION_BINARIES.contains(&exe_basename.as_str()) {
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "executable `{raw_exe}` is not in the strict verification command allowlist"
            )));
        }

        // Enforce safe subcommands for multi-purpose build tools.
        validate_allowlisted_subcommand(&exe_basename, &cmd[1..])?;

        Ok(())
    }
}

fn validate_allowlisted_subcommand(exe_basename: &str, args: &[String]) -> Result<(), AgentError> {
    let first_sub = args
        .iter()
        .find(|a| !a.starts_with('-') && !a.starts_with('+'))
        .map(|s| s.to_ascii_lowercase());

    match exe_basename {
        "cargo" => {
            if let Some(sub) = first_sub.as_deref() {
                if !matches!(
                    sub,
                    "test"
                        | "check"
                        | "clippy"
                        | "fmt"
                        | "bench"
                        | "doc"
                        | "build"
                        | "metadata"
                        | "nextest"
                        | "verify-project"
                ) {
                    return Err(AgentError::ForbiddenWriteBoundary(format!(
                        "cargo subcommand `{sub}` is not permitted in verification commands"
                    )));
                }
            }
        }
        "go" => {
            if let Some(sub) = first_sub.as_deref() {
                if !matches!(sub, "test" | "vet" | "build" | "list" | "version") {
                    return Err(AgentError::ForbiddenWriteBoundary(format!(
                        "go subcommand `{sub}` is not permitted in verification commands"
                    )));
                }
            }
        }
        "npm" | "pnpm" | "yarn" | "bun" => {
            if let Some(sub) = first_sub.as_deref() {
                if !matches!(sub, "test" | "t" | "check" | "lint" | "typecheck") {
                    return Err(AgentError::ForbiddenWriteBoundary(format!(
                        "{exe_basename} subcommand `{sub}` is not permitted in verification commands"
                    )));
                }
            }
        }
        "dotnet" => {
            if let Some(sub) = first_sub.as_deref() {
                if !matches!(sub, "test" | "build" | "format") {
                    return Err(AgentError::ForbiddenWriteBoundary(format!(
                        "dotnet subcommand `{sub}` is not permitted in verification commands"
                    )));
                }
            }
        }
        _ => {}
    }

    Ok(())
}
