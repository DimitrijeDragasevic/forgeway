//! Ed25519 DSSE v1 (`application/vnd.in-toto+json`) signer and verifier for
//! tamper-evident Makefast compliance receipts (`SOC2-CC8.1`, `ISO27001-A.8.32`,
//! `ISO42001-6.1`).

use std::collections::BTreeMap;
use std::fmt;

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use mf_protocol::{
    now_utc_rfc3339, sha256_hex, DsseEnvelope, DsseSignature, GateDecision, ProofBundleInput,
    SignedAuditReceipt,
};
use rand::rngs::OsRng;
use rand::RngCore;
use serde::{Deserialize, Serialize};

use crate::GateError;

/// DSSE payload media type for in-toto attestations.
pub const IN_TOTO_PAYLOAD_TYPE: &str = "application/vnd.in-toto+json";

/// in-toto Statement v1 schema URI.
pub const IN_TOTO_STATEMENT_V1_TYPE: &str = "https://in-toto.io/Statement/v1";

/// Makefast proof predicate schema URI.
pub const MAKEFAST_PROOF_PREDICATE_V1: &str = "https://makefast.dev/attestation/proof/v1";

/// Standard compliance control identifiers attested by Makefast receipts.
pub const COMPLIANCE_CONTROLS: &[&str] = &["SOC2-CC8.1", "ISO27001-A.8.32", "ISO42001-6.1"];

/// Ed25519 receipt signing keypair wrapper.
#[derive(Clone)]
pub struct ReceiptSigner {
    signing_key: SigningKey,
}

impl fmt::Debug for ReceiptSigner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReceiptSigner")
            .field("key_id", &self.key_id())
            .field("public_key_hex", &self.public_key_hex())
            .finish_non_exhaustive()
    }
}

impl ReceiptSigner {
    /// Generates a fresh Ed25519 signing key from OS CSPRNG entropy.
    pub fn generate() -> Self {
        let mut seed = [0u8; 32];
        OsRng.fill_bytes(&mut seed);
        Self::from_seed_bytes(seed)
    }

    /// Constructs a deterministic Ed25519 signing key from a 32-byte secret seed.
    pub fn from_seed_bytes(seed: [u8; 32]) -> Self {
        Self {
            signing_key: SigningKey::from_bytes(&seed),
        }
    }

    /// Constructs a deterministic Ed25519 signing key from a 64-character hex seed.
    pub fn from_seed_hex(hex_str: &str) -> Result<Self, GateError> {
        let decoded = hex::decode(hex_str.trim())
            .map_err(|e| GateError::InvalidHex(format!("invalid seed hex: {e}")))?;
        let seed: [u8; 32] = decoded.try_into().map_err(|v: Vec<u8>| {
            GateError::InvalidKey(format!(
                "Ed25519 seed must be exactly 32 bytes (64 hex chars), got {} bytes",
                v.len()
            ))
        })?;
        Ok(Self::from_seed_bytes(seed))
    }

    /// Returns the hex-encoded 32-byte Ed25519 verifying (public) key.
    pub fn public_key_hex(&self) -> String {
        hex::encode(self.signing_key.verifying_key().as_bytes())
    }

    /// Returns a deterministic key identifier derived from the public key's SHA-256 digest.
    pub fn key_id(&self) -> String {
        let pub_hash = sha256_hex(self.signing_key.verifying_key().as_bytes());
        format!("mf-ed25519-{}", &pub_hash[..16])
    }

    /// Signs arbitrary canonical bytes with this Ed25519 key, returning the 64-byte signature.
    pub fn sign_bytes(&self, message: &[u8]) -> [u8; 64] {
        self.signing_key.sign(message).to_bytes()
    }
}

/// in-toto v1 `ResourceDescriptor` subject entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InTotoSubject {
    pub name: String,
    pub digest: BTreeMap<String, String>,
}

/// Makefast proof bundle attestation predicate embedded inside the in-toto Statement.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MakefastProofPredicate {
    pub repo: String,
    pub pr_number: Option<u64>,
    pub base_commit: String,
    pub candidate_commit: String,
    pub change_category: Option<String>,
    pub environment: Option<String>,
    pub triggering_actor: String,
    pub approving_actor: Option<String>,
    pub decision: GateDecision,
    pub compliance_controls: Vec<String>,
    pub issued_at_utc: String,
}

/// Authentic in-toto Statement v1 payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InTotoStatement {
    #[serde(rename = "_type")]
    pub statement_type: String,
    pub subject: Vec<InTotoSubject>,
    #[serde(rename = "predicateType")]
    pub predicate_type: String,
    pub predicate: MakefastProofPredicate,
}

