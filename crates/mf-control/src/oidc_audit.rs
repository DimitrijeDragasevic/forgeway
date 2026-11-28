//! OIDC JWT verification/minting (`EdDSA` & `HS256`), OpenAPI `3.1.0` specification
//! builder, and Ed25519-signed SQLite WAL `ActionAuditStore` (`product-plan.md §3.6`).

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::Utc;
use ed25519_dalek::{Signature, VerifyingKey};
use hmac::{Hmac, Mac};
use mf_gate::ReceiptSigner;
use mf_protocol::{now_utc_rfc3339, sha256_hex};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::Sha256;
use subtle::ConstantTimeEq;

use crate::error::ControlError;

type HmacSha256 = Hmac<Sha256>;

static AUDIT_SEQ: AtomicU64 = AtomicU64::new(1);

// ---------------------------------------------------------------------------
// 1. OIDC JWT Minting & Verification (`EdDSA` & `HS256`)
// ---------------------------------------------------------------------------

/// Strict OIDC JWT validation settings for [`crate::ControlPlaneServer`].
#[derive(Clone)]
pub struct OidcConfig {
    pub expected_issuer: String,
    pub expected_audience: String,
    pub eddsa_public_key_hex: Option<String>,
    pub hs256_secret: Option<Vec<u8>>,
    pub clock_skew_secs: i64,
}

impl std::fmt::Debug for OidcConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OidcConfig")
            .field("expected_issuer", &self.expected_issuer)
            .field("expected_audience", &self.expected_audience)
            .field("eddsa_public_key_hex", &self.eddsa_public_key_hex)
            .field(
                "hs256_secret",
                &self.hs256_secret.as_ref().map(|_| "[REDACTED]"),
            )
            .field("clock_skew_secs", &self.clock_skew_secs)
            .finish()
    }
}

impl OidcConfig {
    /// Creates an [`OidcConfig`] verifying `EdDSA` (Ed25519) JWTs against `public_key_hex`.
    pub fn eddsa(
        expected_issuer: impl Into<String>,
        expected_audience: impl Into<String>,
        public_key_hex: impl Into<String>,
    ) -> Self {
        Self {
            expected_issuer: expected_issuer.into(),
            expected_audience: expected_audience.into(),
            eddsa_public_key_hex: Some(public_key_hex.into()),
            hs256_secret: None,
            clock_skew_secs: 0,
        }
    }

    /// Creates an [`OidcConfig`] verifying `HS256` (HMAC-SHA256) JWTs against `secret`.
    pub fn hs256(
        expected_issuer: impl Into<String>,
        expected_audience: impl Into<String>,
        secret: impl Into<Vec<u8>>,
    ) -> Self {
        Self {
            expected_issuer: expected_issuer.into(),
            expected_audience: expected_audience.into(),
            eddsa_public_key_hex: None,
            hs256_secret: Some(secret.into()),
            clock_skew_secs: 0,
        }
    }

    /// Configures optional clock skew leeway (in seconds) for `exp` and `nbf` checks.
    pub fn with_clock_skew_secs(mut self, skew_secs: i64) -> Self {
        self.clock_skew_secs = skew_secs.max(0);
        self
    }
}

/// Verified OIDC identity extracted from a validated Bearer JWT.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthenticatedPrincipal {
    pub subject: String,
    pub email: Option<String>,
    pub roles: Vec<String>,
    pub issuer: String,
}

/// Standard OIDC JWT claims payload used by [`mint_eddsa_oidc_jwt`] and [`mint_hs256_oidc_jwt`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OidcTokenClaims {
    pub iss: String,
    pub sub: String,
    pub aud: Value,
    pub exp: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub iat: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nbf: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roles: Vec<String>,
}

