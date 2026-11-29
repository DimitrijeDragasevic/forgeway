//! Real RFC 8291 (`aes128gcm` ECDH P-256 + HKDF-SHA256) Web Push message encryption,
//! RFC 8292 (`VAPID` `ES256` JWT) Voluntary Application Server Identification,
//! SQLite WAL `PushSubscriptionStore`, and `reqwest`/`rustls` `WebPushClient`.

use std::fs;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use aes_gcm::aead::Aead;
use aes_gcm::{Aes128Gcm, KeyInit, Nonce};
use base64::engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine as _;
use chrono::Utc;
use hkdf::Hkdf;
use http::StatusCode;
use mf_protocol::now_utc_rfc3339;
use mf_telemetry::ActiveAlarm;
use p256::ecdh::diffie_hellman;
use p256::ecdsa::signature::{Signer, Verifier};
use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
use p256::elliptic_curve::sec1::ToEncodedPoint;
use p256::{PublicKey, SecretKey};
use rand::rngs::OsRng;
use rand::RngCore;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::Sha256;

use crate::error::UiError;
use crate::web::PushSubscriptionRequest;

/// Standard RFC 8188 / RFC 8291 single-record size (`4096` octets).
pub const WEB_PUSH_RECORD_SIZE: u32 = 4096;

/// Standard `aes128gcm` binary header length (`16` salt + `4` rs + `1` idlen + `65` uncompressed P-256 key = `86` bytes).
pub const AES128GCM_HEADER_LEN: usize = 86;

/// Maximum plaintext bytes permitted in a single RFC 8291 Web Push record (`3993` bytes).
pub const MAX_WEB_PUSH_PLAINTEXT_BYTES: usize = 3993;

/// Default Time-To-Live header (`86400` seconds = 24h) sent on Web Push requests.
pub const DEFAULT_PUSH_TTL_SECS: u32 = 86_400;

/// Default VAPID JWT validity horizon (`12` hours in seconds, well within RFC 8292's 24h limit).
pub const DEFAULT_VAPID_EXP_WINDOW_SECS: u64 = 12 * 3600;

fn decode_base64url_flexible(input: &str) -> Result<Vec<u8>, UiError> {
    let trimmed = input.trim();
    URL_SAFE_NO_PAD
        .decode(trimmed)
        .or_else(|_| URL_SAFE.decode(trimmed))
        .map_err(|e| UiError::WebPush(format!("invalid base64url encoding: {e}")))
}

/// Returns `true` when `endpoint` is a local air-gapped PWA push marker (`local-push://` or
/// `local-pwa-push://`) rather than a networked RFC 8030 Web Push endpoint.
pub fn is_local_push_marker(endpoint: &str) -> bool {
    let trimmed = endpoint.trim();
    trimmed.starts_with("local-push://") || trimmed.starts_with("local-pwa-push://")
}

fn is_forbidden_metadata_host(host: &str) -> bool {
    let lower = host
        .trim_matches(|c| c == '[' || c == ']')
        .to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "169.254.169.254" | "fd00:ec2::254" | "metadata.google.internal" | "100.100.100.200"
    ) || lower.starts_with("169.254.")
}

/// Extracts the `https://host[:port]` origin from a Web Push subscription endpoint URL
/// as required for the RFC 8292 VAPID `aud` claim (rejecting cleartext `http://` and metadata IPs).
pub fn extract_push_origin(endpoint: &str) -> Result<String, UiError> {
    extract_push_origin_with_policy(endpoint, false)
}

fn extract_push_origin_with_policy(
    endpoint: &str,
    allow_insecure_http: bool,
) -> Result<String, UiError> {
    let uri: http::Uri = endpoint
        .trim()
        .parse()
        .map_err(|e| UiError::WebPush(format!("invalid push endpoint URI `{endpoint}`: {e}")))?;
    let scheme = uri.scheme_str().ok_or_else(|| {
        UiError::WebPush(format!("push endpoint `{endpoint}` missing URI scheme"))
    })?;
    if scheme != "https" && !(allow_insecure_http && scheme == "http") {
        return Err(UiError::WebPush(format!(
            "push endpoint scheme `{scheme}` rejected (RFC 8030 Web Push requires `https://`)"
        )));
    }
    let authority = uri.authority().ok_or_else(|| {
        UiError::WebPush(format!("push endpoint `{endpoint}` missing host authority"))
    })?;
    if is_forbidden_metadata_host(authority.host()) {
        return Err(UiError::WebPush(format!(
            "push endpoint host `{}` is forbidden",
            authority.host()
        )));
    }
    Ok(format!("{scheme}://{authority}"))
}

/// Validates a [`PushSubscriptionRequest`] prior to persisting or registering it in memory.
pub(crate) fn validate_push_subscription_request(
    sub: &PushSubscriptionRequest,
) -> Result<(), UiError> {
    let ep = sub.endpoint.trim();
    if ep.is_empty() {
        return Err(UiError::WebPush(
            "subscription endpoint must not be empty".to_string(),
        ));
    }
    if !is_local_push_marker(ep) {
        let _ = extract_push_origin(ep)?;
    }
    let _ = validate_subscriber_keys(&sub.p256dh, &sub.auth)?;
    Ok(())
}

