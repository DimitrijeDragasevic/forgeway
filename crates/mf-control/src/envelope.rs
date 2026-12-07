//! Ed25519-signed outbound cluster-agent job envelopes (`product-plan.md §3.6`).
//!
//! Dial-out VPC cluster runners hold no inbound ports and trust no unsigned work items:
//! every claimed [`ControlJob`] is cryptographically bound to all job fields, `issued_at_utc`,
//! and `key_id` using Makefast's Ed25519 DSSE signing primitive.

use chrono::{DateTime, Utc};
use ed25519_dalek::{Signature, VerifyingKey};
use mf_gate::{dsse_pae, ReceiptSigner, IN_TOTO_STATEMENT_V1_TYPE};
use mf_protocol::{now_utc_rfc3339, sha256_hex, ControlJob, JobKind, JobStatus};
use serde::{Deserialize, Serialize};

use crate::error::ControlError;

/// Domain-separated DSSE payload type for signed cluster job envelopes (strictly distinct from
/// `application/vnd.in-toto+json` used by compliance `SignedAuditReceipt`s).
pub const CLUSTER_JOB_ENVELOPE_PAYLOAD_TYPE: &str =
    "application/vnd.makefast.cluster-job-envelope+json";

/// Distinct DSSE in-toto `predicateType` for signed cluster job envelopes so a `SignedJobEnvelope`
/// can NEVER verify as a `SignedAuditReceipt`.
pub const MAKEFAST_JOB_ENVELOPE_PREDICATE_V1: &str =
    "https://makefast.dev/attestation/cluster-job-envelope/v1";

/// Default maximum permitted age (15 minutes) for a claimed [`SignedJobEnvelope`].
pub const DEFAULT_ENVELOPE_MAX_AGE_SECS: i64 = 15 * 60;

/// Maximum tolerated future clock skew (60 seconds) on `issued_at_utc`.
const MAX_ENVELOPE_FUTURE_SKEW_SECS: i64 = 60;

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

#[derive(Serialize)]
struct CanonicalJobEnvelopeSubject<'a> {
    name: &'a str,
    #[serde(rename = "gitCommit")]
    git_commit: &'a str,
    #[serde(rename = "jobDigestSha256")]
    job_digest_sha256: &'a str,
}

#[derive(Serialize)]
struct CanonicalJobEnvelopePredicate<'a> {
    job: CanonicalControlJob<'a>,
    job_digest_sha256: &'a str,
    issued_at_utc: &'a str,
    key_id: &'a str,
}

#[derive(Serialize)]
struct CanonicalJobEnvelopeStatement<'a> {
    #[serde(rename = "_type")]
    statement_type: &'a str,
    subject: CanonicalJobEnvelopeSubject<'a>,
    #[serde(rename = "predicateType")]
    predicate_type: &'a str,
    predicate: CanonicalJobEnvelopePredicate<'a>,
}

fn build_envelope_pae(
    job: &ControlJob,
    issued_at_utc: &str,
    key_id: &str,
) -> Result<Vec<u8>, ControlError> {
    let canonical_job = CanonicalControlJob {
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
    };
    let canonical_job_bytes = serde_json::to_vec(&canonical_job)?;
    let job_digest = sha256_hex(&canonical_job_bytes);

    let statement = CanonicalJobEnvelopeStatement {
        statement_type: IN_TOTO_STATEMENT_V1_TYPE,
        subject: CanonicalJobEnvelopeSubject {
            name: &job.repo,
            git_commit: &job.commit_sha,
            job_digest_sha256: &job_digest,
        },
        predicate_type: MAKEFAST_JOB_ENVELOPE_PREDICATE_V1,
        predicate: CanonicalJobEnvelopePredicate {
            job: canonical_job,
            job_digest_sha256: &job_digest,
            issued_at_utc,
            key_id,
        },
    };
    let payload_bytes = serde_json::to_vec(&statement)?;
    Ok(dsse_pae(CLUSTER_JOB_ENVELOPE_PAYLOAD_TYPE, &payload_bytes))
}

/// Signs a [`ControlJob`] with an Ed25519 [`ClusterJobSigner`] or [`ReceiptSigner`], returning
/// a domain-separated [`SignedJobEnvelope`].
pub fn sign_job_envelope<S: JobEnvelopeSigner>(
    signer: &S,
    job: ControlJob,
) -> Result<SignedJobEnvelope, ControlError> {
    let receipt_signer = signer.as_receipt_signer();
    let issued_at_utc = now_utc_rfc3339();
    let key_id = receipt_signer.key_id();
    let pae = build_envelope_pae(&job, &issued_at_utc, &key_id)?;
    let raw_sig = receipt_signer.sign_bytes(&pae);

    Ok(SignedJobEnvelope {
        job,
        issued_at_utc,
        key_id,
        signature_hex: hex::encode(raw_sig),
    })
}