/// Mints a compact RFC 7515/8037 `EdDSA` (Ed25519) OIDC JWT (`header.payload.signature`,
/// base64url no-pad) signed by `signer` for local IdP stand-ins and integration tests.
pub fn mint_eddsa_oidc_jwt(
    signer: &ReceiptSigner,
    claims: &OidcTokenClaims,
) -> Result<String, ControlError> {
    let header_bytes = serde_json::to_vec(&json!({
        "alg": "EdDSA",
        "typ": "JWT",
        "kid": signer.key_id(),
    }))?;
    let payload_bytes = serde_json::to_vec(claims)?;

    let header_b64 = URL_SAFE_NO_PAD.encode(&header_bytes);
    let payload_b64 = URL_SAFE_NO_PAD.encode(&payload_bytes);
    let signing_input = format!("{header_b64}.{payload_b64}");

    let sig_bytes = signer.sign_bytes(signing_input.as_bytes());
    let sig_b64 = URL_SAFE_NO_PAD.encode(sig_bytes);

    Ok(format!("{signing_input}.{sig_b64}"))
}

/// Mints a compact RFC 7515 `HS256` (HMAC-SHA256) OIDC JWT (`header.payload.signature`,
/// base64url no-pad) signed with `secret`.
pub fn mint_hs256_oidc_jwt(
    secret: &[u8],
    claims: &OidcTokenClaims,
) -> Result<String, ControlError> {
    if secret.is_empty() {
        return Err(ControlError::InvalidInput(
            "HS256 secret must not be empty".to_string(),
        ));
    }
    let header_bytes = serde_json::to_vec(&json!({
        "alg": "HS256",
        "typ": "JWT",
    }))?;
    let payload_bytes = serde_json::to_vec(claims)?;

    let header_b64 = URL_SAFE_NO_PAD.encode(&header_bytes);
    let payload_b64 = URL_SAFE_NO_PAD.encode(&payload_bytes);
    let signing_input = format!("{header_b64}.{payload_b64}");

    let mut mac = HmacSha256::new_from_slice(secret)
        .map_err(|e| ControlError::InvalidInput(format!("invalid HMAC key: {e}")))?;
    mac.update(signing_input.as_bytes());
    let sig_bytes = mac.finalize().into_bytes();
    let sig_b64 = URL_SAFE_NO_PAD.encode(sig_bytes);

    Ok(format!("{signing_input}.{sig_b64}"))
}

/// Verifies a compact OIDC JWT (`header.payload.signature`) against `config` at the
/// current UTC wall-clock timestamp.
pub fn verify_oidc_jwt(
    token: &str,
    config: &OidcConfig,
) -> Result<AuthenticatedPrincipal, ControlError> {
    verify_oidc_jwt_at(token, config, Utc::now().timestamp())
}

