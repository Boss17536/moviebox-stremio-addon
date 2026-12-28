use crate::cache::{CacheStore, CachedImdbMeta, ResolvedStream, ResolvedSubtitle};
use crate::providers::cinemeta::resolve_tmdb_id;
use crate::providers::fourkhdhub::{validate_playback_url, DESKTOP_CHROME_UA};
use anyhow::{anyhow, Result};
use serde::Deserialize;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;
use tracing::debug;
use url::Url;

const PLACEHOLDER_MAX_SEGMENTS: usize = 24;
const PLACEHOLDER_MAX_SECONDS: f64 = 180.0;
const MIN_MEDIA_PLAYLIST_BYTES: usize = 1024;

/// Native Rust port of `Dhairya3391/kari/internal/provider/vidora`.
/// Queries Prism (`stream.hls.lol/mbox`) and subtitles (`natsuki.hls.lol/subs`) concurrently,
/// plus optional Aphrodite (`cdn.hls.lol/content/...`) with honest 401/403 PoW handling and
/// stand-in placeholder duration filtering.
pub struct VidoraClient {
    client: reqwest::Client,
    site_base: String,
    stream_base: String,
    subs_base: String,
    #[allow(dead_code)]
    content_base: String,
    tmdb_api_key: Option<String>,
    cache: Arc<CacheStore>,
    allow_insecure_test_upstream: bool,
}

#[derive(Debug, Deserialize)]
struct StreamResponse {
    server: Option<String>,
    #[serde(default)]
    tracks: Vec<StreamTrack>,
}

