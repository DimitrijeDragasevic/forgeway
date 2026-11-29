//! Production integration & security tests for `mf_cloud::iac_driver`:
//! - Live `IacWorkspaceDriver` subprocess execution (`init`, `validate`, `plan`, `show -json`),
//!   scrubbed environment verification, symlinked workspace rejection, and wall-clock timeout.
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
    build_ustar_gzip_archive, discover_iac_binary, parse_terraform_lock_hcl,
    safe_unpack_gzip_tar_or_entries, verify_provider_archive_sha256, ArchiveEntryInput, CloudError,
    IacEngineKind, IacWorkspaceDriver, LockedProvider, MAX_PROVIDER_ARCHIVE_DECOMPRESSED_BYTES,
};
use mf_protocol::sha256_hex;
use serde_json::Value;
use tempfile::TempDir;

#[cfg(unix)]
fn write_executable_script(path: &Path, content: &str) {
    use std::os::unix::fs::PermissionsExt;
    fs::write(path, content.as_bytes()).expect("write script");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod +x");
}

#[cfg(unix)]
#[tokio::test]
async fn iac_workspace_driver_executes_pipeline_scrubs_env_rejects_symlinks_and_enforces_timeout() {
    let tmp = TempDir::new().expect("tempdir");
    let bin_dir = tmp.path().join("bin");
    let ws_dir = tmp.path().join("workspace");
    fs::create_dir_all(&bin_dir).expect("mkdir bin");
    fs::create_dir_all(&ws_dir).expect("mkdir ws");

    fs::write(
        ws_dir.join("main.tf"),
        "resource \"aws_s3_bucket\" \"logs\" {\n  bucket = \"mf-prod-logs\"\n}\n",
    )
    .expect("write main.tf");

    let trace_log = tmp.path().join("tofu-invocations.log");
    let mock_tofu = bin_dir.join("tofu");
    let mock_terraform = bin_dir.join("terraform");

    let script = format!(
        r#"#!/bin/sh
set -eu
TRACE_FILE="{trace}"
echo "CMD:$*" >> "$TRACE_FILE"
echo "ENV:TF_IN_AUTOMATION=${{TF_IN_AUTOMATION:-}}:CHECKPOINT_DISABLE=${{CHECKPOINT_DISABLE:-}}:TF_VAR_region=${{TF_VAR_region:-}}:LD_PRELOAD=${{LD_PRELOAD:-}}:CARGO_PKG_NAME=${{CARGO_PKG_NAME:-}}" >> "$TRACE_FILE"

SUBCMD="${{1:-}}"
case "$SUBCMD" in
  init)
    mkdir -p .terraform
    echo "initialized" > .terraform/init.marker
    echo "OpenTofu initialized in offline backend=false mode"
    ;;
  validate)
    printf '%s\n' '{{"format_version":"1.0","valid":true,"error_count":0,"warning_count":0,"diagnostics":[]}}'
    ;;
  plan)
    OUT_PATH=""
    for arg in "$@"; do
      case "$arg" in
        -out=*) OUT_PATH="${{arg#-out=}}" ;;
      esac
    done
    if [ -z "$OUT_PATH" ]; then
      echo "missing -out flag" >&2
      exit 2
    fi
    printf 'TFPLAN-BINARY-V1' > "$OUT_PATH"
    echo "Saved plan to $OUT_PATH"
    ;;
  show)
    PLAN_FILE="${{4:-}}"
    if [ ! -f "$PLAN_FILE" ]; then
      echo "missing plan file $PLAN_FILE" >&2
      exit 3
    fi
    printf '%s\n' '{{"format_version":"1.2","terraform_version":"1.8.5","resource_changes":[{{"address":"aws_s3_bucket.logs","type":"aws_s3_bucket","change":{{"actions":["create"],"before":null,"after":{{"bucket":"mf-prod-logs"}}}}}}]}}'
    ;;
  *)
    echo "unexpected subcommand $SUBCMD" >&2
    exit 1
    ;;