/// Verifies a compact OIDC JWT (`header.payload.signature`) against `config` at
/// `now_epoch_secs`, strictly defending against `alg: none` and algorithm confusion.
pub fn verify_oidc_jwt_at(
    token: &str,
    config: &OidcConfig,
    now_epoch_secs: i64,
) -> Result<AuthenticatedPrincipal, ControlError> {
    let trimmed = token.trim();
    let parts: Vec<&str> = trimmed.split('.').collect();
    if parts.len() != 3 || parts[0].is_empty() || parts[1].is_empty() {
        return Err(ControlError::Unauthorized(
            "malformed JWT compact serialization (expected 3 dot-separated segments)".to_string(),
        ));
    }

    let header_bytes = URL_SAFE_NO_PAD.decode(parts[0]).map_err(|_| {
        ControlError::Unauthorized("invalid base64url JWT header encoding".to_string())
    })?;
    let header_val: Value = serde_json::from_slice(&header_bytes)
        .map_err(|_| ControlError::Unauthorized("invalid JSON in JWT header".to_string()))?;
    let header_obj = header_val.as_object().ok_or_else(|| {
        ControlError::Unauthorized("JWT header must be a JSON object".to_string())
    })?;

    let alg = header_obj
        .get("alg")
        .and_then(Value::as_str)
        .ok_or_else(|| ControlError::Unauthorized("JWT header missing string 'alg'".to_string()))?;

    if alg.eq_ignore_ascii_case("none") {
        return Err(ControlError::Unauthorized(
            "JWT alg 'none' is strictly forbidden".to_string(),
        ));
    }

    if parts[2].is_empty() {
        return Err(ControlError::Unauthorized(
            "JWT signature segment must not be empty".to_string(),
        ));
    }
    let sig_bytes = URL_SAFE_NO_PAD.decode(parts[2]).map_err(|_| {
        ControlError::Unauthorized("invalid base64url JWT signature encoding".to_string())
    })?;

    let signing_input = format!("{}.{}", parts[0], parts[1]);

    match alg {
        "EdDSA" => {
            let Some(pk_hex) = config.eddsa_public_key_hex.as_deref() else {
                return Err(ControlError::Unauthorized(
                    "EdDSA JWT rejected: Ed25519 key is not configured".to_string(),
                ));
            };
            let pk_vec = hex::decode(pk_hex.trim()).map_err(|e| {
                ControlError::InvalidHex(format!("configured EdDSA public key hex invalid: {e}"))
            })?;
            let pk_bytes: [u8; 32] = pk_vec.try_into().map_err(|v: Vec<u8>| {
                ControlError::InvalidHex(format!(
                    "configured EdDSA public key must be 32 bytes, got {}",
                    v.len()
                ))
            })?;
            let verifying_key = VerifyingKey::from_bytes(&pk_bytes).map_err(|_| {
                ControlError::Unauthorized("invalid Ed25519 verifying key".to_string())
            })?;
            let sig = Signature::from_slice(&sig_bytes).map_err(|_| {
                ControlError::Unauthorized("invalid Ed25519 JWT signature length".to_string())
            })?;
            verifying_key
                .verify_strict(signing_input.as_bytes(), &sig)
                .map_err(|_| {
                    ControlError::Unauthorized(
                        "EdDSA JWT signature verification failed".to_string(),
                    )
                })?;
        }
        "HS256" => {
            let Some(secret) = config.hs256_secret.as_deref().filter(|s| !s.is_empty()) else {
                return Err(ControlError::Unauthorized(
                    "HS256 JWT rejected: HMAC secret is not configured".to_string(),
                ));
            };
            if sig_bytes.len() != 32 {
                return Err(ControlError::Unauthorized(
                    "invalid HS256 JWT signature length".to_string(),
                ));
            }
            let mut mac = HmacSha256::new_from_slice(secret).map_err(|_| {
                ControlError::Unauthorized("invalid configured HS256 secret".to_string())
            })?;
            mac.update(signing_input.as_bytes());
            let expected = mac.finalize().into_bytes();
            if !bool::from(expected.as_slice().ct_eq(sig_bytes.as_slice())) {
                return Err(ControlError::Unauthorized(
                    "HS256 JWT signature verification failed".to_string(),
                ));
            }
        }
        other => {
            return Err(ControlError::Unauthorized(format!(
                "unsupported JWT algorithm '{other}'"
            )));
        }
    }

    let payload_bytes = URL_SAFE_NO_PAD.decode(parts[1]).map_err(|_| {
        ControlError::Unauthorized("invalid base64url JWT payload encoding".to_string())
    })?;
    let payload_val: Value = serde_json::from_slice(&payload_bytes)
        .map_err(|_| ControlError::Unauthorized("invalid JSON in JWT payload".to_string()))?;
    let claims = payload_val.as_object().ok_or_else(|| {
        ControlError::Unauthorized("JWT payload must be a JSON object".to_string())
    })?;

    let issuer = claims
        .get("iss")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            ControlError::Unauthorized("JWT missing non-empty 'iss' claim".to_string())
        })?;
    if issuer != config.expected_issuer {
        return Err(ControlError::Unauthorized(format!(
            "JWT issuer mismatch: expected '{}', got '{issuer}'",
            config.expected_issuer
        )));
    }

    let aud_ok = match claims.get("aud") {
        Some(Value::String(s)) => s == &config.expected_audience,
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(Value::as_str)
            .any(|s| s == config.expected_audience),
        _ => false,
    };
    if !aud_ok {
        return Err(ControlError::Unauthorized(format!(
            "JWT audience mismatch: expected '{}'",
            config.expected_audience
        )));
    }

    let exp = claims
        .get("exp")
        .and_then(Value::as_i64)
        .ok_or_else(|| ControlError::Unauthorized("JWT missing integer 'exp' claim".to_string()))?;
    let skew = config.clock_skew_secs.max(0);
    if now_epoch_secs.saturating_sub(skew) >= exp {
        return Err(ControlError::Unauthorized(
            "JWT token has expired".to_string(),
        ));
    }

    if let Some(nbf_val) = claims.get("nbf") {
        if !nbf_val.is_null() {
            let nbf = nbf_val.as_i64().ok_or_else(|| {
                ControlError::Unauthorized("JWT 'nbf' claim must be an integer".to_string())
            })?;
            if now_epoch_secs.saturating_add(skew) < nbf {
                return Err(ControlError::Unauthorized(
                    "JWT token is not yet valid ('nbf' in future)".to_string(),
                ));
            }
        }
    }

    let subject = claims
        .get("sub")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| ControlError::Unauthorized("JWT missing non-empty 'sub' claim".to_string()))?
        .to_string();

    let email = match claims.get("email") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => {
            return Err(ControlError::Unauthorized(
                "JWT 'email' claim must be a string".to_string(),
            ));
        }
    };

    let roles = match claims.get("roles") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => {
            let mut parsed_roles = Vec::with_capacity(items.len());
            for item in items {
                let r = item.as_str().ok_or_else(|| {
                    ControlError::Unauthorized(
                        "JWT 'roles' claim elements must be strings".to_string(),
                    )
                })?;
                parsed_roles.push(r.to_string());
            }
            parsed_roles
        }
        Some(_) => {
            return Err(ControlError::Unauthorized(
                "JWT 'roles' claim must be an array of strings".to_string(),
            ));
        }
    };

    Ok(AuthenticatedPrincipal {
        subject,
        email,
        roles,
        issuer: issuer.to_string(),
    })
}

