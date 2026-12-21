//! Integration verification suite for `mf-runner` Recorded Workflow Replay & Isolation
//! Runtime Driver (`Subsystem 5`, `product-plan.md §3.5 & §7 Slice 3`):
//! 1. `PinnedImageDigest` (`sha256:<64hex>`) and `IsolationRuntimeSpec` validation.
//! 2. Recording a multi-step cloud workflow run (`CloudHypervisor`) with `inputs`, `safe_env`,
//!    `SecretReference`s, and `cache_entries`, verifying **zero** raw secret plaintext is written
//!    to the persisted `RecordedWorkflowBundle` JSON!
//! 3. Replaying the recorded bundle in a completely clean laptop directory (`MacosSeatbelt` on
//!    macOS) and verifying `100%` deterministic workspace output & SLSA v1.0 provenance parity,
//!    including mid-job CoW step-snapshot resume (`resume_step = Some(1)`).

use std::collections::BTreeMap;
use std::fs;

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use mf_gate::ReceiptSigner;
use mf_protocol::sha256_hex;
#[cfg(target_os = "macos")]
use mf_runner::detect_preferred_local_runtime;
use mf_runner::{
    record_workflow_job_run, replay_recorded_workflow_job, verify_slsa_provenance,
    IsolationRuntimeKind, IsolationRuntimeSpec, PinnedImageDigest, RecordedWorkflowBundle,
    RunnerError, SecretReference, SlsaInTotoStatement, WorkflowRecordRequest,
    SLSA_PROVENANCE_V1_TYPE,
};

#[test]
fn validates_pinned_image_digest_and_isolation_runtime_spec() {
    let digest = PinnedImageDigest::parse(
        "sha256:A3F5C8D9E0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456",
    )
    .expect("valid sha256 digest");
    assert_eq!(
        digest.as_str(),
        "sha256:a3f5c8d9e0123456789abcdef0123456789abcdef0123456789abcdef0123456"
    );

    // Reject mutable tags, truncated hashes, and non-hex characters.
    for invalid in [
        "ubuntu:latest",
        "ghcr.io/makefast/runner:v1.0.0",
        "sha256:short",
        "sha512:a3f5c8d9e0123456789abcdef0123456789abcdef0123456789abcdef0123456",
        "sha256:zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz",
    ] {
        assert!(
            matches!(
                PinnedImageDigest::parse(invalid),
                Err(RunnerError::InvalidRuntimeSpec(_))
            ),
            "expected `{invalid}` to be rejected"
        );
    }

    assert!(IsolationRuntimeSpec::new(
        IsolationRuntimeKind::CloudHypervisor,
        digest.clone(),
        0,
        4096,
        true,
    )
    .is_err());

    assert!(IsolationRuntimeSpec::new(
        IsolationRuntimeKind::CloudHypervisor,
        digest.clone(),
        4,
        32,
        true,
    )
    .is_err());

    let valid_spec =
        IsolationRuntimeSpec::new(IsolationRuntimeKind::CloudHypervisor, digest, 4, 8192, true)
            .expect("valid IsolationRuntimeSpec");
    assert!(valid_spec.network_sealed);

    #[cfg(target_os = "macos")]
    assert_eq!(
        detect_preferred_local_runtime(),
        IsolationRuntimeKind::MacosSeatbelt
    );
}

