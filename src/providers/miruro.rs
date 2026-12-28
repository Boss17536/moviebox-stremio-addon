use crate::cache::{CacheStore, CachedImdbMeta, ResolvedStream, ResolvedSubtitle};
use crate::providers::fourkhdhub::{validate_playback_url, DESKTOP_CHROME_UA};
use crate::providers::moviebox::title_similarity_score;
use crate::providers::origin_from_url;
use anyhow::{anyhow, Result};
use dashmap::DashMap;
use serde::Deserialize;
use serde_json::{Map, Value};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;
use tracing::debug;
use url::Url;

const DEAD_HOSTS: &[&str] = &["shiora.top"];
const PLACEHOLDER_SLUG: &str = "x";

/// Native Rust port of `Dhairya3391/kari/internal/provider/miruro` (`resolve.go`, `devalue.go`, `payload.go`).
/// Consumes Miruro's SvelteKit `__data.json` NDJSON streaming documents with devalue pointer hydration.
pub struct MiruroClient {
    client: reqwest::Client,
    probe_client: reqwest::Client,
    base: String,
    cache: Arc<CacheStore>,
    show_cache: DashMap<String, (String, String)>,
    allow_insecure_test_upstream: bool,
}

#[derive(Debug, Deserialize)]
struct SvelteDoc {
    #[serde(rename = "type", default)]
    doc_type: String,
    #[serde(default)]
    nodes: Vec<SvelteNode>,
    #[serde(default)]
    data: Vec<Value>,
    #[serde(default)]
    location: String,
}

#[derive(Debug, Deserialize)]
struct SvelteNode {
    #[serde(rename = "type", default)]
    node_type: String,
    #[serde(default)]
    data: Vec<Value>,
}

#[derive(Debug, Clone)]
pub struct MiruroSearchItem {
    pub show_id: String,
    pub anilist_id: Option<String>,
    pub title: String,
}

#[derive(Debug, Clone)]
pub struct MiruroTrack {
    pub track: String,
    pub provider_name: String,
    pub server: String,
    pub referer: Option<String>,
    pub streams: Vec<(String, String, u32)>,
    pub subtitles: Vec<(String, String, String)>,
}

