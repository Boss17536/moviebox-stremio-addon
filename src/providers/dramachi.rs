use crate::cache::{
    CacheStore, CachedImdbMeta, CachedProviderMatch, ProviderDub, ResolvedStream,
};
use crate::providers::moviebox::title_similarity_score;
use crate::security::now_unix_secs;
use anyhow::{anyhow, Result};
use dashmap::DashMap;
use regex::Regex;
use serde_json::Value;
use std::collections::HashSet;
use std::sync::Arc;

pub struct DramachiClient {
    client: reqwest::Client,
    base_url: String,
    cache: Arc<CacheStore>,
    title_cache: DashMap<String, (Value, u64)>,
    eplist_cache: DashMap<String, (Vec<Value>, u64)>,
}

#[derive(Debug, Clone)]
pub struct DramachiRipVersion {
    pub rip: String,
    pub version_name: String,
    pub is_hindi: bool,
}

impl DramachiClient {
    pub fn new(client: reqwest::Client, base_url: String, cache: Arc<CacheStore>) -> Self {
        Self {
            client,
            base_url: base_url.trim_end_matches('/').to_string(),
            cache,
            title_cache: DashMap::new(),
            eplist_cache: DashMap::new(),
        }
    }

    pub async fn resolve_match(&self, meta: &CachedImdbMeta) -> Result<CachedProviderMatch> {
        if let Some(cached) = self
            .cache
            .get_provider_mapping(&meta.imdb_id, "dramachi", 7 * 24 * 3600)
        {
            return Ok(cached);
        }

        let query: String = url::form_urlencoded::byte_serialize(meta.title.as_bytes()).collect();
        let url = format!("{}/?interface=search&q={query}&filter=all&page=1", self.base_url);
        let json: Value = self
            .client
            .get(&url)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;

        let items = json
            .as_array()
            .or_else(|| json.get("data").and_then(|v| v.as_array()))
            .or_else(|| json.get("results").and_then(|v| v.as_array()))
            .ok_or_else(|| anyhow!("Dramachi returned no search array"))?;

        let mut best: Option<(i32, String, String)> = None;
        for item in items {
            let id = item
                .get("id")
                .and_then(|v| {
                    v.as_str()
                        .map(|s| s.to_string())
                        .or_else(|| v.as_i64().map(|n| n.to_string()))
                })
                .unwrap_or_default();
            let title = item
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            if id.is_empty() || title.is_empty() {
                continue;
            }
            let score = title_similarity_score(&meta.title, &title);
            if score >= 50 && best.as_ref().map(|(s, _, _)| score > *s).unwrap_or(true) {
                best = Some((score, id, title));
            }
        }

        let (_, id, title) = best.ok_or_else(|| anyhow!("No Dramachi match for {}", meta.title))?;
        let details_url = format!("{}/?interface=title_v2&id={id}", self.base_url);
        let details_text = self
            .client
            .get(&details_url)
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;

        let has_hindi = details_text.contains("Hindi Dub") || details_text.contains("HI DUB");
        let mut dubs = Vec::new();
        if has_hindi {
            dubs.push(ProviderDub {
                subject_id: id.clone(),
                language: "Hindi Dub".to_string(),
                is_hindi: true,
            });
        }

        let mapped = CachedProviderMatch {
            imdb_id: meta.imdb_id.clone(),
            provider: "dramachi".to_string(),
            subject_id: id,
            title,
            year: meta.year,
            dubs,
            updated_at: now_unix_secs(),
        };
        self.cache.put_provider_mapping(&mapped);
        Ok(mapped)
    }

