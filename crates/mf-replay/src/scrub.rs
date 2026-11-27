//! L7 boundary PII header & credential token redactor and corpus persistence.

use std::collections::BTreeMap;
use std::path::Path;

use mf_protocol::{sha256_hex, ReplayCorpus};

use crate::ReplayError;

const REDACTED_PREFIX: &str = "REDACTED-SHA256:";

/// Sensitive HTTP headers that must never persist in unredacted form in a replay corpus.
const SENSITIVE_HEADERS: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "cookie",
    "set-cookie",
    "x-api-key",
    "x-auth-token",
    "x-csrf-token",
    "x-xsrf-token",
    "x-amz-security-token",
    "x-goog-api-key",
    "x-hub-signature-256",
    "x-stripe-signature",
];

const SENSITIVE_QUERY_KEYS: &[&str] = &[
    "token",
    "api_key",
    "apikey",
    "access_token",
    "refresh_token",
    "secret",
    "client_secret",
    "password",
    "sig",
    "signature",
];

const SENSITIVE_JSON_KEYS: &[&str] = &[
    "password",
    "passwd",
    "secret",
    "client_secret",
    "api_key",
    "access_token",
    "refresh_token",
    "id_token",
    "private_key",
];

/// Lowercases all header names and deterministically redacts sensitive authentication
/// and session headers (`authorization`, `proxy-authorization`, `cookie`, `set-cookie`,
/// `x-api-key`, `x-auth-token`) into `REDACTED-SHA256:<12hex>`.
pub fn scrub_headers(headers: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for (name, value) in headers {
        let lower = name.to_ascii_lowercase();
        let scrubbed_val = if is_sensitive_header(&lower) {
            if is_already_redacted(value) {
                value.clone()
            } else {
                let digest = sha256_hex(value.as_bytes());
                format!("{REDACTED_PREFIX}{}", &digest[..12])
            }
        } else {
            value.clone()
        };
        out.insert(lower, scrubbed_val);
    }
    out
}

fn is_sensitive_header(lower_name: &str) -> bool {
    SENSITIVE_HEADERS.contains(&lower_name)
}

/// Scrubs sensitive query parameters (`?token=...&api_key=...`) in a request path+query.
pub fn scrub_path_and_query(path_and_query: &str) -> String {
    let Some((path, query)) = path_and_query.split_once('?') else {
        return path_and_query.to_string();
    };
    let parts: Vec<String> = query
        .split('&')
        .map(|pair| {
            if let Some((k, v)) = pair.split_once('=') {
                let lower_k = k.to_ascii_lowercase();
                if SENSITIVE_QUERY_KEYS.contains(&lower_k.as_str()) && !is_already_redacted(v) {
                    let digest = sha256_hex(v.as_bytes());
                    return format!("{k}={REDACTED_PREFIX}{}", &digest[..12]);
                }
            }
            pair.to_string()
        })
        .collect();
    format!("{path}?{}", parts.join("&"))
}

/// Scrubs sensitive credential fields inside JSON HTTP bodies when `scrub_pii = true`.
pub fn scrub_body_text(body: &str) -> String {
    let Ok(mut val) = serde_json::from_str::<serde_json::Value>(body) else {
        return body.to_string();
    };
    if scrub_json_value(&mut val) {
        serde_json::to_string(&val).unwrap_or_else(|_| body.to_string())
    } else {
        body.to_string()
    }
}

fn scrub_json_value(val: &mut serde_json::Value) -> bool {
    let mut changed = false;
    match val {
        serde_json::Value::Object(map) => {
            for (k, v) in map.iter_mut() {
                let lower = k.to_ascii_lowercase();
                if SENSITIVE_JSON_KEYS.contains(&lower.as_str()) {
                    if let serde_json::Value::String(s) = v {
                        if !is_already_redacted(s) {
                            let digest = sha256_hex(s.as_bytes());
                            *s = format!("{REDACTED_PREFIX}{}", &digest[..12]);
                            changed = true;
                        }
                    }
                } else if scrub_json_value(v) {
                    changed = true;
                }
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                if scrub_json_value(item) {
                    changed = true;
                }
            }
        }
        _ => {}
    }
    changed
}

fn is_already_redacted(value: &str) -> bool {
    if let Some(hex_suffix) = value.strip_prefix(REDACTED_PREFIX) {
        hex_suffix.len() == 12
            && hex_suffix
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    } else {
        false
    }
}

/// Persists a [`ReplayCorpus`] as pretty-printed JSON at `path`, creating parent directories
/// if needed.
pub fn save_corpus(path: &Path, corpus: &ReplayCorpus) -> Result<(), ReplayError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let bytes = serde_json::to_vec_pretty(corpus)?;
    std::fs::write(path, bytes)?;
    Ok(())
}

/// Loads and deserializes a [`ReplayCorpus`] from JSON on disk at `path`.
pub fn load_corpus(path: &Path) -> Result<ReplayCorpus, ReplayError> {
    let bytes = std::fs::read(path)?;
    let corpus = serde_json::from_slice(&bytes)?;
    Ok(corpus)
}