/// Decoded JWT claims inside an RFC 8292 VAPID `ES256` token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VapidClaims {
    pub aud: String,
    pub exp: u64,
    pub sub: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct VapidJwtHeader {
    typ: String,
    alg: String,
}

/// RFC 8292 VAPID P-256 (`ES256`) key pair used to authenticate the Makefast application
/// server to Web Push services and expose `GET /api/push/vapid-public-key` to browsers.
#[derive(Clone)]
pub struct VapidKeyPair {
    secret_key: SecretKey,
    signing_key: SigningKey,
    verifying_key: VerifyingKey,
}

impl std::fmt::Debug for VapidKeyPair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VapidKeyPair")
            .field("public_key_base64url", &self.public_key_base64url())
            .finish_non_exhaustive()
    }
}

impl VapidKeyPair {
    /// Generates a fresh cryptographically random P-256 VAPID key pair.
    pub fn generate() -> Self {
        let secret_key = SecretKey::random(&mut OsRng);
        let signing_key = SigningKey::from(&secret_key);
        let verifying_key = *signing_key.verifying_key();
        Self {
            secret_key,
            signing_key,
            verifying_key,
        }
    }

    /// Reconstructs a [`VapidKeyPair`] from a 32-byte P-256 private scalar.
    pub fn from_private_key_bytes(bytes: &[u8]) -> Result<Self, UiError> {
        let secret_key = SecretKey::from_slice(bytes)
            .map_err(|e| UiError::WebPush(format!("invalid P-256 VAPID private key: {e}")))?;
        let signing_key = SigningKey::from(&secret_key);
        let verifying_key = *signing_key.verifying_key();
        Ok(Self {
            secret_key,
            signing_key,
            verifying_key,
        })
    }

    /// Exports the raw 32-byte P-256 private scalar.
    pub fn to_private_key_bytes(&self) -> [u8; 32] {
        let fb = self.secret_key.to_bytes();
        let mut out = [0u8; 32];
        out.copy_from_slice(fb.as_slice());
        out
    }

    /// Reconstructs a [`VapidKeyPair`] from a base64url-encoded 32-byte private key.
    pub fn from_private_key_base64url(b64: &str) -> Result<Self, UiError> {
        let raw = decode_base64url_flexible(b64)?;
        Self::from_private_key_bytes(&raw)
    }

    /// Exports the 32-byte P-256 private key as unpadded base64url.
    pub fn private_key_base64url(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.to_private_key_bytes())
    }

    /// Loads an existing VAPID key pair from `path` or generates and atomically persists a new one.
    pub fn load_or_generate(path: impl AsRef<Path>) -> Result<Self, UiError> {
        let path_ref = path.as_ref();
        if path_ref.is_file() {
            let raw = fs::read_to_string(path_ref)?;
            return Self::from_private_key_base64url(raw.trim());
        }
        if let Some(parent) = path_ref.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let generated = Self::generate();
        fs::write(path_ref, generated.private_key_base64url())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(path_ref, fs::Permissions::from_mode(0o600));
        }
        Ok(generated)
    }

    /// Returns the `p256::ecdsa::VerifyingKey` for this VAPID key pair.
    pub fn verifying_key(&self) -> &VerifyingKey {
        &self.verifying_key
    }

    /// Exports the 65-byte uncompressed SEC1 P-256 public point (`0x04 || X || Y`).
    pub fn public_key_bytes(&self) -> [u8; 65] {
        let point = self.secret_key.public_key().to_encoded_point(false);
        let mut out = [0u8; 65];
        out.copy_from_slice(point.as_bytes());
        out
    }

    /// Exports the 65-byte uncompressed P-256 public point as unpadded base64url (RFC 8292 §4.2).
    pub fn public_key_base64url(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.public_key_bytes())
    }

    /// Mints a signed `ES256` JWS compact token for `audience`, `subject`, and `exp_unix`.
    pub fn mint_jwt(
        &self,
        audience: &str,
        subject: &str,
        exp_unix: u64,
    ) -> Result<String, UiError> {
        if audience.trim().is_empty() {
            return Err(UiError::WebPush(
                "VAPID audience must not be empty".to_string(),
            ));
        }
        if subject.trim().is_empty() {
            return Err(UiError::WebPush(
                "VAPID subject must not be empty".to_string(),
            ));
        }
        let header = VapidJwtHeader {
            typ: "JWT".to_string(),
            alg: "ES256".to_string(),
        };
        let claims = VapidClaims {
            aud: audience.to_string(),
            exp: exp_unix,
            sub: subject.to_string(),
        };
        let header_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&header)?);
        let claims_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims)?);
        let signing_input = format!("{header_b64}.{claims_b64}");

        // JWS ES256 (RFC 7515 §3.4) uses fixed-width 64-byte IEEE P1363 (R || S) encoding.
        let sig: Signature = self.signing_key.sign(signing_input.as_bytes());
        let sig_b64 = URL_SAFE_NO_PAD.encode(sig.to_bytes().as_slice());
        Ok(format!("{signing_input}.{sig_b64}"))
    }

    /// Formats the RFC 8292 §3.2 `Authorization` header (`vapid t=<jwt>, k=<pub_b64url>`)
    /// for a target `endpoint` and `exp_unix`.
    pub fn authorization_header_at(
        &self,
        endpoint: &str,
        subject: &str,
        exp_unix: u64,
    ) -> Result<String, UiError> {
        let origin = extract_push_origin(endpoint)?;
        let jwt = self.mint_jwt(&origin, subject, exp_unix)?;
        Ok(format!("vapid t={jwt}, k={}", self.public_key_base64url()))
    }

    /// Formats the RFC 8292 §3.2 `Authorization` header (`vapid t=<jwt>, k=<pub_b64url>`)
    /// with a 12-hour expiration horizon from current UTC time.
    pub fn authorization_header(&self, endpoint: &str, subject: &str) -> Result<String, UiError> {
        let now_secs = Utc::now().timestamp().max(0) as u64;
        self.authorization_header_at(endpoint, subject, now_secs + DEFAULT_VAPID_EXP_WINDOW_SECS)
    }
}

