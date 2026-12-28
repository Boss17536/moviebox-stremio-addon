use crate::cache::{CacheStore, CachedImdbMeta, ResolvedStream};
use crate::providers::catflix::parse_hls_variants;
use crate::providers::cinemeta::resolve_tmdb_id;
use crate::providers::fourkhdhub::{validate_playback_url, DESKTOP_CHROME_UA};
use crate::providers::vidora::contains_placeholder_marker;
use anyhow::{anyhow, Result};
use base64::engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine;
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;
use tracing::debug;
use url::Url;

pub const DEFAULT_VIDROCK_BASE: &str = "https://vidrock.net";
const VIDROCK_STREAM_KEY_HEX: &str =
    "7f3e9c2a8b5d1f4e6a9c3b7d2e5f8a1c4b6d9e2f5a8c1b4d7e9f2a5c8b1d4e7f";
const GCM_IV_LEN: usize = 12;
const GCM_TAG_LEN: usize = 16;

// FIPS-197 AES S-box & round constants (pure Rust, zero extra crates).
const SBOX: [u8; 256] = [
    0x63, 0x7c, 0x77, 0x7b, 0xf2, 0x6b, 0x6f, 0xc5, 0x30, 0x01, 0x67, 0x2b, 0xfe, 0xd7, 0xab, 0x76,
    0xca, 0x82, 0xc9, 0x7d, 0xfa, 0x59, 0x47, 0xf0, 0xad, 0xd4, 0xa2, 0xaf, 0x9c, 0xa4, 0x72, 0xc0,
    0xb7, 0xfd, 0x93, 0x26, 0x36, 0x3f, 0xf7, 0xcc, 0x34, 0xa5, 0xe5, 0xf1, 0x71, 0xd8, 0x31, 0x15,
    0x04, 0xc7, 0x23, 0xc3, 0x18, 0x96, 0x05, 0x9a, 0x07, 0x12, 0x80, 0xe2, 0xeb, 0x27, 0xb2, 0x75,
    0x09, 0x83, 0x2c, 0x1a, 0x1b, 0x6e, 0x5a, 0xa0, 0x52, 0x3b, 0xd6, 0xb3, 0x29, 0xe3, 0x2f, 0x84,
    0x53, 0xd1, 0x00, 0xed, 0x20, 0xfc, 0xb1, 0x5b, 0x6a, 0xcb, 0xbe, 0x39, 0x4a, 0x4c, 0x58, 0xcf,
    0xd0, 0xef, 0xaa, 0xfb, 0x43, 0x4d, 0x33, 0x85, 0x45, 0xf9, 0x02, 0x7f, 0x50, 0x3c, 0x9f, 0xa8,
    0x51, 0xa3, 0x40, 0x8f, 0x92, 0x9d, 0x38, 0xf5, 0xbc, 0xb6, 0xda, 0x21, 0x10, 0xff, 0xf3, 0xd2,
    0xcd, 0x0c, 0x13, 0xec, 0x5f, 0x97, 0x44, 0x17, 0xc4, 0xa7, 0x7e, 0x3d, 0x64, 0x5d, 0x19, 0x73,
    0x60, 0x81, 0x4f, 0xdc, 0x22, 0x2a, 0x90, 0x88, 0x46, 0xee, 0xb8, 0x14, 0xde, 0x5e, 0x0b, 0xdb,
    0xe0, 0x32, 0x3a, 0x0a, 0x49, 0x06, 0x24, 0x5c, 0xc2, 0xd3, 0xac, 0x62, 0x91, 0x95, 0xe4, 0x79,
    0xe7, 0xc8, 0x37, 0x6d, 0x8d, 0xd5, 0x4e, 0xa9, 0x6c, 0x56, 0xf4, 0xea, 0x65, 0x7a, 0xae, 0x08,
    0xba, 0x78, 0x25, 0x2e, 0x1c, 0xa6, 0xb4, 0xc6, 0xe8, 0xdd, 0x74, 0x1f, 0x4b, 0xbd, 0x8b, 0x8a,
    0x70, 0x3e, 0xb5, 0x66, 0x48, 0x03, 0xf6, 0x0e, 0x61, 0x35, 0x57, 0xb9, 0x86, 0xc1, 0x1d, 0x9e,
    0xe1, 0xf8, 0x98, 0x11, 0x69, 0xd9, 0x8e, 0x94, 0x9b, 0x1e, 0x87, 0xe9, 0xce, 0x55, 0x28, 0xdf,
    0x8c, 0xa1, 0x89, 0x0d, 0xbf, 0xe6, 0x42, 0x68, 0x41, 0x99, 0x2d, 0x0f, 0xb0, 0x54, 0xbb, 0x16,
];