impl MiruroClient {
    pub fn new(
        client: reqwest::Client,
        base: String,
        cache: Arc<CacheStore>,
        allow_insecure_test_upstream: bool,
    ) -> Self {
        // No-redirect client so HEAD /watch/{id}/x?ep=1 captures the canonical 301 Location header.
        let probe_client = reqwest::Client::builder()
            .dns_resolver(Arc::new(crate::security::AntiRebindResolver))
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(4))
            .build()
            .unwrap_or_else(|_| client.clone());
        Self {
            client,
            probe_client,
            base: base.trim_end_matches('/').to_string(),
            cache,
            show_cache: DashMap::new(),
            allow_insecure_test_upstream,
        }
    }

    pub async fn fetch_streams_and_subs(
        &self,
        meta: &CachedImdbMeta,
        _season: Option<u32>,
        episode: Option<u32>,
    ) -> Result<(Vec<ResolvedStream>, Vec<ResolvedSubtitle>)> {
        let ep_num = episode.unwrap_or(1);
        let (show_id, slug) = self.resolve_show(meta).await?;
        let watch_url = format!(
            "{}/watch/{show_id}/{slug}/__data.json?ep={ep_num}",
            self.base
        );
        let body = self.get_text(&watch_url).await?;
        let actual_body = if let Some(new_slug) = parse_redirect_slug(&body) {
            if new_slug != slug && !new_slug.is_empty() {
                self.show_cache
                    .insert(meta.imdb_id.clone(), (show_id.clone(), new_slug.clone()));
                let retry_url = format!(
                    "{}/watch/{show_id}/{new_slug}/__data.json?ep={ep_num}",
                    self.base
                );
                self.get_text(&retry_url).await?
            } else {
                body
            }
        } else {
            body
        };

        let tracks = parse_watch_tracks(&actual_body)?;
        let mut streams = Vec::new();
        let mut subs = Vec::new();
        let mut seen_urls = HashSet::new();
        let mut seen_subs = HashSet::new();

        for tr in tracks {
            let is_dub = tr.track.eq_ignore_ascii_case("dub");
            let is_sub = tr.track.eq_ignore_ascii_case("sub") || tr.track.eq_ignore_ascii_case("ssub");
            if !is_dub && !is_sub {
                continue;
            }
            let audio_lang = if is_dub { "English" } else { "Japanese" };
            let origin = tr.referer.as_deref().and_then(origin_from_url);
            let suppress_origin = tr
                .referer
                .as_deref()
                .map(|r| r.to_ascii_lowercase().contains("megaplay.buzz"))
                .unwrap_or(false);
            let filename = format!(
                "{} E{:02}{}",
                meta.title,
                ep_num,
                if is_dub { " [English Dub]" } else { " [Sub]" }
            );

            for (url, fmt, height) in tr.streams {
                if is_dead_host(&url) || !self.is_allowed_url(&url) || !seen_urls.insert(url.clone()) {
                    continue;
                }
                let is_hls = fmt == "HLS";
                streams.push(ResolvedStream {
                    provider: "Miruro".to_string(),
                    url,
                    format: fmt,
                    codec: "H.264".to_string(),
                    audio_codec: "AAC".to_string(),
                    audio_language: audio_lang.to_string(),
                    is_hindi: false,
                    is_dual_audio: false,
                    height,
                    file_size: None,
                    filename: Some(filename.clone()),
                    referer: tr.referer.clone(),
                    origin: if suppress_origin {
                        Some(String::new())
                    } else {
                        origin.clone()
                    },
                    user_agent: Some(DESKTOP_CHROME_UA.to_string()),
                    cookie: None,
                    resource_id: None,
                    is_dash: false,
                    is_hls,
                    // Heavily prioritized anime fallback when Consumet mirrors hit 451 / fail.
                    cdn_rank: if is_dub { 115 } else { 108 },
                    known_size: None,
                });
            }

            for (sub_url, lang, label) in tr.subtitles {
                if !self.is_allowed_url(&sub_url) || !seen_subs.insert(sub_url.clone()) {
                    continue;
                }
                subs.push(ResolvedSubtitle {
                    provider: "Miruro".to_string(),
                    url: sub_url,
                    language: lang,
                    label,
                    referer: tr.referer.clone(),
                    origin: if suppress_origin {
                        Some(String::new())
                    } else {
                        origin.clone()
                    },
                    user_agent: Some(DESKTOP_CHROME_UA.to_string()),
                    cookie: None,
                });
            }
        }

        Ok((streams, subs))
    }

    async fn resolve_show(&self, meta: &CachedImdbMeta) -> Result<(String, String)> {
        if let Some(hit) = self.show_cache.get(&meta.imdb_id) {
            return Ok(hit.value().clone());
        }
        let kv_key = format!("miruro_show:{}", meta.imdb_id);
        if let Some(raw) = self.cache.get_kv(&kv_key) {
            if let Some((sid, sl)) = raw.split_once('|') {
                if !sid.is_empty() && !sl.is_empty() {
                    let pair = (sid.to_string(), sl.to_string());
                    self.show_cache.insert(meta.imdb_id.clone(), pair.clone());
                    return Ok(pair);
                }
            }
        }

        let anilist_target = meta.anilist_id.map(|id| id.to_string());
        let encoded: String = url::form_urlencoded::byte_serialize(meta.title.as_bytes()).collect();
        let search_url = format!("{}/search/__data.json?q={encoded}", self.base);
        let body = self.get_text(&search_url).await?;
        let items = parse_search_items(&body)?;

        let chosen = if let Some(ref target_id) = anilist_target {
            items
                .into_iter()
                .find(|it| it.anilist_id.as_deref() == Some(target_id.as_str()))
        } else {
            let mut best: Option<(i32, MiruroSearchItem)> = None;
            for it in items {
                let score = title_similarity_score(&meta.title, &it.title);
                if score >= 82 && best.as_ref().map(|(s, _)| score > *s).unwrap_or(true) {
                    best = Some((score, it));
                }
            }
            best.map(|(_, it)| it)
        };

        let item = chosen.ok_or_else(|| anyhow!("Miruro catalog miss for {}", meta.title))?;
        let slug = self.probe_watch_slug(&item.show_id).await.unwrap_or_else(|e| {
            debug!("Miruro slug probe fallback for {}: {e}", item.show_id);
            PLACEHOLDER_SLUG.to_string()
        });
        let pair = (item.show_id, slug);
        self.show_cache.insert(meta.imdb_id.clone(), pair.clone());
        self.cache
            .put_kv(&kv_key, &format!("{}|{}", pair.0, pair.1), 7 * 24 * 3600);
        Ok(pair)
    }

    async fn probe_watch_slug(&self, show_id: &str) -> Result<String> {
        let probe_url = format!("{}/watch/{show_id}/{PLACEHOLDER_SLUG}?ep=1", self.base);
        if let Ok(resp) = self
            .probe_client
            .head(&probe_url)
            .header("User-Agent", DESKTOP_CHROME_UA)
            .send()
            .await
        {
            if matches!(resp.status().as_u16(), 301 | 302 | 307 | 308) {
                if let Some(loc) = resp.headers().get(reqwest::header::LOCATION).and_then(|v| v.to_str().ok()) {
                    if let Some(slug) = extract_slug_from_location(loc) {
                        return Ok(slug);
                    }
                }
            }
        }
        // Fallback: read initial SvelteKit redirect document
        let data_url = format!(
            "{}/watch/{show_id}/{PLACEHOLDER_SLUG}/__data.json?ep=1",
            self.base
        );
        if let Ok(body) = self.get_text(&data_url).await {
            if let Some(slug) = parse_redirect_slug(&body) {
                return Ok(slug);
            }
        }
        Ok(PLACEHOLDER_SLUG.to_string())
    }

    async fn get_text(&self, url: &str) -> Result<String> {
        let resp = self
            .client
            .get(url)
            .header("User-Agent", DESKTOP_CHROME_UA)
            .timeout(Duration::from_secs(4))
            .send()
            .await?;
        let code = resp.status().as_u16();
        if code != 200 {
            return Err(anyhow!("Miruro HTTP {code}"));
        }
        Ok(resp.text().await?)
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

fn parse_docs(body: &str) -> Result<Vec<SvelteDoc>> {
    let mut docs = Vec::new();
    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let doc: SvelteDoc = serde_json::from_str(trimmed)
            .map_err(|e| anyhow!("Miruro decode __data.json line: {e}"))?;
        docs.push(doc);
    }
    if docs.is_empty() {
        return Err(anyhow!("Miruro empty __data.json response"));
    }
    Ok(docs)
}