/// Verifies an RFC 8292 `Authorization: vapid t=<jwt>, k=<pub_b64url>` header, validating
/// the 65-byte uncompressed P-256 public key `k`, the `ES256` ECDSA-SHA256 JWS signature,
/// `aud == expected_audience`, and `exp > now_unix`.
pub fn verify_vapid_authorization_header(
    auth_header: &str,
    expected_audience: &str,
    now_unix: u64,
) -> Result<(VapidClaims, [u8; 65]), UiError> {
    let trimmed = auth_header.trim();
    let params_str = trimmed
        .strip_prefix("vapid ")
        .or_else(|| trimmed.strip_prefix("VAPID "))
        .ok_or_else(|| {
            UiError::WebPush("Authorization header must start with `vapid `".to_string())
        })?;

    let mut token_opt: Option<&str> = None;
    let mut key_opt: Option<&str> = None;
    for part in params_str.split(',') {
        let kv = part.trim();
        if let Some(t) = kv.strip_prefix("t=") {
            token_opt = Some(t.trim());
        } else if let Some(k) = kv.strip_prefix("k=") {
            key_opt = Some(k.trim());
        }
    }

    let jwt =
        token_opt.ok_or_else(|| UiError::WebPush("missing VAPID `t` parameter".to_string()))?;
    let key_b64 =
        key_opt.ok_or_else(|| UiError::WebPush("missing VAPID `k` parameter".to_string()))?;

    let pub_raw = decode_base64url_flexible(key_b64)?;
    if pub_raw.len() != 65 || pub_raw[0] != 0x04 {
        return Err(UiError::WebPush(
            "VAPID `k` must be a 65-byte uncompressed P-256 point".to_string(),
        ));
    }
    let verifying_key = VerifyingKey::from_sec1_bytes(&pub_raw)
        .map_err(|e| UiError::WebPush(format!("invalid VAPID P-256 public key: {e}")))?;

    let segments: Vec<&str> = jwt.split('.').collect();
    if segments.len() != 3 {
        return Err(UiError::WebPush(
            "VAPID JWT must have exactly 3 dot-separated segments".to_string(),
        ));
    }

    let header_bytes = decode_base64url_flexible(segments[0])?;
    let header: VapidJwtHeader = serde_json::from_slice(&header_bytes)
        .map_err(|e| UiError::WebPush(format!("invalid VAPID JWT header JSON: {e}")))?;
    if header.alg != "ES256" {
        return Err(UiError::WebPush(format!(
            "unsupported VAPID JWT alg `{}` (expected ES256)",
            header.alg
        )));
    }

    let sig_bytes = decode_base64url_flexible(segments[2])?;
    let signature = Signature::from_slice(&sig_bytes)
        .map_err(|e| UiError::WebPush(format!("invalid 64-byte ES256 signature: {e}")))?;
    let signing_input = format!("{}.{}", segments[0], segments[1]);
    verifying_key
        .verify(signing_input.as_bytes(), &signature)
        .map_err(|e| UiError::WebPush(format!("VAPID ES256 signature verification failed: {e}")))?;

    let claims_bytes = decode_base64url_flexible(segments[1])?;
    let claims: VapidClaims = serde_json::from_slice(&claims_bytes)
        .map_err(|e| UiError::WebPush(format!("invalid VAPID JWT claims JSON: {e}")))?;

    if claims.aud != expected_audience {
        return Err(UiError::WebPush(format!(
            "VAPID audience mismatch: got `{}`, expected `{expected_audience}`",
            claims.aud
        )));
    }
    if claims.exp <= now_unix {
        return Err(UiError::WebPush(format!(
            "VAPID token expired (`exp={}` <= `now={now_unix}`)",
            claims.exp
        )));
    }

    let mut pub_arr = [0u8; 65];
    pub_arr.copy_from_slice(&pub_raw);
    Ok((claims, pub_arr))
}

