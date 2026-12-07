//! Authentic SLSA Build Provenance v1.0 (`https://slsa.dev/provenance/v1`)
//! `in-toto` v1 Statement generator and Ed25519 DSSE envelope verifier.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use ed25519_dalek::Signature;
use mf_gate::{
    dsse_pae, InTotoSubject, ReceiptSigner, IN_TOTO_PAYLOAD_TYPE, IN_TOTO_STATEMENT_V1_TYPE,
};
use mf_protocol::{sha256_hex, DsseEnvelope, DsseSignature, WorkflowStepResult};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::crypto::{decode_public_key_hex_bytes, parse_verifying_key, sign_ed25519};
use crate::RunnerError;

/// Official SLSA Build Provenance v1.0 predicate schema URI.
pub const SLSA_PROVENANCE_V1_TYPE: &str = "https://slsa.dev/provenance/v1";

/// Makefast GitHub Actions workflow buildType URI.
pub const SLSA_BUILD_TYPE_V1: &str = "https://makefast.dev/runner/github-actions/v1";

/// Makefast SLSA builder identifier URI.
pub const SLSA_BUILDER_ID_V1: &str = "https://makefast.dev/builder/mf-runner/v1";

/// SLSA v1.0 `ResourceDescriptor` entry used in `resolvedDependencies` and `byproducts`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlsaResourceDescriptor {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uri: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub digest: BTreeMap<String, String>,
}

/// SLSA v1.0 `BuildDefinition` object.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlsaBuildDefinition {
    #[serde(rename = "buildType")]
    pub build_type: String,
    #[serde(rename = "externalParameters")]
    pub external_parameters: Value,
    #[serde(
        rename = "internalParameters",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub internal_parameters: Option<Value>,
    #[serde(
        rename = "resolvedDependencies",
        default,
        skip_serializing_if = "Vec::is_empty"
    )]
    pub resolved_dependencies: Vec<SlsaResourceDescriptor>,
}

/// SLSA v1.0 `Builder` object.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlsaBuilder {
    pub id: String,
}

/// SLSA v1.0 `BuildMetadata` object.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlsaBuildMetadata {
    #[serde(rename = "invocationId")]
    pub invocation_id: String,
    #[serde(rename = "startedOn")]
    pub started_on: String,
    #[serde(rename = "finishedOn")]
    pub finished_on: String,
}

/// SLSA v1.0 `RunDetails` object.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlsaRunDetails {
    pub builder: SlsaBuilder,
    pub metadata: SlsaBuildMetadata,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub byproducts: Vec<SlsaResourceDescriptor>,
}

/// Official SLSA Build Provenance v1.0 predicate payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlsaProvenancePredicate {
    #[serde(rename = "buildDefinition")]
    pub build_definition: SlsaBuildDefinition,
    #[serde(rename = "runDetails")]
    pub run_details: SlsaRunDetails,
}

/// Authentic `in-toto` v1 Statement carrying a [`SlsaProvenancePredicate`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlsaInTotoStatement {
    #[serde(rename = "_type")]
    pub statement_type: String,
    pub subject: Vec<InTotoSubject>,
    #[serde(rename = "predicateType")]
    pub predicate_type: String,
    pub predicate: SlsaProvenancePredicate,
}

/// Input metadata used to mint a SLSA v1.0 provenance attestation for a workflow job run.
pub struct SlsaProvenanceInput<'a> {
    pub run_id: &'a str,
    pub workflow_name: &'a str,
    pub job_id: &'a str,
    pub commit_sha: &'a str,
    pub resumed_from_step: Option<usize>,
    pub passed: bool,
    pub started_at_utc: &'a str,
    pub finished_at_utc: &'a str,
    pub workspace_dir: &'a Path,
    pub steps: &'a [WorkflowStepResult],
    /// Pre-execution workspace manifest SHA-256 computed BEFORE steps ran.
    pub input_workspace_sha256: Option<&'a str>,
    /// Canonical SHA-256 digest of the executed workflow specification.
    pub workflow_sha256: Option<&'a str>,
}

