//! Integration tests for `mf_cloud::iac_driver`:
//! - `IacWorkspaceDriver` against a stand-in engine script, which proves only what the driver
//!   itself does: the arguments of each command (var files included), which environment
//!   variables reach the engine, the plan file kept out of the workspace, the engine identity
//!   check, symlinked workspace rejection and the timeout. What an engine does with a plan is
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
    verify_provider_archive_sha256, ArchiveEntryInput, CloudError, IacEngineKind,
    IacWorkspaceDriver, LockedProvider, MAX_PROVIDER_ARCHIVE_DECOMPRESSED_BYTES,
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
      case "$arg" in -out=*) printf 'TFPLAN' > "${{arg#-out=}}" ;; esac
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
async fn driver_rejects_symlinked_workspace_and_times_out_a_hung_engine() {
    let tmp = TempDir::new().expect("tempdir");
    let ws_dir = tmp.path().join("workspace");
    fs::create_dir_all(&ws_dir).unwrap();
    let tofu = tmp.path().join("tofu");
    write_executable_script(&tofu, "#!/bin/sh\nsleep 5\n");

    let symlink_ws = tmp.path().join("symlink-ws");
    std::os::unix::fs::symlink(&ws_dir, &symlink_ws).expect("symlink ws");
    let sym_err = IacWorkspaceDriver::new(IacEngineKind::OpenTofu, &tofu, &symlink_ws)
        .expect_err("symlinked workspace must be rejected");
    assert!(matches!(sym_err, CloudError::UnsafePath { .. }));

    let timeout_err = IacWorkspaceDriver::new(IacEngineKind::OpenTofu, &tofu, &ws_dir)
        .unwrap()
        .with_timeout(Duration::from_millis(60))
        .plan_json()
        .await
        .expect_err("hung engine must time out");
    assert!(matches!(timeout_err, CloudError::IacCommandTimeout { .. }));
    assert_eq!(
        timeout_err.to_string(),
        "`tofu version` did not finish within 60ms and was stopped. Raise the limit with \
         `--timeout` or `timeout` under [iac] in makefast.toml"
    );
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