/// Validates a subscriber's base64url `p256dh` (65-byte uncompressed P-256 point) and
/// `auth` (16-byte authentication secret) per RFC 8291 §3.1–3.2.
pub fn validate_subscriber_keys(
    p256dh_b64: &str,
    auth_b64: &str,
) -> Result<(PublicKey, [u8; 65], [u8; 16]), UiError> {
    let ua_pub_vec = decode_base64url_flexible(p256dh_b64)?;
    if ua_pub_vec.len() != 65 || ua_pub_vec[0] != 0x04 {
        return Err(UiError::WebPush(format!(
            "subscriber p256dh must be a 65-byte uncompressed P-256 point (got {} bytes)",
            ua_pub_vec.len()
        )));
    }
    let ua_public = PublicKey::from_sec1_bytes(&ua_pub_vec)
        .map_err(|e| UiError::WebPush(format!("invalid subscriber P-256 p256dh point: {e}")))?;

    let auth_vec = decode_base64url_flexible(auth_b64)?;
    if auth_vec.len() != 16 {
        return Err(UiError::WebPush(format!(
            "subscriber auth secret must be 16 bytes (got {} bytes)",
            auth_vec.len()
        )));
    }

    let mut ua_pub_bytes = [0u8; 65];
    ua_pub_bytes.copy_from_slice(&ua_pub_vec);
    let mut auth_secret = [0u8; 16];
    auth_secret.copy_from_slice(&auth_vec);
    Ok((ua_public, ua_pub_bytes, auth_secret))
}

fn derive_rfc8291_cek_and_nonce(
    ecdh_secret: &[u8],
    auth_secret: &[u8; 16],
    ua_pub_bytes: &[u8; 65],
    as_pub_bytes: &[u8; 65],
    salt: &[u8; 16],
) -> Result<([u8; 16], [u8; 12]), UiError> {
    // RFC 8291 §3.3 & §3.4:
    // PRK_key = HMAC-SHA-256(auth_secret, ecdh_secret)
    // key_info = "WebPush: info" || 0x00 || ua_public || as_public
    // IKM = HKDF-Expand(PRK_key, key_info, 32)
    let mut key_info = Vec::with_capacity(14 + 65 + 65);
    key_info.extend_from_slice(b"WebPush: info\0");
    key_info.extend_from_slice(ua_pub_bytes);
    key_info.extend_from_slice(as_pub_bytes);

    let hkdf_auth = Hkdf::<Sha256>::new(Some(auth_secret), ecdh_secret);
    let mut ikm = [0u8; 32];
    hkdf_auth
        .expand(&key_info, &mut ikm)
        .map_err(|e| UiError::WebPush(format!("HKDF IKM expansion failed: {e}")))?;

    // RFC 8188 §2.2 & §2.3:
    // PRK = HMAC-SHA-256(salt, IKM)
    // CEK = HKDF-Expand(PRK, "Content-Encoding: aes128gcm\0", 16)
    // NONCE = HKDF-Expand(PRK, "Content-Encoding: nonce\0", 12)
    let hkdf_ce = Hkdf::<Sha256>::new(Some(salt), &ikm);
    let mut cek = [0u8; 16];
    hkdf_ce
        .expand(b"Content-Encoding: aes128gcm\0", &mut cek)
        .map_err(|e| UiError::WebPush(format!("HKDF CEK expansion failed: {e}")))?;
    let mut nonce = [0u8; 12];
    hkdf_ce
        .expand(b"Content-Encoding: nonce\0", &mut nonce)
        .map_err(|e| UiError::WebPush(format!("HKDF Nonce expansion failed: {e}")))?;

    Ok((cek, nonce))
}

/// Encrypts `plaintext` using RFC 8291 (`aes128gcm` ECDH P-256 + HKDF-SHA256 + AES-128-GCM),
/// returning the 86-byte `aes128gcm` binary header concatenated with the AEAD ciphertext + tag.
pub fn encrypt_web_push_rfc8291(
    p256dh_b64: &str,
    auth_b64: &str,
    plaintext: &[u8],
) -> Result<Vec<u8>, UiError> {
    if plaintext.len() > MAX_WEB_PUSH_PLAINTEXT_BYTES {
        return Err(UiError::WebPush(format!(
            "web push plaintext ({} bytes) exceeds {MAX_WEB_PUSH_PLAINTEXT_BYTES}-byte RFC 8291 limit",
            plaintext.len()
        )));
    }

    let (ua_public, ua_pub_bytes, auth_secret) = validate_subscriber_keys(p256dh_b64, auth_b64)?;
    let as_secret = SecretKey::random(&mut OsRng);
    let mut salt = [0u8; 16];
    OsRng.fill_bytes(&mut salt);

    encrypt_web_push_rfc8291_deterministic(
        &ua_public,
        &ua_pub_bytes,
        &auth_secret,
        &as_secret,
        &salt,
        plaintext,
    )
}

