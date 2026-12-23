//! OIDC JWT verification/minting (`RS256`, `ES256`, `EdDSA`, & `HS256`), live OIDC
//! Discovery + RFC 7517 JWKS rotation/caching (`OidcJwksVerifier`), OpenAPI `3.1.0`
//! specification builder, and Ed25519-signed SQLite WAL `ActionAuditStore` (`product-plan.md §3.6`).

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::Utc;
use ed25519_dalek::{Signature, VerifyingKey};
use hmac::{Hmac, Mac};
use mf_gate::ReceiptSigner;
use mf_protocol::{now_utc_rfc3339, sha256_hex};
use p256::ecdsa::{
    Signature as P256Signature, SigningKey as P256SigningKey, VerifyingKey as P256VerifyingKey,
};
use p256::{EncodedPoint, FieldBytes};
use rsa::pkcs1v15::{
    Signature as RsaPkcs1v15Signature, SigningKey as RsaPkcs1v15SigningKey,
    VerifyingKey as RsaPkcs1v15VerifyingKey,
};
use rsa::signature::{SignatureEncoding, Signer, Verifier};
use rsa::traits::PublicKeyParts;
use rsa::{BigUint, RsaPrivateKey, RsaPublicKey};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::Sha256;
use subtle::ConstantTimeEq;
use tokio::sync::{Mutex as AsyncMutex, RwLock as AsyncRwLock};

use crate::error::ControlError;

type HmacSha256 = Hmac<Sha256>;

static AUDIT_SEQ: AtomicU64 = AtomicU64::new(1);

const DEFAULT_JWKS_CACHE_TTL: Duration = Duration::from_secs(300);
const DEFAULT_JWKS_MIN_REFRESH_INTERVAL: Duration = Duration::from_secs(10);
const DEFAULT_OIDC_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_OIDC_REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
/// Maximum allowed OIDC discovery or JWKS HTTP response size (1 MiB).
pub const MAX_OIDC_RESPONSE_BYTES: usize = 1024 * 1024;
const MIN_RSA_MODULUS_BYTES: usize = 256; // 2048 bits
const MAX_RSA_MODULUS_BYTES: usize = 1024; // 8192 bits

// ---------------------------------------------------------------------------
// 1. OIDC JWT Minting & Verification (`EdDSA`, `HS256`, `RS256`, `ES256` & JWKS)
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

/// Standard OIDC JWT claims payload used by [`mint_eddsa_oidc_jwt`], [`mint_hs256_oidc_jwt`],
/// [`mint_rs256_oidc_jwt`], and [`mint_es256_oidc_jwt`].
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

/// Mints a compact RFC 7515/7518 `RS256` (RSASSA-PKCS1-v1_5 SHA-256) OIDC JWT signed by
/// `private_key`, embedding an optional `kid` in the JOSE header.
pub fn mint_rs256_oidc_jwt(
    private_key: &RsaPrivateKey,
    kid: Option<&str>,
    claims: &OidcTokenClaims,
) -> Result<String, ControlError> {
    let mut header_obj = json!({
        "alg": "RS256",
        "typ": "JWT",
    });
    if let Some(k) = kid.map(str::trim).filter(|s| !s.is_empty()) {
        header_obj["kid"] = Value::String(k.to_string());
    }
    let header_bytes = serde_json::to_vec(&header_obj)?;
    let payload_bytes = serde_json::to_vec(claims)?;

    let header_b64 = URL_SAFE_NO_PAD.encode(&header_bytes);
    let payload_b64 = URL_SAFE_NO_PAD.encode(&payload_bytes);
    let signing_input = format!("{header_b64}.{payload_b64}");

    let signing_key = RsaPkcs1v15SigningKey::<Sha256>::new(private_key.clone());
    let sig = signing_key.sign(signing_input.as_bytes());
    let sig_b64 = URL_SAFE_NO_PAD.encode(SignatureEncoding::to_vec(&sig));

    Ok(format!("{signing_input}.{sig_b64}"))
}