/// Generates an authentic SLSA v1.0 (`https://slsa.dev/provenance/v1`) `in-toto` Statement
/// and signs its DSSE v1 PAE with `signer`.
pub fn sign_slsa_provenance(
    signer: &ReceiptSigner,
    input: &SlsaProvenanceInput<'_>,
) -> Result<DsseEnvelope, RunnerError> {
    let output_workspace_digest = compute_directory_manifest_sha256(input.workspace_dir)?;
    let input_workspace_digest = input
        .input_workspace_sha256
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| output_workspace_digest.clone());

    let mut subject_digest = BTreeMap::new();
    subject_digest.insert("sha256".to_string(), output_workspace_digest);
    subject_digest.insert("gitCommit".to_string(), input.commit_sha.to_string());

    let mut source_dep_digest = BTreeMap::new();
    source_dep_digest.insert("gitCommit".to_string(), input.commit_sha.to_string());
    source_dep_digest.insert("sha256".to_string(), input_workspace_digest);

    let mut resolved_dependencies = vec![SlsaResourceDescriptor {
        uri: Some("git+https://makefast.local/workspace".to_string()),
        name: Some(input.workflow_name.to_string()),
        digest: source_dep_digest,
    }];
    if let Some(wf_sha) = input
        .workflow_sha256
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let mut wf_digest = BTreeMap::new();
        wf_digest.insert("sha256".to_string(), wf_sha.to_string());
        resolved_dependencies.push(SlsaResourceDescriptor {
            uri: Some("workflow://makefast/spec".to_string()),
            name: Some(format!("{}.workflow", input.workflow_name)),
            digest: wf_digest,
        });
    }

    let mut external_parameters = json!({
        "workflow": input.workflow_name,
        "job_id": input.job_id,
        "commit_sha": input.commit_sha,
        "resumed_from_step": input.resumed_from_step,
    });
    if let (Some(wf_sha), Some(obj)) = (
        input
            .workflow_sha256
            .map(str::trim)
            .filter(|s| !s.is_empty()),
        external_parameters.as_object_mut(),
    ) {
        obj.insert("workflow_sha256".to_string(), json!(wf_sha));
    }

    let byproducts: Vec<SlsaResourceDescriptor> = input
        .steps
        .iter()
        .map(|step| {
            let mut step_digest = BTreeMap::new();
            step_digest.insert(
                "sha256".to_string(),
                sha256_hex(
                    format!(
                        "{}:{}:{}:{:?}",
                        step.step_index, step.name, step.outcome, step.exit_code
                    )
                    .as_bytes(),
                ),
            );
            SlsaResourceDescriptor {
                uri: step
                    .snapshot_dir
                    .as_ref()
                    .map(|dir| format!("file://{dir}")),
                name: Some(format!("step-{}:{}", step.step_index, step.name)),
                digest: step_digest,
            }
        })
        .collect();

    let statement = SlsaInTotoStatement {
        statement_type: IN_TOTO_STATEMENT_V1_TYPE.to_string(),
        subject: vec![InTotoSubject {
            name: format!("{}/{}", input.workflow_name, input.job_id),
            digest: subject_digest,
        }],
        predicate_type: SLSA_PROVENANCE_V1_TYPE.to_string(),
        predicate: SlsaProvenancePredicate {
            build_definition: SlsaBuildDefinition {
                build_type: SLSA_BUILD_TYPE_V1.to_string(),
                external_parameters,
                internal_parameters: Some(json!({
                    "runner": "mf-runner",
                    "passed": input.passed,
                    "step_count": input.steps.len(),
                })),
                resolved_dependencies,
            },
            run_details: SlsaRunDetails {
                builder: SlsaBuilder {
                    id: SLSA_BUILDER_ID_V1.to_string(),
                },
                metadata: SlsaBuildMetadata {
                    invocation_id: input.run_id.to_string(),
                    started_on: input.started_at_utc.to_string(),
                    finished_on: input.finished_at_utc.to_string(),
                },
                byproducts,
            },
        },
    };

    let payload_bytes = serde_json::to_vec(&statement)?;
    let pae = dsse_pae(IN_TOTO_PAYLOAD_TYPE, &payload_bytes);
    let signature = sign_ed25519(signer, &pae)?;

    Ok(DsseEnvelope {
        payload_type: IN_TOTO_PAYLOAD_TYPE.to_string(),
        payload_base64: BASE64_STANDARD.encode(&payload_bytes),
        signatures: vec![DsseSignature {
            keyid: signer.key_id(),
            sig_base64: BASE64_STANDARD.encode(signature.to_bytes()),
        }],
    })
}