fn encrypt_web_push_rfc8291_deterministic(
    ua_public: &PublicKey,
    ua_pub_bytes: &[u8; 65],
    auth_secret: &[u8; 16],
    as_secret: &SecretKey,
    salt: &[u8; 16],
    plaintext: &[u8],
) -> Result<Vec<u8>, UiError> {
    let as_point = as_secret.public_key().to_encoded_point(false);
    let mut as_pub_bytes = [0u8; 65];
    as_pub_bytes.copy_from_slice(as_point.as_bytes());

    let shared = diffie_hellman(as_secret.to_nonzero_scalar(), ua_public.as_affine());
    let (cek, nonce) = derive_rfc8291_cek_and_nonce(
        shared.raw_secret_bytes().as_slice(),
        auth_secret,
        ua_pub_bytes,
        &as_pub_bytes,
        salt,
    )?;

    // Single final record: append delimiter octet `0x02` (RFC 8188 §2).
    let mut padded = Vec::with_capacity(plaintext.len() + 1);
    padded.extend_from_slice(plaintext);
    padded.push(0x02);

    let cipher = Aes128Gcm::new_from_slice(&cek)
        .map_err(|e| UiError::WebPush(format!("AES-128-GCM key init error: {e}")))?;
    let ciphertext_and_tag = cipher
        .encrypt(Nonce::from_slice(&nonce), padded.as_slice())
        .map_err(|e| UiError::WebPush(format!("AES-128-GCM encryption failed: {e}")))?;

    // Header: salt(16) || rs(4 BE = 4096) || idlen(1 = 65) || as_pub(65) = 86 bytes.
    let mut out = Vec::with_capacity(AES128GCM_HEADER_LEN + ciphertext_and_tag.len());
    out.extend_from_slice(salt);
    out.extend_from_slice(&WEB_PUSH_RECORD_SIZE.to_be_bytes());
    out.push(65u8);
    out.extend_from_slice(&as_pub_bytes);
    out.extend_from_slice(&ciphertext_and_tag);
    Ok(out)
}

/// Decrypts an RFC 8291 `aes128gcm` Web Push payload using the subscriber's P-256 private key
/// and 16-byte `auth` secret (base64url), verifying the GCM tag and RFC 8188 `0x02` delimiter.
pub fn decrypt_web_push_rfc8291(
    encrypted: &[u8],
    subscriber_secret_key: &SecretKey,
    auth_b64: &str,
) -> Result<Vec<u8>, UiError> {
    // Minimum valid message: 86-byte header + 1-byte delimiter + 16-byte GCM tag = 103 bytes.
    if encrypted.len() < AES128GCM_HEADER_LEN + 17 {
        return Err(UiError::WebPush(format!(
            "encrypted aes128gcm body too short ({} bytes)",
            encrypted.len()
        )));
    }

    let auth_vec = decode_base64url_flexible(auth_b64)?;
    if auth_vec.len() != 16 {
        return Err(UiError::WebPush(format!(
            "subscriber auth secret must be 16 bytes (got {} bytes)",
            auth_vec.len()
        )));
    }
    let mut auth_secret = [0u8; 16];
    auth_secret.copy_from_slice(&auth_vec);

    let mut salt = [0u8; 16];
    salt.copy_from_slice(&encrypted[0..16]);

    let rs = u32::from_be_bytes([encrypted[16], encrypted[17], encrypted[18], encrypted[19]]);
    if rs < 18 {
        return Err(UiError::WebPush(format!(
            "invalid aes128gcm record size rs={rs}"
        )));
    }

    let idlen = encrypted[20] as usize;
    if idlen != 65 || 21 + idlen > encrypted.len() {
        return Err(UiError::WebPush(format!(
            "invalid aes128gcm keyid length idlen={idlen} (expected 65)"
        )));
    }

    let as_pub_slice = &encrypted[21..21 + idlen];
    let as_public = PublicKey::from_sec1_bytes(as_pub_slice)
        .map_err(|e| UiError::WebPush(format!("invalid ephemeral P-256 keyid point: {e}")))?;
    let mut as_pub_bytes = [0u8; 65];
    as_pub_bytes.copy_from_slice(as_pub_slice);

    let ua_point = subscriber_secret_key.public_key().to_encoded_point(false);
    let mut ua_pub_bytes = [0u8; 65];
    ua_pub_bytes.copy_from_slice(ua_point.as_bytes());

    let shared = diffie_hellman(
        subscriber_secret_key.to_nonzero_scalar(),
        as_public.as_affine(),
    );
    let (cek, nonce) = derive_rfc8291_cek_and_nonce(
        shared.raw_secret_bytes().as_slice(),
        &auth_secret,
        &ua_pub_bytes,
        &as_pub_bytes,
        &salt,
    )?;

    let ciphertext = &encrypted[21 + idlen..];
    let cipher = Aes128Gcm::new_from_slice(&cek)
        .map_err(|e| UiError::WebPush(format!("AES-128-GCM key init error: {e}")))?;
    let mut padded = cipher
        .decrypt(Nonce::from_slice(&nonce), ciphertext)
        .map_err(|e| UiError::WebPush(format!("AES-128-GCM decryption failed: {e}")))?;

    // Strip any trailing `0x00` padding octets and verify `0x02` final-record delimiter.
    while padded.last() == Some(&0x00) {
        padded.pop();
    }
    match padded.pop() {
        Some(0x02) => Ok(padded),
        other => Err(UiError::WebPush(format!(
            "invalid RFC 8188 final record delimiter {other:?} (expected Some(0x02))"
        ))),
    }
}

