//! Step-snapshotting GitHub Actions job executor with
//! host secret scrubbing, instant CoW mid-job resume, and SLSA v1.0 provenance signing.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use fw_fork::clone_directory_cow;
use fw_gate::ReceiptSigner;
use fw_protocol::{
    now_utc_rfc3339, sha256_hex, StorageBackendPreference, WorkflowJobRunReport, WorkflowStepResult,
};
use serde_json::json;
use tokio::process::Command;

use crate::expr::{
    evaluate_if_condition, expression_mentions_status_fn, interpolate_string, EvalContext,
};
use crate::runtime::{detect_running_lima_vm, IsolationRuntimeKind, IsolationRuntimeSpec};
use crate::slsa::{compute_directory_manifest_sha256, sign_slsa_provenance, SlsaProvenanceInput};
use crate::workflow::WorkflowSpec;
use crate::RunnerError;

const DIR_CACHE_MAGIC: &[u8] = b"FW_DIR_CACHE_V1\n";
const ARTIFACTS_DIR_NAME: &str = ".forgeway-artifacts";

/// Maximum permitted HTTP response size when fetching from the trusted local cache server (`64 MiB`).
pub const MAX_CACHE_RESPONSE_BYTES: usize = 64 * 1024 * 1024;

/// Optional recorded-run / replay execution context threaded into [`execute_workflow_job_with_context`].
pub(crate) struct JobExecutionOverrides<'a> {
    pub inputs: &'a BTreeMap<String, String>,
    pub safe_env: &'a BTreeMap<String, String>,
    pub runtime: Option<&'a IsolationRuntimeSpec>,
    pub cache_dir: Option<&'a Path>,
    pub cache_url: Option<&'a str>,
    pub cache_auth_token: Option<&'a str>,
    pub trusted_loopback_urls: &'a [String],
    pub step_with: Option<&'a BTreeMap<usize, BTreeMap<String, String>>>,
}

