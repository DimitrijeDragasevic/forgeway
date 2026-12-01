//! Integration tests for `mf_cloud::iac_driver`:
//! - `IacWorkspaceDriver` against a stand-in engine script, which proves only what the driver
//!   itself does: the arguments of each command (var files included), which environment
//!   variables reach the engine, the plan file kept out of the workspace and private, the
//!   engine identity check, symlinked workspace rejection, the timeout stopping everything
//!   the engine started, and what of the engine's output reaches an error. What an engine
//!   does with a plan is
//!   proved against real engines in `engine_plan_reader_tests.rs` and the `plan` command
//!   tests in `mf-cli`.
//! - `.terraform.lock.hcl` parsing (`zh:<64hex>` + `h1:` hashes) and pre-decompression SHA-256 checks.
//! - Decompression bomb (`> 128 MiB`), `..` traversal, leading `/`, embedded NUL, symlink (`'2'`),
//!   and hardlink (`'1'`) tar entry rejection.

use std::fs;
use std::io::Write;
use std::path::Path;
use std::time::Duration;

use flate2::write::GzEncoder;
use flate2::Compression;
use mf_cloud::{
    build_ustar_gzip_archive, parse_terraform_lock_hcl, safe_unpack_gzip_tar_or_entries,
    verify_provider_archive_sha256, ArchiveEntryInput, BackendConfig, CloudError, IacEngineKind,
    IacWorkspaceDriver, LockedProvider, StoppedPlanFile, MAX_PROVIDER_ARCHIVE_DECOMPRESSED_BYTES,
};
use mf_protocol::sha256_hex;
use tempfile::TempDir;

#[cfg(unix)]
fn write_executable_script(path: &Path, content: &str) {
    use std::os::unix::fs::PermissionsExt;
    fs::write(path, content.as_bytes()).expect("write script");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod +x");
}

/// A stand-in `tofu` that records its arguments and environment and prints a one-resource plan.
#[cfg(unix)]
fn stand_in_engine_script(trace: &Path, version_line: &str) -> String {
    format!(
        r#"#!/bin/sh
set -eu
echo "CMD:$*" >> "{trace}"
echo "ENV:TF_IN_AUTOMATION=${{TF_IN_AUTOMATION:-}}:CHECKPOINT_DISABLE=${{CHECKPOINT_DISABLE:-}}:TF_VAR_region=${{TF_VAR_region:-}}:LD_PRELOAD=${{LD_PRELOAD:-}}:TF_CLI_ARGS_plan=${{TF_CLI_ARGS_plan:-}}:CARGO_PKG_NAME=${{CARGO_PKG_NAME:-}}" >> "{trace}"
case "${{1:-}}" in
  version) echo "{version_line}"; echo "on darwin_arm64" ;;
  init) mkdir -p .terraform ;;
  plan)
    for arg in "$@"; do
      case "$arg" in
        -out=*)
          ls -l "${{arg#-out=}}" | cut -c1-10 | sed 's/^/MODE:/' >> "{trace}"
          printf 'TFPLAN' > "${{arg#-out=}}" ;;
      esac
    done
    ;;
  show)
    [ -f "$4" ] || {{ echo "missing plan file $4" >&2; exit 3; }}
    printf '%s\n' '{{"format_version":"1.2","terraform_version":"1.13.11","planned_values":{{}},"resource_changes":[{{"address":"terraform_data.a","change":{{"actions":["create"],"before":null,"after":{{}}}}}}]}}'
    ;;
  *) echo "unexpected subcommand $1" >&2; exit 1 ;;
esac
"#,
        trace = trace.display()
    )
}

