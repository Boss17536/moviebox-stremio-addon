use crate::cache::{CachedImdbMeta, ResolvedStream, ResolvedSubtitle};
use crate::providers::fourkhdhub::{validate_playback_url, DESKTOP_CHROME_UA};
use crate::providers::moviebox::title_similarity_score;
use anyhow::{anyhow, Result};
use regex::Regex;
use serde::Deserialize;
use std::collections::HashSet;
use std::sync::OnceLock;
use std::time::Duration;
use url::Url;

pub const DEFAULT_ANIMEYUBI_BASE: &str = "https://animeyubi.com/api/v4/hianime";
const ANIMEYUBI_TIMEOUT: Duration = Duration::from_millis(2500);

#[derive(Debug, Clone, Deserialize)]
struct AnimeYubiSearchResponse {
    #[serde(default)]
    list: Vec<AnimeYubiSearchItem>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct AnimeYubiSearchItem {
    #[serde(default)]
    pub anime: String,
    #[serde(default)]
    pub slug: String,
}

#[derive(Debug, Clone, Deserialize)]
struct AnimeYubiEpisodeResponse {
    #[serde(default)]
    videos: Vec<AnimeYubiVideo>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AnimeYubiVideo {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub audio: String,
    #[serde(default)]
    pub url: String,
    pub is_public: Option<bool>,
    #[serde(default)]
    pub subtitles: Vec<AnimeYubiSub>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AnimeYubiSub {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub src: String,
}

/// AnimeYubi (`ZokoAnime` only — ignores `HD-1`) pure-JSON direct-link anime provider.
/// Zero crypto, zero PoW, bare 200/206 adaptive 360–1080p HLS Sub + Dub.
pub struct AnimeYubiClient {
    client: reqwest::Client,
    base_url: String,
    allow_insecure_test_upstream: bool,
}

impl AnimeYubiClient {
    pub fn new(
        client: reqwest::Client,
        base_url: String,
        allow_insecure_test_upstream: bool,
    ) -> Self {
        Self {
            client,
            base_url: base_url.trim().trim_end_matches('/').to_string(),
            allow_insecure_test_upstream,
        }
    }

    pub async fn fetch_streams_and_subs(
        &self,
        meta: &CachedImdbMeta,
        season: Option<u32>,
        episode: Option<u32>,
    ) -> Result<(Vec<ResolvedStream>, Vec<ResolvedSubtitle>)> {
        let ep = episode.unwrap_or(1);
        let q: String = url::form_urlencoded::byte_serialize(meta.title.as_bytes()).collect();
        let search_url = format!("{}/?q={q}", self.base_url);

        let sr = self
            .client
            .get(&search_url)
            .header("User-Agent", DESKTOP_CHROME_UA)
            .header("Referer", "https://animeyubi.com/")
            .header("Accept", "application/json")
            .timeout(ANIMEYUBI_TIMEOUT)
            .send()
            .await?;
        if !sr.status().is_success() {
            return Err(anyhow!("AnimeYubi search HTTP {}", sr.status().as_u16()));
        }
        let search: AnimeYubiSearchResponse = sr.json().await?;
        let Some(hit) = select_best_anime_match(&search.list, &meta.title, season) else {
            return Err(anyhow!("No AnimeYubi match for {}", meta.title));
        };

        let slug_enc: String = url::form_urlencoded::byte_serialize(hit.slug.as_bytes()).collect();
        let ep_url = format!("{}/episode/?anime={slug_enc}&episode={ep}", self.base_url);
        let er = self
            .client
            .get(&ep_url)
            .header("User-Agent", DESKTOP_CHROME_UA)
            .header("Referer", "https://animeyubi.com/")
            .header("Accept", "application/json")
            .timeout(ANIMEYUBI_TIMEOUT)
            .send()
            .await?;
        if !er.status().is_success() {
            return Err(anyhow!("AnimeYubi episode HTTP {}", er.status().as_u16()));
        }
        let ep_data: AnimeYubiEpisodeResponse = er.json().await?;
        Ok(parse_animeyubi_videos(
            &ep_data.videos,
            &meta.title,
            ep,
            self.allow_insecure_test_upstream,
        ))
    }
}

fn extract_season_marker(text: &str) -> Option<u32> {
    static RE_SEASON: OnceLock<Regex> = OnceLock::new();
    static RE_ORD: OnceLock<Regex> = OnceLock::new();
    let lower = text.to_ascii_lowercase();
    let re_season =
        RE_SEASON.get_or_init(|| Regex::new(r"\b(?:season|s)\s*([0-9]+)\b").unwrap());
    if let Some(c) = re_season.captures(&lower) {
        return c.get(1)?.as_str().parse::<u32>().ok();
    }
    let re_ord =
        RE_ORD.get_or_init(|| Regex::new(r"\b([2-9])(?:nd|rd|th)\s+season\b").unwrap());
    if let Some(c) = re_ord.captures(&lower) {
        return c.get(1)?.as_str().parse::<u32>().ok();
    }
    None
}

fn has_spin_off_or_sequel_marker(text: &str) -> bool {
    static RE_PART: OnceLock<Regex> = OnceLock::new();
    let lower = text.to_ascii_lowercase();
    let re_part = RE_PART.get_or_init(|| Regex::new(r"\bpart\s*([2-9])\b").unwrap());
    re_part.is_match(&lower)
        || lower.contains("movie")
        || lower.contains("ova")
        || lower.contains("special")
        || lower.contains("recap")
}

fn strip_season_marker(text: &str) -> String {
    static RE_STRIP: OnceLock<Regex> = OnceLock::new();
    let re = RE_STRIP.get_or_init(|| {
        Regex::new(r"(?i)\s*(?:\b[2-9](?:nd|rd|th)\s+season\b|\bseason\s*[0-9]+\b|\bs[0-9]+\b)\s*").unwrap()
    });
    re.replace_all(text, " ").trim().to_string()
}

/// Strictly match an AnimeYubi search result to `target_title` and `season`
/// so Season 1 requests never accidentally select Season 2/3 (e.g. JJK Culling Game Part 1).
pub fn select_best_anime_match<'a>(
    list: &'a [AnimeYubiSearchItem],
    target_title: &str,
    season: Option<u32>,
) -> Option<&'a AnimeYubiSearchItem> {
    let want_season = season.unwrap_or(1);
    let target_lower = target_title.trim().to_ascii_lowercase();
    let target_has_spin = has_spin_off_or_sequel_marker(&target_lower);
    let target_season = extract_season_marker(&target_lower);

