use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use hmac::{Hmac, Mac};
use rand::RngCore;
use regex::Regex;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::redirect::{self, Policy};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::error::Error as StdError;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::sync::OnceLock;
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
    HlsAsset,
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
    if let Some(idx) = masked.find("/hls/") {
        return format!("{}/hls/[TOKEN]", &masked[..idx]);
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

// ============================================================================
// Centralized SSRF & Anti-DNS-Rebinding Security Gateway
// ============================================================================

/// Stable-Rust equivalent of unstable `IpAddr::is_global()` with IPv4-mapped IPv6
/// unwrapping and NAT64/6to4/Teredo/CGNAT/IMDS blocking.
pub fn is_globally_routable(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_globally_routable_v4(v4),
        IpAddr::V6(v6) => is_globally_routable_v6(v6),
    }
}

fn is_globally_routable_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _d] = ip.octets();
    // 0.0.0.0/8 ("this network", incl. 0.0.0.0 unspecified)
    if a == 0 {
        return false;
    }
    // 10.0.0.0/8 (RFC 1918 private)
    if a == 10 {
        return false;
    }
    // 100.64.0.0/10 (RFC 6598 CGNAT / Tailscale / internal cloud)
    if a == 100 && (64..=127).contains(&b) {
        return false;
    }
    // 127.0.0.0/8 (loopback)
    if a == 127 {
        return false;
    }
    // 169.254.0.0/16 (link-local & cloud IMDS 169.254.169.254)
    if a == 169 && b == 254 {
        return false;
    }
    // 172.16.0.0/12 (RFC 1918 private)
    if a == 172 && (16..=31).contains(&b) {
        return false;
    }
    // 192.0.0.0/24 (IETF protocol assignments) & 192.0.2.0/24 (TEST-NET-1)
    if a == 192 && b == 0 && (c == 0 || c == 2) {
        return false;
    }
    // 192.168.0.0/16 (RFC 1918 private)
    if a == 192 && b == 168 {
        return false;
    }
    // 198.18.0.0/15 (benchmarking) & 198.51.100.0/24 (TEST-NET-2)
    if a == 198 && ((b == 18 || b == 19) || (b == 51 && c == 100)) {
        return false;
    }
    // 203.0.113.0/24 (TEST-NET-3)
    if a == 203 && b == 0 && c == 113 {
        return false;
    }
    // 224.0.0.0/4 (multicast) & 240.0.0.0/4 (reserved, incl. 255.255.255.255 broadcast)
    if a >= 224 {
        return false;
    }
    true
}

fn is_globally_routable_v6(ip: Ipv6Addr) -> bool {
    // Unwrap IPv4-mapped IPv6 (::ffff:a.b.c.d) so ::ffff:127.0.0.1 cannot bypass IPv6 filters.
    if let Some(mapped_v4) = ip.to_ipv4_mapped() {
        return is_globally_routable_v4(mapped_v4);
    }
    if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
        return false;
    }
    let s = ip.segments();
    // Deprecated IPv4-compatible addresses (::a.b.c.d)
    if s[0] == 0 && s[1] == 0 && s[2] == 0 && s[3] == 0 && s[4] == 0 && s[5] == 0 {
        return false;
    }
    // Discard-only prefix (100::/64)
    if s[0] == 0x0100 && s[1] == 0 && s[2] == 0 && s[3] == 0 {
        return false;
    }
    // Unique local addresses (fc00::/7)
    if (s[0] & 0xfe00) == 0xfc00 {
        return false;
    }
    // Link-local unicast (fe80::/10) & deprecated site-local (fec0::/10)
    if (s[0] & 0xffc0) == 0xfe80 || (s[0] & 0xffc0) == 0xfec0 {
        return false;
    }
    // Documentation (2001:db8::/32) & Teredo (2001::/32)
    if s[0] == 0x2001 && (s[1] == 0x0db8 || s[1] == 0x0000) {
        return false;
    }
    // 6to4 (2002::/16 — can embed arbitrary private IPv4)
    if s[0] == 0x2002 {
        return false;
    }
    // NAT64 well-known (64:ff9b::/96) & local-use (64:ff9b:1::/48)
    if s[0] == 0x0064 && s[1] == 0xff9b {
        return false;
    }
    // Require Global Unicast space (2000::/3)
    (s[0] & 0xe000) == 0x2000
}

