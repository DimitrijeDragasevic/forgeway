//! GitHub App `X-Hub-Signature-256` constant-time HMAC-SHA256 verification and
//! `pull_request` / `merge_group` webhook event ingestion into [`JobQueue`].

use hmac::{Hmac, Mac};
use mf_protocol::{ControlJob, JobKind};
use serde_json::Value;
use sha2::Sha256;
use subtle::ConstantTimeEq;

use crate::error::ControlError;
use crate::queue::JobQueue;

type HmacSha256 = Hmac<Sha256>;

/// Computes the GitHub `X-Hub-Signature-256` header value (`sha256=<hex>`) for `(secret, body)`.
pub fn compute_github_signature(secret: &[u8], body: &[u8]) -> String {
    let mut mac = HmacSha256::new_from_slice(secret).expect("HMAC-SHA256 accepts any key length");
    mac.update(body);
    format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
}

/// Verifies a GitHub App `X-Hub-Signature-256` (`sha256=<hex>`) HMAC-SHA256 signature
/// using [`subtle::ConstantTimeEq`] so timing side-channels are impossible.
pub fn verify_github_signature(secret: &[u8], signature_header: &str, body: &[u8]) -> bool {
    if secret.is_empty() {
        return false;
    }

    let Some(hex_digest) = signature_header.trim().strip_prefix("sha256=") else {
        return false;
    };

    let Ok(provided_bytes) = hex::decode(hex_digest) else {
        return false;
    };
    if provided_bytes.len() != 32 {
        return false;
    }

    let Ok(mut mac) = HmacSha256::new_from_slice(secret) else {
        return false;
    };
    mac.update(body);
    let expected = mac.finalize().into_bytes();

    bool::from(expected.as_slice().ct_eq(provided_bytes.as_slice()))
}

/// Parses an incoming GitHub App webhook payload and enqueues a proof job when actionable:
///
/// - `pull_request` with `action` in `["opened", "synchronize", "reopened"]` -> [`JobKind::PrProof`]
/// - `merge_group` with `action == "checks_requested"` -> [`JobKind::MergeGroupProof`]
/// - All other events / actions (`ping`, `pull_request` `closed`, etc.) -> `Ok(None)`.
pub fn handle_github_webhook_event(
    queue: &JobQueue,
    github_event: &str,
    body: &[u8],
) -> Result<Option<ControlJob>, ControlError> {
    let raw_json = std::str::from_utf8(body)
        .map_err(|e| ControlError::InvalidInput(format!("webhook body is not valid UTF-8: {e}")))?;
    let payload: Value = serde_json::from_str(raw_json)?;

    match github_event.trim() {
        "pull_request" => {
            let action = payload.get("action").and_then(Value::as_str).unwrap_or("");
            if !matches!(action, "opened" | "synchronize" | "reopened") {
                return Ok(None);
            }

            let repo = required_non_empty_str(&payload, "/repository/full_name", "pull_request")?;
            let pr_number = payload
                .get("number")
                .and_then(Value::as_u64)
                .or_else(|| {
                    payload
                        .pointer("/pull_request/number")
                        .and_then(Value::as_u64)
                })
                .ok_or_else(|| {
                    ControlError::InvalidInput(
                        "missing pull_request number in webhook payload".to_string(),
                    )
                })?;
            let head_sha =
                required_non_empty_str(&payload, "/pull_request/head/sha", "pull_request")?;

            let job = queue.enqueue(JobKind::PrProof, repo, Some(pr_number), head_sha, raw_json)?;
            Ok(Some(job))
        }
        "merge_group" => {
            let action = payload.get("action").and_then(Value::as_str).unwrap_or("");
            if action != "checks_requested" {
                return Ok(None);
            }

            let repo = required_non_empty_str(&payload, "/repository/full_name", "merge_group")?;
            let head_sha =
                required_non_empty_str(&payload, "/merge_group/head_sha", "merge_group")?;

            let job = queue.enqueue(JobKind::MergeGroupProof, repo, None, head_sha, raw_json)?;
            Ok(Some(job))
        }
        _ => Ok(None),
    }
}

fn required_non_empty_str<'a>(
    payload: &'a Value,
    pointer: &str,
    event_name: &str,
) -> Result<&'a str, ControlError> {
    payload
        .pointer(pointer)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ControlError::InvalidInput(format!(
                "missing or empty `{pointer}` in `{event_name}` webhook payload"
            ))
        })
}