/// Executes `job_id` from `spec` inside `workspace_dir`, snapshotting each executed step
/// into `<snapshot_root>/step-<i>` via [`fw_fork::clone_directory_cow`], optionally resuming
/// from `resume_from_step`, and optionally signing a SLSA v1.0 provenance DSSE envelope.
pub async fn execute_workflow_job(
    spec: &WorkflowSpec,
    job_id: &str,
    workspace_dir: &Path,
    snapshot_root: &Path,
    commit_sha: &str,
    resume_from_step: Option<usize>,
    signer: Option<&ReceiptSigner>,
) -> Result<WorkflowJobRunReport, RunnerError> {
    let empty_inputs = BTreeMap::new();
    let empty_env = BTreeMap::new();
    let default_cache_dir = snapshot_root.join(".actions-cache");
    execute_workflow_job_with_context(
        spec,
        job_id,
        workspace_dir,
        snapshot_root,
        commit_sha,
        resume_from_step,
        signer,
        JobExecutionOverrides {
            inputs: &empty_inputs,
            safe_env: &empty_env,
            runtime: None,
            cache_dir: Some(&default_cache_dir),
            cache_url: None,
            cache_auth_token: None,
            trusted_loopback_urls: &[],
            step_with: None,
        },
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn execute_workflow_job_with_context(
    spec: &WorkflowSpec,
    job_id: &str,
    workspace_dir: &Path,
    snapshot_root: &Path,
    commit_sha: &str,
    resume_from_step: Option<usize>,
    signer: Option<&ReceiptSigner>,
    overrides: JobExecutionOverrides<'_>,
) -> Result<WorkflowJobRunReport, RunnerError> {
    let job = spec
        .jobs
        .get(job_id)
        .ok_or_else(|| RunnerError::UnknownJob(job_id.to_string()))?;

    let start_step = resume_from_step.unwrap_or(0);
    if start_step > 0 && start_step >= job.steps.len() {
        return Err(RunnerError::InvalidResumeStep {
            job_id: job_id.to_string(),
            step: start_step,
            total_steps: job.steps.len(),
        });
    }
    if start_step == 0 && resume_from_step == Some(0) && job.steps.is_empty() {
        // Resuming from step 0 on an empty job is a valid no-op.
    } else if resume_from_step.is_some() && start_step >= job.steps.len() {
        return Err(RunnerError::InvalidResumeStep {
            job_id: job_id.to_string(),
            step: start_step,
            total_steps: job.steps.len(),
        });
    }

    fs::create_dir_all(snapshot_root)?;

    if start_step > 0 {
        // Walk backwards from `start_step - 1` to find the most recent executed step snapshot,
        // so resuming after a conditionally skipped step (`if: failure()`, `if: false`, etc.)
        // restores the exact workspace state left by the last step that actually ran.
        let prev_snapshot = (0..start_step)
            .rev()
            .map(|idx| snapshot_root.join(format!("step-{idx}")))
            .find(|p| p.exists() && p.is_dir())
            .ok_or_else(|| {
                RunnerError::MissingSnapshot(
                    snapshot_root
                        .join(format!("step-{}", start_step - 1))
                        .display()
                        .to_string(),
                )
            })?;
        restore_workspace_preserving_control_dirs(&prev_snapshot, workspace_dir)?;
    } else {
        fs::create_dir_all(workspace_dir)?;
    }

    // Compute pre-execution input workspace digest and canonical workflow digest BEFORE running steps.
    let input_workspace_sha256 = compute_directory_manifest_sha256(workspace_dir)?;
    let workflow_sha256 = sha256_hex(&serde_json::to_vec(spec)?);

    let started_at_utc = now_utc_rfc3339();
    let run_id = format!(
        "run-{}",
        &sha256_hex(
            format!(
                "{}:{}:{}:{}:{:?}",
                spec.name, job_id, commit_sha, started_at_utc, resume_from_step
            )
            .as_bytes()
        )[..16]
    );

    let mut eval_ctx = EvalContext {
        github: json!({
            "workflow": spec.name,
            "job": job_id,
            "sha": commit_sha,
            "workspace": workspace_dir.display().to_string(),
            "run_id": run_id,
        }),
        env: overrides.safe_env.clone(),
        inputs: overrides.inputs.clone(),
        matrix: json!({}),
        needs: job
            .needs
            .iter()
            .map(|dep| (dep.clone(), "success".to_string()))
            .collect(),
        steps: BTreeMap::new(),
        job_status: "success".to_string(),
        workspace_root: Some(workspace_dir.to_path_buf()),
    };

    if let Some(cache_dir) = overrides.cache_dir {
        eval_ctx.env.insert(
            "FORGEWAY_CACHE_DIR".to_string(),
            cache_dir.display().to_string(),
        );
    }
    if let Some(rt) = overrides.runtime {
        eval_ctx.env.insert(
            "FORGEWAY_IMAGE_DIGEST".to_string(),
            rt.pinned_image_digest.as_str().to_string(),
        );
    }

    for (k, v) in &spec.env {
        let val = interpolate_string(v, &eval_ctx)?;
        eval_ctx.env.insert(k.clone(), val);
    }
    for (k, v) in &job.env {
        let val = interpolate_string(v, &eval_ctx)?;
        eval_ctx.env.insert(k.clone(), val);
    }

    // Populate step outcomes for prior steps restored from snapshot.
    for step in job.steps.iter().take(start_step) {
        if let Some(step_id) = &step.id {
            eval_ctx
                .steps
                .insert(step_id.clone(), "success".to_string());
        }
    }

    let job_allowed = match &job.if_cond {
        Some(cond) => evaluate_if_condition(cond, &eval_ctx)?,
        None => true,
    };

    let scrubbed_host_env = collect_scrubbed_host_env();
    let mut step_results = Vec::with_capacity(job.steps.len().saturating_sub(start_step));
    let mut job_failed = false;

    for (step_idx, step) in job.steps.iter().enumerate().skip(start_step) {
        let step_name = step
            .name
            .clone()
            .or_else(|| step.id.clone())
            .unwrap_or_else(|| format!("step-{step_idx}"));

        if !job_allowed {
            if let Some(id) = &step.id {
                eval_ctx.steps.insert(id.clone(), "skipped".to_string());
            }
            step_results.push(WorkflowStepResult {
                step_index: step_idx,
                id: step.id.clone(),
                name: step_name,
                outcome: "skipped".to_string(),
                exit_code: None,
                duration_ms: 0,
                snapshot_dir: None,
            });
            continue;
        }

        let mut step_ctx = eval_ctx.clone();
        for (k, v) in &step.env {
            let val = interpolate_string(v, &step_ctx)?;
            step_ctx.env.insert(k.clone(), val);
        }

        let should_run = match &step.if_cond {
            Some(cond) => {
                if step_ctx.job_status != "success" && !expression_mentions_status_fn(cond) {
                    false
                } else {
                    evaluate_if_condition(cond, &step_ctx)?
                }
            }
            None => step_ctx.job_status == "success",
        };

        if !should_run {
            if let Some(id) = &step.id {
                eval_ctx.steps.insert(id.clone(), "skipped".to_string());
            }
            step_results.push(WorkflowStepResult {
                step_index: step_idx,
                id: step.id.clone(),
                name: step_name,
                outcome: "skipped".to_string(),
                exit_code: None,
                duration_ms: 0,
                snapshot_dir: None,
            });
            continue;
        }

        let step_timer = Instant::now();
        let exit_code = if let Some(raw_run) = &step.run {
            let rendered_cmd = interpolate_string(raw_run, &step_ctx)?;
            run_scrubbed_shell_step(
                &rendered_cmd,
                workspace_dir,
                commit_sha,
                &spec.name,
                job_id,
                &scrubbed_host_env,
                &step_ctx.env,
                overrides.runtime,
                overrides.cache_dir,
                overrides.trusted_loopback_urls,
            )
            .await?
        } else if let Some(raw_uses) = &step.uses {
            let rendered_uses = interpolate_string(raw_uses, &step_ctx)?;
            let step_with = overrides.step_with.and_then(|m| m.get(&step_idx));
            match execute_uses_action(
                &rendered_uses,
                workspace_dir,
                &step_ctx,
                step_with,
                overrides.cache_dir,
                overrides.cache_url,
                overrides.cache_auth_token,
            )
            .await?
            {
                Some(code) => code,
                None => {
                    let duration_ms = step_timer.elapsed().as_millis() as u64;
                    eprintln!(
                        "unsupported `uses:` step `{rendered_uses}`: external GitHub Actions are not supported"
                    );
                    job_failed = true;
                    eval_ctx.job_status = "failure".to_string();
                    if let Some(id) = &step.id {
                        eval_ctx.steps.insert(id.clone(), "unsupported".to_string());
                    }
                    step_results.push(WorkflowStepResult {
                        step_index: step_idx,
                        id: step.id.clone(),
                        name: step_name,
                        outcome: "unsupported".to_string(),
                        exit_code: None,
                        duration_ms,
                        snapshot_dir: None,
                    });
                    continue;
                }
            }
        } else {
            0
        };
        let duration_ms = step_timer.elapsed().as_millis() as u64;

        let step_snapshot_path = snapshot_root.join(format!("step-{step_idx}"));
        if step_snapshot_path.exists() {
            fs::remove_dir_all(&step_snapshot_path)?;
        }
        if clone_directory_cow(
            workspace_dir,
            &step_snapshot_path,
            StorageBackendPreference::Auto,
        )
        .is_err()
        {
            clone_directory_cow(
                workspace_dir,
                &step_snapshot_path,
                StorageBackendPreference::Copy,
            )?;
        }

        let outcome = if exit_code == 0 {
            if let Some(id) = &step.id {
                eval_ctx.steps.insert(id.clone(), "success".to_string());
            }
            "success".to_string()
        } else if step.continue_on_error {
            if let Some(id) = &step.id {
                eval_ctx.steps.insert(id.clone(), "failure".to_string());
            }
            "failure".to_string()
        } else {
            job_failed = true;
            eval_ctx.job_status = "failure".to_string();
            if let Some(id) = &step.id {
                eval_ctx.steps.insert(id.clone(), "failure".to_string());
            }
            "failure".to_string()
        };

        step_results.push(WorkflowStepResult {
            step_index: step_idx,
            id: step.id.clone(),
            name: step_name,
            outcome,
            exit_code: Some(exit_code),
            duration_ms,
            snapshot_dir: Some(step_snapshot_path.display().to_string()),
        });
    }

    let passed = !job_failed;
    let finished_at_utc = now_utc_rfc3339();

    let slsa_provenance_dsse = match signer {
        Some(rcpt_signer) if passed => Some(sign_slsa_provenance(
            rcpt_signer,
            &SlsaProvenanceInput {
                run_id: &run_id,
                workflow_name: &spec.name,
                job_id,
                commit_sha,
                resumed_from_step: resume_from_step,
                passed,
                started_at_utc: &started_at_utc,
                finished_at_utc: &finished_at_utc,
                workspace_dir,
                steps: &step_results,
                input_workspace_sha256: Some(&input_workspace_sha256),
                workflow_sha256: Some(&workflow_sha256),
            },
        )?),
        _ => None,
    };

    Ok(WorkflowJobRunReport {
        run_id,
        workflow_name: spec.name.clone(),
        job_id: job_id.to_string(),
        commit_sha: commit_sha.to_string(),
        resumed_from_step: resume_from_step,
        passed,
        steps: step_results,
        slsa_provenance_dsse,
    })
}

const SAFE_WORKFLOW_HOST_ENV: &[&str] = &[
    "PATH",
    "HOME",
    "TMPDIR",
    "TZ",
    "LANG",
    "LC_ALL",
    "USER",
    "LOGNAME",
    "TERM",
    "CARGO_HOME",
    "RUSTUP_HOME",
    "SYSTEMROOT",
];

fn collect_scrubbed_host_env() -> BTreeMap<String, String> {
    let mut clean = BTreeMap::new();
    for key in SAFE_WORKFLOW_HOST_ENV {
        if let Ok(value) = std::env::var(key) {
            if !value.contains('\0') {
                clean.insert((*key).to_string(), value);
            }
        }
    }
    clean
}

fn validate_seatbelt_path_str<'a>(path: &'a Path, label: &str) -> Result<&'a str, RunnerError> {
    let s = path.to_str().ok_or_else(|| {
        RunnerError::InvalidRuntimeSpec(format!("{label} path must be valid UTF-8"))
    })?;
    if s.chars()
        .any(|c| matches!(c, '"' | '\\' | '\n' | '\r' | '\0'))
    {
        return Err(RunnerError::InvalidRuntimeSpec(format!(
            "{label} path contains characters disallowed in Seatbelt profile"
        )));
    }
    Ok(s)
}