    pub async fn fetch_streams(
        &self,
        matched: &CachedProviderMatch,
        season: Option<u32>,
        episode: Option<u32>,
        hindi_only: bool,
    ) -> Result<Vec<ResolvedStream>> {
        let details_json = self.get_cached_title(&matched.subject_id).await?;

        let mut rips = extract_season_rips(&details_json, season);
        if hindi_only && rips.iter().any(|v| v.is_hindi) {
            rips.retain(|v| v.is_hindi);
        }

        let ep_futs = rips.iter().map(|ver| async move {
            let arr = self.get_cached_eplist(&matched.subject_id, &ver.rip).await.ok()?;
            Some((ver.clone(), arr))
        });
        let ep_results = futures_util::future::join_all(ep_futs).await;

        let mut candidates: Vec<(String, String, Option<String>, DramachiRipVersion)> = Vec::new();
        let target_ep = episode.unwrap_or(1) as usize;
        for (ver, arr) in ep_results.into_iter().flatten() {
            for (idx, item) in arr.iter().enumerate() {
                let f_title = item
                    .get("f_title")
                    .or_else(|| item.get("title"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let parsed_ep = item
                    .get("ep")
                    .or_else(|| item.get("episode"))
                    .and_then(|v| v.as_u64().map(|n| n as usize).or_else(|| v.as_str().and_then(|s| s.parse().ok())))
                    .or_else(|| parse_episode_number(f_title))
                    .unwrap_or(idx + 1);

                if episode.is_some() && parsed_ep != target_ep {
                    continue;
                }

                let Some(fid) = item.get("fid").or_else(|| item.get("id")).and_then(|v| {
                    v.as_str()
                        .map(|s| s.to_string())
                        .or_else(|| v.as_i64().map(|n| n.to_string()))
                }) else {
                    continue;
                };
                let disk = item
                    .get("disk")
                    .and_then(|v| {
                        v.as_str()
                            .map(|s| s.to_string())
                            .or_else(|| v.as_i64().map(|n| n.to_string()))
                    })
                    .unwrap_or_else(|| "0".to_string());
                let quality = item
                    .get("quality")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());

                candidates.push((fid, disk, quality, ver.clone()));
                if episode.is_none() {
                    break;
                }
            }
        }

        let gf_futs = candidates.into_iter().map(|(fid, disk, quality, ver)| async move {
            let gf_url = format!("{}/?interface=getFile&fid={fid}&findex={disk}", self.base_url);
            let resp = self.client.get(&gf_url).send().await.ok()?;
            let gf_json = resp.json::<Value>().await.ok()?;
            Some((fid, quality, ver, gf_json))
        });
        let gf_results = futures_util::future::join_all(gf_futs).await;

        let mut streams = Vec::new();
        let mut seen = HashSet::new();
        for (fid, quality, ver, gf_json) in gf_results.into_iter().flatten() {
            let Some(stream_url) = parse_stream_url(&gf_json) else { continue };
            if !seen.insert(stream_url.clone()) {
                continue;
            }

            let file_info = gf_json.pointer("/fileInfo/0");
            let filename = file_info
                .and_then(|f| f.get("filename").or_else(|| f.get("f_title")))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let ext = file_info
                .and_then(|f| f.get("ext"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let format = if ext.eq_ignore_ascii_case("mkv") || stream_url.to_ascii_lowercase().contains(".mkv") {
                "MKV".to_string()
            } else {
                "MP4".to_string()
            };
            let height = quality
                .as_deref()
                .and_then(|q| q.trim_end_matches('p').parse::<u32>().ok())
                .unwrap_or(1080);

            let lower_ver = ver.version_name.to_ascii_lowercase();
            let audio_language = if ver.is_hindi {
                "Hindi Dub".to_string()
            } else if lower_ver.contains("dub") || ver.rip.to_ascii_lowercase().contains("dub") {
                "English Dub".to_string()
            } else {
                "Original".to_string()
            };

            streams.push(ResolvedStream {
                provider: "Dramachi".to_string(),
                url: stream_url,
                format,
                codec: "H.264".to_string(),
                audio_codec: "AAC".to_string(),
                audio_language,
                is_hindi: ver.is_hindi,
                is_dual_audio: false,
                height,
                file_size: None,
                filename,
                referer: None,
                user_agent: None,
                cookie: None,
                resource_id: Some(fid),
                is_dash: false,
                cdn_rank: 88,
                known_size: None,
            });
        }

        Ok(streams)
    }

    async fn get_cached_title(&self, subject_id: &str) -> Result<Value> {
        let now = now_unix_secs();
        if let Some(entry) = self.title_cache.get(subject_id) {
            if entry.value().1 > now {
                return Ok(entry.value().0.clone());
            }
        }
        let details_url = format!("{}/?interface=title_v2&id={subject_id}", self.base_url);
        let details_json: Value = self
            .client
            .get(&details_url)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        self.title_cache.insert(
            subject_id.to_string(),
            (details_json.clone(), now_unix_secs().saturating_add(600)),
        );
        Ok(details_json)
    }

    async fn get_cached_eplist(&self, subject_id: &str, rip: &str) -> Result<Vec<Value>> {
        let now = now_unix_secs();
        let key = format!("{subject_id}:{rip}");
        if let Some(entry) = self.eplist_cache.get(&key) {
            if entry.value().1 > now {
                return Ok(entry.value().0.clone());
            }
        }
        let rip_enc: String = url::form_urlencoded::byte_serialize(rip.as_bytes()).collect();
        let ep_url = format!(
            "{}/?interface=eplist&season={rip_enc}&id={subject_id}",
            self.base_url
        );
        let val: Value = self.client.get(&ep_url).send().await?.error_for_status()?.json().await?;
        let arr = val
            .get("episode_list")
            .or_else(|| val.get("episodes"))
            .and_then(|v| v.as_array())
            .or_else(|| val.as_array())
            .cloned()
            .ok_or_else(|| anyhow!("Dramachi eplist empty"))?;
        self.eplist_cache.insert(key, (arr.clone(), now_unix_secs().saturating_add(600)));
        Ok(arr)
    }
}

pub fn extract_season_rips(details_json: &Value, season: Option<u32>) -> Vec<DramachiRipVersion> {
    let mut out = Vec::new();
    let Some(seasons_obj) = details_json.get("seasons").and_then(|v| v.as_object()) else {
        let fallback_rip = match season {
            Some(s) => format!("Season {s:02}"),
            None => "hd Rip".to_string(),
        };
        out.push(DramachiRipVersion {
            rip: fallback_rip,
            version_name: "Original".to_string(),
            is_hindi: false,
        });
        return out;
    };

    for (key, group) in seasons_obj {
        if let Some(target_s) = season {
            if extract_leading_season_number(key) != Some(target_s) {
                continue;
            }
        }
        if let Some(versions) = group.get("versions").and_then(|v| v.as_array()) {
            for v in versions {
                let Some(rip) = v.get("rip").and_then(|r| r.as_str()) else { continue };
                let vname = v
                    .get("version_name")
                    .and_then(|r| r.as_str())
                    .unwrap_or("Original")
                    .to_string();
                let langs = v
                    .get("audio_languages")
                    .and_then(|a| a.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|x| x.as_str())
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .unwrap_or_default();
                let lower_all = format!("{vname} {rip} {langs}").to_ascii_lowercase();
                let is_hindi = lower_all.contains("hindi") || lower_all.contains("hi dub");
                out.push(DramachiRipVersion {
                    rip: rip.to_string(),
                    version_name: vname,
                    is_hindi,
                });
            }
        }
        if season.is_none() && !out.is_empty() {
            break;
        }
    }

    if out.is_empty() {
        if let Some(s) = season {
            out.push(DramachiRipVersion {
                rip: format!("Season {s:02}"),
                version_name: "Original".to_string(),
                is_hindi: false,
            });
        }
    }
    out
}

pub fn extract_leading_season_number(key: &str) -> Option<u32> {
    let re = Regex::new(r"(?i)(?:season|s)\s*0*(\d+)").ok()?;
    re.captures(key)
        .and_then(|c| c.get(1))
        .and_then(|m| m.as_str().parse::<u32>().ok())
}

pub fn parse_episode_number(f_title: &str) -> Option<usize> {
    let re = Regex::new(r"(?i)(?:s\d+\s*e|ep(?:isode)?\s*|e)0*(\d+)").ok()?;
    re.captures(f_title)
        .and_then(|c| c.get(1))
        .and_then(|m| m.as_str().parse::<usize>().ok())
}

pub fn thumb_url(thumb: &str) -> String {
    if thumb.starts_with("http://") || thumb.starts_with("https://") {
        thumb.to_string()
    } else {
        format!("https://static.nodeobjects.com/thumbnail/{thumb}")
    }
}

pub fn parse_stream_url(getfile_json: &Value) -> Option<String> {
    let host = getfile_json
        .pointer("/hostInfo/host")
        .and_then(|v| v.as_str())?
        .trim();
    let file_path = getfile_json
        .pointer("/fileInfo/0/url")
        .and_then(|v| v.as_str())?
        .trim()
        .trim_start_matches('/');
    if host.is_empty() || file_path.is_empty() {
        return None;
    }
    Some(format!("https://{host}/cdn/{file_path}"))
}
