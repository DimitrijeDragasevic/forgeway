//! Internal Ed25519 signing and key-verification helpers bridging [`mf_gate::ReceiptSigner`]
//! with RFC 8037 `EdDSA` JWTs and SLSA v1.0 DSSE envelopes.

use ed25519_dalek::{Signature, VerifyingKey};
use mf_gate::ReceiptSigner;

use crate::RunnerError;

/// Signs `message` with the Ed25519 key inside `signer` and strictly self-verifies
/// both public-key identity and the produced signature before returning.
pub(crate) fn sign_ed25519(
    signer: &ReceiptSigner,
    message: &[u8],
) -> Result<Signature, RunnerError> {
    let pk_bytes = decode_public_key_hex_bytes(&signer.public_key_hex())?;
    let verifying_key = VerifyingKey::from_bytes(&pk_bytes)
        .map_err(|e| RunnerError::Crypto(format!("invalid Ed25519 verifying key: {e}")))?;

    let sig_bytes = signer.sign_bytes(message);
    let signature = Signature::from_bytes(&sig_bytes);
    verifying_key
        .verify_strict(message, &signature)
        .map_err(|e| RunnerError::Crypto(format!("Ed25519 self-verification failed: {e}")))?;

    Ok(signature)
}

/// Decodes a 64-character hex Ed25519 public key into its raw 32 bytes.
pub(crate) fn decode_public_key_hex_bytes(public_key_hex: &str) -> Result<[u8; 32], RunnerError> {
    let decoded = hex::decode(public_key_hex.trim())
        .map_err(|e| RunnerError::InvalidHex(format!("invalid public key hex: {e}")))?;
    decoded.try_into().map_err(|v: Vec<u8>| {
        RunnerError::InvalidHex(format!(
            "Ed25519 public key hex must decode to 32 bytes, got {} bytes",
            v.len()
        ))
    })
}

/// Decodes a 64-character hex Ed25519 public key into a [`VerifyingKey`] if structurally valid.
pub(crate) fn parse_verifying_key(bytes: &[u8; 32]) -> Option<VerifyingKey> {
    VerifyingKey::from_bytes(bytes).ok()
}

/// Constant-time string comparison via SHA-256 digest + byte-length check.
pub(crate) fn constant_time_str_eq(expected: &str, provided: &str) -> bool {
    use sha2::{Digest, Sha256};

    let expected_digest = Sha256::digest(expected.as_bytes());
    let provided_digest = Sha256::digest(provided.as_bytes());
    let mut diff = 0u8;
    for (a, b) in expected_digest.iter().zip(provided_digest.iter()) {
        diff |= a ^ b;
    }
    let len_diff = expected.len() ^ provided.len();
    diff == 0 && len_diff == 0
}