esac
"#,
        trace = trace_log.display()
    );

    write_executable_script(&mock_tofu, &script);
    write_executable_script(&mock_terraform, "#!/bin/sh\nexit 0\n");

    // Verify binary discovery for explicit OpenTofu and Terraform paths.
    let (disc_tofu, disc_tofu_path) =
        discover_iac_binary(Some(IacEngineKind::OpenTofu), Some(&mock_tofu)).unwrap();
    assert_eq!(disc_tofu, IacEngineKind::OpenTofu);
    assert_eq!(disc_tofu_path, mock_tofu);

    let (disc_tf, _) = discover_iac_binary(None, Some(&mock_terraform)).unwrap();
    assert_eq!(disc_tf, IacEngineKind::Terraform);

    // Note: during `cargo test`, `CARGO_PKG_NAME` is present in the parent process env;
    // verify `IacWorkspaceDriver` scrubs `CARGO_PKG_NAME` and blocks `LD_PRELOAD` injection!
    assert!(std::env::var_os("CARGO_PKG_NAME").is_some());

    let driver =
        IacWorkspaceDriver::discover(&ws_dir, Some(IacEngineKind::OpenTofu), Some(&mock_tofu))
            .expect("construct IacWorkspaceDriver")
            .with_env("TF_VAR_region", "us-east-1")
            .with_env("LD_PRELOAD", "/tmp/hijack.so")
            .with_timeout(Duration::from_secs(10));

    assert_eq!(driver.engine(), IacEngineKind::OpenTofu);
    assert_eq!(driver.working_dir(), ws_dir.as_path());

    let pipeline = driver
        .run_full_plan_pipeline()
        .await
        .expect("full init -> validate -> plan -> show pipeline succeeds");
    assert_eq!(pipeline.engine, IacEngineKind::OpenTofu);
    assert!(pipeline.validation.valid);
    assert_eq!(pipeline.validation.error_count, 0);

    let plan_val: Value = serde_json::from_str(&pipeline.plan_json).expect("valid plan JSON");
    assert_eq!(plan_val["format_version"], "1.2");
    assert_eq!(
        plan_val["resource_changes"][0]["address"],
        "aws_s3_bucket.logs"
    );

    let trace = fs::read_to_string(&trace_log).expect("read invocation trace");
    assert!(trace.contains("CMD:init -backend=false -input=false -no-color"));
    assert!(trace.contains("CMD:validate -json -no-color"));
    assert!(trace.contains("plan -input=false -lock=false -no-color -out="));
    assert!(trace.contains("show -json -no-color "));
    assert!(trace.contains(
        "ENV:TF_IN_AUTOMATION=1:CHECKPOINT_DISABLE=1:TF_VAR_region=us-east-1:LD_PRELOAD=:CARGO_PKG_NAME="
    ));

    // Reject symlinked workspace directory.
    let symlink_ws = tmp.path().join("symlink-ws");
    std::os::unix::fs::symlink(&ws_dir, &symlink_ws).expect("symlink ws");
    let sym_err = IacWorkspaceDriver::new(IacEngineKind::OpenTofu, &mock_tofu, &symlink_ws)
        .expect_err("symlinked workspace must be rejected");
    assert!(matches!(sym_err, CloudError::UnsafePath { .. }));

    // Enforce wall-clock timeout on hung IaC subprocess.
    let slow_tofu = bin_dir.join("slow-tofu");
    write_executable_script(&slow_tofu, "#!/bin/sh\nsleep 5\n");
    let slow_driver = IacWorkspaceDriver::new(IacEngineKind::OpenTofu, &slow_tofu, &ws_dir)
        .unwrap()
        .with_timeout(Duration::from_millis(60));
    let timeout_err = slow_driver
        .init()
        .await
        .expect_err("hung tofu init must time out");
    assert!(matches!(timeout_err, CloudError::IacCommandTimeout { .. }));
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
