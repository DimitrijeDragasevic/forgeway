//! Slack ChatOps notifications, `v0` HMAC-SHA256 request signature verification,
//! Block Kit builders, and interactive approval callback decoding (`product-plan.md §2`).
//!
//! Per `product-plan.md §2`: *"Approval of an agent's change happens in the pull request.
//! The console, chat and PWA link to it and can record a decision, but the pull request
//! holds the record."*

use bytes::Bytes;
use hmac::{Hmac, Mac};
use http::header::{HeaderName, HeaderValue, ACCEPT, USER_AGENT};
use http::{Method, Uri};
use mf_protocol::{now_utc_rfc3339, RiskLevel};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::Sha256;
use subtle::ConstantTimeEq;

use crate::error::ForgeMcpError;
use crate::forge_client::{send_http1_request, HttpTarget};

type HmacSha256 = Hmac<Sha256>;

/// Parsed interactive approval or rejection decision received from a Slack `block_actions` callback.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlackApprovalDecision {
    pub actor_handle: String,
    pub repo: String,
    pub pr_number: u64,
    pub commit_sha: String,
    pub approved: bool,
    pub action_ts: String,
}

/// Computes the Slack `X-Slack-Signature` (`v0=<hex>`) over `"v0:{timestamp}:{raw_body}"`.
pub fn compute_slack_signature(signing_secret: &[u8], timestamp: &str, raw_body: &[u8]) -> String {
    let mut mac =
        HmacSha256::new_from_slice(signing_secret).expect("HMAC-SHA256 accepts any key length");
    mac.update(b"v0:");
    mac.update(timestamp.as_bytes());
    mac.update(b":");
    mac.update(raw_body);
    format!("v0={}", hex::encode(mac.finalize().into_bytes()))
}

/// Verifies a Slack `X-Slack-Signature` (`v0=<hex>`) and `X-Slack-Request-Timestamp`
/// in constant time (`subtle::ConstantTimeEq`), rejecting replay attempts outside `max_skew_secs`.
pub fn verify_slack_signature(
    signing_secret: &[u8],
    timestamp: &str,
    signature_header: &str,
    raw_body: &[u8],
    now_epoch_secs: i64,
    max_skew_secs: i64,
) -> bool {
    if signing_secret.is_empty() || max_skew_secs < 0 {
        return false;
    }
    if timestamp.is_empty() || timestamp != timestamp.trim() {
        return false;
    }

    let Ok(ts) = timestamp.parse::<i64>() else {
        return false;
    };

    let skew = (i128::from(now_epoch_secs) - i128::from(ts)).abs();
    if skew > i128::from(max_skew_secs) {
        return false;
    }

    let Some(hex_digest) = signature_header.trim().strip_prefix("v0=") else {
        return false;
    };
    let Ok(provided_bytes) = hex::decode(hex_digest) else {
        return false;
    };
    if provided_bytes.len() != 32 {
        return false;
    }

    let Ok(mut mac) = HmacSha256::new_from_slice(signing_secret) else {
        return false;
    };
    mac.update(b"v0:");
    mac.update(timestamp.as_bytes());
    mac.update(b":");
    mac.update(raw_body);
    let expected = mac.finalize().into_bytes();

    bool::from(expected.as_slice().ct_eq(provided_bytes.as_slice()))
}

/// Builds a Slack Block Kit message for PR human-approval review with interactive
/// `approve_pr` and `reject_pr` buttons plus a direct link to the canonical Pull Request.
pub fn build_slack_pr_approval_blocks(
    repo: &str,
    pr_number: u64,
    commit_sha: &str,
    risk: RiskLevel,
    summary: &str,
    pr_url: &str,
) -> Value {
    let risk_str = match risk {
        RiskLevel::Low => "low",
        RiskLevel::Medium => "medium",
        RiskLevel::High => "high",
        RiskLevel::Critical => "critical",
    };

    let button_value = json!({
        "repo": repo,
        "pr_number": pr_number,
        "commit_sha": commit_sha,
        "pr_url": pr_url,
    })
    .to_string();

    json!({
        "text": format!(
            "Makefast PR #{pr_number} in {repo} ({commit_sha}) awaits approval [risk: {risk_str}]"
        ),
        "blocks": [
            {
                "type": "header",
                "text": {
                    "type": "plain_text",
                    "text": format!("Makefast Proof Gate — PR #{pr_number} ({repo})")
                }
            },
            {
                "type": "section",
                "text": {
                    "type": "mrkdwn",
                    "text": format!(
                        "*Repository:* `{repo}`\n*Pull Request:* <{pr_url}|#{pr_number}> _(canonical record)_\n*Commit:* `{commit_sha}`\n*Computed Risk:* `{risk_str}`\n*Summary:* {summary}"
                    )
                }
            },
            {
                "type": "actions",
                "block_id": "makefast_pr_approval",
                "elements": [
                    {
                        "type": "button",
                        "action_id": "approve_pr",
                        "style": "primary",
                        "text": {
                            "type": "plain_text",
                            "text": "Approve Change"
                        },
                        "value": button_value
                    },
                    {
                        "type": "button",
                        "action_id": "reject_pr",
                        "style": "danger",
                        "text": {
                            "type": "plain_text",
                            "text": "Reject Change"
                        },
                        "value": button_value
                    },
                    {
                        "type": "button",
                        "action_id": "open_pr_link",
                        "text": {
                            "type": "plain_text",
                            "text": "Open Pull Request"
                        },
                        "url": pr_url
                    }
                ]
            }
        ]
    })
}