/// Computes the authentic DSSE v1 Pre-Authentication Encoding (PAE):
/// `"DSSEv1 " || LEN(payload_type) || " " || payload_type || " " || LEN(payload) || " " || payload`.
pub fn dsse_pae(payload_type: &str, payload_bytes: &[u8]) -> Vec<u8> {
    let header = format!(
        "DSSEv1 {} {} {} ",
        payload_type.len(),
        payload_type,
        payload_bytes.len()
    );
    let mut pae = Vec::with_capacity(header.len() + payload_bytes.len());
    pae.extend_from_slice(header.as_bytes());
    pae.extend_from_slice(payload_bytes);
    pae
}

/// Builds an `in-toto` v1 Statement for `(input, decision)` and signs its DSSE v1 PAE
/// with `signer`, returning a self-contained [`SignedAuditReceipt`].
pub fn sign_receipt(
    signer: &ReceiptSigner,
    input: &ProofBundleInput,
    decision: GateDecision,
) -> Result<SignedAuditReceipt, GateError> {
    let created_at_utc = now_utc_rfc3339();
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
            issued_at_utc: created_at_utc.clone(),
        },
    };

    let payload_bytes =
        serde_json::to_vec(&statement).map_err(|e| GateError::Json(e.to_string()))?;
    let statement_sha256 = sha256_hex(&payload_bytes);
    let pae = dsse_pae(IN_TOTO_PAYLOAD_TYPE, &payload_bytes);
    let signature: Signature = signer.signing_key.sign(&pae);

    let envelope = DsseEnvelope {
        payload_type: IN_TOTO_PAYLOAD_TYPE.to_string(),
        payload_base64: BASE64_STANDARD.encode(&payload_bytes),
        signatures: vec![DsseSignature {
            keyid: signer.key_id(),
            sig_base64: BASE64_STANDARD.encode(signature.to_bytes()),
        }],
    };

    let receipt_id = format!("rcpt-{}", &statement_sha256[..16]);

    Ok(SignedAuditReceipt {
        receipt_id,
        created_at_utc,
        statement_sha256,
        compliance_controls,
        decision,
        envelope,
    })
}

