//! Shadow-Masked Golden Parent deterministic PII and secret stream masker.

use std::fs;
use std::path::Path;
use std::sync::LazyLock;

use hmac::{Hmac, Mac};
use mf_protocol::MaskingReport;
use regex::{Captures, Regex};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use crate::storage::write_file_cow_safe;
use crate::ForkError;

type HmacSha256 = Hmac<Sha256>;

/// Deterministic seeded administrator test account written to `.makefast/seeded_accounts.json`.
pub const SEEDED_ADMIN_EMAIL: &str = "test-admin@masked.invalid";
/// Deterministic seeded member test account written to `.makefast/seeded_accounts.json`.
pub const SEEDED_MEMBER_EMAIL: &str = "test-member@masked.invalid";

const TEXT_EXTENSIONS: &[&str] = &[
    "sql",
    "json",
    "jsonl",
    "csv",
    "tsv",
    "env",
    "toml",
    "yaml",
    "yml",
    "txt",
    "conf",
    "ini",
    "cfg",
    "properties",
    "xml",
    "pem",
    "key",
];

static RE_PEM_PRIVATE_KEY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*?-----END [A-Z0-9 ]*PRIVATE KEY-----")
        .expect("valid PEM regex")
});

static RE_URI_PASSWORD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)((?:postgres(?:ql)?|mysql|redis(?:s)?|amqp(?:s)?|mongodb(?:\+srv)?)://[^:\s/@]+:)([^@\s/]+)(@)")
        .expect("valid URI password regex")
});

static RE_JWT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\beyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\b").expect("valid JWT regex")
});

static RE_AWS_KEY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b").expect("valid AWS key regex"));

static RE_STRIPE_LIVE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(?:sk|rk)_(?:live|test)_[A-Za-z0-9_]+\b").expect("valid Stripe key regex")
});

static RE_GITHUB_TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(?:gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,})\b")
        .expect("valid GitHub token regex")
});

static RE_ANTHROPIC_KEY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\bsk-ant-[A-Za-z0-9_-]{16,}\b").expect("valid Anthropic API key regex")
});

static RE_OPENAI_KEY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\bsk-(?:proj-|svcacct-|admin-)?[A-Za-z0-9_-]{16,}\b")
        .expect("valid OpenAI API key regex")
});

static RE_GOOGLE_API_KEY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\bAIza[0-9A-Za-z_-]{20,}\b").expect("valid Google API key regex")
});

static RE_SLACK_TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\bxox[baprs]-[0-9A-Za-z-]{10,}\b").expect("valid Slack token regex")
});

static RE_BEARER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(Bearer\s+)([A-Za-z0-9._~+/=-]{8,})").expect("valid Bearer token regex")
});

static RE_KV_DOUBLE_QUOTED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\b((?:password|passwd|api[_-]key|client[_-]secret|oauth[_-]token|access[_-]token|refresh[_-]token|secret[_-]key|private[_-]key|webhook[_-]secret|aws[_-]secret[_-]access[_-]key)"?\s*[:=]\s*")([^"\r\n]+)(")"#)
        .expect("valid double-quoted KV secret regex")
});

static RE_KV_SINGLE_QUOTED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b((?:password|passwd|api[_-]key|client[_-]secret|oauth[_-]token|access[_-]token|refresh[_-]token|secret[_-]key|private[_-]key|webhook[_-]secret|aws[_-]secret[_-]access[_-]key)'?\s*[:=]\s*')([^'\r\n]+)(')")
        .expect("valid single-quoted KV secret regex")
});

static RE_KV_UNQUOTED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\b((?:password|passwd|api[_-]key|client[_-]secret|oauth[_-]token|access[_-]token|refresh[_-]token|secret[_-]key|private[_-]key|webhook[_-]secret|aws[_-]secret[_-]access[_-]key)\s*[:=]\s*)([^"'\s,;}\]\r\n]+)"#)
        .expect("valid unquoted KV secret regex")
});

static RE_EMAIL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b([A-Za-z0-9._%+-]+)@([A-Za-z0-9.-]+\.[A-Za-z]{2,})\b")
        .expect("valid email regex")
});

static RE_PHONE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:\+[1-9]\d{9,14}\b|\+[1-9]\d{0,2}[\s.-]\(?\d{2,4}\)?[\s.-]\d{3,4}[\s.-]\d{4,6}\b|\(\d{3}\)[\s.-]?\d{3}[\s.-]\d{4}\b|\b\d{3}-\d{3}-\d{4}\b)",
    )
    .expect("valid phone regex")
});