#[cfg(unix)]
#[tokio::test]
async fn driver_runs_version_init_plan_show_with_user_env_and_no_plan_file_in_workspace() {
    let tmp = TempDir::new().expect("tempdir");
    let ws_dir = tmp.path().join("workspace");
    fs::create_dir_all(&ws_dir).expect("mkdir ws");
    let trace_log = tmp.path().join("trace.log");
    let tofu = tmp.path().join("tofu");
    write_executable_script(
        &tofu,
        &stand_in_engine_script(&trace_log, "OpenTofu v1.13.11"),
    );

    // `cargo test` sets CARGO_PKG_NAME in this process: an ordinary variable of the user's
    // environment, which the engine receives.
    assert_eq!(std::env::var("CARGO_PKG_NAME").unwrap(), "mf-cloud");

    let out = IacWorkspaceDriver::locate(&ws_dir, IacEngineKind::OpenTofu, Some(&tofu))
        .expect("driver")
        .with_env("TF_VAR_region", "us-east-1")
        .with_env("LD_PRELOAD", "/tmp/hijack.so")
        .with_env("TF_CLI_ARGS_plan", "-destroy")
        .with_var_file("common.tfvars")
        .unwrap()
        .with_var_file(tmp.path().join("prod.tfvars"))
        .unwrap()
        .with_timeout(Duration::from_secs(10))
        .plan_json()
        .await
        .expect("plan succeeds");
    assert_eq!(out.engine, IacEngineKind::OpenTofu);
    assert_eq!(out.engine_version, "1.13.11");
    assert!(out.plan_json.contains("terraform_data.a"));

    let trace = fs::read_to_string(&trace_log).expect("trace");
    let cmds: Vec<&str> = trace
        .lines()
        .filter_map(|l| l.strip_prefix("CMD:"))
        .collect();
    assert_eq!(cmds.len(), 4, "{trace}");
    assert_eq!(cmds[0], "version");
    // The backend is initialised, so the plan is made against real state.
    assert_eq!(cmds[1], "init -input=false -no-color");
    // Var files go to `plan` only, absolute (the engine runs in the module directory), in
    // the order given, so a later file overrides an earlier one as with the engine's flag.
    let cwd = std::env::current_dir().unwrap();
    let plan_prefix = format!(
        "plan -input=false -lock=false -no-color -var-file={} -var-file={} -out=",
        cwd.join("common.tfvars").display(),
        tmp.path().join("prod.tfvars").display()
    );
    assert!(cmds[2].starts_with(&plan_prefix), "{}", cmds[2]);
    assert!(cmds[3].starts_with("show -json -no-color "));
    let plan_path = cmds[2].trim_start_matches(&plan_prefix);
    assert!(
        !Path::new(plan_path).starts_with(&ws_dir),
        "plan file must not be written into the customer's directory: {plan_path}"
    );
    assert!(!Path::new(plan_path).exists(), "plan file is removed");
    // The file exists, readable by the user alone, before the engine writes the plan in.
    assert!(trace.contains("MODE:-rw-------\n"), "{trace}");
    let env_lines: Vec<&str> = trace.lines().filter(|l| l.starts_with("ENV:")).collect();
    assert_eq!(env_lines.len(), 4);
    assert!(
        env_lines.iter().all(|l| *l
            == "ENV:TF_IN_AUTOMATION=1:CHECKPOINT_DISABLE=1:TF_VAR_region=us-east-1:LD_PRELOAD=:TF_CLI_ARGS_plan=:CARGO_PKG_NAME=mf-cloud"),
        "{trace}"
    );
    let leftovers: Vec<String> = fs::read_dir(&ws_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(leftovers, vec![".terraform".to_string()]);
}

#[cfg(unix)]
#[tokio::test]
async fn driver_refuses_a_binary_that_is_not_the_chosen_engine() {
    let tmp = TempDir::new().expect("tempdir");
    let trace_log = tmp.path().join("trace.log");
    let tofu_named_terraform = tmp.path().join("terraform");
    write_executable_script(
        &tofu_named_terraform,
        &stand_in_engine_script(&trace_log, "OpenTofu v1.13.11"),
    );

    let err = IacWorkspaceDriver::new(IacEngineKind::Terraform, &tofu_named_terraform, tmp.path())
        .unwrap()
        .plan_json()
        .await
        .expect_err("an OpenTofu binary must not stand in for Terraform");
    assert!(
        err.to_string()
            .ends_with("is OpenTofu, but the chosen engine is Terraform"),
        "{err}"
    );
    let trace = fs::read_to_string(&trace_log).unwrap();
    assert!(!trace.contains("CMD:init"), "nothing runs after the check");
}

#[cfg(unix)]
#[tokio::test]
async fn driver_rejects_a_symlinked_workspace() {
    let tmp = TempDir::new().expect("tempdir");
    let ws_dir = tmp.path().join("workspace");
    fs::create_dir_all(&ws_dir).unwrap();
    let tofu = tmp.path().join("tofu");
    write_executable_script(&tofu, "#!/bin/sh\nexit 0\n");
    let symlink_ws = tmp.path().join("symlink-ws");
    std::os::unix::fs::symlink(&ws_dir, &symlink_ws).expect("symlink ws");
    let sym_err = IacWorkspaceDriver::new(IacEngineKind::OpenTofu, &tofu, &symlink_ws)
        .expect_err("symlinked workspace must be rejected");
    assert!(matches!(sym_err, CloudError::UnsafePath { .. }));
}

/// True while a process with this pid exists (a zombie counts until it is reaped).
#[cfg(unix)]
fn process_exists(pid: &str) -> bool {
    std::process::Command::new("kill")
        .args(["-0", pid])
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap()
        .success()
}

/// Waits up to five seconds for the process to be gone.
#[cfg(unix)]
async fn process_gone(pid: &str) -> bool {
    for _ in 0..100 {
        if !process_exists(pid) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

#[cfg(unix)]
#[tokio::test]
async fn timeout_stops_the_engine_and_every_process_it_started() {
    let tmp = TempDir::new().expect("tempdir");
    let pid_file = tmp.path().join("child.pid");
    let tofu = tmp.path().join("tofu");
    // The shell forks the sleep and waits for it, so stopping the shell alone would leave
    // the sleep running. The limit leaves room for a new script's first start, which can
    // take over a second on a loaded machine.
    write_executable_script(
        &tofu,
        &format!(
            "#!/bin/sh\nsleep 30 &\necho $! > \"{}\"\nwait\n",
            pid_file.display()
        ),
    );

    let started = std::time::Instant::now();
    let timeout_err = IacWorkspaceDriver::new(IacEngineKind::OpenTofu, &tofu, tmp.path())
        .unwrap()
        .with_timeout(Duration::from_secs(5))
        .plan_json()
        .await
        .expect_err("hung engine must time out");
    assert!(started.elapsed() < Duration::from_secs(20));
    assert_eq!(
        timeout_err.to_string(),
        "`tofu version` did not finish within 5s and was stopped. Raise the limit with \
         `--timeout` or `timeout` under [iac] in makefast.toml"
    );
    let pid = fs::read_to_string(&pid_file).expect("the engine started its child");
    assert!(
        process_gone(pid.trim()).await,
        "the engine's child {} still runs",
        pid.trim()
    );
}

/// A stand-in `tofu` whose `version` and `init` succeed and whose `plan` and `show` run the
/// given shell code.
#[cfg(unix)]
fn scripted_engine(dir: &Path, trace: &Path, plan: &str, show: &str) -> std::path::PathBuf {
    let tofu = dir.join("tofu");
    write_executable_script(
        &tofu,
        &format!(
            r#"#!/bin/sh
echo "CMD:$*" >> "{trace}"
case "$1" in
  version) echo "OpenTofu v1.13.11" ;;
  init) ;;
  plan) {plan} ;;
  show) {show} ;;
esac
"#,
            trace = trace.display()
        ),
    );
    tofu
}