/// Mints a compact RFC 7515/7518 `ES256` (ECDSA P-256 SHA-256, 64-byte `r || s`) OIDC JWT
/// signed by `signing_key`, embedding an optional `kid` in the JOSE header.
pub fn mint_es256_oidc_jwt(
    signing_key: &P256SigningKey,
    kid: Option<&str>,
    claims: &OidcTokenClaims,
) -> Result<String, ControlError> {
    let mut header_obj = json!({
        "alg": "ES256",
        "typ": "JWT",
    });
    if let Some(k) = kid.map(str::trim).filter(|s| !s.is_empty()) {
        header_obj["kid"] = Value::String(k.to_string());
    }
    let header_bytes = serde_json::to_vec(&header_obj)?;
    let payload_bytes = serde_json::to_vec(claims)?;

    let header_b64 = URL_SAFE_NO_PAD.encode(&header_bytes);
    let payload_b64 = URL_SAFE_NO_PAD.encode(&payload_bytes);
    let signing_input = format!("{header_b64}.{payload_b64}");

    let sig: P256Signature = signing_key.sign(signing_input.as_bytes());
    let sig_b64 = URL_SAFE_NO_PAD.encode(SignatureEncoding::to_vec(&sig));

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
    let parsed = parse_compact_jwt_segments(token)?;

    match parsed.alg.as_str() {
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
            let sig = Signature::from_slice(&parsed.sig_bytes).map_err(|_| {
                ControlError::Unauthorized("invalid Ed25519 JWT signature length".to_string())
            })?;
            verifying_key
                .verify_strict(parsed.signing_input.as_bytes(), &sig)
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
            if parsed.sig_bytes.len() != 32 {
                return Err(ControlError::Unauthorized(
                    "invalid HS256 JWT signature length".to_string(),
                ));
            }
            let mut mac = HmacSha256::new_from_slice(secret).map_err(|_| {
                ControlError::Unauthorized("invalid configured HS256 secret".to_string())
            })?;
            mac.update(parsed.signing_input.as_bytes());
            let expected = mac.finalize().into_bytes();
            if !bool::from(expected.as_slice().ct_eq(parsed.sig_bytes.as_slice())) {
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

    validate_oidc_claims_segment(
        parsed.payload_b64,
        &config.expected_issuer,
        &config.expected_audience,
        config.clock_skew_secs,
        now_epoch_secs,
    )
}

// ---------------------------------------------------------------------------
// 1b. RFC 7517 JSON Web Key Set (`JwkKey` / `JwkSet`) & Live `OidcJwksVerifier`
// ---------------------------------------------------------------------------

/// RFC 7517 JSON Web Key (`JWK`) entry supporting `RS256` (`RSA`), `ES256` (`EC` `P-256`),
/// and `EdDSA` (`OKP` `Ed25519`) public keys.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JwkKey {
    pub kty: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alg: Option<String>,
    #[serde(default, rename = "use", skip_serializing_if = "Option::is_none")]
    pub key_use: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crv: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub n: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub e: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<String>,
}

impl JwkKey {
    /// Builds an RFC 7517/7518 `RS256` (`kty = "RSA"`) JWK from an [`RsaPublicKey`].
    pub fn from_rsa_public_key(kid: Option<String>, public_key: &RsaPublicKey) -> Self {
        Self {
            kty: "RSA".to_string(),
            kid,
            alg: Some("RS256".to_string()),
            key_use: Some("sig".to_string()),
            crv: None,
            n: Some(URL_SAFE_NO_PAD.encode(public_key.n().to_bytes_be())),
            e: Some(URL_SAFE_NO_PAD.encode(public_key.e().to_bytes_be())),
            x: None,
            y: None,
        }
    }

    /// Builds an RFC 7517/7518 `ES256` (`kty = "EC"`, `crv = "P-256"`) JWK from a [`P256VerifyingKey`].
    pub fn from_p256_verifying_key(kid: Option<String>, verifying_key: &P256VerifyingKey) -> Self {
        let point = verifying_key.to_encoded_point(false);
        let x_b64 = point.x().map(|xb| URL_SAFE_NO_PAD.encode(xb.as_slice()));
        let y_b64 = point.y().map(|yb| URL_SAFE_NO_PAD.encode(yb.as_slice()));
        Self {
            kty: "EC".to_string(),
            kid,
            alg: Some("ES256".to_string()),
            key_use: Some("sig".to_string()),
            crv: Some("P-256".to_string()),
            n: None,
            e: None,
            x: x_b64,
            y: y_b64,
        }
    }

    /// Builds an RFC 8037 `EdDSA` (`kty = "OKP"`, `crv = "Ed25519"`) JWK from 32-byte public key bytes.
    pub fn from_ed25519_public_key_bytes(kid: Option<String>, public_key_bytes: &[u8; 32]) -> Self {
        Self {
            kty: "OKP".to_string(),
            kid,
            alg: Some("EdDSA".to_string()),
            key_use: Some("sig".to_string()),
            crv: Some("Ed25519".to_string()),
            n: None,
            e: None,
            x: Some(URL_SAFE_NO_PAD.encode(public_key_bytes)),
            y: None,
        }
    }
}

/// RFC 7517 JSON Web Key Set (`JWKS`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JwkSet {
    pub keys: Vec<JwkKey>,
}

/// OpenID Connect Discovery 1.0 metadata document (`/.well-known/openid-configuration`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OidcDiscoveryDocument {
    pub issuer: String,
    pub jwks_uri: String,
}

struct ParsedCompactJwt<'a> {
    alg: String,
    kid: Option<String>,
    payload_b64: &'a str,
    signing_input: String,
    sig_bytes: Vec<u8>,
}

fn parse_compact_jwt_segments(token: &str) -> Result<ParsedCompactJwt<'_>, ControlError> {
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

    let kid = match header_obj.get("kid") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            let clean = s.trim();
            if clean.is_empty() {
                return Err(ControlError::Unauthorized(
                    "JWT header 'kid' must not be empty when present".to_string(),
                ));
            }
            Some(clean.to_string())
        }
        Some(_) => {
            return Err(ControlError::Unauthorized(
                "JWT header 'kid' must be a string".to_string(),
            ));
        }
    };

    if parts[2].is_empty() {
        return Err(ControlError::Unauthorized(
            "JWT signature segment must not be empty".to_string(),
        ));
    }
    let sig_bytes = URL_SAFE_NO_PAD.decode(parts[2]).map_err(|_| {
        ControlError::Unauthorized("invalid base64url JWT signature encoding".to_string())
    })?;

    Ok(ParsedCompactJwt {
        alg: alg.to_string(),
        kid,
        payload_b64: parts[1],
        signing_input: format!("{}.{}", parts[0], parts[1]),
        sig_bytes,
    })
}