fn hydrate_index(arr: &[Value], idx: usize) -> Value {
    match arr.get(idx) {
        Some(v) => hydrate_value(arr, v, 0),
        None => Value::Null,
    }
}

fn hydrate_ref(arr: &[Value], v: &Value, depth: u8) -> Value {
    if let Some(n) = v.as_u64() {
        let idx = n as usize;
        if idx < arr.len() && v.as_f64() == Some(n as f64) {
            return hydrate_value(arr, &arr[idx], depth);
        }
    }
    v.clone()
}

fn hydrate_value(arr: &[Value], v: &Value, depth: u8) -> Value {
    if depth > 32 {
        return Value::Null;
    }
    match v {
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, child) in map {
                out.insert(k.clone(), hydrate_ref(arr, child, depth + 1));
            }
            Value::Object(out)
        }
        Value::Array(items) => {
            let out = items
                .iter()
                .map(|child| hydrate_ref(arr, child, depth + 1))
                .collect();
            Value::Array(out)
        }
        _ => v.clone(),
    }
}

pub fn parse_search_items(body: &str) -> Result<Vec<MiruroSearchItem>> {
    let docs = parse_docs(body)?;
    for doc in docs {
        if doc.doc_type == "redirect" {
            continue;
        }
        for node in doc.nodes {
            if node.node_type != "data" || node.data.is_empty() {
                continue;
            }
            let root = hydrate_index(&node.data, 0);
            let Some(items) = root.get("items").and_then(|v| v.as_array()) else {
                continue;
            };
            let mut out = Vec::new();
            for raw in items {
                let Some(obj) = raw.as_object() else { continue };
                if !obj.contains_key("external_ids") {
                    continue;
                }
                let show_id = obj
                    .get("id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if show_id.is_empty() {
                    continue;
                }
                let anilist_id = obj
                    .get("external_ids")
                    .and_then(|e| e.get("anilist"))
                    .and_then(|a| a.as_array())
                    .and_then(|a| a.iter().filter_map(|v| v.as_str()).find(|s| !s.trim().is_empty()))
                    .map(|s| s.trim().to_string());
                let title_obj = obj.get("title").and_then(|v| v.as_object());
                let title = ["english", "romaji", "native"]
                    .iter()
                    .filter_map(|k| title_obj.and_then(|t| t.get(*k)).and_then(|v| v.as_str()))
                    .map(|s| s.trim())
                    .find(|s| !s.is_empty())
                    .unwrap_or("")
                    .to_string();
                if !title.is_empty() {
                    out.push(MiruroSearchItem {
                        show_id,
                        anilist_id,
                        title,
                    });
                }
            }
            return Ok(out);
        }
    }
    Err(anyhow!("Miruro search payload missing catalog items"))
}