/// Builds a Slack Block Kit incident alarm notification linking to the Makefast console.
pub fn build_slack_alarm_blocks(
    service: &str,
    title: &str,
    error_rate_pct: impl Into<Option<f64>>,
    incident_id: &str,
    console_url: &str,
) -> Value {
    let err_rate_str = match error_rate_pct.into() {
        Some(pct) => format!("{pct:.2}%"),
        None => "n/a".to_string(),
    };

    json!({
        "text": format!("Makefast Alarm [{incident_id}] on {service}: {title} (error rate: {err_rate_str})"),
        "blocks": [
            {
                "type": "header",
                "text": {
                    "type": "plain_text",
                    "text": format!("ALARM: {service} — {title}")
                }
            },
            {
                "type": "section",
                "fields": [
                    {
                        "type": "mrkdwn",
                        "text": format!("*Service:*\n`{service}`")
                    },
                    {
                        "type": "mrkdwn",
                        "text": format!("*Incident ID:*\n`{incident_id}`")
                    },
                    {
                        "type": "mrkdwn",
                        "text": format!("*5xx Error Rate:*\n`{err_rate_str}`")
                    },
                    {
                        "type": "mrkdwn",
                        "text": format!("*Console & Repro Fork:*\n<{console_url}|Inspect in Makefast Console>")
                    }
                ]
            }
        ]
    })
}

/// Posts a JSON Block Kit payload to a live Slack incoming webhook URL over HTTP/1.1.
pub async fn post_slack_webhook(webhook_url: &str, payload: &Value) -> Result<(), ForgeMcpError> {
    let trimmed = webhook_url.trim();
    if trimmed.is_empty() {
        return Err(ForgeMcpError::InvalidInput(
            "webhook_url must not be empty".to_string(),
        ));
    }

    let uri: Uri = trimmed.parse().map_err(|e: http::uri::InvalidUri| {
        ForgeMcpError::InvalidInput(format!("invalid Slack webhook URL `{trimmed}`: {e}"))
    })?;

    match uri.scheme_str() {
        Some("http") => {}
        Some(other) => {
            return Err(ForgeMcpError::InvalidInput(format!(
                "unsupported URI scheme `{other}` in Slack webhook URL (expected `http`)"
            )));
        }
        None => {
            return Err(ForgeMcpError::InvalidInput(
                "Slack webhook URL missing scheme".to_string(),
            ));
        }
    }

    let authority = uri
        .authority()
        .ok_or_else(|| ForgeMcpError::InvalidInput("Slack webhook URL missing authority".into()))?
        .as_str()
        .to_string();
    let host_raw = uri
        .host()
        .ok_or_else(|| ForgeMcpError::InvalidInput("Slack webhook URL missing host".into()))?;
    let connect_host = host_raw
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host_raw)
        .to_string();
    let port = uri.port_u16().unwrap_or(80);
    let path_and_query = uri
        .path_and_query()
        .map(|pq| pq.as_str().to_string())
        .unwrap_or_else(|| "/".to_string());

    let extra_headers: Vec<(HeaderName, HeaderValue)> = vec![
        (USER_AGENT, HeaderValue::from_static("makefast-slack/1.0")),
        (
            ACCEPT,
            HeaderValue::from_static("application/json, text/plain, */*"),
        ),
    ];

    let body = Bytes::from(serde_json::to_vec(payload)?);
    send_http1_request(
        HttpTarget {
            connect_host: &connect_host,
            port,
            authority: &authority,
        },
        Method::POST,
        &path_and_query,
        &extra_headers,
        Some(body),
        None,
    )
    .await?;

    Ok(())
}