// ---------------------------------------------------------------------------
// 2. Signed Action Audit Log (`ActionAuditStore` & Ed25519 Verification)
// ---------------------------------------------------------------------------

/// Originating Makefast surface where an audited action occurred.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditSurface {
    Cli,
    Console,
    ControlPlane,
    Mcp,
    Slack,
}

impl AuditSurface {
    fn as_str(self) -> &'static str {
        match self {
            AuditSurface::Cli => "cli",
            AuditSurface::Console => "console",
            AuditSurface::ControlPlane => "control_plane",
            AuditSurface::Mcp => "mcp",
            AuditSurface::Slack => "slack",
        }
    }
}

/// Tamper-evident Ed25519-signed audit entry recording an operator, CI, webhook, or tool action.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedActionAuditEntry {
    pub audit_id: String,
    pub timestamp_utc: String,
    pub surface: AuditSurface,
    pub actor: String,
    pub action: String,
    pub target: String,
    pub allowed: bool,
    pub detail_json: String,
    pub payload_sha256: String,
    pub key_id: String,
    pub signature_hex: String,
}

#[derive(Serialize)]
struct CanonicalActionAuditPayload<'a> {
    action: &'a str,
    actor: &'a str,
    allowed: bool,
    audit_id: &'a str,
    detail_json: &'a str,
    surface: AuditSurface,
    target: &'a str,
    timestamp_utc: &'a str,
}

fn serialize_canonical_audit_payload(
    payload: &CanonicalActionAuditPayload<'_>,
) -> Result<Vec<u8>, ControlError> {
    let val = serde_json::to_value(payload)?;
    let sorted = canonicalize_json(val);
    Ok(serde_json::to_vec(&sorted)?)
}

fn canonicalize_json(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let sorted: BTreeMap<String, Value> = map
                .into_iter()
                .map(|(k, v)| (k, canonicalize_json(v)))
                .collect();
            let mut out = serde_json::Map::with_capacity(sorted.len());
            for (k, v) in sorted {
                out.insert(k, v);
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.into_iter().map(canonicalize_json).collect()),
        other => other,
    }
}

