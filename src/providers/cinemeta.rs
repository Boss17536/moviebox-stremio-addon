use crate::cache::{CacheStore, CachedImdbMeta};
use crate::security::now_unix_secs;
use anyhow::{anyhow, Result};
use serde::Deserialize;
use std::collections::HashMap;

const CINEMETA_CACHE_TTL_SECS: u64 = 30 * 24 * 3600;

#[derive(Debug, Clone)]
pub struct StremioContentId {
    pub media_type: String,
    pub imdb_id: String,
    pub season: Option<u32>,
    pub episode: Option<u32>,
}

impl StremioContentId {
    pub fn parse(media_type: &str, raw_id: &str) -> Result<Self> {
        let cleaned = raw_id.trim().trim_end_matches(".json");
        let parts: Vec<&str> = cleaned.split(':').collect();
        let imdb_id = parts.first().copied().unwrap_or_default().trim().to_string();
        if !imdb_id.starts_with("tt") || imdb_id.len() < 4 {
            return Err(anyhow!("unsupported non-IMDb id"));
        }
        let season = parts.get(1).and_then(|s| s.parse::<u32>().ok());
        let episode = parts.get(2).and_then(|s| s.parse::<u32>().ok());
        let norm_type = if media_type.eq_ignore_ascii_case("series") || season.is_some() {
            "series".to_string()
        } else {
            "movie".to_string()
        };
        Ok(Self {
            media_type: norm_type,
            imdb_id,
            season,
            episode,
        })
    }

    pub fn cache_key(&self) -> String {
        match (self.season, self.episode) {
            (Some(s), Some(e)) => format!("{}:{}:{}", self.imdb_id, s, e),
            _ => self.imdb_id.clone(),
        }
    }

    pub fn next_episode(&self) -> Option<Self> {
        match (self.season, self.episode) {
            (Some(s), Some(e)) => Some(Self {
                media_type: self.media_type.clone(),
                imdb_id: self.imdb_id.clone(),
                season: Some(s),
                episode: Some(e + 1),
            }),
            _ => None,
        }
    }
}

#[derive(Debug, Deserialize)]
struct CinemetaResponse {
    meta: Option<CinemetaMetaPayload>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CinemetaMetaPayload {
    name: Option<String>,
    release_info: Option<String>,
    year: Option<serde_json::Value>,
    videos: Option<Vec<CinemetaVideo>>,
}

#[derive(Debug, Deserialize)]
struct CinemetaVideo {
    season: Option<u32>,
    episode: Option<u32>,
    number: Option<u32>,
    title: Option<String>,
    name: Option<String>,
}

pub async fn resolve_imdb_meta(
    client: &reqwest::Client,
    cache: &CacheStore,
    cinemeta_base_url: &str,
    content: &StremioContentId,
) -> Result<CachedImdbMeta> {
    if let Some(hit) = cache.get_imdb_meta(&content.imdb_id, CINEMETA_CACHE_TTL_SECS) {
        return Ok(hit);
    }

    let url = format!(
        "{}/meta/{}/{}.json",
        cinemeta_base_url.trim_end_matches('/'),
        content.media_type,
        content.imdb_id
    );
    let resp = client.get(&url).send().await?.error_for_status()?;
    let body: CinemetaResponse = resp.json().await?;
    let meta = body
        .meta
        .ok_or_else(|| anyhow!("missing meta in Cinemeta response"))?;

    let title = meta
        .name
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("missing title in Cinemeta metadata"))?;

    let year = extract_year(meta.year.as_ref(), meta.release_info.as_deref());
    let mut episode_titles = HashMap::new();
    if let Some(videos) = meta.videos {
        for v in videos {
            if let (Some(s), Some(e)) = (v.season, v.episode.or(v.number)) {
                let ep_title = v
                    .title
                    .or(v.name)
                    .unwrap_or_else(|| format!("Episode {e}"));
                episode_titles.insert(format!("{s}:{e}"), ep_title);
            }
        }
    }

    let cached = CachedImdbMeta {
        imdb_id: content.imdb_id.clone(),
        media_type: content.media_type.clone(),
        title,
        year,
        episode_titles,
        updated_at: now_unix_secs(),
    };
    cache.put_imdb_meta(&cached);
    Ok(cached)
}

fn extract_year(year_val: Option<&serde_json::Value>, release_info: Option<&str>) -> Option<u16> {
    if let Some(v) = year_val {
        if let Some(n) = v.as_u64() {
            if (1900..=2100).contains(&n) {
                return Some(n as u16);
            }
        }
        if let Some(s) = v.as_str() {
            if let Some(y) = first_4_digit_year(s) {
                return Some(y);
            }
        }
    }
    release_info.and_then(first_4_digit_year)
}

pub fn first_4_digit_year(s: &str) -> Option<u16> {
    let bytes = s.as_bytes();
    if bytes.len() < 4 {
        return None;
    }
    for win in bytes.windows(4) {
        if win.iter().all(|b| b.is_ascii_digit()) {
            if let Ok(text) = std::str::from_utf8(win) {
                if let Ok(y) = text.parse::<u16>() {
                    if (1900..=2100).contains(&y) {
                        return Some(y);
                    }
                }
            }
        }
    }
    None
}
