use crate::cache::{CachedImdbMeta, ResolvedStream};
use crate::providers::fourkhdhub::{
    parse_human_size, parse_release_metadata, validate_playback_url, DESKTOP_CHROME_UA,
};
use anyhow::{anyhow, Result};
use base64::engine::general_purpose::STANDARD as B64_STD;
use base64::Engine;
use serde::Deserialize;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use url::Url;

pub const DEFAULT_DAHMERMOVIES_BASE: &str = "https://st.111477.xyz";
pub const DEFAULT_DAHMERMOVIES_TARGET: &str = "https://a.111477.xyz/";
const MIN_REQUEST_SPACING: Duration = Duration::from_secs(2);

#[derive(Debug, Deserialize)]
struct DahmerResponse {
    #[serde(default)]
    streams: Vec<DahmerStreamEntry>,
}

#[derive(Debug, Deserialize)]
struct DahmerStreamEntry {
    #[serde(default)]
    name: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    url: String,
}

/// DahmerMovies (`st.111477.xyz`) 4K DV / HDR10 / Remux MKV direct-link provider.
/// Enforces a minimum 2s spacing between outbound calls to avoid HTTP 429 bursts.
/// Requires `tmdb_api_key` (live check confirmed `st.111477.xyz` returns 400 Invalid token without it).
pub struct DahmerMoviesClient {
    client: reqwest::Client,
    base_url: String,
    target_base: String,
    tmdb_api_key: Option<String>,
    rate_gate: Arc<Mutex<Option<Instant>>>,
    allow_insecure_test_upstream: bool,
}

impl DahmerMoviesClient {
    pub fn new(
        client: reqwest::Client,
        base_url: String,
        target_base: String,
        tmdb_api_key: Option<String>,
        allow_insecure_test_upstream: bool,
    ) -> Self {
        Self {
            client,
            base_url: base_url.trim().trim_end_matches('/').to_string(),
            target_base: if target_base.trim().ends_with('/') {
                target_base.trim().to_string()
            } else {
                format!("{}/", target_base.trim())
            },
            tmdb_api_key: tmdb_api_key
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            rate_gate: Arc::new(Mutex::new(None)),
            allow_insecure_test_upstream,
        }
    }

    pub async fn fetch_streams(
        &self,
        meta: &CachedImdbMeta,
        season: Option<u32>,
        episode: Option<u32>,
    ) -> Result<Vec<ResolvedStream>> {
        if !meta.imdb_id.starts_with("tt") {
            return Ok(Vec::new());
        }
        let Some(ref api_key) = self.tmdb_api_key else {
            return Ok(Vec::new());
        };

        let tag_raw = format!("{}:A11::tmdb={api_key}::limit=3", self.target_base);
        let tag_b64 = B64_STD.encode(tag_raw.as_bytes());
        let tag_enc: String = url::form_urlencoded::byte_serialize(tag_b64.as_bytes()).collect();

        let is_tv = meta.media_type == "series" || season.is_some() || episode.is_some();
        let url = if is_tv {
            format!(
                "{}/config/{tag_enc}/stream/series/{}:{}:{}.json",
                self.base_url,
                meta.imdb_id,
                season.unwrap_or(1),
                episode.unwrap_or(1)
            )
        } else {
            format!(
                "{}/config/{tag_enc}/stream/movie/{}.json",
                self.base_url, meta.imdb_id
            )
        };

        self.wait_rate_slot().await;

        let resp = self
            .client
            .get(&url)
            .header("User-Agent", DESKTOP_CHROME_UA)
            .header("Accept", "application/json")
            .timeout(Duration::from_secs(5))
            .send()
            .await?;
        let status = resp.status().as_u16();
        if status == 404 {
            return Ok(Vec::new());
        }
        if status != 200 {
            return Err(anyhow!("DahmerMovies HTTP {status}"));
        }
        let body = resp.text().await?;
        parse_dahmer_streams(&body, self.allow_insecure_test_upstream)
    }