static RE_SSN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b\d{3}-\d{2}-\d{4}\b").expect("valid SSN regex"));

/// Single deterministic synthetic test account written into `.makefast/seeded_accounts.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeededAccount {
    pub email: String,
    pub role: String,
    pub deterministic_id: String,
}

/// Manifest written to `<fork_root>/.makefast/seeded_accounts.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeededAccountsManifest {
    pub accounts: Vec<SeededAccount>,
}

/// Deterministic HMAC-SHA256 Format-Preserving PII and secret masker.
#[derive(Debug, Clone)]
pub struct ShadowMasker {
    salt: Vec<u8>,
}

impl ShadowMasker {
    /// Creates a new `ShadowMasker` keyed with `salt`.
    pub fn new(salt: &str) -> Self {
        Self {
            salt: salt.as_bytes().to_vec(),
        }
    }

    /// Masks raw PII (emails, phone numbers) and scrubs credentials/secrets in
    /// `raw`, returning `(masked_text, fields_masked, secrets_scrubbed)`.
    ///
    /// Masking is deterministic for a given `salt` (preserving relational FK and
    /// cross-fixture join equality) and idempotent when applied repeatedly.
    pub fn mask_str(&self, raw: &str) -> (String, usize, usize) {
        let mut secrets_scrubbed = 0usize;
        let mut fields_masked = 0usize;

        let text = self.scrub_standalone_tokens(raw, &RE_PEM_PRIVATE_KEY, &mut secrets_scrubbed);
        let text = RE_URI_PASSWORD
            .replace_all(&text, |caps: &Captures<'_>| {
                let prefix = &caps[1];
                let pw = &caps[2];
                let suffix = &caps[3];
                if is_already_scrubbed(pw) {
                    return caps[0].to_string();
                }
                secrets_scrubbed += 1;
                format!("{prefix}{}{suffix}", self.scrub_token(pw))
            })
            .into_owned();
        let text = self.scrub_standalone_tokens(&text, &RE_JWT, &mut secrets_scrubbed);
        let text = self.scrub_standalone_tokens(&text, &RE_AWS_KEY, &mut secrets_scrubbed);
        let text = self.scrub_standalone_tokens(&text, &RE_STRIPE_LIVE, &mut secrets_scrubbed);
        let text = self.scrub_standalone_tokens(&text, &RE_GITHUB_TOKEN, &mut secrets_scrubbed);
        let text = self.scrub_standalone_tokens(&text, &RE_ANTHROPIC_KEY, &mut secrets_scrubbed);
        let text = self.scrub_standalone_tokens(&text, &RE_OPENAI_KEY, &mut secrets_scrubbed);
        let text = self.scrub_standalone_tokens(&text, &RE_GOOGLE_API_KEY, &mut secrets_scrubbed);
        let text = self.scrub_standalone_tokens(&text, &RE_SLACK_TOKEN, &mut secrets_scrubbed);
        let text = self.scrub_bearer_tokens(&text, &mut secrets_scrubbed);
        let text = self.scrub_kv_secrets(&text, &mut secrets_scrubbed);

        let text = self.mask_emails(&text, &mut fields_masked);
        let text = self.mask_phones(&text, &mut fields_masked);
        let text = self.mask_ssns(&text, &mut fields_masked);