    let mut best: Option<(i32, &'a AnimeYubiSearchItem)> = None;
    for item in list {
        if item.slug.trim().is_empty() || item.anime.trim().is_empty() {
            continue;
        }
        let cand_lower = item.anime.trim().to_ascii_lowercase();
        if cand_lower.contains("(dub)") {
            continue;
        }

        let cand_season = extract_season_marker(&cand_lower);
        let compare_title = if want_season <= 1 && target_season.is_none() {
            if let Some(cs) = cand_season {
                if cs >= 2 {
                    continue;
                }
            }
            if !target_has_spin && has_spin_off_or_sequel_marker(&cand_lower) {
                continue;
            }
            item.anime.trim().to_string()
        } else if let Some(cs) = cand_season {
            if cs != want_season {
                continue;
            }
            if target_season.is_none() {
                strip_season_marker(item.anime.trim())
            } else {
                item.anime.trim().to_string()
            }
        } else if want_season >= 2 {
            // Looking for Season 2+ but candidate has no season marker.
            continue;
        } else {
            item.anime.trim().to_string()
        };

        let cmp_lower = compare_title.to_ascii_lowercase();
        let exact_match = cmp_lower == target_lower;
        let sim = title_similarity_score(target_title, &compare_title);
        let score = if exact_match {
            1000
        } else if sim >= 85 {
            sim
        } else {
            continue;
        };
        if best.map(|(s, _)| score > s).unwrap_or(true) {
            best = Some((score, item));
        }
    }
    best.map(|(_, item)| item)
}

/// Strip wrapper prefix `url=` before `&headers=` from AnimeYubi `ZokoAnime` links.
pub fn unwrap_zoko_stream_url(raw_url: &str) -> Option<String> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return None;
    }
    let extracted = if let Some(pos) = trimmed.find("url=") {
        let after = &trimmed[pos + 4..];
        let cut = after.split("&headers=").next().unwrap_or(after);
        cut.trim()
    } else {
        trimmed
    };
    if extracted.starts_with("https://") || extracted.starts_with("http://") {
        Some(extracted.to_string())
    } else {
        None
    }
}