pub fn parse_redirect_slug(body: &str) -> Option<String> {
    let docs = parse_docs(body).ok()?;
    for doc in docs {
        if doc.doc_type == "redirect" && !doc.location.is_empty() {
            if let Some(slug) = extract_slug_from_location(&doc.location) {
                return Some(slug);
            }
        }
    }
    None
}

fn extract_slug_from_location(loc: &str) -> Option<String> {
    let path = Url::parse(loc)
        .map(|u| u.path().to_string())
        .unwrap_or_else(|_| loc.split('?').next().unwrap_or(loc).to_string());
    let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
    if parts.len() >= 3 && parts[0] == "watch" {
        let slug = parts[2].trim();
        if !slug.is_empty() && slug != PLACEHOLDER_SLUG {
            return Some(slug.to_string());
        }
    }
    None
}

pub fn parse_watch_tracks(body: &str) -> Result<Vec<MiruroTrack>> {
    let docs = parse_docs(body)?;
    for doc in docs {
        if doc.doc_type == "redirect" || doc.data.is_empty() {
            continue;
        }
        let has_tracks_slot = doc
            .data
            .iter()
            .any(|slot| slot.as_object().map(|m| m.contains_key("tracks")).unwrap_or(false));
        if !has_tracks_slot {
            continue;
        }
        let mut out = Vec::new();
        for idx in 0..doc.data.len() {
            let hydrated = hydrate_index(&doc.data, idx);
            let Some(raw_tracks) = hydrated.get("tracks").and_then(|v| v.as_array()) else {
                continue;
            };
            for tm in raw_tracks {
                let track_name = tm
                    .get("track")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let Some(providers) = tm.get("providers").and_then(|v| v.as_array()) else {
                    continue;
                };
                for pm in providers {
                    let pname = pm
                        .get("provider")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let subs: Vec<(String, String, String)> = pm
                        .get("subtitles")
                        .and_then(|v| v.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|s| {
                                    let file = s.get("file")?.as_str()?.trim().to_string();
                                    if file.is_empty() {
                                        return None;
                                    }
                                    let label = s
                                        .get("label")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("Unknown")
                                        .to_string();
                                    let lang = s
                                        .get("language")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or(&label)
                                        .trim()
                                        .to_ascii_lowercase();
                                    Some((file, lang, label))
                                })
                                .collect()
                        })
                        .unwrap_or_default();

                    if let Some(servers) = pm.get("servers").and_then(|v| v.as_array()) {
                        for sm in servers {
                            let server = sm
                                .get("server")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            let referer = sm
                                .pointer("/headers/Referer")
                                .and_then(|v| v.as_str())
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty());
                            let streams: Vec<(String, String, u32)> = sm
                                .get("streams")
                                .and_then(|v| v.as_array())
                                .map(|arr| {
                                    arr.iter()
                                        .filter_map(|st| {
                                            let u = st.get("url")?.as_str()?.trim().to_string();
                                            if u.is_empty() {
                                                return None;
                                            }
                                            let raw_fmt = st
                                                .get("format")
                                                .and_then(|v| v.as_str())
                                                .unwrap_or("")
                                                .to_ascii_lowercase();
                                            let fmt = if raw_fmt == "mp4" || u.to_ascii_lowercase().contains(".mp4") {
                                                "MP4".to_string()
                                            } else if raw_fmt == "hls" || u.to_ascii_lowercase().contains(".m3u8") {
                                                "HLS".to_string()
                                            } else {
                                                return None;
                                            };
                                            let res = st
                                                .get("resolution")
                                                .or_else(|| st.get("quality"))
                                                .and_then(|v| v.as_str())
                                                .unwrap_or("");
                                            Some((u, fmt, parse_miruro_height(res)))
                                        })
                                        .collect()
                                })
                                .unwrap_or_default();
                            if !streams.is_empty() {
                                out.push(MiruroTrack {
                                    track: track_name.clone(),
                                    provider_name: pname.clone(),
                                    server,
                                    referer,
                                    streams,
                                    subtitles: subs.clone(),
                                });
                            }
                        }
                    }
                }
            }
            return Ok(out);
        }
    }
    Err(anyhow!("Miruro watch payload missing tracks chunk"))
}

pub fn is_dead_host(raw_url: &str) -> bool {
    Url::parse(raw_url.trim())
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
        .map(|h| {
            DEAD_HOSTS
                .iter()
                .any(|d| h == *d || h.ends_with(&format!(".{d}")))
        })
        .unwrap_or(false)
}

fn parse_miruro_height(raw: &str) -> u32 {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("2160") || lower.contains("4k") {
        2160
    } else if lower.contains("1080") {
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