fn validate_oidc_claims_segment(
    payload_b64: &str,
    expected_issuer: &str,
    expected_audience: &str,
    clock_skew_secs: i64,
    now_epoch_secs: i64,
) -> Result<AuthenticatedPrincipal, ControlError> {
    let payload_bytes = URL_SAFE_NO_PAD.decode(payload_b64).map_err(|_| {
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
    if issuer != expected_issuer {
        return Err(ControlError::Unauthorized(format!(
            "JWT issuer mismatch: expected '{expected_issuer}', got '{issuer}'"
        )));
    }

    let aud_ok = match claims.get("aud") {
        Some(Value::String(s)) => s == expected_audience,
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(Value::as_str)
            .any(|s| s == expected_audience),
        _ => false,
    };
    if !aud_ok {
        return Err(ControlError::Unauthorized(format!(
            "JWT audience mismatch: expected '{expected_audience}'"
        )));
    }

    let exp = claims
        .get("exp")
        .and_then(Value::as_i64)
        .ok_or_else(|| ControlError::Unauthorized("JWT missing integer 'exp' claim".to_string()))?;
    let skew = clock_skew_secs.max(0);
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

fn verify_signature_against_jwk(
    jwk: &JwkKey,
    jwt_alg: &str,
    signing_input: &[u8],
    sig_bytes: &[u8],
) -> Result<(), ControlError> {
    if let Some(use_val) = jwk.key_use.as_deref() {
        if use_val != "sig" {
            return Err(ControlError::Unauthorized(format!(
                "JWK key 'use' must be 'sig', got '{use_val}'"
            )));
        }
    }
    if let Some(jwk_alg) = jwk.alg.as_deref() {
        if jwk_alg != jwt_alg {
            return Err(ControlError::Unauthorized(format!(
                "JWK 'alg' ('{jwk_alg}') does not match JWT header 'alg' ('{jwt_alg}')"
            )));
        }
    }

    match jwt_alg {
        "RS256" => {
            if jwk.kty != "RSA" {
                return Err(ControlError::Unauthorized(format!(
                    "RS256 requires JWK kty 'RSA', got '{}'",
                    jwk.kty
                )));
            }
            let n_b64 = jwk.n.as_deref().filter(|s| !s.is_empty()).ok_or_else(|| {
                ControlError::Unauthorized("RSA JWK missing modulus 'n'".to_string())
            })?;
            let e_b64 = jwk.e.as_deref().filter(|s| !s.is_empty()).ok_or_else(|| {
                ControlError::Unauthorized("RSA JWK missing exponent 'e'".to_string())
            })?;
            let n_bytes = URL_SAFE_NO_PAD.decode(n_b64).map_err(|_| {
                ControlError::Unauthorized("invalid base64url RSA modulus 'n'".to_string())
            })?;
            let e_bytes = URL_SAFE_NO_PAD.decode(e_b64).map_err(|_| {
                ControlError::Unauthorized("invalid base64url RSA exponent 'e'".to_string())
            })?;
            if n_bytes.is_empty() || e_bytes.is_empty() {
                return Err(ControlError::Unauthorized(
                    "RSA JWK 'n' and 'e' must be non-empty".to_string(),
                ));
            }
            let significant_n_bytes = n_bytes.iter().skip_while(|&&b| b == 0).count();
            if significant_n_bytes < MIN_RSA_MODULUS_BYTES {
                return Err(ControlError::Unauthorized(
                    "RSA JWK modulus must be at least 2048 bits".to_string(),
                ));
            }
            if significant_n_bytes > MAX_RSA_MODULUS_BYTES {
                return Err(ControlError::Unauthorized(
                    "RSA JWK modulus exceeds maximum allowed 8192 bits".to_string(),
                ));
            }
            let significant_e_bytes = e_bytes.iter().skip_while(|&&b| b == 0).count();
            if significant_e_bytes == 0 || significant_e_bytes > 8 {
                return Err(ControlError::Unauthorized(
                    "RSA JWK exponent is invalid or exceeds maximum size".to_string(),
                ));
            }
            let pub_key = RsaPublicKey::new(
                BigUint::from_bytes_be(&n_bytes),
                BigUint::from_bytes_be(&e_bytes),
            )
            .map_err(|_| ControlError::Unauthorized("invalid RSA JWK parameters".to_string()))?;
            if pub_key.size() < MIN_RSA_MODULUS_BYTES || pub_key.size() > MAX_RSA_MODULUS_BYTES {
                return Err(ControlError::Unauthorized(
                    "RSA JWK modulus must be between 2048 and 8192 bits".to_string(),
                ));
            }
            let verifying_key = RsaPkcs1v15VerifyingKey::<Sha256>::new(pub_key);
            let sig = RsaPkcs1v15Signature::try_from(sig_bytes).map_err(|_| {
                ControlError::Unauthorized("invalid RS256 signature encoding".to_string())
            })?;
            verifying_key.verify(signing_input, &sig).map_err(|_| {
                ControlError::Unauthorized("RS256 signature verification failed".into())
            })
        }
        "ES256" => {
            if jwk.kty != "EC" || jwk.crv.as_deref() != Some("P-256") {
                return Err(ControlError::Unauthorized(format!(
                    "ES256 requires JWK kty 'EC' and crv 'P-256' (got kty='{}', crv={:?})",
                    jwk.kty, jwk.crv
                )));
            }
            if sig_bytes.len() != 64 {
                return Err(ControlError::Unauthorized(format!(
                    "ES256 JWS signature must be 64-byte fixed r||s, got {} bytes",
                    sig_bytes.len()
                )));
            }
            let x_b64 = jwk.x.as_deref().filter(|s| !s.is_empty()).ok_or_else(|| {
                ControlError::Unauthorized("EC P-256 JWK missing 'x' coordinate".to_string())
            })?;
            let y_b64 = jwk.y.as_deref().filter(|s| !s.is_empty()).ok_or_else(|| {
                ControlError::Unauthorized("EC P-256 JWK missing 'y' coordinate".to_string())
            })?;
            let x_vec = URL_SAFE_NO_PAD.decode(x_b64).map_err(|_| {
                ControlError::Unauthorized("invalid base64url EC 'x' coordinate".to_string())
            })?;
            let y_vec = URL_SAFE_NO_PAD.decode(y_b64).map_err(|_| {
                ControlError::Unauthorized("invalid base64url EC 'y' coordinate".to_string())
            })?;
            let x_arr: [u8; 32] = x_vec.try_into().map_err(|_| {
                ControlError::Unauthorized("EC P-256 'x' coordinate must be 32 bytes".to_string())
            })?;
            let y_arr: [u8; 32] = y_vec.try_into().map_err(|_| {
                ControlError::Unauthorized("EC P-256 'y' coordinate must be 32 bytes".to_string())
            })?;
            let x_fb = FieldBytes::from(x_arr);
            let y_fb = FieldBytes::from(y_arr);
            let point = EncodedPoint::from_affine_coordinates(&x_fb, &y_fb, false);
            let verifying_key = P256VerifyingKey::from_encoded_point(&point).map_err(|_| {
                ControlError::Unauthorized("invalid EC P-256 public key point".to_string())
            })?;
            let sig = P256Signature::from_slice(sig_bytes).map_err(|_| {
                ControlError::Unauthorized("invalid ES256 r||s signature".to_string())
            })?;
            verifying_key.verify(signing_input, &sig).map_err(|_| {
                ControlError::Unauthorized("ES256 signature verification failed".into())
            })
        }
        "EdDSA" => {
            if jwk.kty != "OKP" || jwk.crv.as_deref() != Some("Ed25519") {
                return Err(ControlError::Unauthorized(format!(
                    "EdDSA requires JWK kty 'OKP' and crv 'Ed25519' (got kty='{}', crv={:?})",
                    jwk.kty, jwk.crv
                )));
            }
            let x_b64 = jwk.x.as_deref().filter(|s| !s.is_empty()).ok_or_else(|| {
                ControlError::Unauthorized("OKP Ed25519 JWK missing 'x' parameter".to_string())
            })?;
            let x_vec = URL_SAFE_NO_PAD.decode(x_b64).map_err(|_| {
                ControlError::Unauthorized("invalid base64url OKP 'x' parameter".to_string())
            })?;
            let pk_bytes: [u8; 32] = x_vec.try_into().map_err(|_| {
                ControlError::Unauthorized("Ed25519 JWK 'x' must be 32 bytes".to_string())
            })?;
            let verifying_key = VerifyingKey::from_bytes(&pk_bytes).map_err(|_| {
                ControlError::Unauthorized("invalid Ed25519 JWK public key".to_string())
            })?;
            let sig = Signature::from_slice(sig_bytes).map_err(|_| {
                ControlError::Unauthorized("invalid Ed25519 JWS signature length".to_string())
            })?;
            verifying_key
                .verify_strict(signing_input, &sig)
                .map_err(|_| {
                    ControlError::Unauthorized("EdDSA signature verification failed".into())
                })
        }
        other => Err(ControlError::Unauthorized(format!(
            "unsupported JWKS asymmetric algorithm '{other}'"
        ))),
    }
}

/// Verifies a compact OIDC JWT against an RFC 7517 [`JwkSet`] at the current UTC wall-clock time.
pub fn verify_jwt_with_jwks(
    token: &str,
    jwks: &JwkSet,
    expected_issuer: &str,
    expected_audience: &str,
    clock_skew_secs: i64,
) -> Result<AuthenticatedPrincipal, ControlError> {
    verify_jwt_with_jwks_at(
        token,
        jwks,
        expected_issuer,
        expected_audience,
        clock_skew_secs,
        Utc::now().timestamp(),
    )
}

/// Verifies a compact OIDC JWT (`RS256`, `ES256`, or `EdDSA`) against `jwks` at `now_epoch_secs`,
/// enforcing `kid` matching, strict `kty`/`alg`/`crv` pinning, `alg: none` rejection, and
/// `iss`/`aud`/`exp`/`nbf`/`sub`/`email`/`roles` validation.
pub fn verify_jwt_with_jwks_at(
    token: &str,
    jwks: &JwkSet,
    expected_issuer: &str,
    expected_audience: &str,
    clock_skew_secs: i64,
    now_epoch_secs: i64,
) -> Result<AuthenticatedPrincipal, ControlError> {
    let parsed = parse_compact_jwt_segments(token)?;
    if !matches!(parsed.alg.as_str(), "RS256" | "ES256" | "EdDSA") {
        return Err(ControlError::Unauthorized(format!(
            "unsupported JWKS JWT algorithm '{}'",
            parsed.alg
        )));
    }

    let candidates: Vec<&JwkKey> = if let Some(ref required_kid) = parsed.kid {
        jwks.keys
            .iter()
            .filter(|k| k.kid.as_deref() == Some(required_kid.as_str()))
            .collect()
    } else {
        jwks.keys.iter().collect()
    };

    if candidates.is_empty() {
        return Err(ControlError::Unauthorized(match parsed.kid {
            Some(kid) => format!("no matching JWK found in JWKS for kid '{kid}'"),
            None => "JWKS contains no candidate verification keys".to_string(),
        }));
    }

    let mut verified = false;
    let mut last_err = None;
    for jwk in candidates {
        match verify_signature_against_jwk(
            jwk,
            &parsed.alg,
            parsed.signing_input.as_bytes(),
            &parsed.sig_bytes,
        ) {
            Ok(()) => {
                verified = true;
                break;
            }
            Err(e) => {
                last_err = Some(e);
            }
        }
    }

    if !verified {
        return Err(last_err.unwrap_or_else(|| {
            ControlError::Unauthorized("JWT signature verification against JWKS failed".to_string())
        }));
    }

    validate_oidc_claims_segment(
        parsed.payload_b64,
        expected_issuer,
        expected_audience,
        clock_skew_secs,
        now_epoch_secs,
    )
}

#[derive(Debug, Clone)]
struct CachedJwksSnapshot {
    jwks: JwkSet,
    fetched_at: Instant,
}

fn is_blocked_non_loopback_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let octets = v4.octets();
            let is_cgnat = octets[0] == 100 && (octets[1] & 0b1100_0000) == 64;
            let is_zero_net = octets[0] == 0;
            v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || v4.is_documentation()
                || is_cgnat
                || is_zero_net
        }
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return mapped.is_loopback() || is_blocked_non_loopback_ip(IpAddr::V4(mapped));
            }
            let seg0 = v6.segments()[0];
            let is_ula = (seg0 & 0xfe00) == 0xfc00;
            let is_link_local = (seg0 & 0xffc0) == 0xfe80;
            v6.is_unspecified() || v6.is_multicast() || is_ula || is_link_local
        }
    }
}