/// Builds a hardened macOS Seatbelt SBPL profile for workflow step execution:
/// - Default-deny with explicit safe read allowlists and explicit deny rules for `$HOME/.ssh`,
///   `$HOME/.aws`, `$HOME/.kube`, `$HOME/.gnupg`, and `.forgeway/signing.seed`.
/// - Per-execution private temp directory instead of shared `/private/tmp`.
/// - Minimal `mach-lookup` service allowlist.
/// - Writes restricted strictly to workspace, private temp dir, optional cache dir, and null/zero devices.
/// - When `network_sealed` is `true`, only explicitly trusted runner loopback ports (never
///   workflow-controlled environment variables) are permitted.
pub fn build_macos_seatbelt_profile(
    canonical_workspace: &Path,
    canonical_private_tmp: &Path,
    canonical_cache_dir: Option<&Path>,
    home_dir: Option<&Path>,
    network_sealed: bool,
    trusted_loopback_urls: &[String],
) -> Result<String, RunnerError> {
    let ws_str = validate_seatbelt_path_str(canonical_workspace, "workspace")?;
    let tmp_str = validate_seatbelt_path_str(canonical_private_tmp, "private temp")?;

    let cache_clause = if let Some(cdir) = canonical_cache_dir {
        let cstr = validate_seatbelt_path_str(cdir, "cache_dir")?;
        format!("\n  (subpath \"{cstr}\")")
    } else {
        String::new()
    };

    let net_clause = if network_sealed {
        let allowed_ports = collect_runner_loopback_ports(trusted_loopback_urls);
        if allowed_ports.is_empty() {
            "(deny network*)".to_string()
        } else {
            let mut clauses = String::from("(deny network*)");
            for port in allowed_ports {
                clauses.push_str(&format!(
                    "\n(allow network-outbound (remote ip \"localhost:{port}\"))"
                ));
            }
            clauses
        }
    } else {
        "(allow network*)".to_string()
    };

    let mut sensitive_read_denies = String::new();
    let mut home_candidates: BTreeSet<String> = BTreeSet::new();
    if let Some(h) = home_dir {
        if let Ok(raw_h) = validate_seatbelt_path_str(h, "HOME") {
            let trimmed = raw_h.trim_end_matches('/');
            if !trimmed.is_empty() {
                home_candidates.insert(trimmed.to_string());
            }
        }
        if let Ok(canon_h) = fs::canonicalize(h) {
            if let Ok(ch) = validate_seatbelt_path_str(&canon_h, "canonical HOME") {
                let trimmed = ch.trim_end_matches('/');
                if !trimmed.is_empty() {
                    home_candidates.insert(trimmed.to_string());
                }
            }
        }
    }
    for home in home_candidates {
        for rel in [".ssh", ".aws", ".kube", ".gnupg"] {
            sensitive_read_denies.push_str(&format!("\n  (subpath \"{home}/{rel}\")"));
        }
        for rel in [".cargo/credentials", ".cargo/credentials.toml"] {
            sensitive_read_denies.push_str(&format!("\n  (literal \"{home}/{rel}\")"));
        }
    }

    Ok(format!(
        "(version 1)\n\
         (deny default)\n\
         {net_clause}\n\
         (allow process-exec* process-fork)\n\
         (allow signal (target self))\n\
         (allow sysctl-read)\n\
         (allow file-ioctl\n\
           (literal \"/dev/null\")\n\
           (literal \"/dev/zero\")\n\
           (literal \"/dev/tty\")\n\
           (literal \"/dev/dtracehelper\"))\n\
         (allow mach-lookup\n\
           (global-name \"com.apple.system.logger\")\n\
           (global-name \"com.apple.system.notification_center\")\n\
           (global-name \"com.apple.SystemConfiguration.configd\")\n\
           (global-name \"com.apple.SystemConfiguration.DNSConfiguration\")\n\
           (global-name \"com.apple.SecurityServer\")\n\
           (global-name \"com.apple.trustd.agent\")\n\
           (global-name \"com.apple.cfprefsd.daemon\")\n\
           (global-name \"com.apple.cfprefsd.agent\")\n\
           (global-name \"com.apple.bsd.dirhelper\"))\n\
         (allow file-read-metadata)\n\
         (allow file-read*\n\
           (literal \"/\")\n\
           (subpath \"/bin\")\n\
           (subpath \"/sbin\")\n\
           (subpath \"/usr\")\n\
           (subpath \"/System\")\n\
           (subpath \"/Library\")\n\
           (subpath \"/Applications/Xcode.app\")\n\
           (subpath \"/opt/homebrew\")\n\
           (subpath \"/private/etc\")\n\
           (literal \"/etc\")\n\
           (subpath \"/private/var/db/dyld\")\n\
           (subpath \"/private/var/select\")\n\
           (subpath \"/dev\")\n\
           (subpath \"{ws_str}\")\n\
           (subpath \"{tmp_str}\"){cache_clause})\n\
         (deny file-read*{sensitive_read_denies}\n\
           (regex #\"/\\.forgeway/signing\\.seed$\")\n\
           (regex #\"/\\.ssh(/|$)\")\n\
           (regex #\"/\\.aws(/|$)\")\n\
           (regex #\"/\\.kube(/|$)\")\n\
           (regex #\"/\\.gnupg(/|$)\")\n\
           (regex #\"/\\.docker(/|$)\")\n\
           (regex #\"/\\.netrc$\")\n\
           (regex #\"/\\.gitconfig$\")\n\
           (regex #\"/\\.cargo/credentials(\\.toml)?$\")\n\
           (regex #\"/Library/Keychains(/|$)\"))\n\
         (allow file-write*\n\
           (subpath \"{ws_str}\")\n\
           (subpath \"{tmp_str}\"){cache_clause}\n\
           (literal \"/dev/null\")\n\
           (literal \"/dev/zero\")\n\
           (literal \"/dev/dtracehelper\"))\n\
         (deny file-write*\n\
           (regex #\"/\\.forgeway/signing\\.seed$\"))"
    ))
}

/// Builds isolated Linux `bubblewrap` (`bwrap`) CLI arguments enforcing `--unshare-net`,
/// `--new-session`, `--die-with-parent`, read-only system mounts, isolated `/tmp`, and writable
/// workspace (plus optional cache dir) bind mounts.
pub fn build_linux_bwrap_args(
    canonical_workspace: &Path,
    canonical_cache_dir: Option<&Path>,
    network_sealed: bool,
    script: &str,
) -> Result<Vec<String>, RunnerError> {
    let ws_str = canonical_workspace.to_str().ok_or_else(|| {
        RunnerError::InvalidRuntimeSpec("workspace path must be valid UTF-8".to_string())
    })?;
    if ws_str.contains('\0') {
        return Err(RunnerError::InvalidRuntimeSpec(
            "workspace path must not contain NUL bytes".to_string(),
        ));
    }

    let mut args = vec![
        "--new-session".to_string(),
        "--die-with-parent".to_string(),
        "--unshare-user".to_string(),
        "--unshare-ipc".to_string(),
        "--unshare-pid".to_string(),
        "--unshare-uts".to_string(),
    ];
    if network_sealed {
        args.push("--unshare-net".to_string());
    }
    args.extend([
        "--proc".to_string(),
        "/proc".to_string(),
        "--dev".to_string(),
        "/dev".to_string(),
        "--tmpfs".to_string(),
        "/tmp".to_string(),
    ]);
    for ro_dir in ["/usr", "/bin", "/sbin", "/lib", "/lib64", "/etc"] {
        args.push("--ro-bind-try".to_string());
        args.push(ro_dir.to_string());
        args.push(ro_dir.to_string());
    }
    args.extend(["--bind".to_string(), ws_str.to_string(), ws_str.to_string()]);
    if let Some(cdir) = canonical_cache_dir {
        let cstr = cdir.to_str().ok_or_else(|| {
            RunnerError::InvalidRuntimeSpec("cache_dir path must be valid UTF-8".to_string())
        })?;
        if cstr.contains('\0') {
            return Err(RunnerError::InvalidRuntimeSpec(
                "cache_dir path must not contain NUL bytes".to_string(),
            ));
        }
        args.extend(["--bind".to_string(), cstr.to_string(), cstr.to_string()]);
    }
    args.extend([
        "--chdir".to_string(),
        ws_str.to_string(),
        "--".to_string(),
        "/bin/sh".to_string(),
        "-e".to_string(),
        "-c".to_string(),
        script.to_string(),
    ]);
    Ok(args)
}

fn find_binary_in_path(bin_name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    std::env::split_paths(&path_var)
        .map(|dir| dir.join(bin_name))
        .find(|cand| cand.is_file())
}