const RCON: [u8; 7] = [0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40];

#[derive(Debug, Clone, Deserialize)]
struct VidRockEntry {
    #[serde(default)]
    url: String,
    #[serde(default)]
    language: String,
    #[serde(default, rename = "type")]
    stream_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VidRockLane {
    pub lane: String,
    pub encrypted_url: String,
    pub language: String,
    pub stream_type: String,
}

/// Fast direct-link VidRock client.
/// Emits only `Astra` and `Lyra` (header-free real MPEG-TS HLS). Explicitly skips `Nova`
/// (PNG/WebP wrapper + 403 without Referer) and all unverified lanes.
pub struct VidRockClient {
    client: reqwest::Client,
    base_url: String,
    tmdb_api_key: Option<String>,
    cache: Arc<CacheStore>,
    allow_insecure_test_upstream: bool,
}

impl VidRockClient {
    pub fn new(
        client: reqwest::Client,
        base_url: String,
        tmdb_api_key: Option<String>,
        cache: Arc<CacheStore>,
        allow_insecure_test_upstream: bool,
    ) -> Self {
        Self {
            client,
            base_url: base_url.trim().trim_end_matches('/').to_string(),
            tmdb_api_key,
            cache,
            allow_insecure_test_upstream,
        }
    }

    pub async fn fetch_streams(
        &self,
        meta: &CachedImdbMeta,
        season: Option<u32>,
        episode: Option<u32>,
    ) -> Result<Vec<ResolvedStream>> {
        let Some(tmdb_id) = resolve_tmdb_id(
            &self.client,
            &self.cache,
            meta,
            self.tmdb_api_key.as_deref(),
        )
        .await
        else {
            return Ok(Vec::new());
        };

        let is_tv = meta.media_type == "series" || season.is_some() || episode.is_some();
        let s = season.unwrap_or(1);
        let e = episode.unwrap_or(1);
        let api_url = if is_tv {
            format!("{}/api/tv/{tmdb_id}/{s}/{e}", self.base_url)
        } else {
            format!("{}/api/movie/{tmdb_id}", self.base_url)
        };
        let filename = if is_tv {
            format!("{} S{:02}E{:02}", meta.title, s, e)
        } else {
            meta.title.clone()
        };

        let resp = self
            .client
            .get(&api_url)
            .header("User-Agent", DESKTOP_CHROME_UA)
            .header("Referer", format!("{}/", self.base_url))
            .header("Origin", &self.base_url)
            .header("Accept", "application/json")
            .timeout(Duration::from_millis(2500))
            .send()
            .await?;

        let status = resp.status().as_u16();
        if status == 404 {
            return Ok(Vec::new());
        }
        if status != 200 {
            return Err(anyhow!("VidRock HTTP {status}"));
        }

        let payload: Value = resp.json().await?;
        let lanes = extract_allowed_lanes(&payload);
        if lanes.is_empty() {
            return Ok(Vec::new());
        }

        // Resolve Astra & Lyra URLs (accepting plaintext http(s) or AES-256-CTR base64url; Nova skipped).
        let mut astra: Option<(String, String)> = None;
        let mut lyra: Option<(String, String)> = None;
        for lane in lanes {
            let trimmed = lane.encrypted_url.trim();
            let resolved_url = if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
                trimmed.to_string()
            } else {
                match decrypt_vidrock_url(trimmed) {
                    Ok(u) => u,
                    Err(_) => {
                        debug!("VidRock {} decrypt failed", lane.lane);
                        continue;
                    }
                }
            };
            if !self.is_allowed_url(&resolved_url) {
                continue;
            }
            let lang = if lane.language.trim().is_empty() {
                "English".to_string()
            } else {
                lane.language.trim().to_string()
            };
            if lane.lane.eq_ignore_ascii_case("Astra") && astra.is_none() {
                astra = Some((resolved_url, lang));
            } else if lane.lane.eq_ignore_ascii_case("Lyra") && lyra.is_none() {
                lyra = Some((resolved_url, lang));
            }
        }