fn host_is_loopback(host: &str) -> bool {
    let clean = host.trim_matches(|c| c == '[' || c == ']');
    let lower = clean.to_ascii_lowercase();
    if lower == "localhost" || lower.ends_with(".localhost") {
        return true;
    }
    clean.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

fn validate_oidc_url(
    raw_url: &str,
    label: &str,
    allow_loopback: bool,
) -> Result<reqwest::Url, ControlError> {
    let parsed = reqwest::Url::parse(raw_url.trim()).map_err(|e| {
        ControlError::InvalidInput(format!("invalid OIDC {label} URL `{raw_url}`: {e}"))
    })?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(ControlError::InvalidInput(format!(
            "OIDC {label} URL must not contain embedded credentials"
        )));
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| ControlError::InvalidInput(format!("OIDC {label} URL missing host")))?;
    let clean_host = host.trim_matches(|c| c == '[' || c == ']');
    let lower_host = clean_host.to_ascii_lowercase();

    if matches!(
        lower_host.as_str(),
        "metadata.google.internal" | "metadata.goog" | "instance-data"
    ) || lower_host.ends_with(".metadata.google.internal")
    {
        return Err(ControlError::InvalidInput(format!(
            "OIDC {label} URL targets forbidden cloud metadata host `{clean_host}`"
        )));
    }

    let is_loopback = host_is_loopback(clean_host);
    if is_loopback && !allow_loopback {
        return Err(ControlError::InvalidInput(format!(
            "OIDC {label} URL refuses loopback host `{clean_host}` for non-loopback issuer"
        )));
    }

    if let Ok(ip) = clean_host.parse::<IpAddr>() {
        if !ip.is_loopback() && is_blocked_non_loopback_ip(ip) {
            return Err(ControlError::InvalidInput(format!(
                "OIDC {label} URL targets forbidden private/link-local/metadata IP `{ip}`"
            )));
        }
    }

    match parsed.scheme() {
        "https" => {}
        "http" if is_loopback && allow_loopback => {}
        "http" => {
            return Err(ControlError::InvalidInput(format!(
                "OIDC {label} URL must use `https://` for non-loopback host `{clean_host}`"
            )));
        }
        other => {
            return Err(ControlError::InvalidInput(format!(
                "OIDC {label} URL uses unsupported scheme `{other}`"
            )));
        }
    }

    Ok(parsed)
}