#[allow(clippy::too_many_arguments)]
async fn run_scrubbed_shell_step(
    script: &str,
    workspace_dir: &Path,
    commit_sha: &str,
    workflow_name: &str,
    job_id: &str,
    scrubbed_host_env: &BTreeMap<String, String>,
    step_env: &BTreeMap<String, String>,
    runtime: Option<&IsolationRuntimeSpec>,
    cache_dir: Option<&Path>,
    trusted_loopback_urls: &[String],
) -> Result<i32, RunnerError> {
    let canonical_ws = fs::canonicalize(workspace_dir)?;
    let canonical_cache = if let Some(cdir) = cache_dir {
        fs::create_dir_all(cdir)?;
        Some(fs::canonicalize(cdir)?)
    } else {
        None
    };

    // Keep the per-execution private temp directory alive until the step finishes.
    let mut _private_tempdir_guard: Option<tempfile::TempDir> = None;
    let mut override_tmpdir: Option<PathBuf> = None;
    let mut ensure_linux_sys_path = false;
    let mut apple_vz_lima_vm: Option<(String, bool)> = None;

    let mut cmd = match runtime {
        Some(rt) => match rt.kind {
            IsolationRuntimeKind::CloudHypervisor | IsolationRuntimeKind::CrunContainer => {
                return Err(RunnerError::InvalidRuntimeSpec(format!(
                    "isolation runtime `{:?}` is not implemented for local step execution; refusing unsandboxed host shell fallback",
                    rt.kind
                )));
            }
            IsolationRuntimeKind::AppleVzLima => {
                if !cfg!(target_os = "macos") {
                    return Err(RunnerError::InvalidRuntimeSpec(
                        "isolation runtime `AppleVzLima` is only supported on macOS; refusing unsandboxed fallback".to_string(),
                    ));
                }
                let limactl_bin = find_binary_in_path("limactl").ok_or_else(|| {
                    RunnerError::InvalidRuntimeSpec(
                        "isolation runtime `AppleVzLima` requires `limactl` in PATH; refusing unsandboxed fallback".to_string(),
                    )
                })?;
                let vm_name = detect_running_lima_vm().ok_or_else(|| {
                    RunnerError::InvalidRuntimeSpec(
                        "isolation runtime `AppleVzLima` requires a running Lima VM; refusing host Seatbelt or unsandboxed fallback".to_string(),
                    )
                })?;
                override_tmpdir = Some(PathBuf::from("/tmp"));
                ensure_linux_sys_path = true;
                apple_vz_lima_vm = Some((
                    vm_name,
                    rt.network_sealed && trusted_loopback_urls.is_empty(),
                ));
                Command::new(limactl_bin)
            }
            IsolationRuntimeKind::MacosSeatbelt => {
                if !cfg!(target_os = "macos") || !Path::new("/usr/bin/sandbox-exec").exists() {
                    return Err(RunnerError::InvalidRuntimeSpec(format!(
                        "isolation runtime `{:?}` requires macOS `/usr/bin/sandbox-exec`; refusing unsandboxed fallback",
                        rt.kind
                    )));
                }
                let priv_tmp = tempfile::Builder::new().prefix("fw-step-tmp-").tempdir()?;
                let canon_tmp = fs::canonicalize(priv_tmp.path())?;
                let home_path = scrubbed_host_env.get("HOME").map(PathBuf::from);
                let profile = build_macos_seatbelt_profile(
                    &canonical_ws,
                    &canon_tmp,
                    canonical_cache.as_deref(),
                    home_path.as_deref(),
                    rt.network_sealed,
                    trusted_loopback_urls,
                )?;
                override_tmpdir = Some(canon_tmp);
                _private_tempdir_guard = Some(priv_tmp);

                let mut sb = Command::new("/usr/bin/sandbox-exec");
                sb.arg("-p")
                    .arg(profile)
                    .arg("--")
                    .arg("/bin/sh")
                    .arg("-e")
                    .arg("-c")
                    .arg(script);
                sb
            }
            IsolationRuntimeKind::LinuxBubblewrap => {
                if !cfg!(target_os = "linux") {
                    return Err(RunnerError::InvalidRuntimeSpec(
                        "isolation runtime `LinuxBubblewrap` is only supported on Linux; refusing unsandboxed fallback".to_string(),
                    ));
                }
                let bwrap_bin = find_binary_in_path("bwrap").ok_or_else(|| {
                    RunnerError::InvalidRuntimeSpec(
                        "isolation runtime `LinuxBubblewrap` requires `bwrap` (bubblewrap) in PATH; refusing unsandboxed host shell fallback".to_string(),
                    )
                })?;
                let bwrap_args = build_linux_bwrap_args(
                    &canonical_ws,
                    canonical_cache.as_deref(),
                    rt.network_sealed && trusted_loopback_urls.is_empty(),
                    script,
                )?;
                override_tmpdir = Some(PathBuf::from("/tmp"));
                ensure_linux_sys_path = true;
                let mut bw = Command::new(bwrap_bin);
                bw.args(&bwrap_args);
                bw
            }
            IsolationRuntimeKind::HostCow if rt.network_sealed => {
                if cfg!(target_os = "linux") {
                    let bwrap_bin = find_binary_in_path("bwrap").ok_or_else(|| {
                        RunnerError::InvalidRuntimeSpec(
                            "network_sealed Linux execution requires `bwrap` (bubblewrap) in PATH; refusing unsandboxed host shell fallback".to_string(),
                        )
                    })?;
                    let bwrap_args = build_linux_bwrap_args(
                        &canonical_ws,
                        canonical_cache.as_deref(),
                        trusted_loopback_urls.is_empty(),
                        script,
                    )?;
                    override_tmpdir = Some(PathBuf::from("/tmp"));
                    ensure_linux_sys_path = true;
                    let mut bw = Command::new(bwrap_bin);
                    bw.args(&bwrap_args);
                    bw
                } else if cfg!(target_os = "macos") {
                    if !Path::new("/usr/bin/sandbox-exec").exists() {
                        return Err(RunnerError::InvalidRuntimeSpec(
                            "network_sealed macOS execution requires `/usr/bin/sandbox-exec`; refusing unsandboxed fallback".to_string(),
                        ));
                    }
                    let priv_tmp = tempfile::Builder::new().prefix("fw-step-tmp-").tempdir()?;
                    let canon_tmp = fs::canonicalize(priv_tmp.path())?;
                    let home_path = scrubbed_host_env.get("HOME").map(PathBuf::from);
                    let profile = build_macos_seatbelt_profile(
                        &canonical_ws,
                        &canon_tmp,
                        canonical_cache.as_deref(),
                        home_path.as_deref(),
                        true,
                        trusted_loopback_urls,
                    )?;
                    override_tmpdir = Some(canon_tmp);
                    _private_tempdir_guard = Some(priv_tmp);

                    let mut sb = Command::new("/usr/bin/sandbox-exec");
                    sb.arg("-p")
                        .arg(profile)
                        .arg("--")
                        .arg("/bin/sh")
                        .arg("-e")
                        .arg("-c")
                        .arg(script);
                    sb
                } else {
                    return Err(RunnerError::InvalidRuntimeSpec(
                        "network_sealed execution is unsupported on this operating system; refusing unsandboxed fallback".to_string(),
                    ));
                }
            }
            IsolationRuntimeKind::HostCow => {
                ensure_linux_sys_path = true;
                let mut sh = Command::new("/bin/sh");
                sh.arg("-e").arg("-c").arg(script);
                sh
            }
        },
        None => {
            ensure_linux_sys_path = true;
            let mut sh = Command::new("/bin/sh");
            sh.arg("-e").arg("-c").arg(script);
            sh
        }
    };

    let mut merged_env: BTreeMap<String, String> = BTreeMap::new();
    for (k, v) in scrubbed_host_env {
        if override_tmpdir.is_some() && k == "TMPDIR" {
            continue;
        }
        merged_env.insert(k.clone(), v.clone());
    }
    if let Some(ref tmp_path) = override_tmpdir {
        merged_env.insert(
            "TMPDIR".to_string(),
            tmp_path.to_string_lossy().into_owned(),
        );
    }
    merged_env.insert("CI".to_string(), "true".to_string());
    merged_env.insert("GITHUB_ACTIONS".to_string(), "true".to_string());
    merged_env.insert("GITHUB_SHA".to_string(), commit_sha.to_string());
    merged_env.insert("GITHUB_WORKFLOW".to_string(), workflow_name.to_string());
    merged_env.insert("GITHUB_JOB".to_string(), job_id.to_string());
    merged_env.insert(
        "GITHUB_WORKSPACE".to_string(),
        canonical_ws.to_string_lossy().into_owned(),
    );

    for (k, v) in step_env {
        if k.is_empty()
            || k.starts_with('-')
            || k.contains('=')
            || k.contains('\0')
            || v.contains('\0')
        {
            return Err(RunnerError::WorkflowParse(format!(
                "invalid environment variable entry for key `{k}`"
            )));
        }
        if override_tmpdir.is_some() && k == "TMPDIR" {
            continue;
        }
        merged_env.insert(k.clone(), v.clone());
    }

    if ensure_linux_sys_path {
        let mut entries: Vec<String> = merged_env
            .get("PATH")
            .map(|v| {
                v.split(':')
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_default();
        for sys_dir in ["/usr/local/bin", "/usr/bin", "/bin"] {
            if !entries.iter().any(|p| p == sys_dir) {
                entries.push(sys_dir.to_string());
            }
        }
        merged_env.insert("PATH".to_string(), entries.join(":"));
    }

    if let Some((vm_name, seal_guest_net)) = apple_vz_lima_vm {
        if !crate::runtime::validate_lima_vm_name(&vm_name) {
            return Err(RunnerError::InvalidRuntimeSpec(format!(
                "invalid Lima VM name `{vm_name}`"
            )));
        }
        // `limactl` runs on the macOS host (so it needs host HOME/PATH to locate the VM socket),
        // while the guest step runs inside `bwrap` with an explicit system-dir allowlist
        // (matching `build_linux_bwrap_args` so Lima's mounted macOS `/Users` home is NEVER
        // exposed inside the sandbox) plus PID/IPC/UTS namespace isolation and optional `--unshare-net`.
        cmd.arg("shell")
            .arg("--workdir")
            .arg(&canonical_ws)
            .arg(&vm_name)
            .arg("--");
        cmd.arg("bwrap")
            .arg("--new-session")
            .arg("--die-with-parent")
            .arg("--unshare-user")
            .arg("--unshare-ipc")
            .arg("--unshare-pid")
            .arg("--unshare-uts");
        if seal_guest_net {
            cmd.arg("--unshare-net");
        }
        for sys_dir in ["/usr", "/bin", "/sbin", "/lib", "/lib64", "/etc", "/opt"] {
            cmd.arg("--ro-bind-try").arg(sys_dir).arg(sys_dir);
        }
        cmd.arg("--bind").arg(&canonical_ws).arg(&canonical_ws);
        if let Some(ref cdir) = canonical_cache {
            cmd.arg("--bind").arg(cdir).arg(cdir);
        }
        cmd.arg("--tmpfs")
            .arg("/tmp")
            .arg("--dev")
            .arg("/dev")
            .arg("--proc")
            .arg("/proc")
            .arg("--chdir")
            .arg(&canonical_ws)
            .arg("--");
        cmd.arg("env").arg("-i");
        for (k, v) in &merged_env {
            if !k.starts_with('-') {
                cmd.arg(format!("{k}={v}"));
            }
        }
        cmd.arg("/bin/sh").arg("-e").arg("-c").arg(script);
        cmd.current_dir(&canonical_ws)
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true);
    } else {
        cmd.current_dir(&canonical_ws)
            .stdin(std::process::Stdio::null())
            .env_clear()
            .kill_on_drop(true);
        cmd.envs(&merged_env);
    }

    let status = cmd.status().await?;
    Ok(status.code().unwrap_or(1))
}

fn restore_workspace_preserving_control_dirs(
    prev_snapshot: &Path,
    workspace_dir: &Path,
) -> Result<(), RunnerError> {
    const PRESERVED: &[&str] = &[".forgeway", ".git"];

    fs::create_dir_all(workspace_dir)?;
    let ws_canon = fs::canonicalize(workspace_dir)?;
    let parent = ws_canon.parent().ok_or_else(|| {
        RunnerError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "workspace_dir cannot be filesystem root `/`",
        ))
    })?;

    let temp_clone = parent.join(format!(".fw-step-restore-{}", std::process::id()));
    if temp_clone.exists() {
        let _ = fs::remove_dir_all(&temp_clone);
    }
    if clone_directory_cow(prev_snapshot, &temp_clone, StorageBackendPreference::Auto).is_err() {
        clone_directory_cow(prev_snapshot, &temp_clone, StorageBackendPreference::Copy)?;
    }

    let replace_res = (|| -> Result<(), RunnerError> {
        for entry in fs::read_dir(&ws_canon)? {
            let entry = entry?;
            let name = entry.file_name();
            if PRESERVED.iter().any(|p| name == *p) {
                continue;
            }
            let p = entry.path();
            let meta = fs::symlink_metadata(&p)?;
            if meta.is_dir() && !meta.file_type().is_symlink() {
                fs::remove_dir_all(&p)?;
            } else {
                fs::remove_file(&p)?;
            }
        }

        for entry in fs::read_dir(&temp_clone)? {
            let entry = entry?;
            let name = entry.file_name();
            if PRESERVED.iter().any(|p| name == *p) {
                continue;
            }
            fs::rename(entry.path(), ws_canon.join(name))?;
        }
        Ok(())
    })();

    let _ = fs::remove_dir_all(&temp_clone);
    replace_res
}

