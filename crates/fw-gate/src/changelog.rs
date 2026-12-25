//! Ed25519-signed Change Log entries (`product-plan.md §3.4 & §5`).
//!
//! Every change Forgeway evaluates or applies is recorded with what changed, why,
//! the checks that ran, whether the AI Review Council passed, and who or what
//! approved it. Entries are signed over canonical JSON with Ed25519 so the change
//! log serves as a tamper-evident audit record.

use std::collections::BTreeMap;

use ed25519_dalek::{Signature, VerifyingKey};
use fw_protocol::{now_utc_rfc3339, sha256_hex, GateAction};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{GateError, ReceiptSigner};

/// Input payload for recording and signing a Forgeway change-log entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeLogRecordInput {
    pub repo: String,
    #[serde(default)]
    pub pr_number: Option<u64>,
    pub commit_sha: String,
    pub what_changed: String,
    pub why_changed: String,
    #[serde(default)]
    pub checks_ran: Vec<String>,
    pub ai_council_passed: bool,
    pub approved_by: String,
    pub approval_source: String,
    pub gate_action: GateAction,
    #[serde(default)]
    pub receipt_id: Option<String>,
}

/// Canonical payload covered by SHA-256 digesting and Ed25519 signing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct CanonicalChangeLogPayload<'a> {
    pub ai_council_passed: bool,
    pub approval_source: &'a str,
    pub approved_by: &'a str,
    pub checks_ran: &'a [String],
    pub commit_sha: &'a str,
    pub created_at_utc: &'a str,
    pub entry_id: &'a str,
    pub gate_action: GateAction,
    pub pr_number: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prev_entry_sha256: Option<&'a str>,
    pub receipt_id: Option<&'a str>,
    pub repo: &'a str,
    pub what_changed: &'a str,
    pub why_changed: &'a str,
}

/// Tamper-evident Ed25519-signed Forgeway Change Log record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedChangeLogEntry {
    pub entry_id: String,
    pub created_at_utc: String,
    pub repo: String,
    #[serde(default)]
    pub pr_number: Option<u64>,
    pub commit_sha: String,
    pub what_changed: String,
    pub why_changed: String,
    #[serde(default)]
    pub checks_ran: Vec<String>,
    pub ai_council_passed: bool,
    pub approved_by: String,
    pub approval_source: String,
    pub gate_action: GateAction,
    #[serde(default)]
    pub receipt_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev_entry_sha256: Option<String>,
    pub payload_sha256: String,
    pub key_id: String,
    pub signature_hex: String,
}

/// Builds a deterministic canonical JSON payload for `input` and signs it with `signer`,
/// returning a self-contained [`SignedChangeLogEntry`].
pub fn sign_changelog_entry(
    signer: &ReceiptSigner,
    input: ChangeLogRecordInput,
) -> Result<SignedChangeLogEntry, GateError> {
    sign_changelog_entry_chained(signer, input, None)
}

/// Builds a hash-chained deterministic canonical JSON payload for `input`, linking to
/// `prev_entry_sha256` when provided, and signs it with `signer`.
pub fn sign_changelog_entry_chained(
    signer: &ReceiptSigner,
    input: ChangeLogRecordInput,
    prev_entry_sha256: Option<&str>,
) -> Result<SignedChangeLogEntry, GateError> {
    if input.repo.trim().is_empty() {
        return Err(GateError::InvalidInput(
            "changelog repo must not be empty".to_string(),
        ));
    }
    if input.commit_sha.trim().is_empty() {
        return Err(GateError::InvalidInput(
            "changelog commit_sha must not be empty".to_string(),
        ));
    }
    if input.what_changed.trim().is_empty() {
        return Err(GateError::InvalidInput(
            "changelog what_changed must not be empty".to_string(),
        ));
    }
    if input.why_changed.trim().is_empty() {
        return Err(GateError::InvalidInput(
            "changelog why_changed must not be empty".to_string(),
        ));
    }
    if input.approved_by.trim().is_empty() {
        return Err(GateError::InvalidInput(
            "changelog approved_by must not be empty".to_string(),
        ));
    }
    if input.approval_source.trim().is_empty() {
        return Err(GateError::InvalidInput(
            "changelog approval_source must not be empty".to_string(),
        ));
    }

    let prev_sha = prev_entry_sha256
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let created_at_utc = now_utc_rfc3339();
    let seed_material = format!(
        "{}:{}:{:?}:{}:{}:{}:{}:{:?}",
        input.repo,
        input.commit_sha,
        input.pr_number,
        created_at_utc,
        input.what_changed,
        input.approved_by,
        input.approval_source,
        prev_sha,
    );
    let entry_id = format!("chg-{}", &sha256_hex(seed_material.as_bytes())[..16]);

    let canonical_bytes = serialize_canonical_payload(&CanonicalChangeLogPayload {
        ai_council_passed: input.ai_council_passed,
        approval_source: &input.approval_source,
        approved_by: &input.approved_by,
        checks_ran: &input.checks_ran,
        commit_sha: &input.commit_sha,
        created_at_utc: &created_at_utc,
        entry_id: &entry_id,
        gate_action: input.gate_action,
        pr_number: input.pr_number,
        prev_entry_sha256: prev_sha.as_deref(),
        receipt_id: input.receipt_id.as_deref(),
        repo: &input.repo,
        what_changed: &input.what_changed,
        why_changed: &input.why_changed,
    })?;

    let payload_sha256 = sha256_hex(&canonical_bytes);
    let sig_bytes = signer.sign_bytes(&canonical_bytes);

    Ok(SignedChangeLogEntry {
        entry_id,
        created_at_utc,
        repo: input.repo,
        pr_number: input.pr_number,
        commit_sha: input.commit_sha,
        what_changed: input.what_changed,
        why_changed: input.why_changed,
        checks_ran: input.checks_ran,
        ai_council_passed: input.ai_council_passed,
        approved_by: input.approved_by,
        approval_source: input.approval_source,
        gate_action: input.gate_action,
        receipt_id: input.receipt_id,
        prev_entry_sha256: prev_sha,
        payload_sha256,
        key_id: signer.key_id(),
        signature_hex: hex::encode(sig_bytes),
    })
}

