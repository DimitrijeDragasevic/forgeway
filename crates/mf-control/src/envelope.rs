//! Ed25519-signed outbound cluster-agent job envelopes (`product-plan.md §3.6`).
//!
//! Dial-out VPC cluster runners hold no inbound ports and trust no unsigned work items:
//! every claimed [`ControlJob`] is cryptographically bound to all job fields, `issued_at_utc`,
//! and `key_id` using Makefast's Ed25519 DSSE signing primitive.

use std::collections::BTreeMap;

use mf_gate::{
    sign_receipt, verify_receipt, InTotoStatement, InTotoSubject, MakefastProofPredicate,
    ReceiptSigner, COMPLIANCE_CONTROLS, IN_TOTO_PAYLOAD_TYPE, IN_TOTO_STATEMENT_V1_TYPE,
    MAKEFAST_PROOF_PREDICATE_V1,
};
use mf_protocol::{
    sha256_hex, ApprovalMode, ControlJob, DsseEnvelope, DsseSignature, GateAction, GateDecision,
    JobKind, JobStatus, ProofBundleInput, RiskLevel, SignedAuditReceipt,
};
use serde::{Deserialize, Serialize};

use crate::error::ControlError;

/// Domain-separated prefix binding canonical `ControlJob` digests into the signed DSSE predicate.
const ENVELOPE_REASON_PREFIX: &str = "mf-cluster-job-envelope-v1:sha256:";
const ENVELOPE_CATEGORY: &str = "cluster_job_envelope_v1";
const ENVELOPE_ACTOR: &str = "mf-control";

/// Cryptographically signed job assignment returned to dial-out VPC runners on `/api/v1/jobs/claim`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignedJobEnvelope {
    pub job: ControlJob,
    pub issued_at_utc: String,
    pub key_id: String,
    pub signature_hex: String,
}

/// Ed25519 signing keypair wrapper for outbound control-plane job envelopes.
#[derive(Debug, Clone)]
pub struct ClusterJobSigner {
    inner: ReceiptSigner,
}

impl ClusterJobSigner {
    /// Generates a fresh Ed25519 cluster job signing keypair from OS CSPRNG entropy.
    pub fn generate() -> Self {
        Self {
            inner: ReceiptSigner::generate(),
        }
    }

    /// Constructs a deterministic Ed25519 cluster job signer from a 32-byte seed.
    pub fn from_seed_bytes(seed: [u8; 32]) -> Self {
        Self {
            inner: ReceiptSigner::from_seed_bytes(seed),
        }
    }

    /// Constructs a deterministic Ed25519 cluster job signer from a 64-character hex seed.
    pub fn from_seed_hex(hex_str: &str) -> Result<Self, ControlError> {
        Ok(Self {
            inner: ReceiptSigner::from_seed_hex(hex_str)?,
        })
    }

    /// Wraps an existing [`ReceiptSigner`].
    pub fn from_receipt_signer(signer: ReceiptSigner) -> Self {
        Self { inner: signer }
    }

    /// Borrows the underlying [`ReceiptSigner`].
    pub fn receipt_signer(&self) -> &ReceiptSigner {
        &self.inner
    }

    /// Returns the hex-encoded 32-byte Ed25519 verifying (public) key.
    pub fn public_key_hex(&self) -> String {
        self.inner.public_key_hex()
    }

    /// Returns the deterministic key identifier (`mf-ed25519-<16-hex>`).
    pub fn key_id(&self) -> String {
        self.inner.key_id()
    }

    /// Signs `job` into a [`SignedJobEnvelope`].
    pub fn sign(&self, job: ControlJob) -> Result<SignedJobEnvelope, ControlError> {
        sign_job_envelope(self, job)
    }
}

impl From<ReceiptSigner> for ClusterJobSigner {
    fn from(signer: ReceiptSigner) -> Self {
        Self::from_receipt_signer(signer)
    }
}

impl AsRef<ReceiptSigner> for ClusterJobSigner {
    fn as_ref(&self) -> &ReceiptSigner {
        &self.inner
    }
}

/// Trait implemented by both [`ClusterJobSigner`] and [`ReceiptSigner`] so callers can pass either
/// directly to [`sign_job_envelope`].
pub trait JobEnvelopeSigner {
    fn as_receipt_signer(&self) -> &ReceiptSigner;
}

impl JobEnvelopeSigner for ClusterJobSigner {
    fn as_receipt_signer(&self) -> &ReceiptSigner {
        &self.inner
    }
}

impl JobEnvelopeSigner for ReceiptSigner {
    fn as_receipt_signer(&self) -> &ReceiptSigner {
        self
    }
}