/// User-Agent (browser subscriber) P-256 ECDH key pair + 16-byte `auth` secret for
/// constructing and decrypting RFC 8291 Web Push subscriptions.
#[derive(Clone)]
pub struct SubscriberPushKeys {
    secret_key: SecretKey,
    auth_secret: [u8; 16],
}

impl std::fmt::Debug for SubscriberPushKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SubscriberPushKeys")
            .field("p256dh", &self.p256dh_base64url())
            .finish_non_exhaustive()
    }
}

impl SubscriberPushKeys {
    /// Generates a fresh subscriber P-256 key pair and 16-byte random `auth` secret.
    pub fn generate() -> Self {
        let secret_key = SecretKey::random(&mut OsRng);
        let mut auth_secret = [0u8; 16];
        OsRng.fill_bytes(&mut auth_secret);
        Self {
            secret_key,
            auth_secret,
        }
    }

    /// Returns a reference to the subscriber's P-256 [`SecretKey`].
    pub fn secret_key(&self) -> &SecretKey {
        &self.secret_key
    }

    /// Returns the subscriber's 65-byte uncompressed P-256 `p256dh` public key in base64url.
    pub fn p256dh_base64url(&self) -> String {
        let pt = self.secret_key.public_key().to_encoded_point(false);
        URL_SAFE_NO_PAD.encode(pt.as_bytes())
    }

    /// Returns the subscriber's 16-byte `auth` secret in base64url.
    pub fn auth_base64url(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.auth_secret)
    }

    /// Builds a [`PushSubscriptionRequest`] for `endpoint`.
    pub fn to_subscription_request(&self, endpoint: impl Into<String>) -> PushSubscriptionRequest {
        PushSubscriptionRequest {
            endpoint: endpoint.into(),
            p256dh: self.p256dh_base64url(),
            auth: self.auth_base64url(),
        }
    }

    /// Decrypts an `aes128gcm` Web Push payload encrypted for this subscriber.
    pub fn decrypt(&self, encrypted: &[u8]) -> Result<Vec<u8>, UiError> {
        decrypt_web_push_rfc8291(encrypted, &self.secret_key, &self.auth_base64url())
    }
}

/// Persistent SQLite WAL store for browser Web Push subscriptions and server VAPID key state.
pub struct PushSubscriptionStore {
    conn: Mutex<Connection>,
}

impl std::fmt::Debug for PushSubscriptionStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PushSubscriptionStore")
            .finish_non_exhaustive()
    }
}

impl PushSubscriptionStore {
    /// Opens or creates a SQLite WAL [`PushSubscriptionStore`] at `path`.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, UiError> {
        let path_ref = path.as_ref();
        if let Some(parent) = path_ref.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let conn = Connection::open(path_ref)?;
        Self::from_connection(conn)
    }

    /// Opens an in-memory SQLite [`PushSubscriptionStore`].
    pub fn open_in_memory() -> Result<Self, UiError> {
        let conn = Connection::open_in_memory()?;
        Self::from_connection(conn)
    }

    fn from_connection(conn: Connection) -> Result<Self, UiError> {
        conn.busy_timeout(Duration::from_millis(5_000))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             PRAGMA foreign_keys=ON;

             CREATE TABLE IF NOT EXISTS push_subscriptions (
                 endpoint       TEXT PRIMARY KEY,
                 p256dh         TEXT NOT NULL,
                 auth           TEXT NOT NULL,
                 created_at_utc TEXT NOT NULL,
                 updated_at_utc TEXT NOT NULL
             );

             CREATE TABLE IF NOT EXISTS vapid_keys (
                 key_slot         TEXT PRIMARY KEY,
                 private_key_b64 TEXT NOT NULL,
                 created_at_utc  TEXT NOT NULL
             );",
        )?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn lock_conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        match self.conn.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    /// Loads the persisted server [`VapidKeyPair`] or creates and stores a new one.
    pub fn load_or_create_vapid_keypair(&self) -> Result<VapidKeyPair, UiError> {
        let guard = self.lock_conn();
        let existing: Option<String> = guard
            .query_row(
                "SELECT private_key_b64 FROM vapid_keys WHERE key_slot = 'default'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(priv_b64) = existing {
            return VapidKeyPair::from_private_key_base64url(&priv_b64);
        }
        let generated = VapidKeyPair::generate();
        guard.execute(
            "INSERT INTO vapid_keys (key_slot, private_key_b64, created_at_utc) VALUES ('default', ?1, ?2)",
            params![generated.private_key_base64url(), now_utc_rfc3339()],
        )?;
        Ok(generated)
    }

    /// Validates endpoint, `p256dh`, & `auth` and inserts or updates `sub`, returning total stored count.
    pub fn upsert(&self, sub: &PushSubscriptionRequest) -> Result<usize, UiError> {
        validate_push_subscription_request(sub)?;
        let now = now_utc_rfc3339();
        let guard = self.lock_conn();
        guard.execute(
            "INSERT INTO push_subscriptions (endpoint, p256dh, auth, created_at_utc, updated_at_utc)
             VALUES (?1, ?2, ?3, ?4, ?4)
             ON CONFLICT(endpoint) DO UPDATE SET
                 p256dh = excluded.p256dh,
                 auth = excluded.auth,
                 updated_at_utc = excluded.updated_at_utc",
            params![sub.endpoint.trim(), sub.p256dh.trim(), sub.auth.trim(), now],
        )?;
        let count: i64 =
            guard.query_row("SELECT COUNT(*) FROM push_subscriptions", [], |r| r.get(0))?;
        Ok(count as usize)
    }

    /// Removes a subscription endpoint (e.g., when a push server returns `404` or `410 Gone`).
    pub fn remove(&self, endpoint: &str) -> Result<bool, UiError> {
        let guard = self.lock_conn();
        let affected = guard.execute(
            "DELETE FROM push_subscriptions WHERE endpoint = ?1",
            params![endpoint],
        )?;
        Ok(affected > 0)
    }

    /// Lists all active subscriptions ordered by creation timestamp.
    pub fn list(&self) -> Result<Vec<PushSubscriptionRequest>, UiError> {
        let guard = self.lock_conn();
        let mut stmt = guard.prepare(
            "SELECT endpoint, p256dh, auth FROM push_subscriptions ORDER BY created_at_utc ASC, endpoint ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(PushSubscriptionRequest {
                endpoint: row.get(0)?,
                p256dh: row.get(1)?,
                auth: row.get(2)?,
            })
        })?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item?);
        }
        Ok(out)
    }

    /// Returns the number of persisted push subscriptions.
    pub fn len(&self) -> Result<usize, UiError> {
        let guard = self.lock_conn();
        let count: i64 =
            guard.query_row("SELECT COUNT(*) FROM push_subscriptions", [], |r| r.get(0))?;
        Ok(count as usize)
    }

    /// Returns `true` when zero push subscriptions are stored.
    pub fn is_empty(&self) -> Result<bool, UiError> {
        Ok(self.len()? == 0)
    }
}