async fn read_bounded_oidc_response(
    mut resp: reqwest::Response,
    label: &str,
    url: &str,
) -> Result<Vec<u8>, ControlError> {
    if let Some(len) = resp.content_length() {
        if len > MAX_OIDC_RESPONSE_BYTES as u64 {
            return Err(ControlError::Http(format!(
                "{label} response from `{url}` exceeds {MAX_OIDC_RESPONSE_BYTES} byte limit ({len} bytes)"
            )));
        }
    }
    let mut out = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| ControlError::Http(format!("failed reading {label} body from `{url}`: {e}")))?
    {
        if out.len().saturating_add(chunk.len()) > MAX_OIDC_RESPONSE_BYTES {
            return Err(ControlError::Http(format!(
                "{label} response from `{url}` exceeds {MAX_OIDC_RESPONSE_BYTES} byte limit"
            )));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

fn build_oidc_http_client(root_cert_pem: Option<&[u8]>) -> Result<reqwest::Client, ControlError> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut builder = reqwest::Client::builder()
        .use_rustls_tls()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(DEFAULT_OIDC_CONNECT_TIMEOUT)
        .timeout(DEFAULT_OIDC_REQUEST_TIMEOUT);

    if let Some(pem_bytes) = root_cert_pem {
        if pem_bytes.is_empty() {
            return Err(ControlError::InvalidInput(
                "OIDC custom root certificate PEM must not be empty".to_string(),
            ));
        }
        let certs = reqwest::Certificate::from_pem_bundle(pem_bytes).map_err(|e| {
            ControlError::InvalidInput(format!("invalid OIDC root certificate PEM: {e}"))
        })?;
        if certs.is_empty() {
            return Err(ControlError::InvalidInput(
                "no X.509 certificates found in OIDC root certificate PEM".to_string(),
            ));
        }
        for cert in certs {
            builder = builder.add_root_certificate(cert);
        }
    }

    builder
        .build()
        .map_err(|e| ControlError::Http(format!("failed building OIDC HTTPS client: {e}")))
}

/// Live OpenID Connect Discovery + JWKS verifier supporting `RS256`, `ES256`, and `EdDSA`,
/// `tokio::sync::RwLock` key caching, TTL expiration, and rate-limited refresh on uncached `kid`.
pub struct OidcJwksVerifier {
    expected_issuer: String,
    expected_audience: String,
    discovery_url_override: Option<String>,
    cache_ttl: Duration,
    min_refresh_interval: Duration,
    clock_skew_secs: i64,
    client: reqwest::Client,
    cache: AsyncRwLock<Option<CachedJwksSnapshot>>,
    refresh_mutex: AsyncMutex<()>,
}

impl std::fmt::Debug for OidcJwksVerifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OidcJwksVerifier")
            .field("expected_issuer", &self.expected_issuer)
            .field("expected_audience", &self.expected_audience)
            .field("discovery_url_override", &self.discovery_url_override)
            .field("cache_ttl", &self.cache_ttl)
            .field("min_refresh_interval", &self.min_refresh_interval)
            .field("clock_skew_secs", &self.clock_skew_secs)
            .finish_non_exhaustive()
    }
}

impl OidcJwksVerifier {
    /// Creates a live [`OidcJwksVerifier`] validating tokens for `(expected_issuer, expected_audience)`.
    pub fn new(
        expected_issuer: impl Into<String>,
        expected_audience: impl Into<String>,
    ) -> Result<Self, ControlError> {
        let iss = expected_issuer.into().trim().to_string();
        let aud = expected_audience.into().trim().to_string();
        if iss.is_empty() || aud.is_empty() {
            return Err(ControlError::InvalidInput(
                "expected_issuer and expected_audience must not be empty".to_string(),
            ));
        }
        validate_oidc_url(&iss, "expected_issuer", true)?;

        let client = build_oidc_http_client(None)?;
        Ok(Self {
            expected_issuer: iss,
            expected_audience: aud,
            discovery_url_override: None,
            cache_ttl: DEFAULT_JWKS_CACHE_TTL,
            min_refresh_interval: DEFAULT_JWKS_MIN_REFRESH_INTERVAL,
            clock_skew_secs: 0,
            client,
            cache: AsyncRwLock::new(None),
            refresh_mutex: AsyncMutex::new(()),
        })
    }

    /// Overrides `{expected_issuer}/.well-known/openid-configuration` with an explicit URL.
    pub fn with_discovery_url_override(mut self, discovery_url: impl Into<String>) -> Self {
        let u = discovery_url.into().trim().to_string();
        if !u.is_empty() {
            self.discovery_url_override = Some(u);
        }
        self
    }

    /// Sets the JWKS cache time-to-live before scheduled refresh.
    pub fn with_cache_ttl(mut self, ttl: Duration) -> Self {
        self.cache_ttl = ttl;
        self
    }

    /// Sets the minimum interval between JWKS refreshes triggered by an unknown `kid`
    /// (protecting the Identity Provider against unauthenticated `kid`-flooding DoS).
    pub fn with_min_refresh_interval(mut self, min_interval: Duration) -> Self {
        self.min_refresh_interval = min_interval;
        self
    }

    /// Sets clock skew leeway (in seconds) for `exp` and `nbf` claims.
    pub fn with_clock_skew_secs(mut self, skew_secs: i64) -> Self {
        self.clock_skew_secs = skew_secs.max(0);
        self
    }

    /// Configures a custom PEM-encoded root CA certificate for enterprise IdPs or TLS 1.3 tests.
    pub fn with_root_certificate_pem(mut self, cert_pem: &[u8]) -> Result<Self, ControlError> {
        self.client = build_oidc_http_client(Some(cert_pem))?;
        Ok(self)
    }