        let make_stream = |url: String, height: u32, lang: String, lane_name: &str, cdn_rank: i32| {
            let is_hindi = lang.to_ascii_lowercase().contains("hindi");
            ResolvedStream {
                provider: "VidRock".to_string(),
                url,
                format: "HLS".to_string(),
                codec: "H.264".to_string(),
                audio_codec: "AAC".to_string(),
                audio_language: lang,
                is_hindi,
                is_dual_audio: false,
                height,
                file_size: None,
                filename: Some(format!("{filename} [{lane_name}]")),
                // Verified bare 200/206 on Astra & Lyra — safe for DIRECT_LINK_MODE.
                referer: None,
                origin: None,
                user_agent: None,
                cookie: None,
                resource_id: None,
                is_dash: false,
                is_hls: true,
                cdn_rank,
                known_size: None,
            }
        };

        // Strict 2-call limit (mirrors plugin/providers/moviebox-fast.js v1.4.0):
        // Call 1 = API JSON, Call 2 = Astra's <1KB master.m3u8 -> emit all distinct quality tiers +
        // Lyra as unprobed backup CDN (0 extra HTTP calls). Only probe Lyra if Astra is absent or fails.
        if let Some((astra_url, astra_lang)) = astra {
            if let Some(body) = self.fetch_playlist_bare(&astra_url).await {
                let mut streams = Vec::new();
                let mut seen_urls = HashSet::new();
                let mut seen_heights = HashSet::new();
                let mut variants = parse_hls_variants(&body, &astra_url);
                variants.sort_by(|a, b| b.height.cmp(&a.height).then_with(|| b.bandwidth.cmp(&a.bandwidth)));
                for v in variants {
                    let h = if v.height > 0 { v.height } else { infer_height_from_url(&v.url) };
                    if self.is_allowed_url(&v.url) && seen_heights.insert(h) && seen_urls.insert(v.url.clone()) {
                        streams.push(make_stream(v.url, h, astra_lang.clone(), "Astra", 102));
                    }
                }
                if streams.is_empty() && seen_urls.insert(astra_url.clone()) {
                    let h = infer_height_from_url(&astra_url);
                    streams.push(make_stream(astra_url, h, astra_lang, "Astra", 102));
                }
                // Emit Lyra as unprobed backup CDN (0 extra HTTP calls; avoids 232KB playlist fetch).
                if let Some((lyra_url, lyra_lang)) = lyra {
                    if seen_urls.insert(lyra_url.clone()) {
                        let h = infer_height_from_url(&lyra_url);
                        streams.push(make_stream(lyra_url, h, lyra_lang, "Lyra", 98));
                    }
                }
                return Ok(streams);
            }
            debug!("VidRock Astra playlist rejected or failed; falling back to Lyra");
        }

        // Astra absent or failed: probe Lyra as the 2nd HTTP call.
        if let Some((lyra_url, lyra_lang)) = lyra {
            if self.fetch_playlist_bare(&lyra_url).await.is_some() {
                let h = infer_height_from_url(&lyra_url);
                return Ok(vec![make_stream(lyra_url, h, lyra_lang, "Lyra", 98)]);
            }
        }
        Ok(Vec::new())
    }