#[derive(Serialize)]
struct CanonicalControlJob<'a> {
    job_id: &'a str,
    kind: JobKind,
    status: JobStatus,
    repo: &'a str,
    pr_number: Option<u64>,
    commit_sha: &'a str,
    payload_json: &'a str,
    worker_id: Option<&'a str>,
    created_at_utc: &'a str,
    updated_at_utc: &'a str,
    attempts: u32,
    last_error: Option<&'a str>,
}

fn build_envelope_binding(
    job: &ControlJob,
) -> Result<(ProofBundleInput, GateDecision), ControlError> {
    let canonical_bytes = serde_json::to_vec(&CanonicalControlJob {
        job_id: &job.job_id,
        kind: job.kind,
        status: job.status,
        repo: &job.repo,
        pr_number: job.pr_number,
        commit_sha: &job.commit_sha,
        payload_json: &job.payload_json,
        worker_id: job.worker_id.as_deref(),
        created_at_utc: &job.created_at_utc,
        updated_at_utc: &job.updated_at_utc,
        attempts: job.attempts,
        last_error: job.last_error.as_deref(),
    })?;
    let job_digest = sha256_hex(&canonical_bytes);

    let input = ProofBundleInput {
        repo: job.repo.clone(),
        pr_number: job.pr_number,
        base_commit: job.job_id.clone(),
        candidate_commit: job.commit_sha.clone(),
        change_category: Some(ENVELOPE_CATEGORY.to_string()),
        environment: job.worker_id.clone(),
        triggering_actor: ENVELOPE_ACTOR.to_string(),
        approving_actor: None,
        tri_fork: None,
        browser: None,
        iac: None,
        sql_lint: None,
        external_signals: Vec::new(),
    };

    let decision = GateDecision {
        effective_mode: ApprovalMode::Ask,
        computed_risk: RiskLevel::Low,
        checks_passed: true,
        distinct_approver_satisfied: true,
        action: GateAction::ShadowReportOnly,
        reasons: vec![format!("{ENVELOPE_REASON_PREFIX}{job_digest}")],
    };

    Ok((input, decision))
}

/// Signs a [`ControlJob`] with an Ed25519 [`ClusterJobSigner`] or [`ReceiptSigner`], returning
/// a self-contained [`SignedJobEnvelope`].
pub fn sign_job_envelope<S: JobEnvelopeSigner>(
    signer: &S,
    job: ControlJob,
) -> Result<SignedJobEnvelope, ControlError> {
    let (input, decision) = build_envelope_binding(&job)?;
    let receipt = sign_receipt(signer.as_receipt_signer(), &input, decision)?;

    let sig_entry = receipt.envelope.signatures.first().ok_or_else(|| {
        ControlError::InvalidInput("missing Ed25519 signature in receipt".to_string())
    })?;
    let raw_sig = base64_decode(&sig_entry.sig_base64).ok_or_else(|| {
        ControlError::InvalidInput("invalid base64 signature in receipt".to_string())
    })?;

    Ok(SignedJobEnvelope {
        job,
        issued_at_utc: receipt.created_at_utc,
        key_id: sig_entry.keyid.clone(),
        signature_hex: hex::encode(raw_sig),
    })
}

