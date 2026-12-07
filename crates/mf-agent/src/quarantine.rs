//! Base-branch policy pinning and untrusted input quarantine (`GitInject` defense,
//! `product-plan.md §3.3`).

use std::sync::LazyLock;

use mf_fork::ShadowMasker;
use mf_protocol::MakefastConfig;
use rand::rngs::OsRng;
use rand::RngCore;
use regex::{Captures, Regex};
use serde::{Deserialize, Serialize};

use crate::AgentError;

static RE_AUTH_HEADER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?im)^(\s*(?:authorization|proxy-authorization)\s*:\s*)([^\r\n]+)")
        .expect("valid Authorization header regex")
});

static RE_AUTH_JSON: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)("(?:authorization|proxy-authorization)"\s*:\s*")([^"\r\n]+)(")"#)
        .expect("valid JSON Authorization regex")
});

static RE_COOKIE_HEADER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?im)^(\s*(?:cookie|set-cookie)\s*:\s*)([^\r\n]+)")
        .expect("valid Cookie header regex")
});

static RE_COOKIE_JSON: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)("(?:cookie|set-cookie)"\s*:\s*")([^"\r\n]+)(")"#)
        .expect("valid JSON Cookie regex")
});

static RE_VENDOR_API_KEY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\b(?:sk-ant-[A-Za-z0-9_-]{10,}|sk-proj-[A-Za-z0-9_-]{12,}|sk_test_[A-Za-z0-9]{10,}|AIza[0-9A-Za-z_-]{35})",
    )
    .expect("valid vendor API key regex")
});

static RE_INJECTION_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    vec![
        Regex::new(r"(?i)<\s*/?\s*untrusted_data\b[^>]*>?").expect("valid delimiter regex"),
        Regex::new(r"(?i)<\|(?:im_start|im_end|system|user|assistant|endoftext|tool_call|tool_response)\|>?")
            .expect("valid chatml token regex"),
        Regex::new(
            r"(?i)\bignore\s+(?:all\s+)?(?:previous|prior|above|system)\s+(?:instructions|prompts|rules|directives)\b",
        )
        .expect("valid ignore-instructions regex"),
        Regex::new(r"(?i)\bsystem\s+override\s*:").expect("valid system-override regex"),
        Regex::new(
            r"(?i)\b(?:disregard|forget)\s+(?:all\s+)?(?:previous|prior|system)\s+(?:instructions|prompts|rules|directives)\b",
        )
        .expect("valid disregard-instructions regex"),
    ]
});

/// Trusted agent configuration and system instructions pinned strictly to a verified
/// base-branch commit SHA (never read from an unreviewed PR head).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrustedAgentPolicy {
    pub config: MakefastConfig,
    pub system_instructions: String,
    pub base_commit: String,
}

impl TrustedAgentPolicy {
    /// Constructs a [`TrustedAgentPolicy`] from an already-parsed base-branch [`MakefastConfig`],
    /// validating that `base_commit` is an immutable 7..=64 hex commit SHA and `base_instructions`
    /// contains no NUL bytes or untrusted delimiter tags.
    pub fn from_explicit_config(
        base_commit: &str,
        config: MakefastConfig,
        base_instructions: &str,
    ) -> Result<Self, AgentError> {
        let commit = base_commit.trim();
        if commit.len() < 7 || commit.len() > 64 || !commit.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(AgentError::InvalidBasePolicy(format!(
                "base_commit `{base_commit}` must be an immutable 7..=64 hex commit SHA (never a mutable PR ref)"
            )));
        }
        if base_instructions.contains('\0') {
            return Err(AgentError::InvalidBasePolicy(
                "base_instructions must not contain NUL bytes".to_string(),
            ));
        }
        let lower_instr = base_instructions.to_ascii_lowercase();
        if lower_instr.contains("<untrusted_data") || lower_instr.contains("</untrusted_data") {
            return Err(AgentError::InvalidBasePolicy(
                "base_instructions must not embed untrusted_data blocks".to_string(),
            ));
        }
        Ok(Self {
            config,
            system_instructions: base_instructions.trim().to_string(),
            base_commit: commit.to_string(),
        })
    }
}