/// Signs a single [`SignedActionAuditEntry`] with `signer` without persisting it.
pub fn sign_action_audit_entry(
    signer: &ReceiptSigner,
    surface: AuditSurface,
    actor: &str,
    action: &str,
    target: &str,
    allowed: bool,
    detail: &Value,
) -> Result<SignedActionAuditEntry, ControlError> {
    if actor.trim().is_empty() {
        return Err(ControlError::InvalidInput(
            "audit actor must not be empty".to_string(),
        ));
    }
    if action.trim().is_empty() {
        return Err(ControlError::InvalidInput(
            "audit action must not be empty".to_string(),
        ));
    }

    let timestamp_utc = now_utc_rfc3339();
    let seq = AUDIT_SEQ.fetch_add(1, Ordering::Relaxed);
    let detail_json = serde_json::to_string(&canonicalize_json(detail.clone()))?;
    let id_seed = format!(
        "{}:{}:{}:{}:{}:{}:{}",
        timestamp_utc,
        surface.as_str(),
        actor,
        action,
        target,
        allowed,
        seq
    );
    let audit_id = format!("aud-{}", &sha256_hex(id_seed.as_bytes())[..16]);

    let canonical_bytes = serialize_canonical_audit_payload(&CanonicalActionAuditPayload {
        action,
        actor,
        allowed,
        audit_id: &audit_id,
        detail_json: &detail_json,
        surface,
        target,
        timestamp_utc: &timestamp_utc,
    })?;

    let payload_sha256 = sha256_hex(&canonical_bytes);
    let sig_bytes = signer.sign_bytes(&canonical_bytes);

    Ok(SignedActionAuditEntry {
        audit_id,
        timestamp_utc,
        surface,
        actor: actor.to_string(),
        action: action.to_string(),
        target: target.to_string(),
        allowed,
        detail_json,
        payload_sha256,
        key_id: signer.key_id(),
        signature_hex: hex::encode(sig_bytes),
    })
}

/// Verifies the canonical SHA-256 digest, key binding, and Ed25519 signature of `entry`
/// against `pubkey_hex`.
///
/// Returns:
/// - `Err(ControlError)` when `pubkey_hex` is malformed hex or not 32 bytes.
/// - `Ok(false)` when any field of `entry` or its signature is tampered, or signed by another key.
/// - `Ok(true)` when strict Ed25519 verification succeeds.
pub fn verify_action_audit_entry(
    entry: &SignedActionAuditEntry,
    pubkey_hex: &str,
) -> Result<bool, ControlError> {
    let pk_vec = hex::decode(pubkey_hex.trim())
        .map_err(|e| ControlError::InvalidHex(format!("invalid public key hex: {e}")))?;
    let pk_bytes: [u8; 32] = pk_vec.try_into().map_err(|v: Vec<u8>| {
        ControlError::InvalidHex(format!(
            "Ed25519 public key hex must decode to 32 bytes, got {} bytes",
            v.len()
        ))
    })?;

    let Ok(sig_vec) = hex::decode(entry.signature_hex.trim()) else {
        return Ok(false);
    };
    if sig_vec.len() != 64 {
        return Ok(false);
    }

    let Ok(verifying_key) = VerifyingKey::from_bytes(&pk_bytes) else {
        return Ok(false);
    };
    let Ok(sig) = Signature::from_slice(&sig_vec) else {
        return Ok(false);
    };

    let expected_key_id = format!("mf-ed25519-{}", &sha256_hex(&pk_bytes)[..16]);
    if entry.key_id != expected_key_id {
        return Ok(false);
    }

    let canonical_bytes = serialize_canonical_audit_payload(&CanonicalActionAuditPayload {
        action: &entry.action,
        actor: &entry.actor,
        allowed: entry.allowed,
        audit_id: &entry.audit_id,
        detail_json: &entry.detail_json,
        surface: entry.surface,
        target: &entry.target,
        timestamp_utc: &entry.timestamp_utc,
    })?;

    if sha256_hex(&canonical_bytes) != entry.payload_sha256 {
        return Ok(false);
    }

    Ok(verifying_key.verify_strict(&canonical_bytes, &sig).is_ok())
}

/// Thread-safe SQLite WAL store persisting [`SignedActionAuditEntry`] records in `action_audit_log`.
pub struct ActionAuditStore {
    conn: Mutex<Connection>,
}

impl std::fmt::Debug for ActionAuditStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ActionAuditStore").finish_non_exhaustive()
    }
}

impl ActionAuditStore {
    /// Opens (or creates) a persistent SQLite WAL audit log database at `path`.
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self, ControlError> {
        let path_ref = path.as_ref();
        if let Some(parent) = path_ref.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let conn = Connection::open(path_ref)?;
        Self::from_connection(conn)
    }

    /// Opens an ephemeral in-memory SQLite audit log database.
    pub fn open_in_memory() -> Result<Self, ControlError> {
        let conn = Connection::open_in_memory()?;
        Self::from_connection(conn)
    }