/// Parses an interactive Slack callback body in either direct JSON format or standard
/// `application/x-www-form-urlencoded` (`payload=<percent-encoded-json>`) format.
pub fn parse_slack_interaction_payload(
    raw_body: &[u8],
) -> Result<SlackApprovalDecision, ForgeMcpError> {
    let raw_str = std::str::from_utf8(raw_body).map_err(|e| {
        ForgeMcpError::InvalidInput(format!("Slack interaction body is not valid UTF-8: {e}"))
    })?;
    let trimmed = raw_str.trim();
    if trimmed.is_empty() {
        return Err(ForgeMcpError::InvalidInput(
            "Slack interaction body must not be empty".to_string(),
        ));
    }

    let root: Value = if trimmed.starts_with('{') {
        serde_json::from_str(trimmed)?
    } else {
        let decoded_json = extract_urlencoded_payload_field(trimmed)?;
        serde_json::from_str(&decoded_json)?
    };

    let actor_handle = root
        .pointer("/user/username")
        .and_then(Value::as_str)
        .or_else(|| root.pointer("/user/name").and_then(Value::as_str))
        .or_else(|| root.pointer("/user/id").and_then(Value::as_str))
        .or_else(|| root.get("actor_handle").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ForgeMcpError::InvalidInput(
                "Slack interaction payload missing `user.username` / `actor_handle`".to_string(),
            )
        })?
        .to_string();

    let first_action = root
        .get("actions")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first());

    let approved = if let Some(action) = first_action {
        let action_id = action
            .get("action_id")
            .and_then(Value::as_str)
            .unwrap_or("");
        match action_id {
            "approve_pr" => true,
            "reject_pr" => false,
            other => {
                return Err(ForgeMcpError::InvalidInput(format!(
                    "unsupported Slack action_id `{other}` (expected `approve_pr` or `reject_pr`)"
                )));
            }
        }
    } else if let Some(b) = root.get("approved").and_then(Value::as_bool) {
        b
    } else {
        return Err(ForgeMcpError::InvalidInput(
            "Slack interaction payload missing `actions[0]` or `approved`".to_string(),
        ));
    };

    let embedded_meta: Option<Value> = first_action
        .and_then(|a| a.get("value"))
        .and_then(Value::as_str)
        .and_then(|val_str| serde_json::from_str::<Value>(val_str).ok());

    let repo = embedded_meta
        .as_ref()
        .and_then(|m| m.get("repo"))
        .and_then(Value::as_str)
        .or_else(|| root.get("repo").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ForgeMcpError::InvalidInput("Slack interaction payload missing `repo`".to_string())
        })?
        .to_string();

    let pr_number = embedded_meta
        .as_ref()
        .and_then(|m| m.get("pr_number"))
        .and_then(Value::as_u64)
        .or_else(|| root.get("pr_number").and_then(Value::as_u64))
        .filter(|&n| n > 0)
        .ok_or_else(|| {
            ForgeMcpError::InvalidInput(
                "Slack interaction payload missing positive `pr_number`".to_string(),
            )
        })?;

    let commit_sha = embedded_meta
        .as_ref()
        .and_then(|m| m.get("commit_sha"))
        .and_then(Value::as_str)
        .or_else(|| root.get("commit_sha").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ForgeMcpError::InvalidInput(
                "Slack interaction payload missing `commit_sha`".to_string(),
            )
        })?
        .to_string();

    let action_ts = first_action
        .and_then(|a| a.get("action_ts"))
        .and_then(Value::as_str)
        .or_else(|| root.get("action_ts").and_then(Value::as_str))
        .or_else(|| {
            root.pointer("/container/message_ts")
                .and_then(Value::as_str)
        })
        .or_else(|| root.pointer("/message/ts").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(now_utc_rfc3339);

    Ok(SlackApprovalDecision {
        actor_handle,
        repo,
        pr_number,
        commit_sha,
        approved,
        action_ts,
    })
}

fn extract_urlencoded_payload_field(form: &str) -> Result<String, ForgeMcpError> {
    for pair in form.split('&') {
        let Some((raw_key, raw_val)) = pair.split_once('=') else {
            continue;
        };
        let key = percent_decode_form_component(raw_key)?;
        if key == "payload" {
            return percent_decode_form_component(raw_val);
        }
    }
    Err(ForgeMcpError::InvalidInput(
        "URL-encoded Slack body missing `payload=` field".to_string(),
    ))
}

fn percent_decode_form_component(input: &str) -> Result<String, ForgeMcpError> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;

    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' => {
                if i + 2 >= bytes.len() {
                    return Err(ForgeMcpError::InvalidInput(
                        "incomplete percent-escape in form payload".to_string(),
                    ));
                }
                let hi = hex_nibble(bytes[i + 1]).ok_or_else(|| {
                    ForgeMcpError::InvalidInput("invalid hex digit in percent-escape".to_string())
                })?;
                let lo = hex_nibble(bytes[i + 2]).ok_or_else(|| {
                    ForgeMcpError::InvalidInput("invalid hex digit in percent-escape".to_string())
                })?;
                out.push((hi << 4) | lo);
                i += 3;
            }
            other => {
                out.push(other);
                i += 1;
            }
        }
    }

    String::from_utf8(out).map_err(|e| {
        ForgeMcpError::InvalidInput(format!("percent-decoded form field is invalid UTF-8: {e}"))
    })
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