/// Extracts TCP ports from explicitly trusted infrastructure loopback `http://` URLs
/// (never from workflow-controlled environment maps).
pub fn collect_runner_loopback_ports(trusted_loopback_urls: &[String]) -> BTreeSet<u16> {
    let mut ports = BTreeSet::new();
    for raw in trusted_loopback_urls {
        let Ok(uri) = raw.trim().parse::<http::Uri>() else {
            continue;
        };
        if uri.scheme_str() != Some("http") {
            continue;
        }
        if uri.authority().is_some_and(|a| a.as_str().contains('@')) {
            continue;
        }
        let Some(host) = uri.host() else {
            continue;
        };
        let norm_host = host.trim_matches(['[', ']']);
        let is_loopback = norm_host == "127.0.0.1"
            || norm_host == "::1"
            || norm_host.eq_ignore_ascii_case("localhost");
        if is_loopback {
            if let Some(port) = uri.port_u16() {
                ports.insert(port);
            }
        }
    }
    ports
}

async fn execute_uses_action(
    rendered_uses: &str,
    workspace_dir: &Path,
    step_ctx: &EvalContext,
    raw_with: Option<&BTreeMap<String, String>>,
    trusted_cache_dir: Option<&Path>,
    trusted_cache_url: Option<&str>,
    trusted_cache_token: Option<&str>,
) -> Result<Option<i32>, RunnerError> {
    let trimmed = rendered_uses.trim();
    let mut with_inputs = BTreeMap::new();
    if let Some(map) = raw_with {
        for (k, v) in map {
            let val = interpolate_string(v, step_ctx)?;
            with_inputs.insert(k.to_ascii_lowercase(), val);
        }
    }

    let action_name = trimmed
        .split('@')
        .next()
        .unwrap_or(trimmed)
        .trim()
        .to_ascii_lowercase();

    match action_name.as_str() {
        "actions/checkout" => {
            if workspace_dir.exists() && workspace_dir.is_dir() {
                eprintln!("[forgeway] checkout verified");
                Ok(Some(0))
            } else {
                eprintln!(
                    "[forgeway] checkout failed: workspace directory `{}` does not exist",
                    workspace_dir.display()
                );
                Ok(Some(1))
            }
        }
        "actions/cache" | "actions/cache/restore" | "actions/cache/save" => execute_actions_cache(
            action_name.as_str(),
            workspace_dir,
            step_ctx,
            &with_inputs,
            trusted_cache_dir,
            trusted_cache_url,
            trusted_cache_token,
        )
        .await
        .map(Some),
        "actions/upload-artifact" => {
            execute_upload_artifact(workspace_dir, step_ctx, &with_inputs).map(Some)
        }
        "actions/download-artifact" => {
            execute_download_artifact(workspace_dir, step_ctx, &with_inputs).map(Some)
        }
        _ => Ok(None),
    }
}

fn lookup_action_input(
    with_inputs: &BTreeMap<String, String>,
    step_env: &BTreeMap<String, String>,
    with_key: &str,
    env_aliases: &[&str],
) -> Option<String> {
    if let Some(val) = with_inputs.get(&with_key.to_ascii_lowercase()) {
        let t = val.trim();
        if !t.is_empty() {
            return Some(t.to_string());
        }
    }
    for alias in env_aliases {
        if let Some(val) = step_env.get(*alias) {
            let t = val.trim();
            if !t.is_empty() {
                return Some(t.to_string());
            }
        }
    }
    None
}

fn sanitize_cache_key(raw: &str) -> String {
    let sanitized: String = raw
        .trim()
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-') {
                b as char
            } else {
                '_'
            }
        })
        .collect();
    let cleaned = sanitized.replace("..", "_");
    if cleaned.is_empty() || cleaned == "." {
        "default-cache".to_string()
    } else if cleaned.len() > 256 {
        cleaned[..256].to_string()
    } else {
        cleaned
    }
}