#[tokio::test]
async fn records_workflow_scrubs_raw_secrets_and_replays_with_100_pct_deterministic_and_slsa_parity(
) {
    let temp = tempfile::tempdir().expect("tempdir");
    let cloud_workspace = temp.path().join("cloud-workspace");
    let cloud_snapshots = temp.path().join("cloud-snapshots");
    let bundle_path = temp.path().join("recordings/build-bundle.json");
    let laptop_workspace = temp.path().join("laptop-clean-replay");
    let laptop_snapshots = temp.path().join("laptop-snapshots");

    let image_digest = PinnedImageDigest::from_manifest_bytes(b"makefast-runner-rootfs-2026-11");
    let cloud_runtime = IsolationRuntimeSpec::new(
        IsolationRuntimeKind::CloudHypervisor,
        image_digest.clone(),
        4,
        8192,
        true,
    )
    .expect("cloud runtime spec");

    let raw_signing_secret = "super-secret-prod-signing-key-DO-NOT-PERSIST-998877";
    let raw_stripe_secret = "sk_live_51MakefastSecretDoNotWriteToBundleJson";
    let raw_aws_secret = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY";
    let raw_gh_token = "ghp_1234567890abcdefghijklmnopqrstuvwx";

    let workflow_yaml = r#"
name: Release Deterministic Bundle
env:
  PIPELINE_STAGE: deterministic-ci
jobs:
  release-bundle:
    runs-on: ubuntu-latest
    steps:
      - id: stage-1
        name: Materialize release metadata from inputs and cache
        run: |
          if [ -n "${AWS_SECRET_ACCESS_KEY:-}" ] || [ -n "${PROD_SIGNING_SECRET:-}" ] || [ -n "${STRIPE_API_SECRET:-}" ]; then
            echo "RAW SECRET LEAKED INTO STEP ENV" >&2
            exit 91
          fi
          mkdir -p dist
          cat "$MAKEFAST_CACHE_DIR/deps-lock-v1" > dist/deps.lock
          printf "channel=${{ inputs.release_channel }}\narch=${{ inputs.target_arch }}\nversion=${{ env.APP_VERSION }}\nstage=${{ env.PIPELINE_STAGE }}\nsha=${{ github.sha }}\nimage=${{ env.MAKEFAST_IMAGE_DIGEST }}\n" > dist/manifest.txt
      - id: stage-2
        name: Compute deterministic package checksum
        if: ${{ steps.stage-1.outcome == 'success' && inputs.release_channel == 'production' }}
        run: |
          cat dist/deps.lock dist/manifest.txt > dist/release-package.bundle
          echo "READY:${{ inputs.target_arch }}" > dist/status.txt
      - id: stage-3
        name: Optional canary hook
        if: ${{ inputs.release_channel == 'canary' }}
        run: |
          echo "canary-only" > dist/canary.txt
"#;

    let inputs = BTreeMap::from([
        ("release_channel".to_string(), "production".to_string()),
        (
            "target_arch".to_string(),
            "aarch64-unknown-linux-musl".to_string(),
        ),
    ]);
    let env = BTreeMap::from([
        ("APP_VERSION".to_string(), "1.4.2".to_string()),
        (
            "AWS_SECRET_ACCESS_KEY".to_string(),
            raw_aws_secret.to_string(),
        ),
        ("GITHUB_TOKEN".to_string(), raw_gh_token.to_string()),
    ]);
    let secrets = BTreeMap::from([
        (
            "PROD_SIGNING_SECRET".to_string(),
            raw_signing_secret.to_string(),
        ),
        (
            "STRIPE_API_SECRET".to_string(),
            raw_stripe_secret.to_string(),
        ),
    ]);
    let cache_entries = BTreeMap::from([(
        "deps-lock-v1".to_string(),
        "serde=1.0.215\ntokio=1.41.1\n".to_string(),
    )]);

    let signer = ReceiptSigner::from_seed_bytes([0x55u8; 32]);
    let commit_sha = "9f8e7d6c5b4a3210fedcba9876543210abcdef12";

    let (initial_report, bundle) = record_workflow_job_run(
        &WorkflowRecordRequest {
            workflow_yaml: workflow_yaml.to_string(),
            job_id: "release-bundle".to_string(),
            commit_sha: commit_sha.to_string(),
            runtime: cloud_runtime,
            inputs: inputs.clone(),
            env,
            secrets,
            cache_entries,
            workspace_dir: cloud_workspace.clone(),
            snapshot_root: cloud_snapshots,
        },
        Some(&signer),
    )
    .await
    .expect("record cloud workflow run");

    assert!(initial_report.passed);
    assert_eq!(initial_report.steps.len(), 3);
    assert_eq!(initial_report.steps[0].outcome, "success");
    assert_eq!(initial_report.steps[1].outcome, "success");
    assert_eq!(initial_report.steps[2].outcome, "skipped");

    // Persist bundle to JSON file and verify ZERO raw secrets appear anywhere on disk!
    bundle
        .save_to_file(&bundle_path)
        .expect("save RecordedWorkflowBundle");
    let raw_bundle_json = fs::read_to_string(&bundle_path).expect("read bundle JSON");

    for forbidden_secret in [
        raw_signing_secret,
        raw_stripe_secret,
        raw_aws_secret,
        raw_gh_token,
    ] {
        assert!(
            !raw_bundle_json.contains(forbidden_secret),
            "RecordedWorkflowBundle JSON leaked raw secret `{forbidden_secret}`!"
        );
    }

    let loaded_bundle =
        RecordedWorkflowBundle::load_from_file(&bundle_path).expect("load RecordedWorkflowBundle");
    assert_eq!(loaded_bundle.runtime.pinned_image_digest, image_digest);
    assert_eq!(
        loaded_bundle
            .safe_env
            .get("APP_VERSION")
            .map(String::as_str),
        Some("1.4.2")
    );
    assert!(!loaded_bundle.safe_env.contains_key("AWS_SECRET_ACCESS_KEY"));
    assert!(!loaded_bundle.safe_env.contains_key("GITHUB_TOKEN"));
    assert_eq!(
        loaded_bundle.secret_refs,
        vec![
            SecretReference {
                name: "AWS_SECRET_ACCESS_KEY".to_string(),
                value_sha256: sha256_hex(raw_aws_secret.as_bytes()),
            },
            SecretReference {
                name: "GITHUB_TOKEN".to_string(),
                value_sha256: sha256_hex(raw_gh_token.as_bytes()),
            },
            SecretReference {
                name: "PROD_SIGNING_SECRET".to_string(),
                value_sha256: sha256_hex(raw_signing_secret.as_bytes()),
            },
            SecretReference {
                name: "STRIPE_API_SECRET".to_string(),
                value_sha256: sha256_hex(raw_stripe_secret.as_bytes()),
            },
        ]
    );

    // Replay the recorded cloud bundle in a completely clean local directory!
    let replay_verification = replay_recorded_workflow_job(
        &loaded_bundle,
        &laptop_workspace,
        &laptop_snapshots,
        None,
        Some(&signer),
    )
    .await
    .expect("replay recorded workflow job");

    assert!(replay_verification.step_count_matched);
    assert!(replay_verification.step_outcomes_matched);
    assert!(replay_verification.workspace_digest_matched);
    assert!(replay_verification.slsa_subject_digest_matched);
    assert!(replay_verification.deterministic_match);
    assert_eq!(
        replay_verification.recorded_workspace_sha256,
        replay_verification.replay_workspace_sha256
    );
    assert_eq!(
        replay_verification.recorded_runtime,
        IsolationRuntimeKind::CloudHypervisor
    );
    #[cfg(target_os = "macos")]
    assert_eq!(
        replay_verification.replay_runtime,
        IsolationRuntimeKind::MacosSeatbelt
    );

    // Verify 100% byte-identical workspace artifacts between cloud run and local replay.
    for rel_file in [
        "dist/deps.lock",
        "dist/manifest.txt",
        "dist/release-package.bundle",
        "dist/status.txt",
    ] {
        let cloud_bytes = fs::read(cloud_workspace.join(rel_file)).expect("read cloud file");
        let laptop_bytes = fs::read(laptop_workspace.join(rel_file)).expect("read laptop file");
        assert_eq!(
            cloud_bytes, laptop_bytes,
            "mismatch in replayed artifact `{rel_file}`"
        );
    }
    assert!(!laptop_workspace.join("dist/canary.txt").exists());

    // Verify SLSA v1.0 cryptographic signatures AND provenance subject/dependency digest parity!
    let cloud_dsse = loaded_bundle
        .initial_report
        .slsa_provenance_dsse
        .as_ref()
        .expect("cloud SLSA DSSE");
    let replay_dsse = replay_verification
        .replay_report
        .slsa_provenance_dsse
        .as_ref()
        .expect("replay SLSA DSSE");
    assert!(verify_slsa_provenance(cloud_dsse, &signer.public_key_hex()).unwrap());
    assert!(verify_slsa_provenance(replay_dsse, &signer.public_key_hex()).unwrap());

    let cloud_stmt: SlsaInTotoStatement =
        serde_json::from_slice(&BASE64_STANDARD.decode(&cloud_dsse.payload_base64).unwrap())
            .unwrap();
    let replay_stmt: SlsaInTotoStatement =
        serde_json::from_slice(&BASE64_STANDARD.decode(&replay_dsse.payload_base64).unwrap())
            .unwrap();
    assert_eq!(cloud_stmt.predicate_type, SLSA_PROVENANCE_V1_TYPE);
    assert_eq!(replay_stmt.predicate_type, SLSA_PROVENANCE_V1_TYPE);
    assert_eq!(cloud_stmt.subject[0].name, replay_stmt.subject[0].name);
    assert_eq!(cloud_stmt.subject[0].digest, replay_stmt.subject[0].digest);
    assert_eq!(
        cloud_stmt.predicate.build_definition.resolved_dependencies[0].digest,
        replay_stmt.predicate.build_definition.resolved_dependencies[0].digest
    );

    // Also verify resuming replay mid-job from step 1 (`resume_step = Some(1)`) restores
    // `step-0` snapshot cleanly and reproduces identical workspace & SLSA subject digests!
    fs::write(
        laptop_workspace.join("dist/release-package.bundle"),
        b"corrupted-local-edit",
    )
    .unwrap();
    fs::write(laptop_workspace.join("stray.tmp"), b"noise").unwrap();

    let resumed_verification = replay_recorded_workflow_job(
        &loaded_bundle,
        &laptop_workspace,
        &laptop_snapshots,
        Some(1),
        Some(&signer),
    )
    .await
    .expect("resumed replay from step 1");

    assert_eq!(resumed_verification.resumed_from_step, Some(1));
    assert!(resumed_verification.step_count_matched);
    assert!(resumed_verification.step_outcomes_matched);
    assert!(resumed_verification.workspace_digest_matched);
    assert!(resumed_verification.slsa_subject_digest_matched);
    assert!(resumed_verification.deterministic_match);
    assert!(!laptop_workspace.join("stray.tmp").exists());

    // Verify drift detection when recorded_workspace_sha256 differs from replayed output.
    let mut drifted_bundle = loaded_bundle.clone();
    drifted_bundle.recorded_workspace_sha256 = "0".repeat(64);
    let drifted_ws = temp.path().join("drifted-replay");
    let drifted_snaps = temp.path().join("drifted-snaps");
    let drifted_res =
        replay_recorded_workflow_job(&drifted_bundle, &drifted_ws, &drifted_snaps, None, None)
            .await
            .expect("drifted replay runs");
    assert!(!drifted_res.workspace_digest_matched);
    assert!(!drifted_res.deterministic_match);
}