    fn from_connection(conn: Connection) -> Result<Self, ControlError> {
        conn.busy_timeout(Duration::from_millis(5_000))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             PRAGMA foreign_keys=ON;

             CREATE TABLE IF NOT EXISTS action_audit_log (
                 seq            INTEGER PRIMARY KEY AUTOINCREMENT,
                 audit_id       TEXT NOT NULL UNIQUE,
                 timestamp_utc  TEXT NOT NULL,
                 surface        TEXT NOT NULL,
                 actor          TEXT NOT NULL,
                 action         TEXT NOT NULL,
                 target         TEXT NOT NULL,
                 allowed        INTEGER NOT NULL,
                 detail_json    TEXT NOT NULL,
                 payload_sha256 TEXT NOT NULL,
                 key_id         TEXT NOT NULL,
                 signature_hex  TEXT NOT NULL,
                 entry_json     TEXT NOT NULL
             );

             CREATE INDEX IF NOT EXISTS idx_action_audit_log_ts
                 ON action_audit_log(timestamp_utc DESC, seq DESC);",
        )?;

        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn lock_conn(&self) -> Result<MutexGuard<'_, Connection>, ControlError> {
        self.conn
            .lock()
            .map_err(|e| ControlError::LockPoisoned(e.to_string()))
    }

    /// Returns the active SQLite `journal_mode` (`"wal"` for file-backed stores).
    pub fn journal_mode(&self) -> Result<String, ControlError> {
        let conn = self.lock_conn()?;
        let mode: String = conn.query_row("PRAGMA journal_mode;", [], |row| row.get(0))?;
        Ok(mode.to_ascii_lowercase())
    }

    /// Signs and persists an action audit record in `action_audit_log`.
    #[allow(clippy::too_many_arguments)]
    pub fn record_signed_action(
        &self,
        signer: &ReceiptSigner,
        surface: AuditSurface,
        actor: &str,
        action: &str,
        target: &str,
        allowed: bool,
        detail: &Value,
    ) -> Result<SignedActionAuditEntry, ControlError> {
        let entry =
            sign_action_audit_entry(signer, surface, actor, action, target, allowed, detail)?;
        let entry_json = serde_json::to_string(&entry)?;
        let allowed_i64 = i64::from(entry.allowed);

        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO action_audit_log (
                 audit_id,
                 timestamp_utc,
                 surface,
                 actor,
                 action,
                 target,
                 allowed,
                 detail_json,
                 payload_sha256,
                 key_id,
                 signature_hex,
                 entry_json
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                entry.audit_id,
                entry.timestamp_utc,
                entry.surface.as_str(),
                entry.actor,
                entry.action,
                entry.target,
                allowed_i64,
                entry.detail_json,
                entry.payload_sha256,
                entry.key_id,
                entry.signature_hex,
                entry_json,
            ],
        )?;

        Ok(entry)
    }

    /// Lists up to `limit` most recent [`SignedActionAuditEntry`] records (newest first).
    pub fn list_entries(&self, limit: usize) -> Result<Vec<SignedActionAuditEntry>, ControlError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let sql_limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT entry_json
             FROM action_audit_log
             ORDER BY seq DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![sql_limit], |row| row.get::<_, String>(0))?;

        let mut out = Vec::new();
        for row in rows {
            out.push(serde_json::from_str::<SignedActionAuditEntry>(&row?)?);
        }
        Ok(out)
    }
}

// ---------------------------------------------------------------------------
// 3. OpenAPI 3.1.0 Control Plane Document (`GET /openapi.json`)
// ---------------------------------------------------------------------------