        (text, fields_masked, secrets_scrubbed)
    }

    /// Walks eligible text files under `fork_root` (skipping `.makefast`
    /// metadata and binary files containing NUL bytes), atomically rewrites
    /// only dirty files so untouched CoW/hardlinked files stay shared with the
    /// parent, and writes `.makefast/seeded_accounts.json`.
    pub fn mask_directory_in_place(&self, fork_root: &Path) -> Result<MaskingReport, ForkError> {
        if !fork_root.exists() || !fork_root.is_dir() {
            return Err(ForkError::InvalidSourceDir(fork_root.display().to_string()));
        }

        let mut report = MaskingReport::default();
        self.walk_and_mask_dir(fork_root, &mut report)?;

        let seeded = vec![
            SEEDED_ADMIN_EMAIL.to_string(),
            SEEDED_MEMBER_EMAIL.to_string(),
        ];
        let manifest = SeededAccountsManifest {
            accounts: vec![
                SeededAccount {
                    email: SEEDED_ADMIN_EMAIL.to_string(),
                    role: "admin".to_string(),
                    deterministic_id: format!(
                        "acct_{}",
                        self.hmac_hex("seeded_account", SEEDED_ADMIN_EMAIL, 6)
                    ),
                },
                SeededAccount {
                    email: SEEDED_MEMBER_EMAIL.to_string(),
                    role: "member".to_string(),
                    deterministic_id: format!(
                        "acct_{}",
                        self.hmac_hex("seeded_account", SEEDED_MEMBER_EMAIL, 6)
                    ),
                },
            ],
        };

        let seeded_path = fork_root.join(".makefast").join("seeded_accounts.json");
        let mut encoded = serde_json::to_vec_pretty(&manifest)?;
        encoded.push(b'\n');

        let already_same = fs::read(&seeded_path)
            .map(|existing| existing == encoded)
            .unwrap_or(false);
        if !already_same {
            write_file_cow_safe(&seeded_path, &encoded)?;
        }

        report.seeded_accounts = seeded;
        Ok(report)
    }

    fn walk_and_mask_dir(&self, dir: &Path, report: &mut MaskingReport) -> Result<(), ForkError> {
        let mut entries: Vec<_> = fs::read_dir(dir)
            .map_err(|e| ForkError::io_at(dir, e))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| ForkError::io_at(dir, e))?;
        entries.sort_by_key(|e| e.file_name());

        for entry in entries {
            let file_name = entry.file_name();
            if file_name == ".makefast" {
                continue;
            }

            let path = entry.path();
            let meta = fs::symlink_metadata(&path).map_err(|e| ForkError::io_at(&path, e))?;
            let file_type = meta.file_type();

            if file_type.is_dir() {
                self.walk_and_mask_dir(&path, report)?;
            } else if file_type.is_file() && is_candidate_text_path(&path) {
                let raw_bytes = fs::read(&path).map_err(|e| ForkError::io_at(&path, e))?;
                if raw_bytes.contains(&0) {
                    continue;
                }
                let Ok(raw_str) = std::str::from_utf8(&raw_bytes) else {
                    continue;
                };

                report.files_scanned += 1;
                let (masked, fields, secrets) = self.mask_str(raw_str);
                report.fields_masked += fields;
                report.secrets_scrubbed += secrets;

                if masked != raw_str {
                    write_file_cow_safe(&path, masked.as_bytes())?;
                }
            }
        }

        Ok(())
    }

    fn scrub_standalone_tokens(
        &self,
        input: &str,
        regex: &Regex,
        secrets_scrubbed: &mut usize,
    ) -> String {
        regex
            .replace_all(input, |caps: &Captures<'_>| {
                let raw = &caps[0];
                if is_already_scrubbed(raw) {
                    return raw.to_string();
                }
                *secrets_scrubbed += 1;
                self.scrub_token(raw)
            })
            .into_owned()
    }

    fn scrub_bearer_tokens(&self, input: &str, secrets_scrubbed: &mut usize) -> String {
        RE_BEARER
            .replace_all(input, |caps: &Captures<'_>| {
                let prefix = &caps[1];
                let token = &caps[2];
                if is_already_scrubbed(token) {
                    return caps[0].to_string();
                }
                *secrets_scrubbed += 1;
                format!("{prefix}{}", self.scrub_token(token))
            })
            .into_owned()
    }

    fn scrub_kv_secrets(&self, input: &str, secrets_scrubbed: &mut usize) -> String {
        let pass1 = RE_KV_DOUBLE_QUOTED
            .replace_all(input, |caps: &Captures<'_>| {
                let prefix = &caps[1];
                let val = &caps[2];
                let suffix = &caps[3];
                if should_skip_kv_value(val, true) {
                    return caps[0].to_string();
                }
                *secrets_scrubbed += 1;
                format!("{prefix}{}{suffix}", self.scrub_token(val))
            })
            .into_owned();

        let pass2 = RE_KV_SINGLE_QUOTED
            .replace_all(&pass1, |caps: &Captures<'_>| {
                let prefix = &caps[1];
                let val = &caps[2];
                let suffix = &caps[3];
                if should_skip_kv_value(val, true) {
                    return caps[0].to_string();
                }
                *secrets_scrubbed += 1;
                format!("{prefix}{}{suffix}", self.scrub_token(val))
            })
            .into_owned();

        RE_KV_UNQUOTED
            .replace_all(&pass2, |caps: &Captures<'_>| {
                let prefix = &caps[1];
                let val = &caps[2];
                if should_skip_kv_value(val, false) {
                    return caps[0].to_string();
                }
                *secrets_scrubbed += 1;
                format!("{prefix}{}", self.scrub_token(val))
            })
            .into_owned()
    }

    fn mask_emails(&self, input: &str, fields_masked: &mut usize) -> String {
        RE_EMAIL
            .replace_all(input, |caps: &Captures<'_>| {
                let full = &caps[0];
                let domain = &caps[2];
                if is_exempt_email_domain(domain) {
                    return full.to_string();
                }
                *fields_masked += 1;
                let canonical = full.to_ascii_lowercase();
                let hex12 = self.hmac_hex("email", &canonical, 6);
                format!("u_{hex12}@masked.invalid")
            })
            .into_owned()
    }

    fn mask_phones(&self, input: &str, fields_masked: &mut usize) -> String {
        let bytes = input.as_bytes();
        RE_PHONE
            .replace_all(input, |caps: &Captures<'_>| {
                let m = caps.get(0).expect("group 0 always present");
                let raw = m.as_str();

                if is_already_masked_phone(raw) {
                    return raw.to_string();
                }

                let prev = m.start().checked_sub(1).map(|i| bytes[i]);
                let next = bytes.get(m.end()).copied();
                if prev.is_some_and(is_disallowed_phone_neighbor)
                    || next.is_some_and(is_disallowed_phone_neighbor)
                {
                    return raw.to_string();
                }

                let canonical_digits = canonicalize_phone_digits(raw);
                if canonical_digits.len() < 10 || canonical_digits.len() > 15 {
                    return raw.to_string();
                }

                *fields_masked += 1;
                let digest = self.hmac_digest("phone", &canonical_digits);
                let raw32 = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]);
                let exchange = 200 + ((raw32 / 10_000) % 800);
                let line_num = raw32 % 10_000;
                format!("+1-555-{exchange:03}-{line_num:04}")
            })
            .into_owned()
    }

    fn mask_ssns(&self, input: &str, fields_masked: &mut usize) -> String {
        let bytes = input.as_bytes();
        RE_SSN
            .replace_all(input, |caps: &Captures<'_>| {
                let m = caps.get(0).expect("group 0 always present");
                let raw = m.as_str();

                if is_already_masked_ssn(raw) {
                    return raw.to_string();
                }

                let prev = m.start().checked_sub(1).map(|i| bytes[i]);
                let next = bytes.get(m.end()).copied();
                if prev.is_some_and(is_disallowed_phone_neighbor)
                    || next.is_some_and(is_disallowed_phone_neighbor)
                {
                    return raw.to_string();
                }

                *fields_masked += 1;
                self.mask_ssn_value(raw)
            })
            .into_owned()
    }

    /// Produces a deterministic 96-bit (24-hex-char) HMAC-SHA256 scrubbed token
    /// (`SCRUBBED_<24hex>`) keyed by this masker's salt.
    pub fn scrub_token(&self, secret: &str) -> String {
        format!("SCRUBBED_{}", self.hmac_hex("secret", secret, 12))
    }

    /// Produces a deterministic format-preserving masked email
    /// (`u_<12hex>@masked.invalid`) keyed by this masker's salt.
    pub fn mask_email_value(&self, raw: &str) -> String {
        let canonical = raw.trim().to_ascii_lowercase();
        let hex12 = self.hmac_hex("email", &canonical, 6);
        format!("u_{hex12}@masked.invalid")
    }

    /// Produces a deterministic format-preserving masked phone number
    /// (`+1-555-XXX-XXXX`) keyed by this masker's salt.
    pub fn mask_phone_value(&self, raw: &str) -> String {
        let trimmed = raw.trim();
        let canonical_digits = canonicalize_phone_digits(trimmed);
        let key_input = if (10..=15).contains(&canonical_digits.len()) {
            canonical_digits.as_str()
        } else {
            trimmed
        };
        let digest = self.hmac_digest("phone", key_input);
        let raw32 = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]);
        let exchange = 200 + ((raw32 / 10_000) % 800);
        let line_num = raw32 % 10_000;
        format!("+1-555-{exchange:03}-{line_num:04}")
    }

    /// Produces a deterministic format-preserving synthetic SSN (`9XX-00-XXXX`,
    /// using SSA-invalid area `900-999` and group `00`) keyed by this masker's salt.
    pub fn mask_ssn_value(&self, raw: &str) -> String {
        let digest = self.hmac_digest("ssn", raw.trim());
        let raw32 = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]);
        let area = (raw32 / 10_000) % 100;
        let serial = raw32 % 10_000;
        format!("9{area:02}-00-{serial:04}")
    }

    /// Produces a deterministic masked personal-name token (`MASKED_NAME_<12hex>`)
    /// keyed by this masker's salt.
    pub fn mask_name_value(&self, raw: &str) -> String {
        format!("MASKED_NAME_{}", self.hmac_hex("name", raw.trim(), 6))
    }

    /// Produces a deterministic masked postal-address token (`MASKED_ADDR_<12hex>`)
    /// keyed by this masker's salt.
    pub fn mask_address_value(&self, raw: &str) -> String {
        format!("MASKED_ADDR_{}", self.hmac_hex("address", raw.trim(), 6))
    }

    fn hmac_hex(&self, domain: &str, value: &str, byte_len: usize) -> String {
        let digest = self.hmac_digest(domain, value);
        hex::encode(&digest[..byte_len])
    }

    fn hmac_digest(&self, domain: &str, value: &str) -> [u8; 32] {
        let mut mac =
            HmacSha256::new_from_slice(&self.salt).expect("HMAC-SHA256 accepts any key length");
        mac.update(domain.as_bytes());
        mac.update(b":");
        mac.update(value.as_bytes());
        mac.finalize().into_bytes().into()
    }
}