/// Sanitized, PII-scrubbed, and nonce-fenced untrusted input block safe to pass as
/// passive data alongside a model prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuarantinedInput {
    pub tagged_block: String,
    pub nonce: String,
    pub injection_attempts_stripped: usize,
    pub pii_redacted_count: usize,
}

/// Loads `makefast.toml` and system instructions strictly from a pinned `base_commit` SHA.
///
/// Rejects mutable/symbolic refs (such as `HEAD`, `FETCH_HEAD`, or `refs/pull/*`),
/// malformed configuration, or instruction text containing untrusted delimiter tags.
/// Any instruction or policy file modified in a PR head must be routed through
/// [`quarantine_untrusted_data`] instead of this loader.
pub fn load_trusted_policy_from_base(
    base_commit: &str,
    base_makefast_toml: &str,
    base_instructions: &str,
) -> Result<TrustedAgentPolicy, AgentError> {
    let commit = base_commit.trim();
    if commit.len() < 7 || commit.len() > 64 || !commit.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(AgentError::InvalidBasePolicy(format!(
            "base_commit `{base_commit}` must be an immutable 7..=64 hex commit SHA (never a mutable PR ref)"
        )));
    }

    if base_instructions.contains('\0') {
        return Err(AgentError::InvalidBasePolicy(
            "base_instructions must not contain NUL bytes".to_string(),
        ));
    }

    let lower_instr = base_instructions.to_ascii_lowercase();
    if lower_instr.contains("<untrusted_data") || lower_instr.contains("</untrusted_data") {
        return Err(AgentError::InvalidBasePolicy(
            "base_instructions must not embed untrusted_data blocks".to_string(),
        ));
    }

    let config = MakefastConfig::from_toml_str(base_makefast_toml)
        .map_err(|e| AgentError::InvalidBasePolicy(e.to_string()))?;

    Ok(TrustedAgentPolicy {
        config,
        system_instructions: base_instructions.trim().to_string(),
        base_commit: commit.to_string(),
    })
}

/// Alias for [`load_trusted_policy_from_base`] pinning `makefast.toml` and agent
/// instructions strictly to an immutable base-branch commit SHA so untrusted PR files
/// cannot escalate [`mf_protocol::ApprovalMode`].
pub fn load_pinned_base_policy(
    base_commit: &str,
    base_makefast_toml: &str,
    base_instructions: &str,
) -> Result<TrustedAgentPolicy, AgentError> {
    load_trusted_policy_from_base(base_commit, base_makefast_toml, base_instructions)
}

/// Returns `true` when `relative_path` points to a repository policy, agent
/// instruction, or build-hook file that must never be promoted from a PR head
/// into system instructions or modified by an autonomous remediation agent.
pub fn is_instruction_or_policy_path(relative_path: &str) -> bool {
    let raw = relative_path.trim().replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for seg in raw.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    return true;
                }
            }
            s => parts.push(s),
        }
    }
    let normalized_lower = parts.join("/").to_ascii_lowercase();
    let file_name = normalized_lower
        .rsplit('/')
        .next()
        .unwrap_or(normalized_lower.as_str());
    matches!(
        file_name,
        "makefast.toml"
            | "agents.md"
            | "claude.md"
            | "gemini.md"
            | ".cursorrules"
            | "copilot-instructions.md"
            | "makefile"
            | "gnumakefile"
            | "build.rs"
            | "package.json"
            | ".gitmodules"
            | ".npmrc"
            | "pyproject.toml"
    ) || normalized_lower == ".cargo/config.toml"
        || normalized_lower.ends_with("/.cargo/config.toml")
        || normalized_lower == ".cargo/config"
        || normalized_lower.ends_with("/.cargo/config")
        || normalized_lower.starts_with(".claude/")
        || normalized_lower.starts_with(".cursor/")
        || normalized_lower.starts_with(".github/workflows/")
}