/// Verifies a SLSA Build Provenance v1.0 [`DsseEnvelope`] against `public_key_hex`.
///
/// Returns:
/// - `Err(RunnerError)` when `public_key_hex` or base64 fields are malformed.
/// - `Ok(false)` when payload type, `in-toto` / SLSA v1.0 schema invariants, `keyid`,
///   or the Ed25519 DSSE v1 PAE signature fail verification (e.g. tampering or wrong key).
/// - `Ok(true)` when both the SLSA v1.0 statement structure and Ed25519 DSSE signature verify.
pub fn verify_slsa_provenance(
    envelope: &DsseEnvelope,
    public_key_hex: &str,
) -> Result<bool, RunnerError> {
    let pk_bytes = decode_public_key_hex_bytes(public_key_hex)?;

    let payload_bytes = BASE64_STANDARD
        .decode(envelope.payload_base64.trim())
        .map_err(|e| RunnerError::InvalidBase64(format!("invalid payload_base64: {e}")))?;

    let mut decoded_sigs = Vec::with_capacity(envelope.signatures.len());
    for sig_entry in &envelope.signatures {
        let raw_sig = BASE64_STANDARD
            .decode(sig_entry.sig_base64.trim())
            .map_err(|e| RunnerError::InvalidBase64(format!("invalid sig_base64: {e}")))?;
        decoded_sigs.push(raw_sig);
    }

    if decoded_sigs.is_empty() || envelope.payload_type != IN_TOTO_PAYLOAD_TYPE {
        return Ok(false);
    }

    let Some(verifying_key) = parse_verifying_key(&pk_bytes) else {
        return Ok(false);
    };

    let Ok(statement) = serde_json::from_slice::<SlsaInTotoStatement>(&payload_bytes) else {
        return Ok(false);
    };

    if statement.statement_type != IN_TOTO_STATEMENT_V1_TYPE
        || statement.predicate_type != SLSA_PROVENANCE_V1_TYPE
        || statement.subject.is_empty()
        || statement
            .subject
            .iter()
            .any(|s| s.name.trim().is_empty() || s.digest.is_empty())
        || statement
            .predicate
            .build_definition
            .build_type
            .trim()
            .is_empty()
        || statement.predicate.run_details.builder.id.trim().is_empty()
        || statement
            .predicate
            .run_details
            .metadata
            .invocation_id
            .trim()
            .is_empty()
    {
        return Ok(false);
    }

    let expected_key_id = format!("mf-ed25519-{}", &sha256_hex(&pk_bytes)[..16]);
    let pae = dsse_pae(&envelope.payload_type, &payload_bytes);

    let any_valid =
        envelope
            .signatures
            .iter()
            .zip(decoded_sigs.iter())
            .any(|(sig_entry, raw_sig)| {
                if sig_entry.keyid != expected_key_id {
                    return false;
                }
                let Ok(sig) = Signature::from_slice(raw_sig) else {
                    return false;
                };
                verifying_key.verify_strict(&pae, &sig).is_ok()
            });

    Ok(any_valid)
}

pub(crate) fn compute_directory_manifest_sha256(root: &Path) -> Result<String, RunnerError> {
    if !root.exists() {
        return Ok(sha256_hex(b""));
    }
    let mut files = BTreeMap::new();
    collect_files_sorted(root, root, &mut files)?;

    let mut hasher = Sha256::new();
    for (rel, path) in files {
        hasher.update(rel.as_bytes());
        hasher.update([0u8]);
        let content = fs::read(path)?;
        hasher.update(Sha256::digest(&content));
    }
    Ok(hex::encode(hasher.finalize()))
}

fn collect_files_sorted(
    root: &Path,
    dir: &Path,
    out: &mut BTreeMap<String, std::path::PathBuf>,
) -> Result<(), RunnerError> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_dir() {
            collect_files_sorted(root, &path, out)?;
        } else if meta.file_type().is_file() {
            if let Ok(rel) = path.strip_prefix(root) {
                let rel_str = rel
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/");
                out.insert(rel_str, path);
            }
        }
    }
    Ok(())
}
