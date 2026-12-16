use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use hmac::{Hmac, Mac};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::time::{SystemTime, UNIX_EPOCH};
use subtle::ConstantTimeEq;
use thiserror::Error;
use url::Url;

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TokenKind {
    Play,
    Sub,
    DashAsset,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenClaims {
    pub kind: TokenKind,
    pub target_id: String,
    pub exp: u64,
    pub nonce: u64,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum TokenError {
    #[error("malformed token")]
    Malformed,
    #[error("invalid token signature")]
    InvalidSignature,
    #[error("token expired")]
    Expired,
    #[error("token kind mismatch")]
    WrongKind,
}

#[derive(Clone)]
pub struct TokenSigner {
    key: [u8; 32],
}

impl TokenSigner {
    /// Derive a 32-byte signing key using either an explicit stream secret or domain-separated SHA-256 of SECRET_KEY.
    pub fn new(secret_key: &str, explicit_stream_secret: Option<&str>) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(b"moviebox-stremio-addon:hmac-sha256:v1:");
        if let Some(s) = explicit_stream_secret.filter(|s| !s.is_empty()) {
            hasher.update(b"explicit:");
            hasher.update(s.as_bytes());
        } else {
            hasher.update(b"derived:");
            hasher.update(secret_key.as_bytes());
        }
        let digest = hasher.finalize();
        let mut key = [0u8; 32];
        key.copy_from_slice(&digest);
        Self { key }
    }

    pub fn sign(&self, kind: TokenKind, target_id: &str, ttl_secs: u64) -> String {
        let exp = now_unix_secs().saturating_add(ttl_secs);
        self.sign_at(kind, target_id, exp)
    }

    pub fn sign_at(&self, kind: TokenKind, target_id: &str, exp_unix_secs: u64) -> String {
        let mut nonce_bytes = [0u8; 8];
        rand::thread_rng().fill_bytes(&mut nonce_bytes);
        let nonce = u64::from_le_bytes(nonce_bytes);
        let claims = TokenClaims {
            kind,
            target_id: target_id.to_string(),
            exp: exp_unix_secs,
            nonce,
        };
        let payload_json = serde_json::to_vec(&claims).unwrap_or_default();
        let payload_b64 = URL_SAFE_NO_PAD.encode(payload_json);

        let mut mac = HmacSha256::new_from_slice(&self.key).expect("HMAC key length is fixed 32B");
        mac.update(payload_b64.as_bytes());
        let sig_b64 = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
        format!("{payload_b64}.{sig_b64}")
    }

    pub fn verify(&self, token: &str, expected_kind: TokenKind) -> Result<TokenClaims, TokenError> {
        let (payload_b64, sig_b64) = token.split_once('.').ok_or(TokenError::Malformed)?;
        if payload_b64.is_empty() || sig_b64.is_empty() || sig_b64.contains('.') {
            return Err(TokenError::Malformed);
        }

        let provided_sig = URL_SAFE_NO_PAD
            .decode(sig_b64)
            .map_err(|_| TokenError::Malformed)?;

        let mut mac = HmacSha256::new_from_slice(&self.key).expect("HMAC key length is fixed 32B");
        mac.update(payload_b64.as_bytes());
        let expected_sig = mac.finalize().into_bytes();

        if provided_sig.len() != expected_sig.len()
            || provided_sig.ct_eq(expected_sig.as_slice()).unwrap_u8() != 1
        {
            return Err(TokenError::InvalidSignature);
        }

        let payload_bytes = URL_SAFE_NO_PAD
            .decode(payload_b64)
            .map_err(|_| TokenError::Malformed)?;
        let claims: TokenClaims =
            serde_json::from_slice(&payload_bytes).map_err(|_| TokenError::Malformed)?;

        if claims.kind != expected_kind {
            return Err(TokenError::WrongKind);
        }
        if now_unix_secs() > claims.exp {
            return Err(TokenError::Expired);
        }

        Ok(claims)
    }
}

/// Constant-time comparison for secret route authentication.
pub fn constant_time_secret_eq(provided: &str, expected: &str) -> bool {
    if provided.len() != expected.len() {
        return false;
    }
    provided.as_bytes().ct_eq(expected.as_bytes()).unwrap_u8() == 1
}

/// Redact secrets, paths, queries, and credentials from URLs before emitting logs.
pub fn sanitize_url_for_log(raw: &str) -> String {
    match Url::parse(raw) {
        Ok(u) => {
            let scheme = u.scheme();
            let host = u.host_str().unwrap_or("<no-host>");
            match u.port() {
                Some(p) => format!("{scheme}://{host}:{p}/<redacted>"),
                None => format!("{scheme}://{host}/<redacted>"),
            }
        }
        Err(_) => "<redacted-url>".to_string(),
    }
}

/// Redact secret token segments from request paths before logging.
pub fn sanitize_path_for_log(path: &str, secret_key: &str) -> String {
    let masked = if !secret_key.is_empty() && path.contains(secret_key) {
        path.replace(secret_key, "[SECRET]")
    } else {
        path.to_string()
    };
    if let Some(idx) = masked.find("/play/") {
        return format!("{}/play/[TOKEN]", &masked[..idx]);
    }
    if let Some(idx) = masked.find("/sub/") {
        return format!("{}/sub/[TOKEN]", &masked[..idx]);
    }
    if let Some(idx) = masked.find("/dash/") {
        return format!("{}/dash/[TOKEN]", &masked[..idx]);
    }
    masked
}

pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