/// Verifies a [`SignedChangeLogEntry`] against an Ed25519 `public_key_hex`.
///
/// Returns:
/// - `Err(GateError)` when `public_key_hex` or `signature_hex` is malformed hex.
/// - `Ok(false)` when any covered field, `payload_sha256`, `key_id`, or signature is tampered,
///   or when verified against a mismatched Ed25519 public key.
/// - `Ok(true)` when canonical JSON digest, key binding, and Ed25519 strict verification pass.
pub fn verify_changelog_entry(
    entry: &SignedChangeLogEntry,
    public_key_hex: &str,
) -> Result<bool, GateError> {
    let pk_vec = hex::decode(public_key_hex.trim())
        .map_err(|e| GateError::InvalidHex(format!("invalid public key hex: {e}")))?;
    let pk_bytes: [u8; 32] = pk_vec.try_into().map_err(|v: Vec<u8>| {
        GateError::InvalidHex(format!(
            "Ed25519 public key hex must decode to 32 bytes, got {} bytes",
            v.len()
        ))
    })?;

    let sig_vec = hex::decode(entry.signature_hex.trim())
        .map_err(|e| GateError::InvalidHex(format!("invalid signature_hex: {e}")))?;
    if sig_vec.len() != 64 {
        return Ok(false);
    }

    let Ok(verifying_key) = VerifyingKey::from_bytes(&pk_bytes) else {
        return Ok(false);
    };
    let Ok(sig) = Signature::from_slice(&sig_vec) else {
        return Ok(false);
    };

    let expected_key_id = format!("fw-ed25519-{}", &sha256_hex(&pk_bytes)[..16]);
    if entry.key_id != expected_key_id {
        return Ok(false);
    }

    let canonical_bytes = serialize_canonical_payload(&CanonicalChangeLogPayload {
        ai_council_passed: entry.ai_council_passed,
        approval_source: &entry.approval_source,
        approved_by: &entry.approved_by,
        checks_ran: &entry.checks_ran,
        commit_sha: &entry.commit_sha,
        created_at_utc: &entry.created_at_utc,
        entry_id: &entry.entry_id,
        gate_action: entry.gate_action,
        pr_number: entry.pr_number,
        prev_entry_sha256: entry.prev_entry_sha256.as_deref(),
        receipt_id: entry.receipt_id.as_deref(),
        repo: &entry.repo,
        what_changed: &entry.what_changed,
        why_changed: &entry.why_changed,
    })?;

    if sha256_hex(&canonical_bytes) != entry.payload_sha256 {
        return Ok(false);
    }

    Ok(verifying_key.verify_strict(&canonical_bytes, &sig).is_ok())
}

/// Verifies an ordered (oldest-first) chain of [`SignedChangeLogEntry`] records against
/// `public_key_hex`, checking both every Ed25519 signature and contiguous `prev_entry_sha256` links.
pub fn verify_changelog_chain(
    entries_oldest_first: &[SignedChangeLogEntry],
    public_key_hex: &str,
) -> Result<bool, GateError> {
    let mut expected_prev: Option<&str> = None;
    for entry in entries_oldest_first {
        if !verify_changelog_entry(entry, public_key_hex)? {
            return Ok(false);
        }
        if entry.prev_entry_sha256.as_deref() != expected_prev {
            return Ok(false);
        }
        expected_prev = Some(entry.payload_sha256.as_str());
    }
    Ok(true)
}

fn serialize_canonical_payload(
    payload: &CanonicalChangeLogPayload<'_>,
) -> Result<Vec<u8>, GateError> {
    let raw_val = serde_json::to_value(payload).map_err(|e| GateError::Json(e.to_string()))?;
    let sorted_val = canonicalize_json_value(raw_val);
    serde_json::to_vec(&sorted_val).map_err(|e| GateError::Json(e.to_string()))
}

fn canonicalize_json_value(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let sorted: BTreeMap<String, Value> = map
                .into_iter()
                .map(|(k, v)| (k, canonicalize_json_value(v)))
                .collect();
            let mut out = serde_json::Map::with_capacity(sorted.len());
            for (k, v) in sorted {
                out.insert(k, v);
            }
            Value::Object(out)
        }
        Value::Array(items) => {
            Value::Array(items.into_iter().map(canonicalize_json_value).collect())
        }
        other => other,
    }
}