    /// Returns the expected `iss` claim.
    pub fn expected_issuer(&self) -> &str {
        &self.expected_issuer
    }

    /// Returns the expected `aud` claim.
    pub fn expected_audience(&self) -> &str {
        &self.expected_audience
    }

    fn discovery_url(&self) -> String {
        self.discovery_url_override.clone().unwrap_or_else(|| {
            format!(
                "{}/.well-known/openid-configuration",
                self.expected_issuer.trim_end_matches('/')
            )
        })
    }

    async fn fetch_discovery_and_jwks(&self) -> Result<JwkSet, ControlError> {
        let disc_url = self.discovery_url();
        let disc_parsed = validate_oidc_url(&disc_url, "discovery", true)?;
        let discovery_is_loopback = disc_parsed.host_str().is_some_and(host_is_loopback);

        let disc_resp = self.client.get(&disc_url).send().await.map_err(|e| {
            ControlError::Http(format!(
                "OIDC discovery request to `{disc_url}` failed: {e}"
            ))
        })?;
        if !disc_resp.status().is_success() {
            return Err(ControlError::Http(format!(
                "OIDC discovery endpoint `{disc_url}` returned HTTP {}",
                disc_resp.status().as_u16()
            )));
        }
        let disc_bytes = read_bounded_oidc_response(disc_resp, "OIDC discovery", &disc_url).await?;
        let discovery: OidcDiscoveryDocument =
            serde_json::from_slice(&disc_bytes).map_err(|e| {
                ControlError::Http(format!(
                    "invalid OIDC discovery JSON from `{disc_url}`: {e}"
                ))
            })?;

        if discovery.issuer != self.expected_issuer {
            return Err(ControlError::Unauthorized(format!(
                "OIDC discovery issuer '{}' does not match expected issuer '{}'",
                discovery.issuer, self.expected_issuer
            )));
        }

        validate_oidc_url(&discovery.jwks_uri, "jwks_uri", discovery_is_loopback)?;

        let jwks_resp = self
            .client
            .get(&discovery.jwks_uri)
            .send()
            .await
            .map_err(|e| {
                ControlError::Http(format!(
                    "OIDC JWKS request to `{}` failed: {e}",
                    discovery.jwks_uri
                ))
            })?;
        if !jwks_resp.status().is_success() {
            return Err(ControlError::Http(format!(
                "OIDC JWKS endpoint `{}` returned HTTP {}",
                discovery.jwks_uri,
                jwks_resp.status().as_u16()
            )));
        }
        let jwks_bytes =
            read_bounded_oidc_response(jwks_resp, "OIDC JWKS", &discovery.jwks_uri).await?;
        let jwks: JwkSet = serde_json::from_slice(&jwks_bytes).map_err(|e| {
            ControlError::Http(format!(
                "invalid OIDC JWKS JSON from `{}`: {e}",
                discovery.jwks_uri
            ))
        })?;

        Ok(jwks)
    }

    /// Unconditionally fetches OIDC discovery + JWKS and updates the internal cache.
    pub async fn refresh_jwks(&self) -> Result<JwkSet, ControlError> {
        let _guard = self.refresh_mutex.lock().await;
        let jwks = self.fetch_discovery_and_jwks().await?;
        let mut write_guard = self.cache.write().await;
        *write_guard = Some(CachedJwksSnapshot {
            jwks: jwks.clone(),
            fetched_at: Instant::now(),
        });
        Ok(jwks)
    }

    /// Verifies a Bearer JWT at the current UTC timestamp, automatically fetching or rotating
    /// JWKS keys when expired or when encountering a new `kid` (subject to `min_refresh_interval`).
    pub async fn verify_bearer_token(
        &self,
        token: &str,
    ) -> Result<AuthenticatedPrincipal, ControlError> {
        self.verify_bearer_token_at(token, Utc::now().timestamp())
            .await
    }

    /// Verifies a Bearer JWT at `now_epoch_secs` using cached or freshly discovered JWKS keys.
    pub async fn verify_bearer_token_at(
        &self,
        token: &str,
        now_epoch_secs: i64,
    ) -> Result<AuthenticatedPrincipal, ControlError> {
        // Pre-validate compact JWT framing & asymmetric algorithm before touching cache or network
        // so malformed or `alg: none` tokens never trigger IdP refreshes.
        let (alg, requested_kid) = {
            let pre = parse_compact_jwt_segments(token)?;
            if !matches!(pre.alg.as_str(), "RS256" | "ES256" | "EdDSA") {
                return Err(ControlError::Unauthorized(format!(
                    "unsupported JWKS JWT algorithm '{}'",
                    pre.alg
                )));
            }
            (pre.alg, pre.kid)
        };
        let _ = alg;

        {
            let read_guard = self.cache.read().await;
            if let Some(snapshot) = read_guard.as_ref() {
                let age = snapshot.fetched_at.elapsed();
                let ttl_valid = age < self.cache_ttl;
                let kid_present = match requested_kid.as_deref() {
                    Some(kid) => snapshot
                        .jwks
                        .keys
                        .iter()
                        .any(|k| k.kid.as_deref() == Some(kid)),
                    None => !snapshot.jwks.keys.is_empty(),
                };

                if ttl_valid && kid_present {
                    return verify_jwt_with_jwks_at(
                        token,
                        &snapshot.jwks,
                        &self.expected_issuer,
                        &self.expected_audience,
                        self.clock_skew_secs,
                        now_epoch_secs,
                    );
                }

                // Rate-limit unknown-kid refresh attempts when cache is still within min_refresh_interval.
                if ttl_valid && !kid_present && age < self.min_refresh_interval {
                    return verify_jwt_with_jwks_at(
                        token,
                        &snapshot.jwks,
                        &self.expected_issuer,
                        &self.expected_audience,
                        self.clock_skew_secs,
                        now_epoch_secs,
                    );
                }
            }
        }

        // Coalesce concurrent cache misses behind `refresh_mutex`.
        let jwks_for_eval = {
            let _guard = self.refresh_mutex.lock().await;
            let current_opt = self.cache.read().await.clone();
            let should_fetch = match current_opt.as_ref() {
                None => true,
                Some(snapshot) => {
                    let age = snapshot.fetched_at.elapsed();
                    let ttl_expired = age >= self.cache_ttl;
                    let kid_missing = match requested_kid.as_deref() {
                        Some(kid) => !snapshot
                            .jwks
                            .keys
                            .iter()
                            .any(|k| k.kid.as_deref() == Some(kid)),
                        None => snapshot.jwks.keys.is_empty(),
                    };
                    ttl_expired || (kid_missing && age >= self.min_refresh_interval)
                }
            };

            if should_fetch {
                let fresh = self.fetch_discovery_and_jwks().await?;
                let mut write_guard = self.cache.write().await;
                *write_guard = Some(CachedJwksSnapshot {
                    jwks: fresh.clone(),
                    fetched_at: Instant::now(),
                });
                fresh
            } else {
                current_opt.map(|s| s.jwks).unwrap_or_default()
            }
        };

        verify_jwt_with_jwks_at(
            token,
            &jwks_for_eval,
            &self.expected_issuer,
            &self.expected_audience,
            self.clock_skew_secs,
            now_epoch_secs,
        )
    }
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
    pub(crate) fn as_str(self) -> &'static str {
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev_entry_sha256: Option<String>,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    prev_entry_sha256: Option<&'a str>,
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
fn is_sensitive_audit_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    if lower.contains("api_key")
        || lower.contains("apikey")
        || lower.contains("secret")
        || lower.contains("password")
        || lower.contains("passwd")
        || lower.contains("private_key")
        || lower.contains("access_key")
        || lower.contains("authorization")
        || lower.contains("credential")
        || lower.contains("signing_seed")
        || lower.contains("bearer")
        || lower == "cookie"
        || lower == "set-cookie"
    {
        return true;
    }
    lower == "token" || lower.ends_with("_token")
}