#[cfg(unix)]
async fn plan_error(tofu: std::path::PathBuf, dir: &Path) -> CloudError {
    IacWorkspaceDriver::new(IacEngineKind::OpenTofu, &tofu, dir)
        .unwrap()
        .plan_json()
        .await
        .expect_err("the plan fails")
}

/// A one-line plan whose `input` is marked sensitive and holds `secret`.
fn plan_with_secret(secret: &str) -> String {
    serde_json::json!({
        "format_version": "1.2",
        "resource_changes": [{
            "address": "terraform_data.a",
            "change": {
                "actions": ["update"],
                "before": {"input": secret},
                "after": {"input": "other"},
                "before_sensitive": {"input": true},
                "after_sensitive": {"input": true}
            }
        }]
    })
    .to_string()
}

#[cfg(unix)]
#[tokio::test]
async fn engine_errors_carry_stderr_never_stdout_and_hide_the_secrets_of_a_printed_plan() {
    let tmp = TempDir::new().expect("tempdir");
    let trace = tmp.path().join("trace.log");
    let plan_line = plan_with_secret("SHOWN-SECRET-VALUE");

    // `show` prints the plan, then fails with stderr that quotes a sensitive value.
    let err = plan_error(
        scripted_engine(
            tmp.path(),
            &trace,
            ":",
            &format!("echo '{plan_line}'; echo 'Error: bad value SHOWN-SECRET-VALUE' >&2; exit 1"),
        ),
        tmp.path(),
    )
    .await
    .to_string();
    assert!(err.ends_with("Error: bad value (sensitive)"), "{err}");
    assert!(!err.contains("format_version"), "{err}");

    // `plan` fails with output on stdout only: stdout stays out of the error.
    let err = plan_error(
        scripted_engine(tmp.path(), &trace, "echo 'STDOUT-ONLY-TEXT'; exit 1", ":"),
        tmp.path(),
    )
    .await
    .to_string();
    assert!(err.ends_with("(no error output)"), "{err}");
    assert!(!err.contains("STDOUT-ONLY-TEXT"), "{err}");

    // With no plan to say what is sensitive, stderr is shown as the engine wrote it.
    let err = plan_error(
        scripted_engine(
            tmp.path(),
            &trace,
            "echo 'Error: Invalid reference' >&2; exit 1",
            ":",
        ),
        tmp.path(),
    )
    .await
    .to_string();
    assert!(err.ends_with("Error: Invalid reference"), "{err}");
}