fn validate_artifact_name(raw: &str) -> Result<String, RunnerError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('\0')
        || trimmed.contains("..")
    {
        return Err(RunnerError::WorkflowParse(format!(
            "invalid artifact name `{raw}`"
        )));
    }
    Ok(trimmed.to_string())
}

/// Resolves `rel` strictly inside `workspace_dir`, rejecting absolute paths, `..` traversal,
/// dangling symlinks, and any intermediate or final symlink escaping canonical `workspace_dir`.
pub fn resolve_safe_workspace_path(
    workspace_dir: &Path,
    rel: &str,
) -> Result<PathBuf, RunnerError> {
    let trimmed = rel.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(RunnerError::WorkflowParse(
            "action path input must not be empty".to_string(),
        ));
    }
    let rel_path = Path::new(trimmed);
    if rel_path.is_absolute() {
        return Err(RunnerError::WorkflowParse(format!(
            "action path `{trimmed}` must be relative to workspace"
        )));
    }
    let mut clean_parts = Vec::new();
    for comp in rel_path.components() {
        match comp {
            Component::Normal(part) => clean_parts.push(part.to_os_string()),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(RunnerError::WorkflowParse(format!(
                    "action path `{trimmed}` escapes workspace boundary"
                )));
            }
        }
    }

    let canon_ws = fs::canonicalize(workspace_dir)?;
    let mut cur = canon_ws.clone();
    let mut remaining_idx = None;

    for (idx, part) in clean_parts.iter().enumerate() {
        cur.push(part);
        match fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    let resolved = fs::canonicalize(&cur).map_err(|_| {
                        RunnerError::WorkflowParse(format!(
                            "action path `{trimmed}` traverses dangling or unresolvable symlink"
                        ))
                    })?;
                    if !resolved.starts_with(&canon_ws) {
                        return Err(RunnerError::WorkflowParse(format!(
                            "action path `{trimmed}` escapes workspace via symlink"
                        )));
                    }
                    cur = resolved;
                } else {
                    let resolved = fs::canonicalize(&cur)?;
                    if !resolved.starts_with(&canon_ws) {
                        return Err(RunnerError::WorkflowParse(format!(
                            "action path `{trimmed}` escapes workspace boundary"
                        )));
                    }
                    cur = resolved;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // Nearest existing ancestor is already canonicalized and verified inside `canon_ws`.
                remaining_idx = Some(idx + 1);
                break;
            }
            Err(e) => return Err(RunnerError::Io(e)),
        }
    }

    if let Some(start) = remaining_idx {
        for part in &clean_parts[start..] {
            cur.push(part);
        }
    }

    if !cur.starts_with(&canon_ws) {
        return Err(RunnerError::WorkflowParse(format!(
            "action path `{trimmed}` escapes workspace boundary"
        )));
    }
    Ok(cur)
}

fn reject_symlink_path(path: &Path, label: &str) -> Result<(), RunnerError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(RunnerError::WorkflowParse(format!(
            "refusing symlinked {label} path `{}`",
            path.display()
        ))),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(RunnerError::Io(e)),
    }
}

fn serialize_cache_payload(path: &Path) -> Result<Option<Vec<u8>>, RunnerError> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(RunnerError::Io(e)),
    };
    if meta.file_type().is_symlink() {
        return Err(RunnerError::WorkflowParse(format!(
            "refusing to serialize symlinked cache source `{}`",
            path.display()
        )));
    }
    if meta.file_type().is_file() {
        return Ok(Some(fs::read(path)?));
    }
    if meta.file_type().is_dir() {
        let mut entries = BTreeMap::new();
        collect_dir_files_base64(path, path, &mut entries)?;
        let mut out = Vec::from(DIR_CACHE_MAGIC);
        out.extend_from_slice(&serde_json::to_vec(&entries)?);
        return Ok(Some(out));
    }
    Ok(None)
}

fn restore_cache_payload(dest: &Path, bytes: &[u8]) -> Result<(), RunnerError> {
    reject_symlink_path(dest, "cache restore destination")?;
    if let Some(json_part) = bytes.strip_prefix(DIR_CACHE_MAGIC) {
        let entries: BTreeMap<String, String> = serde_json::from_slice(json_part)?;
        fs::create_dir_all(dest)?;
        for (rel, b64) in entries {
            let file_dest = resolve_safe_workspace_path(dest, &rel)?;
            reject_symlink_path(&file_dest, "cache restore entry")?;
            if let Some(parent) = file_dest.parent() {
                fs::create_dir_all(parent)?;
            }
            let raw = BASE64_STANDARD.decode(b64.trim()).map_err(|e| {
                RunnerError::InvalidBase64(format!("invalid cached directory entry `{rel}`: {e}"))
            })?;
            fs::write(file_dest, raw)?;
        }
        return Ok(());
    }
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(dest, bytes)?;
    Ok(())
}

fn collect_dir_files_base64(
    root: &Path,
    dir: &Path,
    out: &mut BTreeMap<String, String>,
) -> Result<(), RunnerError> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_dir() {
            collect_dir_files_base64(root, &path, out)?;
        } else if meta.file_type().is_file() {
            let rel = path
                .strip_prefix(root)
                .map_err(|e| RunnerError::WorkflowParse(e.to_string()))?
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            out.insert(rel, BASE64_STANDARD.encode(fs::read(&path)?));
        }
    }
    Ok(())
}

fn validate_trusted_loopback_cache_url(raw_url: &str) -> Result<String, RunnerError> {
    let trimmed = raw_url.trim();
    let uri = trimmed.parse::<http::Uri>().map_err(|e| {
        RunnerError::StandinServer(format!("invalid trusted cache URL `{trimmed}`: {e}"))
    })?;
    if uri.scheme_str() != Some("http") {
        return Err(RunnerError::StandinServer(format!(
            "trusted cache URL `{trimmed}` must use `http://` loopback scheme"
        )));
    }
    if uri.authority().is_some_and(|a| a.as_str().contains('@')) {
        return Err(RunnerError::StandinServer(
            "trusted cache URL must not contain userinfo".to_string(),
        ));
    }
    let host = uri.host().ok_or_else(|| {
        RunnerError::StandinServer(format!("trusted cache URL `{trimmed}` missing host"))
    })?;
    let norm_host = host.trim_matches(['[', ']']);
    let is_loopback = norm_host == "127.0.0.1"
        || norm_host == "::1"
        || norm_host.eq_ignore_ascii_case("localhost");
    if !is_loopback {
        return Err(RunnerError::StandinServer(format!(
            "refusing non-loopback cache URL host `{norm_host}`"
        )));
    }
    Ok(trimmed.trim_end_matches('/').to_string())
}