    async fn wait_rate_slot(&self) {
        let mut last = self.rate_gate.lock().await;
        if let Some(prev) = *last {
            let elapsed = prev.elapsed();
            if elapsed < MIN_REQUEST_SPACING {
                tokio::time::sleep(MIN_REQUEST_SPACING - elapsed).await;
            }
        }
        *last = Some(Instant::now());
    }
}

/// Parse DahmerMovies Stremio JSON into header-free `ResolvedStream` entries,
/// detecting 2160p/DV/HDR10/TrueHD/HEVC/MKV and sorting English ahead of Hindi.
pub fn parse_dahmer_streams(
    body: &str,
    allow_insecure_test_upstream: bool,
) -> Result<Vec<ResolvedStream>> {
    let parsed: DahmerResponse =
        serde_json::from_str(body).map_err(|e| anyhow!("DahmerMovies JSON parse error: {e}"))?;
    let mut seen = HashSet::new();
    let mut out = Vec::new();

    for entry in parsed.streams {
        let raw_url = entry.url.trim();
        if raw_url.is_empty() || !seen.insert(raw_url.to_string()) {
            continue;
        }
        let url_ok = if allow_insecure_test_upstream {
            Url::parse(raw_url)
                .map(|u| matches!(u.scheme(), "http" | "https"))
                .unwrap_or(false)
        } else {
            validate_playback_url(raw_url)
        };
        if !url_ok {
            continue;
        }

        let combined = format!("{} {}", entry.name, entry.title);
        let lower = combined.to_ascii_lowercase();
        let size_bytes = parse_human_size(&combined);
        let rel = parse_release_metadata(&combined, raw_url, size_bytes);
        let is_hls = raw_url.to_ascii_lowercase().contains(".m3u8");
        let fmt = if is_hls {
            "HLS".to_string()
        } else {
            rel.container
        };

        let mut tags = Vec::new();
        if lower.contains("dolby vision") || lower.contains(".dv.") || lower.contains(" dv ") {
            tags.push("DV");
        }
        if lower.contains("hdr10+") {
            tags.push("HDR10+");
        } else if lower.contains("hdr10") || lower.contains(" hdr ") {
            tags.push("HDR10");
        }
        if lower.contains("remux") {
            tags.push("REMUX");
        }

        let first_line = entry
            .title
            .lines()
            .find(|l| !l.trim().is_empty())
            .unwrap_or(entry.name.trim())
            .trim();
        let filename = if tags.is_empty() {
            first_line.to_string()
        } else {
            format!("{first_line} [{}]", tags.join(" "))
        };

        let pure_hindi = rel.is_hindi && !rel.is_dual_audio && !lower.contains("english") && !lower.contains("eng");
        let audio_language = if rel.is_hindi && (rel.is_dual_audio || lower.contains("english") || lower.contains("eng")) {
            "English • Dual-Audio".to_string()
        } else if pure_hindi {
            "Hindi".to_string()
        } else {
            rel.audio_language
        };

        out.push(ResolvedStream {
            provider: "DahmerMovies".to_string(),
            url: raw_url.to_string(),
            format: fmt,
            codec: rel.video_codec,
            audio_codec: rel.audio_codec,
            audio_language,
            is_hindi: pure_hindi,
            is_dual_audio: rel.is_dual_audio,
            height: rel.height,
            file_size: rel.size_bytes,
            filename: Some(filename),
            referer: None,
            origin: None,
            user_agent: None,
            cookie: None,
            resource_id: None,
            is_dash: false,
            is_hls,
            cdn_rank: if pure_hindi { 70 } else { 92 },
            known_size: rel.size_bytes,
        });
    }

    // Sort English/non-Hindi strictly ahead of Hindi-only, then highest resolution, then smaller size.
    out.sort_by(|a, b| {
        a.is_hindi
            .cmp(&b.is_hindi)
            .then_with(|| b.height.cmp(&a.height))
            .then_with(|| {
                a.file_size
                    .unwrap_or(u64::MAX)
                    .cmp(&b.file_size.unwrap_or(u64::MAX))
            })
    });
    Ok(out)
}