#[derive(Debug, Deserialize)]
struct StreamTrack {
    url: Option<String>,
    kind: Option<String>,
    quality: Option<String>,
    lang: Option<String>,
    mode: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SubsResponse {
    #[serde(default)]
    subtitles: Vec<SubEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SubEntry {
    url: Option<String>,
    language: Option<String>,
    lang_code: Option<String>,
}

impl VidoraClient {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        client: reqwest::Client,
        site_base: String,
        stream_base: String,
        subs_base: String,
        content_base: String,
        tmdb_api_key: Option<String>,
        cache: Arc<CacheStore>,
        allow_insecure_test_upstream: bool,
    ) -> Self {
        Self {
            client,
            site_base: site_base.trim_end_matches('/').to_string(),
            stream_base: stream_base.trim_end_matches('/').to_string(),
            subs_base: subs_base.trim_end_matches('/').to_string(),
            content_base: content_base.trim_end_matches('/').to_string(),
            tmdb_api_key,
            cache,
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
            return Ok((Vec::new(), Vec::new()));
        };

        let is_tv = meta.media_type == "series" || season.is_some() || episode.is_some();
        let s = season.unwrap_or(1);
        let e = episode.unwrap_or(1);
        let filename = if is_tv {
            format!("{} S{:02}E{:02}", meta.title, s, e)
        } else {
            meta.title.clone()
        };

        // Synced with plugin/providers/moviebox-fast.js v1.4.0: query Prism JSON directly
        // (skips PoW-gated Aphrodite endpoint), while keeping concurrent Natsuki subtitles.
        let (prism_res, subs_res) = tokio::join!(
            self.fetch_prism(tmdb_id, is_tv, s, e, &filename),
            self.fetch_subtitles(tmdb_id, is_tv, s, e),
        );

        let subs = subs_res.unwrap_or_default();
        let streams = prism_res?;
        Ok((streams, subs))
    }

    async fn fetch_prism(
        &self,
        tmdb_id: u64,
        is_tv: bool,
        season: u32,
        episode: u32,
        filename: &str,
    ) -> Result<Vec<ResolvedStream>> {
        let target = if is_tv {
            format!(
                "{}/mbox?tmdbId={tmdb_id}&type=tv&seasonId={season}&episodeId={episode}",
                self.stream_base
            )
        } else {
            format!("{}/mbox?tmdbId={tmdb_id}&type=movie", self.stream_base)
        };
        let payload: StreamResponse = self.get_json(&target).await?;
        let _backend = payload
            .server
            .unwrap_or_else(|| "Prism".to_string());

        let mut mp4s: Vec<ResolvedStream> = Vec::new();
        let mut hls: Vec<ResolvedStream> = Vec::new();
        let mut seen = HashSet::new();

        for track in payload.tracks {
            let Some(playlist) = track.url.map(|u| u.trim().to_string()).filter(|u| !u.is_empty()) else {
                continue;
            };
            if !self.is_allowed_url(&playlist) || !seen.insert(playlist.clone()) {
                continue;
            }
            if contains_placeholder_marker(&playlist)
                || contains_placeholder_marker(track.quality.as_deref().unwrap_or(""))
                || contains_placeholder_marker(track.lang.as_deref().unwrap_or(""))
            {
                debug!("Vidora Prism discarded placeholder-marked track: {playlist}");
                continue;
            }
            let kind = track.kind.unwrap_or_default().to_ascii_lowercase();
            let lower = playlist.to_ascii_lowercase();
            // Skip DASH/MPD tracks (mirrors plugin/providers/moviebox-fast.js).
            if kind == "dash" || kind == "mpd" || lower.contains(".mpd") {
                continue;
            }
            let is_mp4 = kind == "mp4" || (kind != "hls" && kind != "m3u8" && lower.contains(".mp4"));
            let is_hls = !is_mp4;
            let fmt = if is_mp4 { "MP4".to_string() } else { "HLS".to_string() };
            // Only hls.lol lane hosts require the Vidora site Referer; direct CDN MP4s reject foreign Referer with 429.
            let referer = if is_hls_lol_host(&playlist) {
                Some(format!("{}/", self.site_base))
            } else {
                None
            };
            let height = parse_vidora_height(track.quality.as_deref().unwrap_or(""), &playlist);
            let lang_label = normalize_audio_label(track.lang.as_deref(), track.mode.as_deref());
            let is_hindi = lang_label.eq_ignore_ascii_case("Hindi");
            let item = ResolvedStream {
                provider: "Vidora".to_string(),
                url: playlist,
                format: fmt,
                codec: "H.264".to_string(),
                audio_codec: "AAC".to_string(),
                audio_language: lang_label,
                is_hindi,
                is_dual_audio: false,
                height,
                file_size: None,
                filename: Some(filename.to_string()),
                referer,
                // SuppressOrigin=true matching Kari vidora_resolve.go.
                origin: Some(String::new()),
                user_agent: Some(DESKTOP_CHROME_UA.to_string()),
                cookie: None,
                resource_id: None,
                is_dash: false,
                is_hls,
                cdn_rank: 94,
                known_size: None,
            };
            if is_mp4 {
                mp4s.push(item);
            } else {
                hls.push(item);
            }
        }

        // Prefer direct MP4 immediately with 0 extra verification HTTP calls (mirrors plugin v1.4.0).
        if !mp4s.is_empty() {
            return Ok(mp4s);
        }

        if hls.is_empty() {
            return Ok(Vec::new());
        }

        // Rank HLS candidates English/Original-first and highest resolution first, then verify
        // at most the top 1 HLS playlist (fail-closed on 429/errors; avoids per-track fan-out).
        hls.sort_by(|a, b| {
            let rank_lang = |s: &ResolvedStream| -> i32 {
                match s.audio_language.to_ascii_lowercase().as_str() {
                    "english" => 3,
                    "original" | "japanese" | "spanish" | "french" | "korean" => 2,
                    "hindi" | "tamil" | "telugu" => 0,
                    _ => 1,
                }
            };
            rank_lang(b).cmp(&rank_lang(a)).then_with(|| b.height.cmp(&a.height))
        });

        let top = hls.remove(0);
        match self.verify_hls_playable(&top.url).await {
            Ok(true) => Ok(vec![top]),
            Ok(false) => {
                debug!("Vidora Prism discarded stand-in/non-M3U8/<1KB HLS track: {}", top.url);
                Ok(Vec::new())
            }
            Err(e) => {
                debug!("Vidora Prism preflight rejected dead HLS track: {e}");
                Err(e)
            }
        }
    }

    /// Fail-closed HLS preflight check: rejects non-200 HTTP responses (e.g. Cloudflare 429 / 1027),
    /// timeouts, transport errors, non-M3U8 bodies, stand-in/placeholder markers, and <1KB media playlists.
    async fn verify_hls_playable(&self, master_url: &str) -> Result<bool> {
        let master = self.fetch_playlist_text(master_url).await?;
        if !master.trim_start().starts_with("#EXTM3U") || contains_placeholder_marker(&master) {
            return Ok(false);
        }
        // Adaptive master playlist: ensure at least one variant URI exists (0 extra hop, matching JS plugin).
        if master.contains("#EXT-X-STREAM-INF") {
            return Ok(first_hls_variant(&master).is_some());
        }
        // Direct media playlist: enforce <1KB, marker, and stand-in duration checks directly.
        Ok(!is_suspicious_m3u8(&master))
    }

    async fn fetch_playlist_text(&self, url: &str) -> Result<String> {
        let resp = self
            .client
            .get(url)
            .header("User-Agent", DESKTOP_CHROME_UA)
            .header("Referer", format!("{}/", self.site_base))
            .header("Origin", &self.site_base)
            .timeout(Duration::from_millis(2000))
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(anyhow!("Vidora playlist HTTP {}", resp.status().as_u16()));
        }
        Ok(resp.text().await?)
    }