pub fn is_blocked_hostname(raw_host: &str) -> bool {
    let h = raw_host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    h.is_empty()
        || h == "localhost"
        || h.ends_with(".localhost")
        || h.ends_with(".local")
        || h.ends_with(".internal")
        || h == "metadata"
        || h == "metadata.google.internal"
}

/// Validate URL scheme, userinfo, hostname blocklist, and literal IPs without DNS I/O.
pub fn validate_url_syntax_global(url: &Url) -> Result<(String, u16), String> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!("disallowed URL scheme: {}", url.scheme()));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("credentials in URL are not allowed".to_string());
    }
    let raw_host = url
        .host_str()
        .ok_or_else(|| "URL missing host".to_string())?;
    let host = raw_host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_string();
    if is_blocked_hostname(&host) {
        return Err(format!("blocked internal hostname: {host}"));
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        if !is_globally_routable(ip) {
            return Err(format!("non-global IP blocked: {ip}"));
        }
    }
    let port = url.port_or_known_default().unwrap_or(443);
    Ok((host, port))
}

/// Resolve a hostname synchronously (safe inside reqwest's sync redirect policy closure).
fn resolve_host_blocking_global(host: &str, port: u16) -> Result<Vec<SocketAddr>, String> {
    if is_blocked_hostname(host) {
        return Err(format!("blocked internal hostname: {host}"));
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        if is_globally_routable(ip) {
            return Ok(vec![SocketAddr::new(ip, port)]);
        }
        return Err(format!("non-global IP blocked: {ip}"));
    }
    let do_lookup = || {
        (host, port)
            .to_socket_addrs()
            .map(|iter| iter.collect::<Vec<_>>())
            .map_err(|e| format!("DNS resolution failed for {host}: {e}"))
    };
    let addrs = match tokio::runtime::Handle::try_current() {
        Ok(h) if h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(do_lookup)?
        }
        _ => do_lookup()?,
    };
    if addrs.is_empty() {
        return Err(format!("DNS returned no addresses for {host}"));
    }
    // Fail closed if ANY returned record is private/loopback/link-local/multicast.
    for addr in &addrs {
        if !is_globally_routable(addr.ip()) {
            return Err(format!(
                "blocked non-global DNS record {} for {host}",
                addr.ip()
            ));
        }
    }
    Ok(addrs)
}

/// Async centralized URL + DNS validation used by manifest pre-flight sanitizers & asset handlers.
pub async fn validate_url_dns_global(url: &Url) -> Result<(), String> {
    let (host, port) = validate_url_syntax_global(url)?;
    if host.parse::<IpAddr>().is_ok() {
        return Ok(());
    }
    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), port))
        .await
        .map_err(|e| format!("DNS resolution failed for {host}: {e}"))?
        .collect();
    if addrs.is_empty() {
        return Err(format!("DNS returned no addresses for {host}"));
    }
    for addr in &addrs {
        if !is_globally_routable(addr.ip()) {
            return Err(format!(
                "blocked non-global DNS record {} for {host}",
                addr.ip()
            ));
        }
    }
    Ok(())
}

/// Anti-DNS-Rebinding resolver injected into `reqwest::ClientBuilder::dns_resolver(...)`.
/// Resolves right before TCP connect and strictly rejects any non-global IPv4/IPv6 record.
#[derive(Debug, Default, Clone, Copy)]
pub struct AntiRebindResolver;

impl Resolve for AntiRebindResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name
            .as_str()
            .trim_start_matches('[')
            .trim_end_matches(']')
            .trim_end_matches('.')
            .to_string();

        Box::pin(async move {
            if is_blocked_hostname(&host) {
                return Err(Box::new(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("SSRF blocked internal hostname: {host}"),
                )) as Box<dyn StdError + Send + Sync>);
            }

            if let Ok(ip) = host.parse::<IpAddr>() {
                if !is_globally_routable(ip) {
                    return Err(Box::new(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!("SSRF blocked non-global IP: {ip}"),
                    )) as Box<dyn StdError + Send + Sync>);
                }
                let addrs: Addrs = Box::new(std::iter::once(SocketAddr::new(ip, 0)));
                return Ok(addrs);
            }

            let resolved: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0u16))
                .await
                .map_err(|e| {
                    Box::new(io::Error::new(
                        io::ErrorKind::Other,
                        format!("DNS resolution failed for {host}: {e}"),
                    )) as Box<dyn StdError + Send + Sync>
                })?
                .collect();

            if resolved.is_empty() {
                return Err(Box::new(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("DNS returned no addresses for {host}"),
                )) as Box<dyn StdError + Send + Sync>);
            }

            // Fail closed if ANY IP is non-global (prevents mixed public+loopback rebinding records).
            for addr in &resolved {
                if !is_globally_routable(addr.ip()) {
                    return Err(Box::new(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!("SSRF/rebind blocked non-global IP {} for {host}", addr.ip()),
                    )) as Box<dyn StdError + Send + Sync>);
                }
            }

            let addrs: Addrs = Box::new(resolved.into_iter());
            Ok(addrs)
        })
    }
}