pub fn parse_animeyubi_videos(
    videos: &[AnimeYubiVideo],
    title: &str,
    ep: u32,
    allow_insecure_test_upstream: bool,
) -> (Vec<ResolvedStream>, Vec<ResolvedSubtitle>) {
    let mut streams = Vec::new();
    let mut subs = Vec::new();
    let mut seen_urls = HashSet::new();
    let mut seen_subs = HashSet::new();

    for v in videos {
        if v.is_public == Some(false) {
            continue;
        }
        // Only emit ZokoAnime (verified bare 200/206 1080p HLS). Ignore HD-1 and others.
        if !v.title.to_ascii_lowercase().contains("zoko") {
            continue;
        }
        let Some(stream_url) = unwrap_zoko_stream_url(&v.url) else {
            continue;
        };
        let allowed = if allow_insecure_test_upstream {
            Url::parse(&stream_url)
                .map(|u| matches!(u.scheme(), "http" | "https"))
                .unwrap_or(false)
        } else {
            validate_playback_url(&stream_url)
        };
        if !allowed || !seen_urls.insert(stream_url.clone()) {
            continue;
        }

        let audio_upper = v.audio.trim().to_ascii_uppercase();
        let (audio_lang, is_hindi, cdn_rank, tag) = match audio_upper.as_str() {
            "DUB" => ("English", false, 112, "[English Dub]"),
            "SUB" => ("Japanese", false, 104, "[Sub]"),
            "DUB-HI" => ("Hindi", true, 60, "[Hindi Dub]"),
            _ => continue,
        };

        streams.push(ResolvedStream {
            provider: "AnimeYubi".to_string(),
            url: stream_url,
            format: "HLS".to_string(),
            codec: "H.264".to_string(),
            audio_codec: "AAC".to_string(),
            audio_language: audio_lang.to_string(),
            is_hindi,
            is_dual_audio: false,
            height: 1080,
            file_size: None,
            filename: Some(format!("{title} E{ep:02} {tag}")),
            referer: None,
            origin: None,
            user_agent: None,
            cookie: None,
            resource_id: None,
            is_dash: false,
            is_hls: true,
            cdn_rank,
            known_size: None,
        });

        for s in &v.subtitles {
            let sub_url = s.src.trim();
            if sub_url.is_empty() || !seen_subs.insert(sub_url.to_string()) {
                continue;
            }
            let sub_ok = if allow_insecure_test_upstream {
                Url::parse(sub_url)
                    .map(|u| matches!(u.scheme(), "http" | "https"))
                    .unwrap_or(false)
            } else {
                validate_playback_url(sub_url)
            };
            if !sub_ok {
                continue;
            }
            let label = if s.name.trim().is_empty() {
                "English".to_string()
            } else {
                s.name.trim().to_string()
            };
            let lang = if label.to_ascii_lowercase().contains("english") {
                "eng".to_string()
            } else {
                label.to_ascii_lowercase()
            };
            subs.push(ResolvedSubtitle {
                provider: "AnimeYubi".to_string(),
                url: sub_url.to_string(),
                language: lang,
                label,
                referer: None,
                origin: None,
                user_agent: None,
                cookie: None,
            });
        }
    }

    (streams, subs)
}
