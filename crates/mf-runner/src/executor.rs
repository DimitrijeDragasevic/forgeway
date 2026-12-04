//! Step-snapshotting GitHub Actions job executor (`product-plan.md §3.5`) with
//! host secret scrubbing, instant CoW mid-job resume, and SLSA v1.0 provenance signing.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::Instant;

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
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

const DIR_CACHE_MAGIC: &[u8] = b"MF_DIR_CACHE_V1\n";
const ARTIFACTS_DIR_NAME: &str = ".makefast-artifacts";

/// Optional recorded-run / replay execution context threaded into [`execute_workflow_job_with_context`].
pub(crate) struct JobExecutionOverrides<'a> {
    pub inputs: &'a BTreeMap<String, String>,
    pub safe_env: &'a BTreeMap<String, String>,
    pub runtime: Option<&'a IsolationRuntimeSpec>,
    pub cache_dir: Option<&'a Path>,
    pub step_with: Option<&'a BTreeMap<usize, BTreeMap<String, String>>>,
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
        } else if let Some(raw_uses) = &step.uses {
            let rendered_uses = interpolate_string(raw_uses, &step_ctx)?;
            let step_with = overrides.step_with.and_then(|m| m.get(&step_idx));
            execute_uses_action(
                &rendered_uses,
                workspace_dir,
                &step_ctx,
                step_with,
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
        Some(rcpt_signer) => Some(sign_slsa_provenance(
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
        None => None,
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
            Some(
                crate::runtime::IsolationRuntimeKind::MacosSeatbelt
                    | crate::runtime::IsolationRuntimeKind::AppleVzLima
            )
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
            let allowed_ports = collect_runner_loopback_ports(step_env);
            if allowed_ports.is_empty() {
                "(deny network*)".to_string()
            } else {
                let mut clauses = String::from("(deny network*)");
                for port in allowed_ports {
                    clauses.push_str(&format!(
                        "\n             (allow network-outbound (remote ip \"localhost:{port}\"))"
                    ));
                }
                clauses
            }
        } else {
            "(allow network*)".to_string()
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

fn collect_runner_loopback_ports(step_env: &BTreeMap<String, String>) -> BTreeSet<u16> {
    const RUNNER_LOOPBACK_ENV_KEYS: &[&str] = &[
        "HTTP_PROXY",
        "http_proxy",
        "MAKEFAST_STANDIN_URL",
        "ACTIONS_ID_TOKEN_REQUEST_URL",
        "ACTIONS_CACHE_URL",
    ];
    let mut ports = BTreeSet::new();
    for key in RUNNER_LOOPBACK_ENV_KEYS {
        let Some(raw) = step_env.get(*key) else {
            continue;
        };
        let Ok(uri) = raw.trim().parse::<http::Uri>() else {
            continue;
        };
        if uri.scheme_str() != Some("http") {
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
    cache_dir: Option<&Path>,
) -> Result<i32, RunnerError> {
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
                eprintln!("[makefast] checkout verified");
                Ok(0)
            } else {
                eprintln!(
                    "[makefast] checkout failed: workspace directory `{}` does not exist",
                    workspace_dir.display()
                );
                Ok(1)
            }
        }
        "actions/cache" | "actions/cache/restore" | "actions/cache/save" => {
            execute_actions_cache(
                action_name.as_str(),
                workspace_dir,
                step_ctx,
                &with_inputs,
                cache_dir,
            )
            .await
        }
        "actions/upload-artifact" => execute_upload_artifact(workspace_dir, step_ctx, &with_inputs),
        "actions/download-artifact" => {
            execute_download_artifact(workspace_dir, step_ctx, &with_inputs)
        }
        _ => {
            eprintln!("[makefast] action {trimmed} emulated");
            Ok(0)
        }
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

fn resolve_safe_workspace_path(workspace_dir: &Path, rel: &str) -> Result<PathBuf, RunnerError> {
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
    let mut clean = PathBuf::new();
    for comp in rel_path.components() {
        match comp {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(RunnerError::WorkflowParse(format!(
                    "action path `{trimmed}` escapes workspace boundary"
                )));
            }
        }
    }
    Ok(workspace_dir.join(clean))
}

fn serialize_cache_payload(path: &Path) -> Result<Option<Vec<u8>>, RunnerError> {
    if !path.exists() {
        return Ok(None);
    }
    if path.is_file() {
        return Ok(Some(fs::read(path)?));
    }
    if path.is_dir() {
        let mut entries = BTreeMap::new();
        collect_dir_files_base64(path, path, &mut entries)?;
        let mut out = Vec::from(DIR_CACHE_MAGIC);
        out.extend_from_slice(&serde_json::to_vec(&entries)?);
        return Ok(Some(out));
    }
    Ok(None)
}

fn restore_cache_payload(dest: &Path, bytes: &[u8]) -> Result<(), RunnerError> {
    if let Some(json_part) = bytes.strip_prefix(DIR_CACHE_MAGIC) {
        let entries: BTreeMap<String, String> = serde_json::from_slice(json_part)?;
        fs::create_dir_all(dest)?;
        for (rel, b64) in entries {
            let file_dest = resolve_safe_workspace_path(dest, &rel)?;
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

async fn execute_actions_cache(
    action_name: &str,
    workspace_dir: &Path,
    step_ctx: &EvalContext,
    with_inputs: &BTreeMap<String, String>,
    cache_dir: Option<&Path>,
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

    if let Some(raw_cache_url) = step_ctx
        .env
        .get("ACTIONS_CACHE_URL")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        let trimmed_base = raw_cache_url.trim_end_matches('/');
        let entry_url = if trimmed_base.ends_with("/cache") {
            format!("{trimmed_base}/{safe_key}")
        } else {
            format!("{trimmed_base}/cache/{safe_key}")
        };
        let client = reqwest::Client::builder()
            .no_proxy()
            .build()
            .map_err(|e| RunnerError::StandinServer(format!("cache client init failed: {e}")))?;

        if action_name == "actions/cache/save" {
            let payload = match &target_path {
                Some(p) => serialize_cache_payload(p)?.unwrap_or_default(),
                None => Vec::new(),
            };
            let resp = client
                .put(&entry_url)
                .body(payload)
                .send()
                .await
                .map_err(|e| RunnerError::StandinServer(format!("cache PUT failed: {e}")))?;
            if resp.status().is_success() {
                println!("[makefast] cache saved key={safe_key}");
                return Ok(0);
            }
            eprintln!(
                "[makefast] cache save failed key={safe_key} status={}",
                resp.status()
            );
            return Ok(1);
        }

        let resp = client
            .get(&entry_url)
            .send()
            .await
            .map_err(|e| RunnerError::StandinServer(format!("cache GET failed: {e}")))?;
        if resp.status().is_success() {
            let bytes = resp
                .bytes()
                .await
                .map_err(|e| RunnerError::StandinServer(format!("cache read failed: {e}")))?;
            if let Some(dest) = &target_path {
                restore_cache_payload(dest, &bytes)?;
            }
            println!("[makefast] cache hit key={safe_key}");
            return Ok(0);
        }

        if action_name == "actions/cache" {
            if let Some(src) = &target_path {
                if let Some(payload) = serialize_cache_payload(src)? {
                    let _ = client.put(&entry_url).body(payload).send().await;
                }
            }
        }
        println!("[makefast] cache miss key={safe_key}");
        return Ok(0);
    }

    let local_dir = cache_dir
        .map(Path::to_path_buf)
        .or_else(|| step_ctx.env.get("MAKEFAST_CACHE_DIR").map(PathBuf::from));
    if let Some(dir) = local_dir {
        fs::create_dir_all(&dir)?;
        let blob_path = dir.join(&safe_key);
        if action_name == "actions/cache/save" {
            let payload = match &target_path {
                Some(p) => serialize_cache_payload(p)?.unwrap_or_default(),
                None => Vec::new(),
            };
            fs::write(&blob_path, payload)?;
            println!("[makefast] cache saved key={safe_key}");
            return Ok(0);
        }
        if blob_path.is_file() {
            let bytes = fs::read(&blob_path)?;
            if let Some(dest) = &target_path {
                restore_cache_payload(dest, &bytes)?;
            }
            println!("[makefast] cache hit key={safe_key}");
            return Ok(0);
        }
        if action_name == "actions/cache" {
            if let Some(src) = &target_path {
                if let Some(payload) = serialize_cache_payload(src)? {
                    fs::write(&blob_path, payload)?;
                }
            }
        }
        println!("[makefast] cache miss key={safe_key}");
        return Ok(0);
    }

    println!("[makefast] cache miss key={safe_key}");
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
        eprintln!("[makefast] upload-artifact failed: missing required `path` input");
        return Ok(1);
    };
    let src = resolve_safe_workspace_path(workspace_dir, &raw_path)?;
    if !src.exists() {
        eprintln!("[makefast] upload-artifact failed: path `{raw_path}` not found");
        return Ok(1);
    }

    let dest_root = workspace_dir.join(ARTIFACTS_DIR_NAME).join(&name);
    if dest_root.exists() {
        fs::remove_dir_all(&dest_root)?;
    }
    fs::create_dir_all(&dest_root)?;

    if src.is_file() {
        let file_name = src.file_name().ok_or_else(|| {
            RunnerError::WorkflowParse(format!("invalid upload-artifact file path `{raw_path}`"))
        })?;
        fs::copy(&src, dest_root.join(file_name))?;
    } else if src.is_dir() {
        copy_dir_recursive(&src, &dest_root, Some(ARTIFACTS_DIR_NAME))?;
    }

    println!("[makefast] upload-artifact name={name} path={raw_path}");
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
    let src_root = workspace_dir.join(ARTIFACTS_DIR_NAME).join(&name);
    if !src_root.is_dir() {
        eprintln!("[makefast] download-artifact failed: artifact `{name}` not found");
        return Ok(1);
    }

    let dest_dir = match lookup_action_input(
        with_inputs,
        &step_ctx.env,
        "path",
        &["INPUT_PATH", "ARTIFACT_PATH", "path"],
    ) {
        Some(raw_path) => resolve_safe_workspace_path(workspace_dir, &raw_path)?,
        None => workspace_dir.to_path_buf(),
    };
    fs::create_dir_all(&dest_dir)?;
    copy_dir_recursive(&src_root, &dest_dir, None)?;

    println!(
        "[makefast] download-artifact name={name} path={}",
        dest_dir.display()
    );
    Ok(0)
}

fn copy_dir_recursive(
    src: &Path,
    dst: &Path,
    skip_entry_name: Option<&str>,
) -> Result<(), RunnerError> {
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
        if meta.file_type().is_dir() {
            copy_dir_recursive(&src_path, &dst_path, skip_entry_name)?;
        } else if meta.file_type().is_file() {
            fs::copy(&src_path, &dst_path)?;
        }
    }
    Ok(())
}
