//! Step-snapshotting GitHub Actions job executor (`product-plan.md §3.5`) with
//! host secret scrubbing, instant CoW mid-job resume, and SLSA v1.0 provenance signing.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::Instant;

use mf_fork::clone_directory_cow;
use mf_gate::ReceiptSigner;
use mf_protocol::{
    now_utc_rfc3339, sha256_hex, StorageBackendPreference, WorkflowJobRunReport, WorkflowStepResult,
};
use serde_json::json;
use tokio::process::Command;

use crate::expr::{
    evaluate_if_condition, expression_mentions_status_fn, interpolate_string, EvalContext,
};
use crate::runtime::IsolationRuntimeSpec;
use crate::slsa::{sign_slsa_provenance, SlsaProvenanceInput};
use crate::workflow::WorkflowSpec;
use crate::RunnerError;

/// Optional recorded-run / replay execution context threaded into [`execute_workflow_job_with_context`].
pub(crate) struct JobExecutionOverrides<'a> {
    pub inputs: &'a BTreeMap<String, String>,
    pub safe_env: &'a BTreeMap<String, String>,
    pub runtime: Option<&'a IsolationRuntimeSpec>,
    pub cache_dir: Option<&'a Path>,
}

/// Executes `job_id` from `spec` inside `workspace_dir`, snapshotting each executed step
/// into `<snapshot_root>/step-<i>` via [`mf_fork::clone_directory_cow`], optionally resuming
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
            cache_dir: None,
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
        let prev_snapshot = snapshot_root.join(format!("step-{}", start_step - 1));
        if !prev_snapshot.exists() || !prev_snapshot.is_dir() {
            return Err(RunnerError::MissingSnapshot(
                prev_snapshot.display().to_string(),
            ));
        }
        restore_workspace_preserving_control_dirs(&prev_snapshot, workspace_dir)?;
    } else {
        fs::create_dir_all(workspace_dir)?;
    }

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
            "MAKEFAST_CACHE_DIR".to_string(),
            cache_dir.display().to_string(),
        );
    }
    if let Some(rt) = overrides.runtime {
        eval_ctx.env.insert(
            "MAKEFAST_IMAGE_DIGEST".to_string(),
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
    for prior_idx in 0..start_step {
        if let Some(step_id) = &job.steps[prior_idx].id {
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
        if let Some(raw_uses) = &step.uses {
            let rendered_uses = interpolate_string(raw_uses, &step_ctx)?;
            let duration_ms = step_timer.elapsed().as_millis() as u64;
            eprintln!(
                "unsupported `uses:` step `{rendered_uses}`: external GitHub Actions are not supported"
            );
            job_failed = true;
            eval_ctx.job_status = "failure".to_string();
            if let Some(id) = &step.id {
                eval_ctx
                    .steps
                    .insert(id.clone(), "unsupported".to_string());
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
            )
            .await?
        } else {
            0
        };
        let duration_ms = step_timer.elapsed().as_millis() as u64;

        let step_snapshot_path = snapshot_root.join(format!("step-{step_idx}"));
        if step_snapshot_path.exists() {
            fs::remove_dir_all(&step_snapshot_path)?;
        }
        clone_directory_cow(
            workspace_dir,
            &step_snapshot_path,
            StorageBackendPreference::Auto,
        )?;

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
) -> Result<i32, RunnerError> {
    let use_macos_seatbelt = cfg!(target_os = "macos")
        && matches!(
            runtime.map(|r| r.kind),
            Some(crate::runtime::IsolationRuntimeKind::MacosSeatbelt)
        )
        && Path::new("/usr/bin/sandbox-exec").exists();

    let canonical_ws = fs::canonicalize(workspace_dir)?;
    let mut cmd = if use_macos_seatbelt {
        let rt = runtime.expect("checked Some above");
        let ws_str = canonical_ws.to_str().ok_or_else(|| {
            RunnerError::InvalidRuntimeSpec("workspace path must be valid UTF-8".to_string())
        })?;
        if ws_str
            .chars()
            .any(|c| matches!(c, '"' | '\\' | '\n' | '\r' | '\0'))
        {
            return Err(RunnerError::InvalidRuntimeSpec(
                "workspace path contains characters disallowed in Seatbelt profile".to_string(),
            ));
        }

        let cache_subpath_clause = if let Some(cdir) = cache_dir {
            fs::create_dir_all(cdir)?;
            let canon_cache = fs::canonicalize(cdir)?;
            if let Some(cstr) = canon_cache.to_str().filter(|s| {
                !s.chars()
                    .any(|c| matches!(c, '"' | '\\' | '\n' | '\r' | '\0'))
            }) {
                format!("\n           (subpath \"{cstr}\")")
            } else {
                String::new()
            }
        } else {
            String::new()
        };

        let net_clause = if rt.network_sealed {
            "(deny network*)"
        } else {
            "(allow network*)"
        };

        let profile = format!(
            "(version 1)\n\
             (deny default)\n\
             {net_clause}\n\
             (allow process-exec* process-fork)\n\
             (allow signal (target self))\n\
             (allow sysctl-read mach-lookup file-ioctl)\n\
             (allow file-read*)\n\
             (allow file-write*\n\
               (subpath \"{ws_str}\"){cache_subpath_clause}\n\
               (subpath \"/private/tmp\")\n\
               (literal \"/dev/null\")\n\
               (literal \"/dev/zero\")\n\
               (literal \"/dev/dtracehelper\"))"
        );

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
        let mut sh = Command::new("sh");
        sh.arg("-e").arg("-c").arg(script);
        sh
    };

    cmd.current_dir(&canonical_ws)
        .env_clear()
        .kill_on_drop(true);

    for (k, v) in scrubbed_host_env {
        if use_macos_seatbelt && k == "TMPDIR" {
            cmd.env("TMPDIR", "/private/tmp");
        } else {
            cmd.env(k, v);
        }
    }
    cmd.env("CI", "true");
    cmd.env("GITHUB_ACTIONS", "true");
    cmd.env("GITHUB_SHA", commit_sha);
    cmd.env("GITHUB_WORKFLOW", workflow_name);
    cmd.env("GITHUB_JOB", job_id);
    cmd.env("GITHUB_WORKSPACE", canonical_ws.as_os_str());

    for (k, v) in step_env {
        if k.is_empty() || k.contains('=') || k.contains('\0') || v.contains('\0') {
            return Err(RunnerError::WorkflowParse(format!(
                "invalid environment variable entry for key `{k}`"
            )));
        }
        cmd.env(k, v);
    }

    let status = cmd.status().await?;
    Ok(status.code().unwrap_or(1))
}

fn restore_workspace_preserving_control_dirs(
    prev_snapshot: &Path,
    workspace_dir: &Path,
) -> Result<(), RunnerError> {
    const PRESERVED: &[&str] = &[".makefast", ".git"];

    fs::create_dir_all(workspace_dir)?;
    let ws_canon = fs::canonicalize(workspace_dir)?;
    let parent = ws_canon.parent().ok_or_else(|| {
        RunnerError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "workspace_dir cannot be filesystem root `/`",
        ))
    })?;

    let temp_clone = parent.join(format!(".mf-step-restore-{}", std::process::id()));
    if temp_clone.exists() {
        let _ = fs::remove_dir_all(&temp_clone);
    }
    clone_directory_cow(prev_snapshot, &temp_clone, StorageBackendPreference::Auto)?;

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