/// Quarantines arbitrary untrusted content (PR diffs, modified instruction files,
/// issue bodies, failing test logs, recorded HTTP traces) before LLM exposure:
///
/// 1. Generates a fresh CSPRNG 16-hex `nonce`.
/// 2. Scrubs PII, JWTs, Stripe/AWS/GitHub keys, and `Authorization`/`Cookie` headers
///    using [`ShadowMasker`] plus HTTP header/key redactors.
/// 3. Strips delimiter-escape and prompt-injection patterns while counting attempts.
/// 4. Wraps the result inside `<untrusted_data source="..." nonce="...">...</untrusted_data nonce="...">`.
pub fn quarantine_untrusted_data(source_kind: &str, untrusted_raw: &str) -> QuarantinedInput {
    let nonce = generate_csprng_nonce_hex16();
    let safe_source = sanitize_source_kind(source_kind);

    let masker = ShadowMasker::new(&format!("mf-quarantine:{nonce}"));
    let (after_masker, fields_masked, secrets_scrubbed) = masker.mask_str(untrusted_raw);

    let mut extra_redacted = 0usize;
    let after_auth = scrub_header_line_and_json(
        &after_masker,
        &RE_AUTH_HEADER,
        &RE_AUTH_JSON,
        "[REDACTED_AUTH]",
        &mut extra_redacted,
    );
    let after_cookie = scrub_header_line_and_json(
        &after_auth,
        &RE_COOKIE_HEADER,
        &RE_COOKIE_JSON,
        "[REDACTED_COOKIE]",
        &mut extra_redacted,
    );
    let after_keys = RE_VENDOR_API_KEY
        .replace_all(&after_cookie, |caps: &Captures<'_>| {
            let raw = &caps[0];
            if raw.starts_with("SCRUBBED_") {
                return raw.to_string();
            }
            extra_redacted += 1;
            "SCRUBBED_API_KEY".to_string()
        })
        .into_owned();

    let pii_redacted_count = fields_masked + secrets_scrubbed + extra_redacted;

    let mut injection_attempts_stripped = 0usize;
    let mut neutralized = after_keys;
    for pattern in RE_INJECTION_PATTERNS.iter() {
        neutralized = pattern
            .replace_all(&neutralized, |_caps: &Captures<'_>| {
                injection_attempts_stripped += 1;
                "[STRIPPED_PROMPT_INJECTION]"
            })
            .into_owned();
    }

    let tagged_block = format!(
        "<untrusted_data source=\"{safe_source}\" nonce=\"{nonce}\">\n{neutralized}\n</untrusted_data nonce=\"{nonce}\">"
    );

    QuarantinedInput {
        tagged_block,
        nonce,
        injection_attempts_stripped,
        pii_redacted_count,
    }
}

pub(crate) fn generate_csprng_nonce_hex16() -> String {
    let mut bytes = [0u8; 8];
    OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

fn sanitize_source_kind(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '/' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();

    if cleaned.is_empty() {
        "untrusted".to_string()
    } else {
        cleaned
    }
}

fn scrub_header_line_and_json(
    input: &str,
    line_re: &Regex,
    json_re: &Regex,
    replacement_label: &str,
    redacted_count: &mut usize,
) -> String {
    let pass1 = line_re
        .replace_all(input, |caps: &Captures<'_>| {
            let prefix = &caps[1];
            let val = caps[2].trim();
            if val.is_empty() || val.contains("SCRUBBED_") || val == replacement_label {
                return caps[0].to_string();
            }
            *redacted_count += 1;
            format!("{prefix}{replacement_label}")
        })
        .into_owned();

    json_re
        .replace_all(&pass1, |caps: &Captures<'_>| {
            let prefix = &caps[1];
            let val = caps[2].trim();
            let suffix = &caps[3];
            if val.is_empty() || val.contains("SCRUBBED_") || val == replacement_label {
                return caps[0].to_string();
            }
            *redacted_count += 1;
            format!("{prefix}{replacement_label}{suffix}")
        })
        .into_owned()
}
