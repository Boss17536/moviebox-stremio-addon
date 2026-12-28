use crate::cache::{CacheStore, CachedImdbMeta, ResolvedStream, ResolvedSubtitle};
use crate::providers::cinemeta::resolve_tmdb_id;
use crate::providers::fourkhdhub::{validate_playback_url, DESKTOP_CHROME_UA};
use crate::providers::parse_hls_audio_tracks;
use crate::security::now_unix_secs;
use anyhow::{anyhow, Result};
use base64::{engine::general_purpose::STANDARD as B64_STD, engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use dashmap::DashMap;
use serde_json::Value;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;
use url::Url;

const MOVY_REFERER: &str = "https://www.movy.sx/";
const MOVY_ORIGIN: &str = "https://www.movy.sx";
const ACCEPT_LANGUAGE: &str = "en-US,en;q=0.9";

// Synced with plugin/providers/moviebox-fast.js v1.4.0: try miami first, seattle only if miami is empty.
const MOVY_SHARDS: &[&str] = &["miami", "seattle"];

// Exact Kari movysx mvm1 stream cipher constants (ported from Dhairya3391/kari direct.go)
const CIPHER_SLOTS: usize = 61;
const CIPHER_MS: u32 = 2_654_435_769;
const CIPHER_ACC_XOR: u32 = 2_779_096_485;
const CIPHER_MAGIC: &[u8; 4] = b"mvm1";

pub struct KariUpstreamClient {
    client: reqwest::Client,
    movysx_base: String,
    #[allow(dead_code)]
    vidgold_api_base: String,
    #[allow(dead_code)]
    vidgold_player_base: String,
    tmdb_api_key: Option<String>,
    cache: Arc<CacheStore>,
    seed_cache: DashMap<u64, (String, u64)>,
    allow_insecure_test_upstream: bool,
}

impl KariUpstreamClient {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        client: reqwest::Client,
        movysx_base: String,
        vidgold_api_base: String,
        vidgold_player_base: String,
        tmdb_api_key: Option<String>,
        cache: Arc<CacheStore>,
        allow_insecure_test_upstream: bool,
    ) -> Self {
        Self {
            client,
            movysx_base: movysx_base.trim_end_matches('/').to_string(),
            vidgold_api_base: vidgold_api_base.trim_end_matches('/').to_string(),
            vidgold_player_base: vidgold_player_base.trim_end_matches('/').to_string(),
            tmdb_api_key,
            cache,
            seed_cache: DashMap::new(),
            allow_insecure_test_upstream,
        }
    }

    pub async fn fetch_streams_and_subs(
        &self,
        meta: &CachedImdbMeta,
        season: Option<u32>,
        episode: Option<u32>,
    ) -> Result<(Vec<ResolvedStream>, Vec<ResolvedSubtitle>)> {
        let Some(tmdb_id) = resolve_tmdb_id(
            &self.client,
            &self.cache,
            meta,
            self.tmdb_api_key.as_deref(),
        )
        .await
        else {
            return Err(anyhow!("KariUpstream: no TMDB ID for {}", meta.imdb_id));
        };

        // Synced with plugin/providers/moviebox-fast.js v1.4.0: MovySX only (VidGold removed — 3-hop 403).
        self.fetch_movysx(meta, tmdb_id, season, episode).await
    }

    async fn fetch_movysx_seed(&self, tmdb_id: u64) -> Result<String> {
        let now = now_unix_secs();
        if let Some(entry) = self.seed_cache.get(&tmdb_id) {
            if entry.value().1 > now {
                return Ok(entry.value().0.clone());
            }
        }
        let url = format!("{}/seed?mediaId={tmdb_id}", self.movysx_base);
        let resp = self
            .client
            .get(&url)
            .header("User-Agent", DESKTOP_CHROME_UA)
            .header("Referer", MOVY_REFERER)
            .header("Origin", MOVY_ORIGIN)
            .header("Accept-Language", ACCEPT_LANGUAGE)
            .timeout(Duration::from_millis(2200))
            .send()
            .await?
            .error_for_status()?;
        let val: Value = resp.json().await?;
        let seed = val
            .get("seed")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow!("movysx returned empty seed"))?
            .to_string();
        let ttl_secs = val
            .get("ttlMs")
            .and_then(|v| v.as_u64())
            .map(|ms| (ms / 1000).saturating_sub(5))
            .unwrap_or(25)
            .max(5);
        self.seed_cache.insert(tmdb_id, (seed.clone(), now + ttl_secs));
        Ok(seed)
    }

    async fn fetch_movysx(
        &self,
        meta: &CachedImdbMeta,
        tmdb_id: u64,
        season: Option<u32>,
        episode: Option<u32>,
    ) -> Result<(Vec<ResolvedStream>, Vec<ResolvedSubtitle>)> {
        let seed = self.fetch_movysx_seed(tmdb_id).await?;
        let is_tv = meta.media_type == "series" || season.is_some() || episode.is_some();
        let media_type = if is_tv { "tv" } else { "movie" };
        let se = season.unwrap_or(1);
        let ep = episode.unwrap_or(1);

        let is_local = self.movysx_base.contains("127.0.0.1") || self.movysx_base.contains("localhost");
        let shards: &[&str] = if is_local { &["miami"] } else { MOVY_SHARDS };

        let qs = {
            let mut query = url::form_urlencoded::Serializer::new(String::new());
            query
                .append_pair("mediaType", media_type)
                .append_pair("tmdbId", &tmdb_id.to_string())
                .append_pair("episodeId", &ep.to_string())
                .append_pair("seasonId", &se.to_string())
                .append_pair("enc", "2")
                .append_pair("seed", &seed);
            query.finish()
        };

        // Sequential 2-shard fallback (miami -> seattle only if miami is empty), 2200ms per shard.
        for &shard in shards {
            let url = format!("{}/{shard}/sources?{qs}", self.movysx_base);
            let resp = match self
                .client
                .get(&url)
                .header("User-Agent", DESKTOP_CHROME_UA)
                .header("Referer", MOVY_REFERER)
                .header("Origin", MOVY_ORIGIN)
                .header("Accept", "application/json, text/plain, */*")
                .header("Accept-Language", ACCEPT_LANGUAGE)
                .timeout(Duration::from_millis(2200))
                .send()
                .await
            {
                Ok(r) if r.status().is_success() => r,
                _ => continue,
            };
            let Ok(body) = resp.text().await else {
                continue;
            };
            let Ok(plain) = decrypt_movysx_payload(body.trim(), &seed, tmdb_id as u32) else {
                continue;
            };
            let Ok(payload) = serde_json::from_str::<Value>(&plain) else {
                continue;
            };

            let mut streams = Vec::new();
            let mut subs = Vec::new();
            let mut seen_urls = HashSet::new();
            let mut seen_subs = HashSet::new();

            if let Some(arr) = payload.get("sources").and_then(|v| v.as_array()) {
                for src in arr {
                    let raw_url = src
                        .get("url")
                        .or_else(|| src.get("file"))
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .unwrap_or("");
                    if raw_url.is_empty() || !self.is_allowed_url(raw_url) || !seen_urls.insert(raw_url.to_string()) {
                        continue;
                    }
                    let quality = src
                        .get("quality")
                        .and_then(|v| v.as_str())
                        .unwrap_or("auto")
                        .trim();
                    let lang_hint = src
                        .get("lang")
                        .or_else(|| src.get("language"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let combined = format!("{quality} {lang_hint}");
                    let audio_label = classify_movysx_label(&combined);
                    let is_mp4 = raw_url.to_ascii_lowercase().contains(".mp4");
                    let is_hls = !is_mp4;
                    let height = parse_quality_height(quality, raw_url);
                    let is_en = audio_label == "English";

                    streams.push(ResolvedStream {
                        provider: "Kari-MovySX".to_string(),
                        url: raw_url.to_string(),
                        format: if is_mp4 { "MP4".to_string() } else { "HLS".to_string() },
                        codec: "H.264".to_string(),
                        audio_codec: "AAC".to_string(),
                        audio_language: audio_label.to_string(),
                        is_hindi: audio_label == "Hindi",
                        is_dual_audio: false,
                        height,
                        file_size: None,
                        filename: Some(format!("{} [movysx/{shard}]", meta.title)),
                        referer: Some(MOVY_REFERER.to_string()),
                        origin: Some(MOVY_ORIGIN.to_string()),
                        user_agent: Some(DESKTOP_CHROME_UA.to_string()),
                        cookie: None,
                        resource_id: Some(format!("mx-{tmdb_id}-{shard}")),
                        is_dash: false,
                        is_hls,
                        cdn_rank: if is_en { 98 } else { 90 },
                        known_size: None,
                    });
                }
            }

            if let Some(arr) = payload.get("subtitles").and_then(|v| v.as_array()) {
                for sub in arr {
                    let sub_url = sub
                        .get("url")
                        .or_else(|| sub.get("file"))
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .unwrap_or("");
                    let sub_type = sub
                        .get("type")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    if sub_url.is_empty()
                        || sub_type == "thumbnails"
                        || sub_url.to_ascii_lowercase().contains(".m3u8")
                        || !self.is_allowed_url(sub_url)
                        || !seen_subs.insert(sub_url.to_string())
                    {
                        continue;
                    }
                    let lang = sub
                        .get("lang")
                        .or_else(|| sub.get("language"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("en")
                        .to_string();
                    let label = sub
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or(&lang)
                        .to_string();
                    subs.push(ResolvedSubtitle {
                        provider: "Kari-MovySX".to_string(),
                        url: sub_url.to_string(),
                        language: lang,
                        label,
                        referer: Some(MOVY_REFERER.to_string()),
                        origin: Some(MOVY_ORIGIN.to_string()),
                        user_agent: Some(DESKTOP_CHROME_UA.to_string()),
                        cookie: None,
                    });
                }
            }

            if !streams.is_empty() {
                return Ok((streams, subs));
            }
        }

        Ok((Vec::new(), Vec::new()))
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

/// Exact URL-safe base64 no-pad lookup key used by VidGold `/vd/v1/<key>/langs`.
pub fn vidgold_dub_key(media_type: &str, tmdb_id: u64, season: u32, episode: u32) -> String {
    let raw = if media_type == "tv" {
        format!("tv:{tmdb_id}:{season}:{episode}")
    } else {
        format!("movie:{tmdb_id}::")
    };
    URL_SAFE_NO_PAD.encode(raw.as_bytes())
}

fn classify_movysx_label(text: &str) -> &'static str {
    let low = text.to_ascii_lowercase();
    let has = |tokens: &[&str]| {
        low.split(|c: char| !c.is_ascii_alphanumeric())
            .any(|t| !t.is_empty() && tokens.contains(&t))
    };
    if has(&["en", "eng", "english"]) {
        "English"
    } else if has(&["ja", "jpn", "japanese"]) {
        "Japanese"
    } else if has(&["es", "spa", "spanish"]) {
        "Spanish"
    } else if has(&["fr", "fre", "french"]) {
        "French"
    } else if has(&["ko", "kor", "korean"]) {
        "Korean"
    } else if has(&["original"]) {
        "Original"
    } else if has(&["hi", "hin", "hindi"]) {
        "Hindi"
    } else if has(&["ta", "tam", "tamil"]) {
        "Tamil"
    } else if has(&["te", "tel", "telugu"]) {
        "Telugu"
    } else {
        "Unknown"
    }
}

/// Inspect `#EXT-X-MEDIA:TYPE=AUDIO` tracks for English (`en`) first, else Original (`ja`/`es`/`fr`/`ko`).
pub fn detect_global_hls_language(master_m3u8: &str) -> Option<(&'static str, bool)> {
    let tracks = parse_hls_audio_tracks(master_m3u8);
    if tracks.is_empty() {
        return None;
    }
    let has_en = tracks.iter().any(|(l, n)| {
        let nl = n.to_ascii_lowercase();
        matches!(l.as_str(), "en" | "eng" | "english")
            || l.starts_with("en-")
            || nl.contains("english")
    });
    let is_dual = tracks.len() >= 2;
    if has_en {
        return Some(("English", is_dual));
    }
    for (l, n) in &tracks {
        let nl = n.to_ascii_lowercase();
        if matches!(l.as_str(), "ja" | "jpn" | "japanese") || l.starts_with("ja-") || nl.contains("japanese") {
            return Some(("Japanese", is_dual));
        }
        if matches!(l.as_str(), "es" | "spa" | "spanish") || l.starts_with("es-") || nl.contains("spanish") {
            return Some(("Spanish", is_dual));
        }
        if matches!(l.as_str(), "fr" | "fre" | "french") || l.starts_with("fr-") || nl.contains("french") {
            return Some(("French", is_dual));
        }
        if matches!(l.as_str(), "ko" | "kor" | "korean") || l.starts_with("ko-") || nl.contains("korean") {
            return Some(("Korean", is_dual));
        }
    }
    None
}

fn parse_quality_height(quality: &str, url: &str) -> u32 {
    let low = quality.to_ascii_lowercase();
    let url_low = url.to_ascii_lowercase();
    if low.contains("2160") || low.contains("4k") || low.contains("uhd") || url_low.contains("2160p") {
        2160
    } else if low.contains("1440") || low.contains("2k") || url_low.contains("1440p") {
        1440
    } else if low.contains("1080") || low.contains("fhd") || url_low.contains("1080p") {
        1080
    } else if low.contains("720") || low == "hd" || url_low.contains("720p") {
        720
    } else if low.contains("480") || url_low.contains("480p") {
        480
    } else {
        1080
    }
}

// ── Movy.sx mvm1 stream cipher (exact port of Kari internal/provider/movysx/direct.go) ──

fn mix_hash(mut l: u32) -> u32 {
    l ^= l >> 16;
    l = l.wrapping_mul(2_246_822_507);
    l ^= l >> 13;
    l = l.wrapping_mul(3_266_489_909);
    l ^= l >> 16;
    l
}

fn fnv_seed(s: &str) -> u32 {
    let mut o: u32 = 2_166_136_261;
    for b in s.bytes() {
        o = (o ^ (b as u32)).wrapping_mul(16_777_619);
    }
    mix_hash(o)
}

struct CipherState {
    slots: [u32; CIPHER_SLOTS],
    present: [bool; CIPHER_SLOTS],
    acc: u32,
}

impl CipherState {
    fn new(seed: &str, tmdb_id: u32) -> Self {
        let mut st = Self {
            slots: [0; CIPHER_SLOTS],
            present: [false; CIPHER_SLOTS],
            acc: 0,
        };
        let mut i = mix_hash(fnv_seed(seed) ^ mix_hash(tmdb_id ^ CIPHER_MS));
        for r in 0u32..8 {
            let n = (i as usize) % CIPHER_SLOTS;
            i = i.wrapping_add(CIPHER_MS).rotate_left(7 + (r & 7));
            st.slots[n] = i ^ mix_hash(i);
            st.present[n] = true;
            i = mix_hash(i.wrapping_add(n as u32));
        }
        st.acc = mix_hash(i ^ CIPHER_ACC_XOR);
        st
    }

    fn next(&mut self, offset: u32) -> u32 {
        let r = (self.acc as usize) % CIPHER_SLOTS;
        let neg = if self.present[r] { u32::MAX } else { 0 };
        let u = self.slots[r];
        let d = CIPHER_MS.wrapping_mul(offset.wrapping_add(1));
        let x = u ^ d;
        let mut g = (self.acc ^ x) | (self.acc & x & neg);
        g = g.wrapping_add(self.acc).rotate_left((r as u32) & 31)
            ^ self.acc.rotate_left(((r as u32).wrapping_mul(7)) & 31);
        self.acc = mix_hash(g.wrapping_add(CIPHER_MS));
        self.slots[r] = self.acc;
        self.present[r] = true;
        self.acc
    }
}

pub fn movysx_keystream(seed: &str, tmdb_id: u32, n: usize) -> Vec<u8> {
    let mut st = CipherState::new(seed, tmdb_id);
    let mut out = Vec::with_capacity(n);
    let mut offset = 0u32;
    while out.len() < n {
        let d = st.next(offset);
        offset = offset.wrapping_add(1);
        for k in 0..4 {
            if out.len() >= n {
                break;
            }
            out.push((d >> (8 * k)) as u8);
        }
    }
    out
}

pub fn decrypt_movysx_payload(enc: &str, seed: &str, tmdb_id: u32) -> Result<String> {
    if enc.is_empty() || seed.is_empty() {
        return Err(anyhow!("movysx decrypt: empty payload or seed"));
    }
    let mut b64 = enc.replace('-', "+").replace('_', "/");
    let rem = b64.len() % 4;
    if rem != 0 {
        b64.push_str(&"=".repeat(4 - rem));
    }
    let mut raw = B64_STD.decode(b64.as_bytes())?;
    if raw.len() < CIPHER_MAGIC.len() {
        return Err(anyhow!("movysx decrypt: payload too short"));
    }
    let ks = movysx_keystream(seed, tmdb_id, raw.len());
    for (b, k) in raw.iter_mut().zip(ks.iter()) {
        *b ^= *k;
    }
    if &raw[..CIPHER_MAGIC.len()] != CIPHER_MAGIC {
        return Err(anyhow!("movysx decrypt: bad seed or tampered payload"));
    }
    Ok(String::from_utf8(raw[CIPHER_MAGIC.len()..].to_vec())?)
}

pub fn encrypt_movysx_payload(plaintext: &str, seed: &str, tmdb_id: u32) -> String {
    let mut buf = Vec::with_capacity(CIPHER_MAGIC.len() + plaintext.len());
    buf.extend_from_slice(CIPHER_MAGIC);
    buf.extend_from_slice(plaintext.as_bytes());
    let ks = movysx_keystream(seed, tmdb_id, buf.len());
    for (b, k) in buf.iter_mut().zip(ks.iter()) {
        *b ^= *k;
    }
    URL_SAFE_NO_PAD.encode(&buf)
}