/// Defense-in-depth secret redactor applied to every signed audit entry `detail` payload
/// (including nested JSON strings like `arguments_json`) so plaintext API keys, passwords,
/// and tokens are never persisted into `.makefast/audit.db`.
pub fn redact_sensitive_audit_value(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                if is_sensitive_audit_key(k) {
                    let redacted = match v {
                        Value::Null => Value::Null,
                        Value::String(s) if s.is_empty() => Value::String(String::new()),
                        Value::Number(_)
                            if !k.to_ascii_lowercase().contains("secret")
                                && !k.to_ascii_lowercase().contains("key") =>
                        {
                            v.clone()
                        }
                        _ => Value::String("[REDACTED]".to_string()),
                    };
                    out.insert(k.clone(), redacted);
                } else if k.eq_ignore_ascii_case("arguments_json") {
                    if let Value::String(raw) = v {
                        if let Ok(parsed) = serde_json::from_str::<Value>(raw) {
                            let scrubbed = redact_sensitive_audit_value(&parsed);
                            let reserialized = serde_json::to_string(&scrubbed)
                                .unwrap_or_else(|_| "{}".to_string());
                            out.insert(k.clone(), Value::String(reserialized));
                            continue;
                        }
                    }
                    out.insert(k.clone(), redact_sensitive_audit_value(v));
                } else {
                    out.insert(k.clone(), redact_sensitive_audit_value(v));
                }
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(redact_sensitive_audit_value).collect()),
        other => other.clone(),
    }
}

pub fn sign_action_audit_entry(
    signer: &ReceiptSigner,
    surface: AuditSurface,
    actor: &str,
    action: &str,
    target: &str,
    allowed: bool,
    detail: &Value,
) -> Result<SignedActionAuditEntry, ControlError> {
    sign_action_audit_entry_chained(
        signer, surface, actor, action, target, allowed, detail, None,
    )
}

/// Signs a hash-chained [`SignedActionAuditEntry`] linked to `prev_entry_sha256`.
#[allow(clippy::too_many_arguments)]
pub fn sign_action_audit_entry_chained(
    signer: &ReceiptSigner,
    surface: AuditSurface,
    actor: &str,
    action: &str,
    target: &str,
    allowed: bool,
    detail: &Value,
    prev_entry_sha256: Option<&str>,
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
    let redacted_detail = redact_sensitive_audit_value(detail);
    let detail_json = serde_json::to_string(&canonicalize_json(redacted_detail))?;
    let id_seed = format!(
        "{}:{}:{}:{}:{}:{}:{}:{}",
        timestamp_utc,
        surface.as_str(),
        actor,
        action,
        target,
        allowed,
        prev_entry_sha256.unwrap_or(""),
        seq
    );
    let audit_id = format!("aud-{}", &sha256_hex(id_seed.as_bytes())[..16]);

    let canonical_bytes = serialize_canonical_audit_payload(&CanonicalActionAuditPayload {
        action,
        actor,
        allowed,
        audit_id: &audit_id,
        detail_json: &detail_json,
        prev_entry_sha256,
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
        prev_entry_sha256: prev_entry_sha256.map(str::to_string),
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
        prev_entry_sha256: entry.prev_entry_sha256.as_deref(),
        surface: entry.surface,
        target: &entry.target,
        timestamp_utc: &entry.timestamp_utc,
    })?;

    if sha256_hex(&canonical_bytes) != entry.payload_sha256 {
        return Ok(false);
    }

    Ok(verifying_key.verify_strict(&canonical_bytes, &sig).is_ok())
}