/// Text around a plan may quote its values (a plan starts with its variables), so none of
/// output that is not JSON is shown: only the command and the size.
#[cfg(unix)]
#[tokio::test]
async fn show_output_that_is_not_json_names_the_command_and_its_size_and_shows_none_of_it() {
    let tmp = TempDir::new().expect("tempdir");
    let trace = tmp.path().join("trace.log");
    let plan_line = plan_with_secret("WRAPPED-SECRET-VALUE");

    for (show, printed) in [
        // A banner line before the plan.
        (
            format!("echo 'wrapper: banner'; echo '{plan_line}'"),
            format!("wrapper: banner\n{plan_line}\n"),
        ),
        // Text before the plan on the same line.
        (
            format!("echo 'wrapper: {plan_line}'"),
            format!("wrapper: {plan_line}\n"),
        ),
        // The plan, then trailing text.
        (
            format!("echo '{plan_line}'; echo 'trailing text'"),
            format!("{plan_line}\ntrailing text\n"),
        ),
    ] {
        let err = plan_error(scripted_engine(tmp.path(), &trace, ":", &show), tmp.path()).await;
        assert!(matches!(err, CloudError::IacOutputNotJson { .. }), "{err}");
        assert_eq!(
            err.to_string(),
            format!(
                "`tofu show -json` printed {} bytes that are not JSON. A wrapper script around \
                 the engine may be adding text to its output",
                printed.len()
            )
        );
    }
}