/// Strict redirect policy: caps hops and validates every `Location` target (scheme, userinfo,
/// literal IP, blocked hostnames, and DNS resolution) before reqwest follows it.
pub fn strict_redirect_policy(max_hops: usize) -> Policy {
    Policy::custom(move |attempt: redirect::Attempt| {
        if attempt.previous().len() >= max_hops {
            return attempt.error(io::Error::new(
                io::ErrorKind::Other,
                format!("redirect limit ({max_hops}) exceeded"),
            ));
        }
        let next = attempt.url();
        let (host, port) = match validate_url_syntax_global(next) {
            Ok(hp) => hp,
            Err(reason) => {
                return attempt.error(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("redirect blocked by security gateway: {reason}"),
                ));
            }
        };
        if let Err(reason) = resolve_host_blocking_global(&host, port) {
            return attempt.error(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("redirect blocked by security gateway: {reason}"),
            ));
        }
        attempt.follow()
    })
}

/// Extract all URIs referenced in an HLS playlist (media lines + any `URI="..."` tag attributes).
pub fn extract_hls_uris(playlist: &str) -> Vec<String> {
    static HLS_URI_ATTR_RE: OnceLock<Regex> = OnceLock::new();
    let re = HLS_URI_ATTR_RE.get_or_init(|| Regex::new(r#"(?i)URI="([^"]*)""#).unwrap());
    let mut out = Vec::new();
    for raw in playlist.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('#') {
            for caps in re.captures_iter(trimmed) {
                let inner = caps.get(1).map(|m| m.as_str()).unwrap_or("").trim();
                out.push(inner.to_string());
            }
        } else {
            out.push(trimmed.to_string());
        }
    }
    out
}

/// Extract BaseURL values and template/segment URI attributes from a DASH MPD manifest.
pub fn extract_mpd_uris(mpd: &str) -> (Vec<String>, Vec<String>) {
    static MPD_BASE_RE: OnceLock<Regex> = OnceLock::new();
    static MPD_ATTR_RE: OnceLock<Regex> = OnceLock::new();
    let base_re = MPD_BASE_RE
        .get_or_init(|| Regex::new(r#"(?is)<BaseURL(?:\s+[^>]*)?>([^<]*)</BaseURL>"#).unwrap());
    let attr_re = MPD_ATTR_RE.get_or_init(|| {
        Regex::new(r#"(?i)\b(?:initialization|media|sourceURL|index|xlink:href)="([^"]*)""#)
            .unwrap()
    });

    let mut base_urls = Vec::new();
    for caps in base_re.captures_iter(mpd) {
        let v = caps.get(1).map(|m| m.as_str()).unwrap_or("").trim();
        if !v.is_empty() {
            base_urls.push(v.to_string());
        }
    }
    let mut attr_uris = Vec::new();
    for caps in attr_re.captures_iter(mpd) {
        let v = caps.get(1).map(|m| m.as_str()).unwrap_or("").trim();
        if !v.is_empty() {
            attr_uris.push(v.to_string());
        }
    }
    (base_urls, attr_uris)
}

/// Pre-flight DNS validation across a list of already-joined absolute URLs (deduplicated by host:port).
pub async fn validate_manifest_urls_global(urls: &[Url]) -> Result<(), String> {
    let mut checked_hosts: HashSet<(String, u16)> = HashSet::new();
    for u in urls {
        let (host, port) = validate_url_syntax_global(u)?;
        if checked_hosts.insert((host.to_ascii_lowercase(), port)) {
            validate_url_dns_global(u).await?;
        }
    }
    Ok(())
}