/// Verifies the Ed25519 signature and canonical job binding of `envelope` against `public_key_hex`.
///
/// Returns:
/// - `Err(ControlError)` when `public_key_hex` is malformed hex or not 32 bytes.
/// - `Ok(false)` when any field of `envelope` (`job`, `issued_at_utc`, `key_id`, or `signature_hex`)
///   is tampered with or signed by a different key.
/// - `Ok(true)` when the Ed25519 signature strictly verifies against `public_key_hex`.
pub fn verify_job_envelope(
    envelope: &SignedJobEnvelope,
    public_key_hex: &str,
) -> Result<bool, ControlError> {
    let pk_vec = hex::decode(public_key_hex.trim())
        .map_err(|e| ControlError::InvalidHex(format!("invalid public key hex: {e}")))?;
    if pk_vec.len() != 32 {
        return Err(ControlError::InvalidHex(format!(
            "Ed25519 public key hex must decode to 32 bytes, got {} bytes",
            pk_vec.len()
        )));
    }

    if envelope.issued_at_utc.trim().is_empty() || envelope.key_id.trim().is_empty() {
        return Ok(false);
    }

    let Ok(sig_bytes) = hex::decode(envelope.signature_hex.trim()) else {
        return Ok(false);
    };
    if sig_bytes.len() != 64 {
        return Ok(false);
    }

    let (input, decision) = build_envelope_binding(&envelope.job)?;
    let compliance_controls: Vec<String> = COMPLIANCE_CONTROLS
        .iter()
        .map(|c| (*c).to_string())
        .collect();

    let mut subject_digest = BTreeMap::new();
    subject_digest.insert("gitCommit".to_string(), input.candidate_commit.clone());
    subject_digest.insert(
        "sha256".to_string(),
        sha256_hex(format!("{}:{}", input.repo, input.candidate_commit).as_bytes()),
    );

    let statement = InTotoStatement {
        statement_type: IN_TOTO_STATEMENT_V1_TYPE.to_string(),
        subject: vec![InTotoSubject {
            name: input.repo.clone(),
            digest: subject_digest,
        }],
        predicate_type: MAKEFAST_PROOF_PREDICATE_V1.to_string(),
        predicate: MakefastProofPredicate {
            repo: input.repo.clone(),
            pr_number: input.pr_number,
            base_commit: input.base_commit.clone(),
            candidate_commit: input.candidate_commit.clone(),
            change_category: input.change_category.clone(),
            environment: input.environment.clone(),
            triggering_actor: input.triggering_actor.clone(),
            approving_actor: input.approving_actor.clone(),
            decision: decision.clone(),
            compliance_controls: compliance_controls.clone(),
            issued_at_utc: envelope.issued_at_utc.clone(),
        },
    };

    let payload_bytes = serde_json::to_vec(&statement)?;
    let statement_sha256 = sha256_hex(&payload_bytes);
    let receipt_id = format!("rcpt-{}", &statement_sha256[..16]);

    let reconstructed = SignedAuditReceipt {
        receipt_id,
        created_at_utc: envelope.issued_at_utc.clone(),
        statement_sha256,
        compliance_controls,
        decision,
        envelope: DsseEnvelope {
            payload_type: IN_TOTO_PAYLOAD_TYPE.to_string(),
            payload_base64: base64_encode(&payload_bytes),
            signatures: vec![DsseSignature {
                keyid: envelope.key_id.clone(),
                sig_base64: base64_encode(&sig_bytes),
            }],
        },
    };

    Ok(verify_receipt(&reconstructed, public_key_hex)?)
}

const B64_ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0];
        let b1 = if chunk.len() > 1 { chunk[1] } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] } else { 0 };

        let n = (u32::from(b0) << 16) | (u32::from(b1) << 8) | u32::from(b2);
        out.push(char::from(B64_ALPHABET[((n >> 18) & 0x3f) as usize]));
        out.push(char::from(B64_ALPHABET[((n >> 12) & 0x3f) as usize]));
        if chunk.len() > 1 {
            out.push(char::from(B64_ALPHABET[((n >> 6) & 0x3f) as usize]));
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(char::from(B64_ALPHABET[(n & 0x3f) as usize]));
        } else {
            out.push('=');
        }
    }
    out
}

fn b64_val(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn base64_decode(input: &str) -> Option<Vec<u8>> {
    let bytes = input.trim().as_bytes();
    if bytes.is_empty() {
        return Some(Vec::new());
    }
    if !bytes.len().is_multiple_of(4) {
        return None;
    }

    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    for (idx, quad) in bytes.chunks_exact(4).enumerate() {
        let is_last = (idx + 1) * 4 == bytes.len();
        let v0 = b64_val(quad[0])?;
        let v1 = b64_val(quad[1])?;

        match (quad[2], quad[3]) {
            (b'=', b'=') => {
                if !is_last {
                    return None;
                }
                out.push((v0 << 2) | (v1 >> 4));
            }
            (c2, b'=') => {
                if !is_last {
                    return None;
                }
                let v2 = b64_val(c2)?;
                out.push((v0 << 2) | (v1 >> 4));
                out.push((v1 << 4) | (v2 >> 2));
            }
            (b'=', _) => return None,
            (c2, c3) => {
                let v2 = b64_val(c2)?;
                let v3 = b64_val(c3)?;
                out.push((v0 << 2) | (v1 >> 4));
                out.push((v1 << 4) | (v2 >> 2));
                out.push((v2 << 6) | v3);
            }
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc4648_base64_roundtrip() {
        let cases: &[(&[u8], &str)] = &[
            (b"", ""),
            (b"f", "Zg=="),
            (b"fo", "Zm8="),
            (b"foo", "Zm9v"),
            (b"foob", "Zm9vYg=="),
            (b"fooba", "Zm9vYmE="),
            (b"foobar", "Zm9vYmFy"),
        ];
        for (plain, expected) in cases {
            let enc = base64_encode(plain);
            assert_eq!(&enc, expected);
            assert_eq!(base64_decode(&enc).as_deref(), Some(*plain));
        }
    }
}