/// Builds the OpenAPI `3.1.0` JSON description of the Makefast Control Plane HTTP/SSE API.
pub fn build_openapi_v3_1_spec() -> Value {
    json!({
        "openapi": "3.1.0",
        "info": {
            "title": "Makefast Control Plane API",
            "version": "1.0.0",
            "description": "Single-binary Rust HTTP/1.1 & Server-Sent Events control plane for GitHub App webhooks, Ed25519-signed VPC runner job envelopes, live state, OIDC JWT authentication, and tamper-evident action audit logs."
        },
        "components": {
            "securitySchemes": {
                "oidcBearerAuth": {
                    "type": "http",
                    "scheme": "bearer",
                    "bearerFormat": "JWT",
                    "description": "OIDC JWT signed with EdDSA (Ed25519) or HS256"
                },
                "agentBearerAuth": {
                    "type": "http",
                    "scheme": "bearer",
                    "description": "Outbound VPC cluster-agent bearer token"
                },
                "githubWebhookSignature": {
                    "type": "apiKey",
                    "in": "header",
                    "name": "X-Hub-Signature-256",
                    "description": "GitHub App HMAC-SHA256 webhook signature"
                }
            }
        },
        "paths": {
            "/healthz": {
                "get": {
                    "operationId": "getHealthz",
                    "summary": "Liveness probe and Ed25519 envelope verifying key",
                    "responses": {
                        "200": { "description": "Control plane healthy" }
                    }
                }
            },
            "/openapi.json": {
                "get": {
                    "operationId": "getOpenApiSpec",
                    "summary": "OpenAPI 3.1.0 specification document",
                    "responses": {
                        "200": { "description": "OpenAPI 3.1.0 JSON document" }
                    }
                }
            },
            "/webhooks/github": {
                "post": {
                    "operationId": "postGithubWebhook",
                    "summary": "Receive HMAC-verified GitHub App pull_request and merge_group webhooks",
                    "security": [{ "githubWebhookSignature": [] }],
                    "responses": {
                        "200": { "description": "Non-actionable event acknowledged" },
                        "202": { "description": "Control job enqueued" },
                        "401": { "description": "Missing or invalid X-Hub-Signature-256" }
                    }
                }
            },
            "/api/v1/jobs": {
                "get": {
                    "operationId": "listJobs",
                    "summary": "List recent control-plane jobs",
                    "parameters": [
                        {
                            "name": "limit",
                            "in": "query",
                            "required": false,
                            "schema": { "type": "integer", "minimum": 1, "maximum": 1000 }
                        }
                    ],
                    "responses": {
                        "200": { "description": "List of queued, running, and completed ControlJob items" }
                    }
                }
            },
            "/api/v1/jobs/claim": {
                "post": {
                    "operationId": "claimNextJob",
                    "summary": "Atomically lease the next pending job wrapped in an Ed25519 SignedJobEnvelope",
                    "security": [{ "agentBearerAuth": [] }],
                    "responses": {
                        "200": { "description": "SignedJobEnvelope leased to worker" },
                        "204": { "description": "No pending jobs in queue" },
                        "401": { "description": "Invalid or missing agent bearer token" }
                    }
                }
            },
            "/api/v1/jobs/complete": {
                "post": {
                    "operationId": "completeJob",
                    "summary": "Mark a leased job succeeded by its owning VPC worker",
                    "security": [{ "agentBearerAuth": [] }],
                    "responses": {
                        "200": { "description": "Job marked succeeded" },
                        "401": { "description": "Invalid or missing agent bearer token" },
                        "409": { "description": "Job lease conflict or already completed" }
                    }
                }
            },
            "/api/v1/state": {
                "get": {
                    "operationId": "getControlState",
                    "summary": "Inspect active CoW forks, proof runs, and signed DSSE receipts",
                    "responses": {
                        "200": { "description": "ControlStateResponse snapshot" }
                    }
                }
            },
            "/api/v1/events": {
                "get": {
                    "operationId": "streamControlEvents",
                    "summary": "Server-Sent Events (text/event-stream) live ControlEvent stream",
                    "responses": {
                        "200": { "description": "SSE event stream" }
                    }
                }
            },
            "/api/v1/audit": {
                "get": {
                    "operationId": "listActionAuditEntries",
                    "summary": "List recent Ed25519-signed operator, webhook, CLI, console, and MCP audit log entries",
                    "security": [{ "oidcBearerAuth": [] }],
                    "parameters": [
                        {
                            "name": "limit",
                            "in": "query",
                            "required": false,
                            "schema": { "type": "integer", "minimum": 1, "maximum": 1000 }
                        }
                    ],
                    "responses": {
                        "200": { "description": "AuditListResponse containing SignedActionAuditEntry records" },
                        "401": { "description": "Missing or invalid OIDC Bearer JWT" }
                    }
                }
            }
        }
    })
}