    async fn fetch_subtitles(
        &self,
        tmdb_id: u64,
        is_tv: bool,
        season: u32,
        episode: u32,
    ) -> Result<Vec<ResolvedSubtitle>> {
        let target = if is_tv {
            format!(
                "{}/subs?tmdbId={tmdb_id}&season={season}&episode={episode}",
                self.subs_base
            )
        } else {
            format!("{}/subs?tmdbId={tmdb_id}", self.subs_base)
        };
        let payload: SubsResponse = self.get_json(&target).await?;
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for entry in payload.subtitles {
            let Some(url) = entry.url.map(|u| u.trim().to_string()).filter(|u| !u.is_empty()) else {
                continue;
            };
            if !self.is_allowed_url(&url) {
                continue;
            }
            let lang = entry
                .lang_code
                .or(entry.language.clone())
                .unwrap_or_else(|| "und".to_string())
                .trim()
                .to_ascii_lowercase();
            if !seen.insert(lang.clone()) {
                continue;
            }
            let label = entry.language.unwrap_or_else(|| lang.clone());
            out.push(ResolvedSubtitle {
                provider: "Vidora".to_string(),
                url,
                language: lang,
                label,
                referer: Some(format!("{}/", self.site_base)),
                origin: Some(String::new()),
                user_agent: Some(DESKTOP_CHROME_UA.to_string()),
                cookie: None,
            });
        }
        Ok(out)
    }