/// Outcome of delivering a single Web Push notification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PushDeliveryStatus {
    /// Push service accepted the notification (`2xx`, typically `201 Created`).
    Delivered { status: u16 },
    /// Subscription has expired (`404 Not Found` or `410 Gone`) and should be pruned.
    Expired { status: u16 },
}

/// Summary of broadcasting a Web Push notification across a [`PushSubscriptionStore`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PushBroadcastReport {
    pub delivered_count: usize,
    pub pruned_endpoints: Vec<String>,
    pub failed_endpoints: Vec<(String, String)>,
}

/// Asynchronous RFC 8291 + RFC 8292 Web Push delivery client backed by `reqwest` + `rustls`.
#[derive(Clone)]
pub struct WebPushClient {
    vapid: VapidKeyPair,
    subject: String,
    ttl_secs: u32,
    root_cert_pems: Vec<Vec<u8>>,
    http: reqwest::Client,
}

impl std::fmt::Debug for WebPushClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebPushClient")
            .field("subject", &self.subject)
            .field("ttl_secs", &self.ttl_secs)
            .finish_non_exhaustive()
    }
}

impl WebPushClient {
    /// Constructs a [`WebPushClient`] using `rustls` TLS.
    pub fn new(vapid: VapidKeyPair, subject: impl Into<String>) -> Result<Self, UiError> {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let http = Self::build_reqwest_client(&[])?;
        Ok(Self {
            vapid,
            subject: subject.into(),
            ttl_secs: DEFAULT_PUSH_TTL_SECS,
            root_cert_pems: Vec::new(),
            http,
        })
    }

    /// Adds a custom PEM-encoded root CA certificate (e.g. private enterprise CA or test TLS 1.3 CA).
    pub fn with_root_certificate_pem(mut self, cert_pem: &[u8]) -> Result<Self, UiError> {
        self.root_cert_pems.push(cert_pem.to_vec());
        self.http = Self::build_reqwest_client(&self.root_cert_pems)?;
        Ok(self)
    }

    /// Overrides the `TTL` header value in seconds (defaults to `86400`).
    pub fn with_ttl(mut self, ttl_secs: u32) -> Self {
        self.ttl_secs = ttl_secs;
        self
    }

    /// Returns a reference to the client's [`VapidKeyPair`].
    pub fn vapid(&self) -> &VapidKeyPair {
        &self.vapid
    }