    async fn fetch_playlist_bare(&self, url: &str) -> Option<String> {
        let resp = self
            .client
            .get(url)
            .header("User-Agent", DESKTOP_CHROME_UA)
            .timeout(Duration::from_millis(2000))
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let body = resp.text().await.ok()?;
        if !body.trim_start().starts_with("#EXTM3U") || contains_placeholder_marker(&body) {
            return None;
        }
        Some(body)
    }

    fn is_allowed_url(&self, raw: &str) -> bool {
        if self.allow_insecure_test_upstream {
            return Url::parse(raw)
                .map(|u| matches!(u.scheme(), "http" | "https"))
                .unwrap_or(false);
        }
        validate_playback_url(raw)
    }
}

pub fn should_include_lane(name: &str) -> bool {
    matches!(name.trim().to_ascii_lowercase().as_str(), "astra" | "lyra")
}

/// Extract only `Astra` (first) and `Lyra` (second) from VidRock's JSON response.
/// Strictly ignores `Nova` (PNG/WebP wrapper + 403 w/o Referer) and other lanes.
pub fn extract_allowed_lanes(payload: &Value) -> Vec<VidRockLane> {
    let Some(obj) = payload.as_object() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for preferred in ["Astra", "Lyra"] {
        if let Some((k, v)) = obj
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(preferred))
        {
            if let Ok(entry) = serde_json::from_value::<VidRockEntry>(v.clone()) {
                let enc = entry.url.trim();
                if !enc.is_empty() && should_include_lane(k) {
                    out.push(VidRockLane {
                        lane: if k.eq_ignore_ascii_case("Astra") {
                            "Astra".to_string()
                        } else {
                            "Lyra".to_string()
                        },
                        encrypted_url: enc.to_string(),
                        language: entry.language,
                        stream_type: entry.stream_type,
                    });
                }
            }
        }
    }
    out
}

fn infer_height_from_url(url: &str) -> u32 {
    if url.contains("/2160/") {
        2160
    } else if url.contains("/1080/") {
        1080
    } else if url.contains("/720/") {
        720
    } else if url.contains("/480/") {
        480
    } else {
        1080
    }
}

/// Decrypt a VidRock base64url AES-256-CTR payload (`iv[12] || ct || tag[16]`, counter = `iv || BE32(2)`).
pub fn decrypt_vidrock_url(b64url: &str) -> Result<String> {
    let trimmed = b64url.trim();
    let raw = URL_SAFE_NO_PAD
        .decode(trimmed)
        .or_else(|_| URL_SAFE.decode(trimmed))
        .map_err(|e| anyhow!("VidRock base64url decode failed: {e}"))?;
    if raw.len() <= GCM_IV_LEN + GCM_TAG_LEN {
        return Err(anyhow!("VidRock ciphertext too short: {}", raw.len()));
    }
    let key_vec = hex::decode(VIDROCK_STREAM_KEY_HEX)
        .map_err(|e| anyhow!("VidRock key hex decode failed: {e}"))?;
    let key: [u8; 32] = key_vec
        .try_into()
        .map_err(|_| anyhow!("VidRock key must be 32 bytes"))?;
    let mut counter = [0u8; 16];
    counter[..GCM_IV_LEN].copy_from_slice(&raw[..GCM_IV_LEN]);
    counter[12..16].copy_from_slice(&2u32.to_be_bytes());
    let ct = &raw[GCM_IV_LEN..raw.len() - GCM_TAG_LEN];
    let pt = aes256_ctr_xor(&key, &counter, ct);
    let url = String::from_utf8(pt).map_err(|e| anyhow!("VidRock decrypted text not UTF-8: {e}"))?;
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err(anyhow!("VidRock decrypted payload is not a URL"));
    }
    Ok(url)
}

#[inline]
fn xtime(x: u8) -> u8 {
    (x << 1) ^ if (x & 0x80) != 0 { 0x1b } else { 0x00 }
}