/// Verifies a [`SignedAuditReceipt`] against an Ed25519 `public_key_hex`.
///
/// Returns:
/// - `Err(GateError)` **only** when `public_key_hex` or base64 fields are malformed.
/// - `Ok(false)` on any tampered payload, tampered `statement_sha256`, tampered outer
///   receipt fields, invalid statement structure, or invalid/mismatched Ed25519 signature.
/// - `Ok(true)` when the DSSE v1 PAE signature and statement digest both verify cleanly.
pub fn verify_receipt(
    receipt: &SignedAuditReceipt,
    public_key_hex: &str,
) -> Result<bool, GateError> {
    // 1. Decode hex & base64 inputs upfront so malformed encodings strictly return Err.
    let pk_vec = hex::decode(public_key_hex.trim())
        .map_err(|e| GateError::InvalidHex(format!("invalid public key hex: {e}")))?;
    let pk_bytes: [u8; 32] = pk_vec.try_into().map_err(|v: Vec<u8>| {
        GateError::InvalidHex(format!(
            "Ed25519 public key hex must decode to 32 bytes, got {} bytes",
            v.len()
        ))
    })?;

    let payload_bytes = BASE64_STANDARD
        .decode(receipt.envelope.payload_base64.trim())
        .map_err(|e| GateError::InvalidBase64(format!("invalid payload_base64: {e}")))?;

    let mut decoded_sigs = Vec::with_capacity(receipt.envelope.signatures.len());
    for sig_entry in &receipt.envelope.signatures {
        let sig_bytes = BASE64_STANDARD
            .decode(sig_entry.sig_base64.trim())
            .map_err(|e| GateError::InvalidBase64(format!("invalid sig_base64: {e}")))?;
        decoded_sigs.push(sig_bytes);
    }

    // 2. Structural & digest integrity checks -> Ok(false) on tampering.
    if decoded_sigs.is_empty() {
        return Ok(false);
    }
    if receipt.envelope.payload_type != IN_TOTO_PAYLOAD_TYPE {
        return Ok(false);
    }
    if sha256_hex(&payload_bytes) != receipt.statement_sha256 {
        return Ok(false);
    }

    let Ok(verifying_key) = VerifyingKey::from_bytes(&pk_bytes) else {
        return Ok(false);
    };

    let Ok(statement) = serde_json::from_slice::<InTotoStatement>(&payload_bytes) else {
        return Ok(false);
    };

    if statement.statement_type != IN_TOTO_STATEMENT_V1_TYPE
        || statement.predicate_type != MAKEFAST_PROOF_PREDICATE_V1
        || statement.subject.len() != 1
    {
        return Ok(false);
    }

    let subj = &statement.subject[0];
    let expected_subject_sha256 = sha256_hex(
        format!(
            "{}:{}",
            statement.predicate.repo, statement.predicate.candidate_commit
        )
        .as_bytes(),
    );
    if subj.name != statement.predicate.repo
        || subj.digest.get("gitCommit").map(String::as_str)
            != Some(statement.predicate.candidate_commit.as_str())
        || subj.digest.get("sha256").map(String::as_str) != Some(expected_subject_sha256.as_str())
    {
        return Ok(false);
    }

    if chrono::DateTime::parse_from_rfc3339(&statement.predicate.issued_at_utc).is_err() {
        return Ok(false);
    }

    if !decisions_equal(&receipt.decision, &statement.predicate.decision)
        || receipt.compliance_controls != statement.predicate.compliance_controls
    {
        return Ok(false);
    }

    let expected_receipt_id = format!("rcpt-{}", &receipt.statement_sha256[..16]);
    if receipt.receipt_id != expected_receipt_id
        || receipt.created_at_utc != statement.predicate.issued_at_utc
    {
        return Ok(false);
    }

    let expected_key_id = format!("mf-ed25519-{}", &sha256_hex(&pk_bytes)[..16]);

    // 3. Cryptographic DSSE v1 PAE signature verification + keyid binding.
    let pae = dsse_pae(&receipt.envelope.payload_type, &payload_bytes);
    let any_valid = receipt
        .envelope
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

fn decisions_equal(a: &GateDecision, b: &GateDecision) -> bool {
    a.effective_mode == b.effective_mode
        && a.computed_risk == b.computed_risk
        && a.checks_passed == b.checks_passed
        && a.distinct_approver_satisfied == b.distinct_approver_satisfied
        && a.action == b.action
        && a.reasons == b.reasons
}

#[cfg(test)]
mod tests {
    use super::*;
    use mf_protocol::{ApprovalMode, GateAction, RiskLevel};

    fn sample_input_and_decision() -> (ProofBundleInput, GateDecision) {
        let input = ProofBundleInput {
            repo: "acme/checkout".to_string(),
            pr_number: Some(108),
            base_commit: "aaaa1111".to_string(),
            candidate_commit: "bbbb2222".to_string(),
            change_category: Some("backend".to_string()),
            environment: Some("production".to_string()),
            triggering_actor: "codex-agent".to_string(),
            approving_actor: Some("sec-lead".to_string()),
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
            action: GateAction::AutoMergeAllowed,
            reasons: vec!["All proof checks passed".to_string()],
        };
        (input, decision)
    }

    #[test]
    fn dsse_pae_matches_v1_spec_format() {
        let pae = dsse_pae("application/vnd.in-toto+json", b"{\"hello\":1}");
        assert_eq!(
            pae,
            b"DSSEv1 28 application/vnd.in-toto+json 11 {\"hello\":1}"
        );
    }

    #[test]
    fn signs_and_verifies_in_toto_receipt_and_rejects_tampering() {
        let seed_hex = "0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f20";
        let signer = ReceiptSigner::from_seed_hex(seed_hex).expect("valid seed");
        let other_signer = ReceiptSigner::generate();
        let (input, decision) = sample_input_and_decision();

        let receipt = sign_receipt(&signer, &input, decision).expect("sign receipt");
        assert_eq!(
            receipt.compliance_controls,
            vec!["SOC2-CC8.1", "ISO27001-A.8.32", "ISO42001-6.1"]
        );
        assert!(verify_receipt(&receipt, &signer.public_key_hex()).expect("verify ok"));

        // Wrong verifying key -> Ok(false)
        assert!(!verify_receipt(&receipt, &other_signer.public_key_hex()).expect("wrong key"));

        // Tampered payload_base64 -> Ok(false)
        let mut tampered_payload = receipt.clone();
        tampered_payload.envelope.payload_base64 = BASE64_STANDARD.encode(b"{\"tampered\":true}");
        assert!(!verify_receipt(&tampered_payload, &signer.public_key_hex()).unwrap());

        // Tampered statement_sha256 -> Ok(false)
        let mut tampered_hash = receipt.clone();
        tampered_hash.statement_sha256 = "0".repeat(64);
        assert!(!verify_receipt(&tampered_hash, &signer.public_key_hex()).unwrap());

        // Tampered signature bytes (valid base64) -> Ok(false)
        let mut tampered_sig = receipt.clone();
        tampered_sig.envelope.signatures[0].sig_base64 = BASE64_STANDARD.encode([0u8; 64]);
        assert!(!verify_receipt(&tampered_sig, &signer.public_key_hex()).unwrap());

        // Tampered outer decision action -> Ok(false)
        let mut tampered_decision = receipt.clone();
        tampered_decision.decision.action = GateAction::ShadowReportOnly;
        assert!(!verify_receipt(&tampered_decision, &signer.public_key_hex()).unwrap());

        // Malformed hex / base64 -> Err
        assert!(verify_receipt(&receipt, "not-valid-hex!!").is_err());
        assert!(verify_receipt(&receipt, "deadbeef").is_err());
        let mut bad_b64 = receipt;
        bad_b64.envelope.payload_base64 = "%%%not-base64%%%".to_string();
        assert!(verify_receipt(&bad_b64, &signer.public_key_hex()).is_err());
    }
}