    fn build_reqwest_client(root_pems: &[Vec<u8>]) -> Result<reqwest::Client, UiError> {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let mut builder = reqwest::Client::builder()
            .use_rustls_tls()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(15));
        for pem in root_pems {
            let cert = reqwest::Certificate::from_pem(pem).map_err(|e| {
                UiError::WebPush(format!(
                    "invalid root certificate PEM for WebPushClient: {e}"
                ))
            })?;
            builder = builder.add_root_certificate(cert);
        }
        builder
            .build()
            .map_err(|e| UiError::WebPush(format!("failed to build reqwest WebPushClient: {e}")))
    }

    /// Encrypts `payload` with RFC 8291 `aes128gcm`, signs an RFC 8292 `ES256` VAPID JWT,
    /// and delivers the push message to `sub.endpoint`.
    pub async fn send_to_subscription(
        &self,
        sub: &PushSubscriptionRequest,
        payload: &[u8],
    ) -> Result<PushDeliveryStatus, UiError> {
        let body = encrypt_web_push_rfc8291(&sub.p256dh, &sub.auth, payload)?;
        let auth_hdr = self
            .vapid
            .authorization_header(&sub.endpoint, &self.subject)?;

        let resp = self
            .http
            .post(&sub.endpoint)
            .header("Content-Encoding", "aes128gcm")
            .header("Content-Type", "application/octet-stream")
            .header("TTL", self.ttl_secs.to_string())
            .header("Authorization", auth_hdr)
            .body(body)
            .send()
            .await
            .map_err(|e| {
                UiError::Http(format!(
                    "web push request to `{}` failed: {e}",
                    sub.endpoint
                ))
            })?;

        let status = resp.status();
        if status.is_success() {
            Ok(PushDeliveryStatus::Delivered {
                status: status.as_u16(),
            })
        } else if status == StatusCode::NOT_FOUND || status == StatusCode::GONE {
            Ok(PushDeliveryStatus::Expired {
                status: status.as_u16(),
            })
        } else {
            let err_body = resp.text().await.unwrap_or_default();
            Err(UiError::Http(format!(
                "web push endpoint `{}` returned HTTP {}: {}",
                sub.endpoint,
                status.as_u16(),
                err_body
            )))
        }
    }

    /// Broadcasts `payload` to every subscribed endpoint in `store`, automatically pruning
    /// expired `404 Not Found` and `410 Gone` endpoints from SQLite.
    pub async fn broadcast(
        &self,
        store: &PushSubscriptionStore,
        payload: &[u8],
    ) -> Result<PushBroadcastReport, UiError> {
        let subscriptions = store.list()?;
        let mut report = PushBroadcastReport::default();

        for sub in subscriptions {
            if is_local_push_marker(&sub.endpoint) {
                continue;
            }
            match self.send_to_subscription(&sub, payload).await {
                Ok(PushDeliveryStatus::Delivered { .. }) => {
                    report.delivered_count += 1;
                }
                Ok(PushDeliveryStatus::Expired { .. }) => {
                    let _ = store.remove(&sub.endpoint)?;
                    report.pruned_endpoints.push(sub.endpoint);
                }
                Err(err) => {
                    report
                        .failed_endpoints
                        .push((sub.endpoint, err.to_string()));
                }
            }
        }

        Ok(report)
    }

    /// Formats `alarm` as a structured JSON Web Push notification and broadcasts it to `store`.
    pub async fn broadcast_alarm(
        &self,
        store: &PushSubscriptionStore,
        alarm: &ActiveAlarm,
    ) -> Result<PushBroadcastReport, UiError> {
        let payload = serde_json::to_vec(&json!({
            "title": format!("[ALARM {:?}] {}", alarm.severity, alarm.service),
            "body": alarm.title,
            "tag": alarm.alarm_id,
            "alarm_id": alarm.alarm_id,
            "service": alarm.service,
            "severity": alarm.severity,
            "error_rate": alarm.error_rate,
            "p99_ms": alarm.p99_ms,
            "url": "/",
        }))?;
        self.broadcast(store, &payload).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc8291_official_appendix_a_test_vector_matches_bit_for_bit() {
        // Official IETF RFC 8291 Appendix A test vector:
        let ua_priv = URL_SAFE_NO_PAD
            .decode("q1dXpw3UpT5VOmu_cf_v6ih07Aems3njxI-JWgLcM94")
            .unwrap();
        let ua_pub_expected = URL_SAFE_NO_PAD
            .decode("BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4")
            .unwrap();
        let auth_b64 = "BTBZMqHH6r4Tts7J_aSIgg";
        let as_priv = URL_SAFE_NO_PAD
            .decode("yfWPiYE-n46HLnH0KqZOF1fJJU3MYrct3AELtAQ-oRw")
            .unwrap();
        let salt_vec = URL_SAFE_NO_PAD.decode("DGv6ra1nlYgDCS1FRnbzlw").unwrap();
        let expected_body = URL_SAFE_NO_PAD
            .decode("DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A_yl95bQpu6cVPTpK4Mqgkf1CXztLVBSt2Ks3oZwbuwXPXLWyouBWLVWGNWQexSgSxsj_Qulcy4a-fN")
            .unwrap();
        let plaintext = b"When I grow up, I want to be a watermelon";

        let ua_secret = SecretKey::from_slice(&ua_priv).unwrap();
        let as_secret = SecretKey::from_slice(&as_priv).unwrap();
        let (ua_public, ua_pub_bytes, auth_secret) =
            validate_subscriber_keys(&URL_SAFE_NO_PAD.encode(&ua_pub_expected), auth_b64).unwrap();
        let mut salt = [0u8; 16];
        salt.copy_from_slice(&salt_vec);

        let encrypted = encrypt_web_push_rfc8291_deterministic(
            &ua_public,
            &ua_pub_bytes,
            &auth_secret,
            &as_secret,
            &salt,
            plaintext,
        )
        .unwrap();
        assert_eq!(encrypted, expected_body);

        let decrypted = decrypt_web_push_rfc8291(&encrypted, &ua_secret, auth_b64).unwrap();
        assert_eq!(decrypted, plaintext);
    }
}