/// Verifies the domain-separated Ed25519 signature, RFC 3339 freshness window (15 minutes),
/// and canonical job binding of `envelope` against `public_key_hex` at the current UTC time.
///
/// Returns:
/// - `Err(ControlError)` when `public_key_hex` is malformed hex or not 32 bytes.
/// - `Ok(false)` when any field of `envelope` (`job`, `issued_at_utc`, `key_id`, or `signature_hex`)
///   is tampered with, expired/future-dated outside the freshness window, or signed by a different key.
/// - `Ok(true)` when the Ed25519 signature strictly verifies against `public_key_hex`.
pub fn verify_job_envelope(
    envelope: &SignedJobEnvelope,
    public_key_hex: &str,
) -> Result<bool, ControlError> {
    verify_job_envelope_at(
        envelope,
        public_key_hex,
        Utc::now(),
        DEFAULT_ENVELOPE_MAX_AGE_SECS,
    )
}

/// Verifies `envelope` against `public_key_hex` at an explicit UTC timestamp `now_utc` and
/// freshness window `max_age_secs`.
pub fn verify_job_envelope_at(
    envelope: &SignedJobEnvelope,
    public_key_hex: &str,
    now_utc: DateTime<Utc>,
    max_age_secs: i64,
) -> Result<bool, ControlError> {
    let pk_vec = hex::decode(public_key_hex.trim())
        .map_err(|e| ControlError::InvalidHex(format!("invalid public key hex: {e}")))?;
    let pk_bytes: [u8; 32] = pk_vec.try_into().map_err(|v: Vec<u8>| {
        ControlError::InvalidHex(format!(
            "Ed25519 public key hex must decode to 32 bytes, got {} bytes",
            v.len()
        ))
    })?;

    if envelope.issued_at_utc.trim().is_empty() || envelope.key_id.trim().is_empty() {
        return Ok(false);
    }

    let Ok(issued_dt) = DateTime::parse_from_rfc3339(envelope.issued_at_utc.trim()) else {
        return Ok(false);
    };
    let issued_utc = issued_dt.with_timezone(&Utc);
    let age_secs = now_utc.signed_duration_since(issued_utc).num_seconds();
    if age_secs > max_age_secs.max(0) || age_secs < -MAX_ENVELOPE_FUTURE_SKEW_SECS {
        return Ok(false);
    }

    let Ok(sig_bytes) = hex::decode(envelope.signature_hex.trim()) else {
        return Ok(false);
    };
    if sig_bytes.len() != 64 {
        return Ok(false);
    }

    let expected_key_id = format!("mf-ed25519-{}", &sha256_hex(&pk_bytes)[..16]);
    if envelope.key_id != expected_key_id {
        return Ok(false);
    }

    let Ok(verifying_key) = VerifyingKey::from_bytes(&pk_bytes) else {
        return Ok(false);
    };
    let Ok(sig) = Signature::from_slice(&sig_bytes) else {
        return Ok(false);
    };

    let pae = build_envelope_pae(&envelope.job, &envelope.issued_at_utc, &envelope.key_id)?;
    Ok(verifying_key.verify_strict(&pae, &sig).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration as ChronoDuration;

    #[test]
    fn domain_separated_envelope_rejects_expired_and_future_timestamps() {
        let signer = ClusterJobSigner::from_seed_bytes([0x55; 32]);
        let job = ControlJob {
            job_id: "job-fresh-1".to_string(),
            kind: JobKind::PrProof,
            status: JobStatus::Running,
            repo: "acme/api".to_string(),
            pr_number: Some(12),
            commit_sha: "abc123def456".to_string(),
            payload_json: "{}".to_string(),
            worker_id: Some("worker-1".to_string()),
            created_at_utc: now_utc_rfc3339(),
            updated_at_utc: now_utc_rfc3339(),
            attempts: 1,
            last_error: None,
        };
        let env = sign_job_envelope(&signer, job).expect("sign");
        let now = Utc::now();
        assert!(verify_job_envelope_at(&env, &signer.public_key_hex(), now, 900).unwrap());
        // Expired (> 15 min old) -> false
        let future = now + ChronoDuration::seconds(905);
        assert!(!verify_job_envelope_at(&env, &signer.public_key_hex(), future, 900).unwrap());
        // Future-dated (> 60s skew) -> false
        let past = now - ChronoDuration::seconds(120);
        assert!(!verify_job_envelope_at(&env, &signer.public_key_hex(), past, 900).unwrap());
    }
}