#[inline]
fn gmul(mut a: u8, mut b: u8) -> u8 {
    let mut p = 0u8;
    for _ in 0..8 {
        if (b & 1) != 0 {
            p ^= a;
        }
        a = xtime(a);
        b >>= 1;
    }
    p
}

fn expand_aes256_key(key: &[u8; 32]) -> [u8; 240] {
    let mut rk = [0u8; 240];
    rk[..32].copy_from_slice(key);
    let mut i = 8usize; // 32-bit words
    while i < 60 {
        let mut t = [
            rk[(i - 1) * 4],
            rk[(i - 1) * 4 + 1],
            rk[(i - 1) * 4 + 2],
            rk[(i - 1) * 4 + 3],
        ];
        if i % 8 == 0 {
            let tmp = t[0];
            t[0] = SBOX[t[1] as usize] ^ RCON[i / 8 - 1];
            t[1] = SBOX[t[2] as usize];
            t[2] = SBOX[t[3] as usize];
            t[3] = SBOX[tmp as usize];
        } else if i % 8 == 4 {
            for b in &mut t {
                *b = SBOX[*b as usize];
            }
        }
        for j in 0..4 {
            rk[i * 4 + j] = rk[(i - 8) * 4 + j] ^ t[j];
        }
        i += 1;
    }
    rk
}

fn aes256_encrypt_block(block: &mut [u8; 16], rk: &[u8; 240]) {
    for (b, k) in block.iter_mut().zip(&rk[..16]) {
        *b ^= *k;
    }
    for round in 1..=14 {
        for b in block.iter_mut() {
            *b = SBOX[*b as usize];
        }
        // ShiftRows (column-major state)
        let t1 = block[1];
        block[1] = block[5];
        block[5] = block[9];
        block[9] = block[13];
        block[13] = t1;

        let t2 = block[2];
        block[2] = block[10];
        block[10] = t2;
        let t6 = block[6];
        block[6] = block[14];
        block[14] = t6;

        let t15 = block[15];
        block[15] = block[11];
        block[11] = block[7];
        block[7] = block[3];
        block[3] = t15;

        if round != 14 {
            for col in 0..4 {
                let c = col * 4;
                let a0 = block[c];
                let a1 = block[c + 1];
                let a2 = block[c + 2];
                let a3 = block[c + 3];
                block[c] = gmul(a0, 2) ^ gmul(a1, 3) ^ a2 ^ a3;
                block[c + 1] = a0 ^ gmul(a1, 2) ^ gmul(a2, 3) ^ a3;
                block[c + 2] = a0 ^ a1 ^ gmul(a2, 2) ^ gmul(a3, 3);
                block[c + 3] = gmul(a0, 3) ^ a1 ^ a2 ^ gmul(a3, 2);
            }
        }
        let off = round * 16;
        for (b, k) in block.iter_mut().zip(&rk[off..off + 16]) {
            *b ^= *k;
        }
    }
}

/// Pure-Rust AES-256-CTR (increments big-endian 32-bit counter in bytes `12..16`).
pub fn aes256_ctr_xor(key: &[u8; 32], initial_counter: &[u8; 16], data: &[u8]) -> Vec<u8> {
    let rk = expand_aes256_key(key);
    let mut out = vec![0u8; data.len()];
    let mut ctr_block = *initial_counter;
    let mut ctr_val = u32::from_be_bytes([
        ctr_block[12],
        ctr_block[13],
        ctr_block[14],
        ctr_block[15],
    ]);

    for (chunk_idx, chunk) in data.chunks(16).enumerate() {
        ctr_block[12..16].copy_from_slice(&ctr_val.to_be_bytes());
        let mut ks = ctr_block;
        aes256_encrypt_block(&mut ks, &rk);
        let base = chunk_idx * 16;
        for (j, b) in chunk.iter().enumerate() {
            out[base + j] = b ^ ks[j];
        }
        ctr_val = ctr_val.wrapping_add(1);
    }
    out
}