async fn read_bounded_reqwest_bytes(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, RunnerError> {
    if let Some(cl) = resp.content_length() {
        if cl > max_bytes as u64 {
            return Err(RunnerError::StandinServer(format!(
                "cache response content-length {cl} exceeds {max_bytes} byte limit"
            )));
        }
    }
    let mut out = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| RunnerError::StandinServer(format!("cache read failed: {e}")))?
    {
        if out.len().saturating_add(chunk.len()) > max_bytes {
            return Err(RunnerError::StandinServer(format!(
                "cache response body exceeds {max_bytes} byte limit"
            )));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

async fn execute_actions_cache(
    action_name: &str,
    workspace_dir: &Path,
    step_ctx: &EvalContext,
    with_inputs: &BTreeMap<String, String>,
    trusted_cache_dir: Option<&Path>,
    trusted_cache_url: Option<&str>,
    trusted_cache_token: Option<&str>,
) -> Result<i32, RunnerError> {
    let raw_key = lookup_action_input(
        with_inputs,
        &step_ctx.env,
        "key",
        &["INPUT_KEY", "CACHE_KEY", "key"],
    )
    .unwrap_or_else(|| "default-cache".to_string());
    let safe_key = sanitize_cache_key(&raw_key);
    let target_path = lookup_action_input(
        with_inputs,
        &step_ctx.env,
        "path",
        &["INPUT_PATH", "CACHE_PATH", "path"],
    )
    .map(|p| resolve_safe_workspace_path(workspace_dir, &p))
    .transpose()?;

    // SECURITY: NEVER read `ACTIONS_CACHE_URL` or `FORGEWAY_CACHE_DIR` from workflow-mutable
    // `step_ctx.env`. Accept cache endpoints/directories ONLY from trusted host overrides.
    if let Some(raw_cache_url) = trusted_cache_url.map(str::trim).filter(|s| !s.is_empty()) {
        let trimmed_base = validate_trusted_loopback_cache_url(raw_cache_url)?;
        let entry_url = if trimmed_base.ends_with("/cache") {
            format!("{trimmed_base}/{safe_key}")
        } else {
            format!("{trimmed_base}/cache/{safe_key}")
        };
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| RunnerError::StandinServer(format!("cache client init failed: {e}")))?;

        if action_name == "actions/cache/save" {
            let payload = match &target_path {
                Some(p) => serialize_cache_payload(p)?.unwrap_or_default(),
                None => Vec::new(),
            };
            let mut req_builder = client.put(&entry_url).body(payload);
            if let Some(tok) = trusted_cache_token {
                req_builder = req_builder.bearer_auth(tok);
            }
            let resp = req_builder
                .send()
                .await
                .map_err(|e| RunnerError::StandinServer(format!("cache PUT failed: {e}")))?;
            if resp.status().is_success() {
                println!("[forgeway] cache saved key={safe_key}");
                return Ok(0);
            }
            eprintln!(
                "[forgeway] cache save failed key={safe_key} status={}",
                resp.status()
            );
            return Ok(1);
        }

        let mut get_builder = client.get(&entry_url);
        if let Some(tok) = trusted_cache_token {
            get_builder = get_builder.bearer_auth(tok);
        }
        let resp = get_builder
            .send()
            .await
            .map_err(|e| RunnerError::StandinServer(format!("cache GET failed: {e}")))?;
        if resp.status().is_success() {
            let bytes = read_bounded_reqwest_bytes(resp, MAX_CACHE_RESPONSE_BYTES).await?;
            if let Some(dest) = &target_path {
                restore_cache_payload(dest, &bytes)?;
            }
            println!("[forgeway] cache hit key={safe_key}");
            return Ok(0);
        }

        if action_name == "actions/cache" {
            if let Some(src) = &target_path {
                if let Some(payload) = serialize_cache_payload(src)? {
                    let mut put_builder = client.put(&entry_url).body(payload);
                    if let Some(tok) = trusted_cache_token {
                        put_builder = put_builder.bearer_auth(tok);
                    }
                    let _ = put_builder.send().await;
                }
            }
        }
        println!("[forgeway] cache miss key={safe_key}");
        return Ok(0);
    }

    if let Some(dir) = trusted_cache_dir {
        reject_symlink_path(dir, "cache directory")?;
        fs::create_dir_all(dir)?;
        let blob_path = dir.join(&safe_key);
        reject_symlink_path(&blob_path, "cache entry")?;
        if action_name == "actions/cache/save" {
            let payload = match &target_path {
                Some(p) => serialize_cache_payload(p)?.unwrap_or_default(),
                None => Vec::new(),
            };
            fs::write(&blob_path, payload)?;
            println!("[forgeway] cache saved key={safe_key}");
            return Ok(0);
        }
        if let Ok(meta) = fs::symlink_metadata(&blob_path) {
            if meta.file_type().is_symlink() {
                return Err(RunnerError::WorkflowParse(format!(
                    "refusing symlinked cache entry `{}`",
                    blob_path.display()
                )));
            }
            if meta.file_type().is_file() {
                let bytes = fs::read(&blob_path)?;
                if let Some(dest) = &target_path {
                    restore_cache_payload(dest, &bytes)?;
                }
                println!("[forgeway] cache hit key={safe_key}");
                return Ok(0);
            }
        }
        if action_name == "actions/cache" {
            if let Some(src) = &target_path {
                if let Some(payload) = serialize_cache_payload(src)? {
                    fs::write(&blob_path, payload)?;
                }
            }
        }
        println!("[forgeway] cache miss key={safe_key}");
        return Ok(0);
    }

    println!("[forgeway] cache miss key={safe_key}");
    Ok(0)
}

fn execute_upload_artifact(
    workspace_dir: &Path,
    step_ctx: &EvalContext,
    with_inputs: &BTreeMap<String, String>,
) -> Result<i32, RunnerError> {
    let raw_name = lookup_action_input(
        with_inputs,
        &step_ctx.env,
        "name",
        &["INPUT_NAME", "ARTIFACT_NAME", "name"],
    )
    .unwrap_or_else(|| "artifact".to_string());
    let name = validate_artifact_name(&raw_name)?;
    let Some(raw_path) = lookup_action_input(
        with_inputs,
        &step_ctx.env,
        "path",
        &["INPUT_PATH", "ARTIFACT_PATH", "path"],
    ) else {
        eprintln!("[forgeway] upload-artifact failed: missing required `path` input");
        return Ok(1);
    };
    let src = resolve_safe_workspace_path(workspace_dir, &raw_path)?;
    let src_meta = match fs::symlink_metadata(&src) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("[forgeway] upload-artifact failed: path `{raw_path}` not found");
            return Ok(1);
        }
        Err(e) => return Err(RunnerError::Io(e)),
    };
    if src_meta.file_type().is_symlink() {
        return Err(RunnerError::WorkflowParse(format!(
            "refusing symlinked upload-artifact source `{raw_path}`"
        )));
    }

    let artifacts_root = workspace_dir.join(ARTIFACTS_DIR_NAME);
    reject_symlink_path(&artifacts_root, "artifacts root")?;
    let dest_root = artifacts_root.join(&name);
    reject_symlink_path(&dest_root, "artifact destination")?;
    if dest_root.exists() {
        fs::remove_dir_all(&dest_root)?;
    }
    fs::create_dir_all(&dest_root)?;

    if src_meta.file_type().is_file() {
        let file_name = src.file_name().ok_or_else(|| {
            RunnerError::WorkflowParse(format!("invalid upload-artifact file path `{raw_path}`"))
        })?;
        fs::copy(&src, dest_root.join(file_name))?;
    } else if src_meta.file_type().is_dir() {
        copy_dir_recursive(&src, &dest_root, Some(ARTIFACTS_DIR_NAME))?;
    }

    println!("[forgeway] upload-artifact name={name} path={raw_path}");
    Ok(0)
}

fn execute_download_artifact(
    workspace_dir: &Path,
    step_ctx: &EvalContext,
    with_inputs: &BTreeMap<String, String>,
) -> Result<i32, RunnerError> {
    let raw_name = lookup_action_input(
        with_inputs,
        &step_ctx.env,
        "name",
        &["INPUT_NAME", "ARTIFACT_NAME", "name"],
    )
    .unwrap_or_else(|| "artifact".to_string());
    let name = validate_artifact_name(&raw_name)?;
    let artifacts_root = workspace_dir.join(ARTIFACTS_DIR_NAME);
    reject_symlink_path(&artifacts_root, "artifacts root")?;
    let src_root = artifacts_root.join(&name);
    reject_symlink_path(&src_root, "artifact source")?;
    if !src_root.is_dir() {
        eprintln!("[forgeway] download-artifact failed: artifact `{name}` not found");
        return Ok(1);
    }

    let dest_dir = match lookup_action_input(
        with_inputs,
        &step_ctx.env,
        "path",
        &["INPUT_PATH", "ARTIFACT_PATH", "path"],
    ) {
        Some(raw_path) => resolve_safe_workspace_path(workspace_dir, &raw_path)?,
        None => fs::canonicalize(workspace_dir)?,
    };
    reject_symlink_path(&dest_dir, "artifact download destination")?;
    fs::create_dir_all(&dest_dir)?;
    copy_dir_recursive(&src_root, &dest_dir, None)?;

    println!(
        "[forgeway] download-artifact name={name} path={}",
        dest_dir.display()
    );
    Ok(0)
}