    async fn get_json<T: for<'de> Deserialize<'de>>(&self, target: &str) -> Result<T> {
        let resp = self
            .client
            .get(target)
            .header("User-Agent", DESKTOP_CHROME_UA)
            .header("Referer", format!("{}/", self.site_base))
            .header("Origin", &self.site_base)
            .header("Accept", "application/json")
            .timeout(Duration::from_millis(2800))
            .send()
            .await?;
        let code = resp.status().as_u16();
        if code == 404 {
            return Err(anyhow!("Vidora HTTP 404"));
        }
        if code != 200 {
            return Err(anyhow!("Vidora HTTP {code}"));
        }
        Ok(resp.json::<T>().await?)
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

pub fn is_hls_lol_host(raw: &str) -> bool {
    Url::parse(raw.trim())
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
        .map(|h| h == "hls.lol" || h.ends_with(".hls.lol"))
        .unwrap_or(false)
}

pub fn first_hls_variant(master: &str) -> Option<String> {
    let lines: Vec<&str> = master.lines().collect();
    for (i, line) in lines.iter().enumerate() {
        if !line.trim().starts_with("#EXT-X-STREAM-INF") {
            continue;
        }
        for next in &lines[i + 1..] {
            let cand = next.trim();
            if !cand.is_empty() && !cand.starts_with('#') {
                return Some(cand.to_string());
            }
        }
    }
    None
}

pub fn contains_placeholder_marker(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("stand-in")
        || lower.contains("stand_in")
        || lower.contains("standin")
        || lower.contains("placeholder")
}

/// Returns true when an `.m3u8` response is missing `#EXTM3U`, contains placeholder/stand-in
/// markers, or (for media playlists) is smaller than 1 KB or matches the short stand-in clip.
pub fn is_suspicious_m3u8(text: &str) -> bool {
    let trimmed = text.trim_start();
    if !trimmed.starts_with("#EXTM3U") || contains_placeholder_marker(text) {
        return true;
    }
    if text.contains("#EXT-X-STREAM-INF") {
        return first_hls_variant(text).is_none();
    }
    if text.len() < MIN_MEDIA_PLAYLIST_BYTES {
        return true;
    }
    is_placeholder_media_playlist(text)
}

pub fn is_placeholder_media_playlist(media: &str) -> bool {
    if contains_placeholder_marker(media) {
        return true;
    }
    let mut segments = 0usize;
    let mut total_secs = 0.0f64;
    for line in media.lines() {
        if let Some(rest) = line.trim().strip_prefix("#EXTINF:") {
            if let Some(dur_str) = rest.split(',').next() {
                if let Ok(d) = dur_str.trim().parse::<f64>() {
                    segments += 1;
                    total_secs += d;
                }
            }
        }
    }
    segments > 0 && segments <= PLACEHOLDER_MAX_SEGMENTS && total_secs <= PLACEHOLDER_MAX_SECONDS
}

fn parse_vidora_height(raw: &str, url: &str) -> u32 {
    let lower = format!("{raw} {url}").to_ascii_lowercase();
    if lower.contains("2160") || lower.contains("4k") || lower.contains("uhd") {
        2160
    } else if lower.contains("1440") || lower.contains("2k") {
        1440
    } else if lower.contains("1080") || lower.contains("fhd") {
        1080
    } else if lower.contains("720") {
        720
    } else if lower.contains("480") {
        480
    } else if lower.contains("360") {
        360
    } else {
        1080
    }
}

fn normalize_audio_label(lang: Option<&str>, mode: Option<&str>) -> String {
    let raw = lang.unwrap_or("").trim();
    if raw.is_empty() {
        return "Unknown".to_string();
    }
    let lower = raw.to_ascii_lowercase();
    let has = |tokens: &[&str]| {
        lower
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|t| !t.is_empty() && tokens.contains(&t))
    };
    if has(&["en", "eng", "english"]) {
        "English".to_string()
    } else if has(&["ja", "jpn", "japanese"]) {
        "Japanese".to_string()
    } else if has(&["es", "spa", "spanish"]) {
        "Spanish".to_string()
    } else if has(&["fr", "fre", "fra", "french"]) {
        "French".to_string()
    } else if has(&["ko", "kor", "korean"]) {
        "Korean".to_string()
    } else if has(&["original"]) {
        "Original".to_string()
    } else if has(&["hi", "hin", "hindi"]) {
        "Hindi".to_string()
    } else if has(&["ta", "tam", "tamil"]) {
        "Tamil".to_string()
    } else if has(&["te", "tel", "telugu"]) {
        "Telugu".to_string()
    } else if mode.map(|m| m.eq_ignore_ascii_case("dub")).unwrap_or(false) {
        raw.to_string()
    } else {
        raw.to_string()
    }
}