/// Verifies an ordered (oldest-to-newest) hash-chained sequence of [`SignedActionAuditEntry`] records.
///
/// Every entry must pass Ed25519 signature verification, the genesis entry must have
/// `prev_entry_sha256 == None`, and every subsequent entry `i` must bind
/// `entries[i].prev_entry_sha256 == Some(entries[i - 1].payload_sha256)`.
pub fn verify_action_audit_chain(
    entries_chronological: &[SignedActionAuditEntry],
    pubkey_hex: &str,
) -> Result<bool, ControlError> {
    let mut expected_prev: Option<&str> = None;
    for entry in entries_chronological {
        if !verify_action_audit_entry(entry, pubkey_hex)? {
            return Ok(false);
        }
        if entry.prev_entry_sha256.as_deref() != expected_prev {
            return Ok(false);
        }
        expected_prev = Some(entry.payload_sha256.as_str());
    }
    Ok(true)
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

    /// Signs and persists a hash-chained action audit record in `action_audit_log`.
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
        let conn = self.lock_conn()?;
        conn.execute_batch("BEGIN IMMEDIATE;")?;
        let tx_res = (|| -> Result<SignedActionAuditEntry, ControlError> {
            let prev_sha: Option<String> = conn
                .query_row(
                    "SELECT payload_sha256 FROM action_audit_log ORDER BY seq DESC LIMIT 1",
                    [],
                    |row| row.get(0),
                )
                .optional()?;
            let entry = sign_action_audit_entry_chained(
                signer,
                surface,
                actor,
                action,
                target,
                allowed,
                detail,
                prev_sha.as_deref(),
            )?;
            let entry_json = serde_json::to_string(&entry)?;
            let allowed_i64 = i64::from(entry.allowed);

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
        })();

        match tx_res {
            Ok(entry) => {
                conn.execute_batch("COMMIT;")?;
                Ok(entry)
            }
            Err(err) => {
                let _ = conn.execute_batch("ROLLBACK;");
                Err(err)
            }
        }
    }

    /// Verifies the full chronological hash chain and Ed25519 signatures of every entry stored
    /// in `action_audit_log` against `pubkey_hex`, including consistency between indexed SQLite
    /// columns and the signed `entry_json` payload.
    pub fn verify_chain(&self, pubkey_hex: &str) -> Result<bool, ControlError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT audit_id, timestamp_utc, surface, actor, action, target, allowed,
                    detail_json, payload_sha256, key_id, signature_hex, entry_json
             FROM action_audit_log
             ORDER BY seq ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, String>(7)?,
                row.get::<_, String>(8)?,
                row.get::<_, String>(9)?,
                row.get::<_, String>(10)?,
                row.get::<_, String>(11)?,
            ))
        })?;
        let mut chronological = Vec::new();
        for row in rows {
            let (
                col_audit_id,
                col_timestamp_utc,
                col_surface,
                col_actor,
                col_action,
                col_target,
                col_allowed,
                col_detail_json,
                col_payload_sha256,
                col_key_id,
                col_signature_hex,
                entry_json,
            ) = row?;
            let Ok(entry) = serde_json::from_str::<SignedActionAuditEntry>(&entry_json) else {
                return Ok(false);
            };
            if col_audit_id != entry.audit_id
                || col_timestamp_utc != entry.timestamp_utc
                || col_surface != entry.surface.as_str()
                || col_actor != entry.actor
                || col_action != entry.action
                || col_target != entry.target
                || col_allowed != i64::from(entry.allowed)
                || col_detail_json != entry.detail_json
                || col_payload_sha256 != entry.payload_sha256
                || col_key_id != entry.key_id
                || col_signature_hex != entry.signature_hex
            {
                return Ok(false);
            }
            chronological.push(entry);
        }
        verify_action_audit_chain(&chronological, pubkey_hex)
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
            "/readyz": {
                "get": {
                    "operationId": "getReadyz",
                    "summary": "Readiness probe verifying active job store connectivity",
                    "responses": {
                        "200": { "description": "Control plane ready" },
                        "503": { "description": "Backing store unavailable" }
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
            },
            "/api/v1/profiles": {
                "get": {
                    "operationId": "listFeatureProfiles",
                    "summary": "List measured dual-fork A/B FeatureComparisonProfile reports",
                    "responses": { "200": { "description": "Feature profiles list" } }
                }
            },
            "/api/v1/profiles/auto-measure": {
                "post": {
                    "operationId": "autoMeasureProfile",
                    "summary": "Explore git diff, synthesize sandboxed probes/tests, and benchmark baseline vs candidate CoW forks",
                    "responses": { "200": { "description": "AutoMeasureResponse" } }
                }
            },
            "/api/v1/profiles/export-tests": {
                "post": {
                    "operationId": "exportProfileTests",
                    "summary": "Promote archived sandbox-verified tests and replay corpus into a workspace-relative test directory",
                    "responses": { "200": { "description": "ExportProfileTestsResponse" } }
                }
            },
            "/api/v1/replays": {
                "get": {
                    "operationId": "listReplaySessions",
                    "summary": "List scrubbable L7, SQL, and OTel replay timeline sessions",
                    "responses": { "200": { "description": "ReplayTimelineSession list" } }
                }
            },
            "/api/v1/tests/source": {
                "get": {
                    "operationId": "inspectTestSource",
                    "summary": "Locate real workspace test/check source code snippet and CLI invocation",
                    "responses": { "200": { "description": "TestSourceInspection" } }
                }
            },
            "/api/v1/tests/replay": {
                "post": {
                    "operationId": "replayTestOnFork",
                    "summary": "Execute live OS-sandboxed test target and CoW fork/L7/SQL lock assertions",
                    "responses": { "200": { "description": "TestReplayResult" } }
                }
            },
            "/api/v1/ci/init": {
                "post": {
                    "operationId": "initCiWorkflow",
                    "summary": "Bootstrap a parallelized, cached GitHub Actions or GitLab CI workflow wired with Makefast proof gates",
                    "responses": { "200": { "description": "CiInitResponse" } }
                }
            },
            "/api/v1/ci/optimize": {
                "post": {
                    "operationId": "optimizeCiPipeline",
                    "summary": "Diagnose CI pipeline bottlenecks, synthesize a parallel/cached workflow, and optionally verify speedup across Dual CoW Forks",
                    "responses": { "200": { "description": "CiOptimizationReport" } }
                }
            }
        }
    })
}

#[cfg(test)]
mod redaction_tests {
    use super::*;

    #[test]
    fn sign_action_audit_entry_redacts_llm_api_key_and_nested_arguments_json() {
        let signer = ReceiptSigner::generate();
        let detail = serde_json::json!({
            "llm_api_key": "sk-direct-secret-111",
            "arguments_json": "{\"app\":\"api\",\"llm_api_key\":\"sk-nested-secret-222\",\"rounds\":5}",
            "safe_field": "visible"
        });
        let entry = sign_action_audit_entry(
            &signer,
            AuditSurface::Mcp,
            "mcp-client",
            "mcp.profile_auto_measure",
            "profile_auto_measure",
            true,
            &detail,
        )
        .expect("sign audit entry");

        assert!(!entry.detail_json.contains("sk-direct-secret-111"));
        assert!(!entry.detail_json.contains("sk-nested-secret-222"));
        assert!(entry.detail_json.contains("[REDACTED]"));
        assert!(entry.detail_json.contains("visible"));
    }
}