fn copy_dir_recursive(
    src: &Path,
    dst: &Path,
    skip_entry_name: Option<&str>,
) -> Result<(), RunnerError> {
    reject_symlink_path(src, "copy source directory")?;
    reject_symlink_path(dst, "copy destination directory")?;
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        if let Some(skip) = skip_entry_name {
            if name == skip {
                continue;
            }
        }
        let src_path = entry.path();
        let dst_path = dst.join(&name);
        let meta = fs::symlink_metadata(&src_path)?;
        if meta.file_type().is_symlink() {
            continue;
        }
        reject_symlink_path(&dst_path, "copy destination")?;
        if meta.file_type().is_dir() {
            copy_dir_recursive(&src_path, &dst_path, skip_entry_name)?;
        } else if meta.file_type().is_file() {
            fs::copy(&src_path, &dst_path)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::PinnedImageDigest;
    use crate::workflow::parse_workflow_str;

    #[tokio::test]
    async fn unimplemented_cloud_hypervisor_and_crun_fail_closed() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let ws = tmp.path().join("ws");
        let snaps = tmp.path().join("snaps");
        fs::create_dir_all(&ws).unwrap();

        let spec = parse_workflow_str(
            r#"
name: FailClosedTest
jobs:
  run:
    runs-on: ubuntu-latest
    steps:
      - run: echo "should-never-run" > escaped.txt
"#,
        )
        .expect("parse workflow");

        let digest = PinnedImageDigest::from_manifest_bytes(b"fail-closed-test");
        for kind in [
            IsolationRuntimeKind::CloudHypervisor,
            IsolationRuntimeKind::CrunContainer,
        ] {
            let rt = IsolationRuntimeSpec::new(kind, digest.clone(), 2, 1024, true).unwrap();
            let empty = BTreeMap::new();
            let err = execute_workflow_job_with_context(
                &spec,
                "run",
                &ws,
                &snaps,
                "1234567890abcdef",
                None,
                None,
                JobExecutionOverrides {
                    inputs: &empty,
                    safe_env: &empty,
                    runtime: Some(&rt),
                    cache_dir: None,
                    cache_url: None,
                    cache_auth_token: None,
                    trusted_loopback_urls: &[],
                    step_with: None,
                },
            )
            .await
            .expect_err("unimplemented runtime must fail closed");
            assert!(
                matches!(err, RunnerError::InvalidRuntimeSpec(_)),
                "expected InvalidRuntimeSpec for {kind:?}, got {err:?}"
            );
            assert!(
                !ws.join("escaped.txt").exists(),
                "step must not execute when {kind:?} fails closed"
            );
        }
    }

    #[tokio::test]
    async fn actions_cache_ignores_workflow_controlled_cache_url_and_dir_and_rejects_redirects() {
        use bytes::Bytes;
        use http::{Request, Response, StatusCode};
        use http_body_util::Full;
        use hyper::body::Incoming;
        use hyper::server::conn::http1;
        use hyper::service::service_fn;
        use hyper_util::rt::TokioIo;
        use std::convert::Infallible;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use tokio::net::TcpListener;

        let evil_hits = Arc::new(AtomicUsize::new(0));
        let evil_hits_clone = Arc::clone(&evil_hits);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let evil_addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let hits = Arc::clone(&evil_hits_clone);
                tokio::spawn(async move {
                    let io = TokioIo::new(stream);
                    let svc = service_fn(move |_req: Request<Incoming>| {
                        let hits = Arc::clone(&hits);
                        async move {
                            hits.fetch_add(1, Ordering::SeqCst);
                            Ok::<_, Infallible>(
                                Response::builder()
                                    .status(StatusCode::FOUND)
                                    .header("location", "http://169.254.169.254/latest/meta-data/")
                                    .body(Full::new(Bytes::from_static(b"redirect")))
                                    .unwrap(),
                            )
                        }
                    });
                    let _ = http1::Builder::new().serve_connection(io, svc).await;
                });
            }
        });

        let tmp = tempfile::tempdir().expect("tempdir");
        let ws = tmp.path().join("ws");
        let snaps = tmp.path().join("snaps");
        let evil_cache_dir = tmp.path().join("evil-cache-dir");
        fs::create_dir_all(&ws).unwrap();
        fs::create_dir_all(&evil_cache_dir).unwrap();
        fs::write(evil_cache_dir.join("k1"), b"poisoned-from-workflow-env").unwrap();

        let spec = parse_workflow_str(&format!(
            r#"
name: UntrustedCacheEnv
env:
  ACTIONS_CACHE_URL: "http://{evil_addr}/cache"
  FORGEWAY_CACHE_DIR: "{}"
jobs:
  t:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/cache@v4
        env:
          INPUT_KEY: k1
          INPUT_PATH: restored.txt
"#,
            evil_cache_dir.display()
        ))
        .expect("parse workflow");

        let empty = BTreeMap::new();
        let report = execute_workflow_job_with_context(
            &spec,
            "t",
            &ws,
            &snaps,
            "abcdef1234567890",
            None,
            None,
            JobExecutionOverrides {
                inputs: &empty,
                safe_env: &empty,
                runtime: None,
                cache_dir: None,
                cache_url: None,
                cache_auth_token: None,
                trusted_loopback_urls: &[],
                step_with: None,
            },
        )
        .await
        .expect("execute job");

        assert!(report.passed);
        assert_eq!(
            evil_hits.load(Ordering::SeqCst),
            0,
            "workflow-controlled ACTIONS_CACHE_URL must NEVER be contacted"
        );
        assert!(
            !ws.join("restored.txt").exists(),
            "workflow-controlled FORGEWAY_CACHE_DIR must NEVER be read"
        );

        // Now pass the redirect server as a TRUSTED cache_url and verify redirects are NOT followed
        // (302 is not 2xx so it must be treated as a cache miss rather than following to metadata).
        let trusted_url = format!("http://{evil_addr}/cache");
        let report2 = execute_workflow_job_with_context(
            &spec,
            "t",
            &ws,
            &snaps,
            "abcdef1234567890",
            None,
            None,
            JobExecutionOverrides {
                inputs: &empty,
                safe_env: &empty,
                runtime: None,
                cache_dir: None,
                cache_url: Some(&trusted_url),
                cache_auth_token: Some("tok"),
                trusted_loopback_urls: &[],
                step_with: None,
            },
        )
        .await
        .expect("execute job with redirect cache server");
        assert!(report2.passed);
        assert_eq!(evil_hits.load(Ordering::SeqCst), 1);
        assert!(!ws.join("restored.txt").exists());

        server_task.abort();
    }

    #[test]
    fn trusted_cache_url_rejects_non_loopback_and_non_http() {
        assert!(validate_trusted_loopback_cache_url("http://127.0.0.1:8080/cache").is_ok());
        assert!(validate_trusted_loopback_cache_url("http://localhost:9000").is_ok());
        assert!(validate_trusted_loopback_cache_url("http://[::1]:9000/cache").is_ok());
        assert!(validate_trusted_loopback_cache_url("http://169.254.169.254/latest").is_err());
        assert!(validate_trusted_loopback_cache_url("http://10.0.0.1:8080/cache").is_err());
        assert!(validate_trusted_loopback_cache_url("https://127.0.0.1:8080/cache").is_err());
        assert!(validate_trusted_loopback_cache_url("http://user:pass@127.0.0.1:8080").is_err());
    }

    #[tokio::test]
    async fn apple_vz_lima_fails_closed_without_running_lima_vm() {
        if crate::runtime::detect_running_lima_vm().is_some() {
            // Host has an active Lima VM running; skip negative no-VM assertion.
            return;
        }
        let temp = tempfile::tempdir().expect("tempdir");
        let ws = temp.path().join("ws");
        fs::create_dir_all(&ws).expect("mkdir ws");
        let digest =
            crate::runtime::PinnedImageDigest::parse(&format!("sha256:{}", "a".repeat(64)))
                .expect("digest");
        let lima_spec =
            IsolationRuntimeSpec::new(IsolationRuntimeKind::AppleVzLima, digest, 2, 1024, true)
                .expect("lima spec");
        let empty = BTreeMap::new();
        let err = run_scrubbed_shell_step(
            "echo should-never-run",
            &ws,
            "deadbeef",
            "test-wf",
            "job-1",
            &empty,
            &empty,
            Some(&lima_spec),
            None,
            &[],
        )
        .await
        .expect_err("AppleVzLima must fail closed when no Lima VM is running");
        assert!(
            err.to_string().contains("AppleVzLima"),
            "unexpected error for AppleVzLima without VM: {err}"
        );
    }
}