/// A run stopped through `with_stop` fails with `IacStopped` naming the command, kills the
/// engine and everything it started, and says whether a plan file was made: stopped in
/// `plan`, the file and its directory are deleted; stopped in `init`, there was none.
#[cfg(unix)]
#[tokio::test]
async fn stopping_a_run_kills_the_engine_group_and_says_whether_a_plan_file_was_made() {
    for (hang_in, command, plan_file) in [
        ("plan", "tofu plan", StoppedPlanFile::Deleted),
        ("init", "tofu init", StoppedPlanFile::NotMade),
    ] {
        let tmp = TempDir::new().expect("tempdir");
        let ws = tmp.path().join("ws");
        fs::create_dir_all(&ws).unwrap();
        let state = tmp.path();
        let tofu = tmp.path().join("tofu");
        write_executable_script(
            &tofu,
            &format!(
                r#"#!/bin/sh
case "$1" in
  version) echo "OpenTofu v1.13.11" ;;
  {hang_in})
    for arg in "$@"; do
      case "$arg" in -out=*) echo "${{arg#-out=}}" > "{dir}/plan.path" ;; esac
    done
    sleep 30 &
    echo $! > "{dir}/child.pid"
    echo $$ > "{dir}/engine.pid"
    wait ;;
esac
"#,
                dir = state.display()
            ),
        );
        let (stop, stop_rx) = tokio::sync::watch::channel(false);
        let driver = IacWorkspaceDriver::new(IacEngineKind::OpenTofu, &tofu, &ws)
            .unwrap()
            .with_stop(stop_rx);
        let run = tokio::spawn(async move { driver.plan_json().await });
        let engine_pid = state.join("engine.pid");
        for _ in 0..400 {
            if engine_pid.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let engine = fs::read_to_string(&engine_pid).expect("the engine started");
        let child = fs::read_to_string(state.join("child.pid")).unwrap();

        stop.send(true).unwrap();
        let err = run.await.unwrap().expect_err("a stopped run fails");
        // The engine has exited by the time `plan_json` returns. This does not reliably catch
        // a missing wait in `ProcessGroupKiller::stop`: without it, tokio also reaps the
        // engine when its handle is dropped, if the kill has landed by then.
        assert!(
            !process_exists(engine.trim()),
            "{hang_in}: engine not reaped"
        );
        match err {
            CloudError::IacStopped {
                command: c,
                plan_file: f,
            } => {
                assert_eq!(c, command);
                assert_eq!(f, plan_file);
            }
            other => panic!("{hang_in}: {other}"),
        }
        if hang_in == "plan" {
            let path = fs::read_to_string(state.join("plan.path")).unwrap();
            let path = Path::new(path.trim());
            assert!(
                !path.parent().unwrap().exists(),
                "the plan directory is left"
            );
        }
        assert!(process_gone(child.trim()).await, "the engine's child runs");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn init_only_reads_an_existing_lock_file_and_gets_the_backend_config_in_order() {
    let tmp = TempDir::new().expect("tempdir");
    // An `=` in the repository's path must not reach the engine: files are passed relative
    // to the module directory.
    let repo = tmp.path().join("env=prod");
    let ws_dir = repo.join("workspace");
    fs::create_dir_all(&ws_dir).unwrap();
    fs::write(repo.join("backend.hcl"), "").unwrap();
    let trace_log = tmp.path().join("trace.log");
    let tofu = tmp.path().join("tofu");
    write_executable_script(
        &tofu,
        &stand_in_engine_script(&trace_log, "OpenTofu v1.13.11"),
    );
    let driver = || {
        IacWorkspaceDriver::new(IacEngineKind::OpenTofu, &tofu, &ws_dir)
            .unwrap()
            .with_backend_config(BackendConfig::parse("backend.hcl", &repo))
            .unwrap()
            .with_backend_config(BackendConfig::parse("bucket=state-bucket", &repo))
            .unwrap()
    };
    let init_line = || {
        fs::read_to_string(&trace_log)
            .unwrap()
            .lines()
            .filter_map(|l| l.strip_prefix("CMD:"))
            .rfind(|l| l.starts_with("init"))
            .unwrap()
            .to_string()
    };
    let backend_args = "-backend-config=../backend.hcl -backend-config=bucket=state-bucket";

    // No lock file: `init` may create one.
    assert!(!driver().has_lock_file());
    driver().plan_json().await.expect("plan");
    assert_eq!(
        init_line(),
        format!("init -input=false -no-color {backend_args}")
    );

    // With one, `init` must not change it.
    fs::write(ws_dir.join(".terraform.lock.hcl"), "").unwrap();
    assert!(driver().has_lock_file());
    driver().plan_json().await.expect("plan");
    assert_eq!(
        init_line(),
        format!("init -input=false -no-color -lockfile=readonly {backend_args}")
    );
    // Backend settings go to `init` only.
    let trace = fs::read_to_string(&trace_log).unwrap();
    assert!(
        trace
            .lines()
            .filter(|l| l.starts_with("CMD:plan") || l.starts_with("CMD:show"))
            .all(|l| !l.contains("backend")),
        "{trace}"
    );

    // A file whose path from the module directory still has an `=` would be read as a
    // setting, so it is refused; so is a missing file.
    let elsewhere = tmp.path().join("team=ops");
    fs::create_dir_all(&elsewhere).unwrap();
    fs::write(elsewhere.join("b.hcl"), "").unwrap();
    for (value, message) in [
        (
            "b.hcl",
            "its path from the module directory, `../../team=ops/b.hcl`, contains `=`",
        ),
        ("missing.hcl", "is not a file"),
    ] {
        let err = IacWorkspaceDriver::new(IacEngineKind::OpenTofu, &tofu, &ws_dir)
            .unwrap()
            .with_backend_config(BackendConfig::parse(value, &elsewhere))
            .expect_err("refused");
        assert!(matches!(err, CloudError::IacBackendConfig(_)), "{err}");
        assert!(err.to_string().contains(message), "{err}");
    }
}

#[test]
fn terraform_lockfile_parser_and_pre_decompression_sha256_archive_verifier() {
    let tmp = TempDir::new().expect("tempdir");

    let provider_payload = b"#!/bin/sh\necho provider-aws-v5.80.0\n";
    let valid_archive = build_ustar_gzip_archive(&[
        ArchiveEntryInput::regular_file(
            "terraform-provider-aws_v5.80.0_x5",
            provider_payload.to_vec(),
            true,
        ),
        ArchiveEntryInput::regular_file("LICENSE.txt", b"MPL-2.0\n".to_vec(), false),
    ])
    .expect("build valid UStar .tar.gz");
    let archive_sha256 = sha256_hex(&valid_archive);

    let other_sha = "b".repeat(64);
    let lock_hcl = format!(
        r#"
# This file is maintained automatically by "tofu init".
/* Multi-line lockfile header comment */
provider "registry.opentofu.org/hashicorp/aws" {{
  version     = "5.80.0"
  constraints = "~> 5.0"
  hashes = [
    "h1:placeholderBase64HashValue1234567890=",
    "zh:{archive_sha256}",
    "zh:{other_sha}",
  ]
}}

provider "registry.opentofu.org/hashicorp/random" {{
  version = "3.6.3"
  hashes = [
    "zh:{other_sha}"
  ]
}}
"#
    );

    let lockfile = parse_terraform_lock_hcl(&lock_hcl).expect("parse valid .terraform.lock.hcl");
    assert_eq!(lockfile.providers.len(), 2);

    let aws_lock = lockfile
        .provider("registry.opentofu.org/hashicorp/aws")
        .expect("aws provider present");
    assert_eq!(aws_lock.version, "5.80.0");
    assert_eq!(aws_lock.constraints.as_deref(), Some("~> 5.0"));
    assert_eq!(aws_lock.zh_sha256_hex.len(), 2);
    assert_eq!(aws_lock.h1_hashes.len(), 1);

    let verified_hex = verify_provider_archive_sha256(&valid_archive, aws_lock)
        .expect("zh: SHA-256 matches archive");
    assert_eq!(verified_hex, archive_sha256);

    let unpack_dir = tmp.path().join("plugins/aws");
    let extracted =
        safe_unpack_gzip_tar_or_entries(&valid_archive, &unpack_dir, Some(aws_lock)).unwrap();
    assert_eq!(extracted.len(), 2);
    assert_eq!(
        fs::read(unpack_dir.join("terraform-provider-aws_v5.80.0_x5")).unwrap(),
        provider_payload
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(unpack_dir.join("terraform-provider-aws_v5.80.0_x5"))
            .unwrap()
            .permissions()
            .mode();
        assert_ne!(mode & 0o111, 0, "provider binary must remain executable");
    }

    // Tampered archive must fail BEFORE decompression and create zero output directories!
    let mut tampered = valid_archive.clone();
    let last_idx = tampered.len() - 1;
    tampered[last_idx] ^= 0xFF;
    let tampered_dest = tmp.path().join("tampered-out");
    let tamper_err =
        safe_unpack_gzip_tar_or_entries(&tampered, &tampered_dest, Some(aws_lock)).unwrap_err();
    assert!(matches!(tamper_err, CloudError::ArchiveVerification { .. }));
    assert!(!tampered_dest.exists());

    // Malformed lockfiles must fail closed.
    for bad_lock in [
        "",
        r#"provider "../traversal/aws" { version = "1.0.0" hashes = ["zh:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"] }"#,
        r#"provider "registry.opentofu.org/hashicorp/aws" { version = "1.0.0" hashes = ["zh:short"] }"#,
        r#"provider "registry.opentofu.org/hashicorp/aws" { version = "1.0.0" hashes = [] }"#,
    ] {
        assert!(parse_terraform_lock_hcl(bad_lock).is_err());
    }
}

#[test]
fn safe_unpack_rejects_128mib_gzip_bombs_traversal_leading_slash_nul_symlinks_and_hardlinks() {
    let tmp = TempDir::new().expect("tempdir");

    // 1. Construct a >128 MiB (129 MiB) zero-filled gzip bomb (~130 KiB compressed) with a matching `zh:` hash!
    let bomb_uncompressed_len = (MAX_PROVIDER_ARCHIVE_DECOMPRESSED_BYTES as usize) + (1024 * 1024);
    let mut gz = GzEncoder::new(Vec::new(), Compression::fast());
    let zero_chunk = vec![0u8; 1024 * 1024];
    for _ in 0..(bomb_uncompressed_len / zero_chunk.len()) {
        gz.write_all(&zero_chunk).expect("compress chunk");
    }
    let bomb_gzip = gz.finish().expect("finish gzip bomb");
    assert!(
        bomb_gzip.len() < 1024 * 1024,
        "compressed gzip bomb is tiny ({} bytes) despite 129 MiB uncompressed size",
        bomb_gzip.len()
    );

    let bomb_sha = sha256_hex(&bomb_gzip);
    let bomb_lock = LockedProvider {
        address: "registry.opentofu.org/evil/bomb".to_string(),
        version: "1.0.0".to_string(),
        constraints: None,
        hashes: vec![format!("zh:{bomb_sha}")],
        zh_sha256_hex: vec![bomb_sha],
        h1_hashes: Vec::new(),
    };

    let bomb_dest = tmp.path().join("bomb-dest");
    let bomb_err = safe_unpack_gzip_tar_or_entries(&bomb_gzip, &bomb_dest, Some(&bomb_lock))
        .expect_err("129 MiB gzip bomb must be rejected at 128 MiB cap");
    assert!(
        matches!(bomb_err, CloudError::ArchiveVerification { ref reason } if reason.contains("128 MiB")),
        "unexpected error: {bomb_err:?}"
    );
    assert!(!bomb_dest.exists());

    // 2. Reject `..` traversal, leading `/`, symlink ('2'), and hardlink ('1') tar entries.
    let malicious_cases = vec![
        (
            "dotdot-traversal",
            vec![ArchiveEntryInput::regular_file(
                "../../escaped.sh",
                b"pwn".to_vec(),
                true,
            )],
        ),
        (
            "nested-dotdot",
            vec![ArchiveEntryInput::regular_file(
                "plugins/../../../escaped.sh",
                b"pwn".to_vec(),
                false,
            )],
        ),
        (
            "leading-slash",
            vec![ArchiveEntryInput::regular_file(
                "/etc/cron.d/pwn",
                b"pwn".to_vec(),
                false,
            )],
        ),
        (
            "symlink-entry",
            vec![ArchiveEntryInput::symlink_entry(
                "provider-link",
                "/etc/passwd",
            )],
        ),
        (
            "hardlink-entry",
            vec![ArchiveEntryInput::hardlink_entry(
                "provider-hardlink",
                "/etc/shadow",
            )],
        ),
    ];

    for (label, entries) in malicious_cases {
        let archive = build_ustar_gzip_archive(&entries).expect("encode malicious test tar.gz");
        let dest = tmp.path().join(format!("malicious-{label}"));
        let err = safe_unpack_gzip_tar_or_entries(&archive, &dest, None)
            .expect_err("malicious tar entry must be rejected");
        assert!(
            matches!(err, CloudError::UnsafePath { .. }),
            "case `{label}` expected UnsafePath, got {err:?}"
        );
        assert!(
            !dest.exists(),
            "case `{label}` must fail preflight before creating destination directory"
        );
    }

    // 3. Reject embedded NUL byte (`safe\0../evil`) inside raw 512-byte tar name field.
    let mut raw_tar = vec![0u8; 1536];
    let header = &mut raw_tar[..512];
    let sneaky_name = b"safe\0../evil";
    header[..sneaky_name.len()].copy_from_slice(sneaky_name);
    header[100..107].copy_from_slice(b"0000644");
    header[108..115].copy_from_slice(b"0000000");
    header[116..123].copy_from_slice(b"0000000");
    header[124..135].copy_from_slice(b"00000000000");
    header[136..147].copy_from_slice(b"00000000000");
    header[148..156].fill(b' ');
    header[156] = b'0';
    header[257..263].copy_from_slice(b"ustar\0");
    header[263..265].copy_from_slice(b"00");
    let csum: u32 = header.iter().map(|&b| u32::from(b)).sum();
    let csum_oct = format!("{csum:06o}");
    header[148..154].copy_from_slice(csum_oct.as_bytes());
    header[154] = 0;
    header[155] = b' ';

    let mut nul_gz = GzEncoder::new(Vec::new(), Compression::fast());
    nul_gz.write_all(&raw_tar).unwrap();
    let nul_archive = nul_gz.finish().unwrap();

    let nul_dest = tmp.path().join("nul-dest");
    let nul_err = safe_unpack_gzip_tar_or_entries(&nul_archive, &nul_dest, None).unwrap_err();
    assert!(matches!(nul_err, CloudError::UnsafePath { .. }));
    assert!(!nul_dest.exists());
}