fn is_candidate_text_path(path: &Path) -> bool {
    let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if file_name.eq_ignore_ascii_case(".env")
        || file_name.eq_ignore_ascii_case(".pgpass")
        || file_name
            .get(..5)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(".env."))
    {
        return true;
    }

    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    TEXT_EXTENSIONS
        .iter()
        .any(|candidate| ext.eq_ignore_ascii_case(candidate))
}

pub(crate) fn is_already_scrubbed(val: &str) -> bool {
    val.starts_with("SCRUBBED_")
}

pub(crate) fn is_already_scrubbed_token(val: &str) -> bool {
    val.strip_prefix("SCRUBBED_")
        .is_some_and(|hex| hex.len() >= 4 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
}

pub(crate) fn is_already_masked_pii_tag(val: &str) -> bool {
    let rest = val
        .strip_prefix("MASKED_NAME_")
        .or_else(|| val.strip_prefix("MASKED_ADDR_"))
        .or_else(|| val.strip_prefix("MASKED_"));
    rest.is_some_and(|hex| hex.len() >= 4 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn should_skip_kv_value(val: &str, quoted: bool) -> bool {
    let trimmed = val.trim();
    if trimmed.is_empty() || is_already_scrubbed(trimmed) {
        return true;
    }
    if !quoted {
        let lower = trimmed.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "null" | "nil" | "none" | "true" | "false" | "~" | "{" | "["
        ) {
            return true;
        }
        if lower.ends_with(".password")
            || lower.ends_with(".api_key")
            || lower.ends_with(".client_secret")
            || lower.ends_with(".oauth_token")
        {
            return true;
        }
    }
    false
}

pub(crate) fn is_exempt_email_domain(domain: &str) -> bool {
    let lower = domain.to_ascii_lowercase();
    lower == "masked.invalid"
        || lower == "example.com"
        || lower.ends_with(".masked.invalid")
        || lower.ends_with(".example.com")
}

pub(crate) fn is_already_masked_phone(raw: &str) -> bool {
    raw.strip_prefix("+1-555-").is_some_and(|rest| {
        let bytes = rest.as_bytes();
        bytes.len() == 8
            && bytes[0].is_ascii_digit()
            && bytes[1].is_ascii_digit()
            && bytes[2].is_ascii_digit()
            && bytes[3] == b'-'
            && bytes[4].is_ascii_digit()
            && bytes[5].is_ascii_digit()
            && bytes[6].is_ascii_digit()
            && bytes[7].is_ascii_digit()
    })
}

pub(crate) fn is_already_masked_ssn(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes.len() == 11
        && bytes[0] == b'9'
        && bytes[1].is_ascii_digit()
        && bytes[2].is_ascii_digit()
        && bytes[3] == b'-'
        && bytes[4] == b'0'
        && bytes[5] == b'0'
        && bytes[6] == b'-'
        && bytes[7].is_ascii_digit()
        && bytes[8].is_ascii_digit()
        && bytes[9].is_ascii_digit()
        && bytes[10].is_ascii_digit()
}

pub(crate) fn is_already_masked_email_value(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case(SEEDED_ADMIN_EMAIL)
        || trimmed.eq_ignore_ascii_case(SEEDED_MEMBER_EMAIL)
    {
        return true;
    }
    let Some((local, domain)) = trimmed.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && !local.chars().any(char::is_whitespace)
        && !domain.chars().any(char::is_whitespace)
        && is_exempt_email_domain(domain)
}

fn is_disallowed_phone_neighbor(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'/' | b'_')
}

fn canonicalize_phone_digits(raw: &str) -> String {
    let digits: String = raw.chars().filter(|c| c.is_ascii_digit()).collect();
    if !raw.starts_with('+') && digits.len() == 10 {
        format!("1{digits}")
    } else {
        digits
    }
}
