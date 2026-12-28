use crate::cache::{CacheStore, CachedImdbMeta, CachedProviderMatch, ResolvedStream};
use crate::host_pool::{is_retryable_status, HostMetrics, HostPool};
use crate::providers::cinemeta::first_4_digit_year;
use crate::providers::moviebox::title_similarity_score;
use crate::security::now_unix_secs;
use anyhow::{anyhow, Result};
use base64::{engine::general_purpose::STANDARD as B64_STD, Engine};
use dashmap::DashMap;
use futures_util::stream::{FuturesUnordered, StreamExt};
use regex::Regex;
use scraper::{Html, Selector};
use serde_json::Value;
use std::net::Ipv4Addr;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use url::Url;

pub const DESKTOP_CHROME_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/135.0.0.0 Safari/537.36";

pub struct FourKhdHubClient {
    client: reqwest::Client,
    pool: HostPool,
    hosts: Vec<String>,
    cache: Arc<CacheStore>,
    page_cache: DashMap<String, (Vec<ReleaseCandidate>, u64)>,
    direct_link_mode: bool,
}

#[derive(Debug, Clone)]
struct ReleaseCandidate {
    title: String,
    mirror_urls: Vec<String>,
    size_bytes: Option<u64>,
}

impl FourKhdHubClient {
    pub fn new(client: reqwest::Client, hosts: Vec<String>, hedge_delay_ms: u64, cache: Arc<CacheStore>) -> Self {
        let cleaned: Vec<String> = hosts
            .into_iter()
            .map(|h| h.trim().trim_end_matches('/').to_string())
            .filter(|h| !h.is_empty())
            .collect();
        let hosts = if cleaned.is_empty() {
            vec!["https://4khdhub.dad".to_string(), "https://4khdhub.fans".to_string()]
        } else {
            cleaned
        };
        Self {
            client,
            pool: HostPool::new(hosts.clone(), hedge_delay_ms),
            hosts,
            cache,
            page_cache: DashMap::new(),
            direct_link_mode: false,
        }
    }

    pub fn with_direct_link_mode(mut self, enabled: bool) -> Self {
        self.direct_link_mode = enabled;
        self
    }

    pub fn host_metrics(&self) -> Vec<HostMetrics> {
        self.pool.snapshot()
    }

    pub fn update_hosts(&self, new_urls: Vec<String>) -> bool {
        self.pool.replace_hosts(new_urls)
    }

    fn primary_host(&self) -> String {
        self.pool
            .ranked_hosts()
            .into_iter()
            .next()
            .map(|(_, u)| u)
            .unwrap_or_else(|| self.hosts[0].clone())
    }

    pub async fn resolve_match(&self, meta: &CachedImdbMeta) -> Result<CachedProviderMatch> {
        if let Some(cached) = self
            .cache
            .get_provider_mapping(&meta.imdb_id, "4khdhub", 7 * 24 * 3600)
        {
            return Ok(cached);
        }
        let miss_key = format!("miss:4khdhub:{}", meta.imdb_id);
        if self.cache.get_kv(&miss_key).is_some() {
            return Err(anyhow!("No 4KHDHub match (cached) for {}", meta.title));
        }

        let query: String = url::form_urlencoded::byte_serialize(meta.title.as_bytes()).collect();
        let (active_host, html_text) = self
            .pool
            .execute_hedged(|base_url| {
                let client = self.client.clone();
                let q = query.clone();
                async move {
                    let search_url = format!("{base_url}/?s={q}");
                    let resp = client
                        .get(&search_url)
                        .header("User-Agent", DESKTOP_CHROME_UA)
                        .header("Referer", format!("{base_url}/"))
                        .send()
                        .await
                        .map_err(|e| (anyhow!("4KHDHub search transport error on {base_url}: {e}"), true))?;
                    let code = resp.status().as_u16();
                    if code != 200 {
                        return Err((anyhow!("4KHDHub HTTP {code} on {base_url}"), is_retryable_status(code)));
                    }
                    let text = resp
                        .text()
                        .await
                        .map_err(|e| (anyhow!("4KHDHub search read error: {e}"), true))?;
                    Ok((base_url, text))
                }
            })
            .await?;

        static CARD_SEL: OnceLock<Selector> = OnceLock::new();
        static TITLE_SEL: OnceLock<Selector> = OnceLock::new();
        static META_SEL: OnceLock<Selector> = OnceLock::new();
        let doc = Html::parse_document(&html_text);
        let card_sel = CARD_SEL.get_or_init(|| Selector::parse("a.movie-card").unwrap());
        let title_sel = TITLE_SEL.get_or_init(|| Selector::parse(".movie-card-title").unwrap());
        let meta_sel = META_SEL.get_or_init(|| Selector::parse(".movie-card-meta").unwrap());
        let want_series = meta.media_type == "series";

        let mut best: Option<(i32, String, String)> = None;
        for card in doc.select(card_sel) {
            let Some(href) = card.value().attr("href") else { continue };
            let title = card
                .select(title_sel)
                .next()
                .map(|el| el.text().collect::<String>().trim().to_string())
                .unwrap_or_default();
            if title.is_empty() {
                continue;
            }
            let meta_text = card
                .select(meta_sel)
                .next()
                .map(|el| el.text().collect::<String>())
                .unwrap_or_default();

            let mut score = title_similarity_score(&meta.title, &title);
            let is_series = href.contains("-series-");
            if is_series == want_series {
                score += 25;
            } else {
                score -= 35;
            }
            if let (Some(wy), Some(ry)) = (meta.year, first_4_digit_year(&meta_text).or_else(|| first_4_digit_year(&title))) {
                if wy == ry {
                    score += 20;
                }
            }
            if score >= 55 && best.as_ref().map(|(s, _, _)| score > *s).unwrap_or(true) {
                let full_href = if href.starts_with("http") {
                    href.to_string()
                } else {
                    format!("{active_host}{href}")
                };
                best = Some((score, full_href, title));
            }
        }

        let Some((_, page_url, title)) = best else {
            self.cache.put_kv(&miss_key, "1", 180);
            return Err(anyhow!("No 4KHDHub match for {}", meta.title));
        };
        let mapped = CachedProviderMatch {
            imdb_id: meta.imdb_id.clone(),
            provider: "4khdhub".to_string(),
            subject_id: page_url,
            title,
            year: meta.year,
            dubs: Vec::new(),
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
        let now = now_unix_secs();
        let all_candidates = if let Some(entry) = self.page_cache.get(&matched.subject_id) {
            if entry.value().1 > now {
                entry.value().0.clone()
            } else {
                drop(entry);
                self.fetch_and_cache_page_candidates(&matched.subject_id).await?
            }
        } else {
            self.fetch_and_cache_page_candidates(&matched.subject_id).await?
        };

        let mut candidates = filter_release_candidates(all_candidates, season, episode);
        if hindi_only && candidates.iter().any(|c| has_hindi_hint(&c.title)) {
            candidates.retain(|c| has_hindi_hint(&c.title));
        }
        candidates.sort_by(|a, b| score_candidate_priority(b).cmp(&score_candidate_priority(a)));

        let max_cands = if hindi_only { 3 } else { 5 };
        let mut futs: FuturesUnordered<_> = candidates
            .into_iter()
            .take(max_cands)
            .map(|cand| async move { self.resolve_candidate(cand).await })
            .collect();

        // Bound internal resolution at 4.8s (well under the 7s ProviderHub hard abort) so fast
        // candidates always return even if one straggler hangs; exit 350ms after 2 streams resolve.
        let hard_budget = tokio::time::sleep(Duration::from_millis(4800));
        tokio::pin!(hard_budget);
        let mut grace_sleep: Option<Pin<Box<tokio::time::Sleep>>> = None;

        let mut streams = Vec::new();
        while !futs.is_empty() {
            tokio::select! {
                biased;
                res = futs.next() => {
                    let Some(item) = res else { break };
                    if let Ok(resolved) = item {
                        streams.extend(resolved);
                        if streams.len() >= 2 && grace_sleep.is_none() {
                            grace_sleep = Some(Box::pin(tokio::time::sleep(Duration::from_millis(350))));
                        }
                    }
                }
                _ = async {
                    if let Some(ref mut s) = grace_sleep {
                        s.as_mut().await;
                    }
                }, if grace_sleep.is_some() => {
                    break;
                }
                _ = &mut hard_budget => {
                    break;
                }
            }
        }
        Ok(streams)
    }

    async fn fetch_and_cache_page_candidates(&self, page_url: &str) -> Result<Vec<ReleaseCandidate>> {
        let path_and_query = Url::parse(page_url)
            .ok()
            .map(|u| match u.query() {
                Some(q) => format!("{}?{q}", u.path()),
                None => u.path().to_string(),
            })
            .unwrap_or_else(|| page_url.to_string());

        let html_text = self
            .pool
            .execute_hedged(|base_url| {
                let client = self.client.clone();
                let rel = path_and_query.clone();
                async move {
                    let target = if rel.starts_with("http") {
                        rel
                    } else {
                        format!("{base_url}{rel}")
                    };
                    let resp = client
                        .get(&target)
                        .header("User-Agent", DESKTOP_CHROME_UA)
                        .header("Referer", format!("{base_url}/"))
                        .send()
                        .await
                        .map_err(|e| (anyhow!("4KHDHub page transport error on {base_url}: {e}"), true))?;
                    let code = resp.status().as_u16();
                    if code != 200 {
                        return Err((anyhow!("4KHDHub HTTP {code} on {base_url}"), is_retryable_status(code)));
                    }
                    let text = resp
                        .text()
                        .await
                        .map_err(|e| (anyhow!("4KHDHub page read error: {e}"), true))?;
                    Ok(text)
                }
            })
            .await?;
        let parsed = extract_all_release_candidates(&html_text);
        if self.page_cache.len() > 64 {
            let now = now_unix_secs();
            self.page_cache.retain(|_, (_, exp)| *exp > now);
        }
        self.page_cache.insert(
            page_url.to_string(),
            (parsed.clone(), now_unix_secs().saturating_add(600)),
        );
        Ok(parsed)
    }

    async fn resolve_candidate(&self, cand: ReleaseCandidate) -> Result<Vec<ResolvedStream>> {
        let mut last_err = anyhow!("no mirror URLs");
        for mirror_url in cand.mirror_urls {
            match self.resolve_single_mirror(&cand.title, cand.size_bytes, &mirror_url).await {
                Ok(streams) if !streams.is_empty() => return Ok(streams),
                Ok(_) => last_err = anyhow!("mirror yielded no streams"),
                Err(e) => last_err = e,
            }
        }
        Err(last_err)
    }

    async fn resolve_single_mirror(
        &self,
        title: &str,
        size_bytes: Option<u64>,
        mirror_url: &str,
    ) -> Result<Vec<ResolvedStream>> {
        let mut current = mirror_url.to_string();
        let mut resolved_targets: Vec<(String, Option<u64>, bool)> = Vec::new();

        for _ in 0..4 {
            if let Some(norm) = normalize_mirror_url(&current) {
                current = norm;
            }
            let lower = current.to_ascii_lowercase();
            if lower.contains("greenmotors.") || lower.contains("greenmountmotors.") {
                let body = self.fetch_mirror_page(&current).await?;
                let payload = extract_greenmotors_payload(&body)
                    .ok_or_else(|| anyhow!("GreenMotors payload missing"))?;
                let next_url = decode_greenmotors(&payload)
                    .ok_or_else(|| anyhow!("GreenMotors decode failed"))?;
                current = next_url;
            } else if lower.contains("hubdrive.") {
                let body = self.fetch_mirror_page(&current).await?;
                let next_url = extract_hubdrive_link(&body)
                    .ok_or_else(|| anyhow!("HubDrive HubCloud link missing"))?;
                current = next_url;
            } else if lower.contains("hubcloud.") && lower.contains("/drive/") {
                let body = self.fetch_mirror_page(&current).await?;
                let resolver_url = extract_hubcloud_download_link(&body)
                    .ok_or_else(|| anyhow!("HubCloud resolver download link missing"))?;
                let resolver_body = self.fetch_mirror_page(&resolver_url).await?;
                let direct_links = extract_hubcloud_cdn_links(&resolver_body);
                resolved_targets = self
                    .pick_verified_media_links(&direct_links, &resolver_url)
                    .await;
                if resolved_targets.is_empty() {
                    return Err(anyhow!("HubCloud resolver yielded no playable media CDN link"));
                }
                break;
            } else {
                break;
            }
        }

        if resolved_targets.is_empty() {
            if let Some(norm) = normalize_mirror_url(&current) {
                current = norm;
            }
            resolved_targets.push((current, None, false));
        }

        let mut out = Vec::with_capacity(resolved_targets.len());
        for (raw_url, verified_size, open_no_referer) in resolved_targets {
            let final_url = sanitize_media_url(&raw_url);
            if is_intermediate_mirror_url(&final_url) || !validate_playback_url(&final_url) {
                continue;
            }
            let needs_referer = !open_no_referer;
            let meta = parse_release_metadata(title, &final_url, size_bytes);
            out.push(ResolvedStream {
                provider: "4KHDHub".to_string(),
                url: final_url.clone(),
                format: meta.container,
                codec: meta.video_codec,
                audio_codec: meta.audio_codec,
                audio_language: meta.audio_language,
                is_hindi: meta.is_hindi,
                is_dual_audio: meta.is_dual_audio,
                height: meta.height,
                file_size: verified_size.or(meta.size_bytes),
                filename: Some(title.to_string()),
                referer: if needs_referer { Some(self.primary_host()) } else { None },
                origin: None,
                user_agent: Some(DESKTOP_CHROME_UA.to_string()),
                cookie: None,
                resource_id: None,
                is_dash: false,
                is_hls: false,
                cdn_rank: rank_cdn_host(&final_url),
                known_size: verified_size,
            });
        }
        if out.is_empty() {
            return Err(anyhow!("4KHDHub resolved URL remained intermediate or failed SSRF guard"));
        }
        Ok(out)
    }

    async fn fetch_mirror_page(&self, url: &str) -> Result<String> {
        if !validate_playback_url(url) {
            return Err(anyhow!("mirror URL rejected by SSRF guard"));
        }
        Ok(self
            .client
            .get(url)
            .header("User-Agent", DESKTOP_CHROME_UA)
            .header("Referer", self.primary_host())
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?)
    }

    /// Concurrently preflight candidate CDN links with a 4 KiB Range probe, skipping any HTML landing pages or JSON quota errors.
    /// Probes WITHOUT Referer first so open CDNs (eligible for Zero-Egress `DIRECT_LINK_MODE`) are accurately marked header-free.
    /// Returns up to 2 distinct verified CDN hosts so Stremio `bingeGroup` can auto-failover if one host hits HTTP 403 quota.
    async fn pick_verified_media_links(
        &self,
        candidates: &[String],
        referer: &str,
    ) -> Vec<(String, Option<u64>, bool)> {
        let mut ordered = candidates.to_vec();
        ordered.sort_by(|a, b| {
            let a_media = a.to_ascii_lowercase().contains(".mkv") || a.to_ascii_lowercase().contains(".mp4");
            let b_media = b.to_ascii_lowercase().contains(".mkv") || b.to_ascii_lowercase().contains(".mp4");
            b_media.cmp(&a_media).then_with(|| rank_cdn_host(b).cmp(&rank_cdn_host(a)))
        });

        let direct_only = self.direct_link_mode;
        let mut futs: FuturesUnordered<_> = ordered
            .into_iter()
            .take(4)
            .enumerate()
            .map(|(order_idx, url)| async move {
                if !validate_playback_url(&url) {
                    return None;
                }
                let attempts: &[Option<&str>] = if direct_only {
                    &[None]
                } else {
                    &[None, Some(referer)]
                };
                for &attempt_referer in attempts {
                    let mut req = self
                        .client
                        .get(&url)
                        .header("User-Agent", DESKTOP_CHROME_UA)
                        .header("Range", "bytes=0-4095")
                        .timeout(Duration::from_millis(2500));
                    if let Some(ref_val) = attempt_referer {
                        req = req.header("Referer", ref_val);
                    }
                    let Ok(resp) = req.send().await else { continue };
                    if !resp.status().is_success() {
                        continue;
                    }
                    let final_url = sanitize_media_url(resp.url().as_str());
                    if !validate_playback_url(&final_url) {
                        continue;
                    }
                    let ct = resp
                        .headers()
                        .get(reqwest::header::CONTENT_TYPE)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    if ct.contains("text/html") || ct.contains("text/plain") || ct.contains("application/json") {
                        continue;
                    }
                    let known_size = resp
                        .headers()
                        .get(reqwest::header::CONTENT_RANGE)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|cr| cr.rsplit('/').next())
                        .and_then(|s| s.trim().parse::<u64>().ok())
                        .filter(|&sz| sz > 0);
                    let Ok(sample) = resp.bytes().await else { continue };
                    let trimmed = sample.iter().copied().find(|b| !b.is_ascii_whitespace());
                    if sample.is_empty() || matches!(trimmed, Some(b'<') | Some(b'{')) {
                        continue;
                    }
                    let open_no_referer = attempt_referer.is_none();
                    return Some((
                        rank_cdn_host(&final_url),
                        std::cmp::Reverse(order_idx),
                        final_url,
                        known_size,
                        open_no_referer,
                    ));
                }
                None
            })
            .collect();

        let mut valid = Vec::new();
        let mut grace_sleep: Option<Pin<Box<tokio::time::Sleep>>> = None;

        while !futs.is_empty() {
            tokio::select! {
                biased;
                res = futs.next() => {
                    let Some(item) = res else { break };
                    if let Some(hit) = item {
                        let tier1_count = valid.iter().filter(|h: &&(i32, std::cmp::Reverse<usize>, String, Option<u64>, bool)| h.0 >= 80 && h.4).count();
                        let is_tier1 = hit.0 >= 80 && hit.4;
                        valid.push(hit);
                        if is_tier1 && tier1_count >= 1 {
                            // Two distinct-or-high-tier open CDNs verified -> stop immediately.
                            break;
                        }
                        if grace_sleep.is_none() {
                            // Wait briefly for a second mirror (or a non-workers.dev host to beat workers.dev).
                            let ms = if is_tier1 { 220 } else { 400 };
                            grace_sleep = Some(Box::pin(tokio::time::sleep(Duration::from_millis(ms))));
                        }
                    }
                }
                _ = async {
                    if let Some(ref mut s) = grace_sleep {
                        s.as_mut().await;
                    }
                }, if grace_sleep.is_some() => {
                    break;
                }
            }
        }

        valid.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
        let mut out = Vec::new();
        let mut seen_hosts = std::collections::HashSet::new();
        for (_, _, u, sz, open) in valid {
            let host = Url::parse(&u)
                .ok()
                .and_then(|parsed| parsed.host_str().map(|h| h.to_ascii_lowercase()))
                .unwrap_or_default();
            if seen_hosts.insert(host) {
                out.push((u, sz, open));
                if out.len() >= 2 {
                    break;
                }
            }
        }
        out
    }
}

fn has_hindi_hint(title: &str) -> bool {
    let lower = title.to_ascii_lowercase();
    lower.contains("hindi") || lower.contains("dual") || lower.contains("multi") || lower.contains("hin")
}

fn score_candidate_priority(cand: &ReleaseCandidate) -> i32 {
    let lower = cand.title.to_ascii_lowercase();
    let mut s = if has_hindi_hint(&cand.title) { 500 } else { 0 };
    if lower.contains("oad.") || lower.contains(".oad.") || lower.contains(" oad ") || lower.contains("special") {
        s -= 120;
    }
    if lower.contains("final.season") || lower.contains("final season") {
        s -= 80;
    }
    if lower.contains("1080p") {
        s += 60;
    } else if lower.contains("720p") {
        s += 45;
    } else if lower.contains("2160p") || lower.contains("4k") {
        s += 40;
    }
    if lower.contains("remux") || lower.contains("truehd") || lower.contains("dts") {
        s -= 35;
    }
    if let Some(sz) = cand.size_bytes {
        if sz <= 3_800_000_000 {
            s += 25;
        } else if sz >= 6_000_000_000 {
            s -= 30;
        }
    }
    s
}

fn extract_all_release_candidates(html: &str) -> Vec<ReleaseCandidate> {
    static CONTAINER_SEL: OnceLock<Selector> = OnceLock::new();
    static TITLE_SEL: OnceLock<Selector> = OnceLock::new();
    static LINK_SEL: OnceLock<Selector> = OnceLock::new();
    static BADGE_SEL: OnceLock<Selector> = OnceLock::new();

    let doc = Html::parse_document(html);
    let container_sel =
        CONTAINER_SEL.get_or_init(|| Selector::parse("#episodes .episode-download-item, .download-item").unwrap());
    let title_sel = TITLE_SEL.get_or_init(|| Selector::parse(".episode-file-title, .file-title").unwrap());
    let link_sel = LINK_SEL.get_or_init(|| Selector::parse("a[href]").unwrap());
    let badge_sel = BADGE_SEL.get_or_init(|| Selector::parse(".badge-size, .badge").unwrap());

    let mut out = Vec::new();
    for item in doc.select(container_sel) {
        let title = item
            .select(title_sel)
            .next()
            .map(|el| el.text().collect::<String>().trim().to_string())
            .unwrap_or_default();
        let size_bytes = item
            .select(badge_sel)
            .filter_map(|b| parse_human_size(&b.text().collect::<String>()))
            .next();

        let mut mirrors: Vec<(i32, String)> = item
            .select(link_sel)
            .filter_map(|a| {
                let href = a.value().attr("href")?;
                if !href.starts_with("https://") {
                    return None;
                }
                let text = a.text().collect::<String>().to_ascii_lowercase();
                let prio = if text.contains("hubcloud") {
                    0
                } else if text.contains("hubdrive") {
                    2
                } else {
                    1
                };
                Some((prio, href.to_string()))
            })
            .collect();
        mirrors.sort_by_key(|(prio, _)| *prio);
        let mirror_urls: Vec<String> = mirrors.into_iter().map(|(_, u)| u).collect();
        if !mirror_urls.is_empty() {
            out.push(ReleaseCandidate {
                title: if title.is_empty() {
                    "4KHDHub Release".to_string()
                } else {
                    title
                },
                mirror_urls,
                size_bytes,
            });
        }
    }
    out
}

fn filter_release_candidates(
    all: Vec<ReleaseCandidate>,
    season: Option<u32>,
    episode: Option<u32>,
) -> Vec<ReleaseCandidate> {
    let ep_re = match (season, episode) {
        (Some(s), Some(e)) => Regex::new(&format!(r"(?i)\bs0*{s}\s*e0*{e}\b")).ok(),
        _ => None,
    };
    match ep_re {
        Some(re) => all.into_iter().filter(|c| re.is_match(&c.title)).collect(),
        None => all,
    }
}

pub fn extract_greenmotors_payload(html: &str) -> Option<String> {
    let needle = "s(";
    let mut search_idx = 0;
    while let Some(pos) = html[search_idx..].find(needle) {
        let abs_pos = search_idx + pos + needle.len();
        let rest = html[abs_pos..].trim_start();
        let after_key = rest
            .strip_prefix("'o'")
            .or_else(|| rest.strip_prefix("\"o\""));
        let Some(after_key) = after_key else {
            search_idx = abs_pos;
            continue;
        };
        let Some(after_comma) = after_key.trim_start().strip_prefix(',') else {
            search_idx = abs_pos;
            continue;
        };
        let trimmed = after_comma.trim_start();
        let quote = match trimmed.chars().next() {
            Some(c @ ('\'' | '"')) => c,
            _ => {
                search_idx = abs_pos;
                continue;
            }
        };
        let payload_slice = &trimmed[1..];
        if let Some(end) = payload_slice.find(quote) {
            return Some(payload_slice[..end].to_string());
        }
        search_idx = abs_pos;
    }
    None
}

fn extract_hubdrive_link(html: &str) -> Option<String> {
    static SEL: OnceLock<Selector> = OnceLock::new();
    let doc = Html::parse_document(html);
    let sel = SEL.get_or_init(|| Selector::parse("a[href]").unwrap());
    for a in doc.select(sel) {
        if let Some(href) = a.value().attr("href") {
            if let Ok(u) = Url::parse(href) {
                if u.host_str().unwrap_or("").contains("hubcloud.") && u.path().starts_with("/drive/") {
                    return Some(href.to_string());
                }
            }
        }
    }
    None
}

fn extract_hubcloud_download_link(html: &str) -> Option<String> {
    static SEL: OnceLock<Selector> = OnceLock::new();
    let doc = Html::parse_document(html);
    let sel = SEL.get_or_init(|| {
        Selector::parse("a#download, a.btn-primary, a.btn-success, a.btn[href*='/download/'], a[href*='/download/'], a[href*='gamerxyt.com'], a[href*='hubcloud.php']").unwrap()
    });
    for a in doc.select(sel) {
        if let Some(href) = a.value().attr("href") {
            if href.starts_with("https://") {
                return Some(href.to_string());
            }
        }
    }
    None
}

fn extract_hubcloud_cdn_links(html: &str) -> Vec<String> {
    static SEL: OnceLock<Selector> = OnceLock::new();
    let doc = Html::parse_document(html);
    let sel = SEL.get_or_init(|| Selector::parse("a[href]").unwrap());
    let mut links: Vec<String> = Vec::new();

    for prefix in ["https://pixeldrain.dev/u/", "https://pixeldrain.com/u/", "https://pixeldrain.dev/l/", "https://pixeldrain.com/l/"] {
        let mut rem = html;
        while let Some(pos) = rem.find(prefix) {
            let cand = &rem[pos..];
            let end = cand
                .find(|c: char| c == '"' || c == '\'' || c.is_whitespace() || c == '<' || c == '\\')
                .unwrap_or(cand.len());
            if let Some(norm) = normalize_mirror_url(&cand[..end]) {
                if validate_playback_url(&norm) && !links.contains(&norm) {
                    links.push(norm);
                }
            }
            rem = &cand[end..];
        }
    }

    for a in doc.select(sel) {
        let Some(href) = a.value().attr("href") else { continue };
        let resolved = normalize_mirror_url(href).unwrap_or_else(|| href.to_string());
        if validate_playback_url(&resolved) && is_cdn_download_url(&resolved) && !links.contains(&resolved) {
            links.push(resolved);
        }
    }
    links.sort_by(|a, b| rank_cdn_host(b).cmp(&rank_cdn_host(a)));
    links
}

fn is_cdn_download_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    if is_intermediate_mirror_url(&lower) {
        return false;
    }
    lower.contains("pixel.hubcloud.")
        || lower.contains("gpdl.hubcloud.")
        || lower.contains("googleusercontent.com")
        || lower.contains("googlevideo.com")
        || lower.contains("r2.cloudflarestorage.com")
        || lower.contains("r2.dev")
        || lower.contains("workers.dev")
        || lower.contains("storage.googleapis.com")
        || lower.contains("pixeldrain.")
        || lower.contains(".mkv")
        || lower.contains(".mp4")
        || lower.contains("fsl")
        || lower.contains("cdn")
}

fn is_intermediate_mirror_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.contains("greenmotors.")
        || lower.contains("greenmountmotors.")
        || lower.contains("hubdrive.")
        || (lower.contains("hubcloud.") && (lower.contains("/drive/") || lower.contains("/tg/")))
        || lower.contains("gamerxyt.com")
        || lower.contains("hubcloud.php")
}

/// 5-stage GreenMotors decoder: base64 -> base64 -> rot13 -> base64 -> JSON["o"] -> base64.
pub fn decode_greenmotors(payload: &str) -> Option<String> {
    let s1 = String::from_utf8(B64_STD.decode(payload.trim().as_bytes()).ok()?).ok()?;
    let mut s2 = String::from_utf8(B64_STD.decode(s1.trim().as_bytes()).ok()?).ok()?;
    rot13_inplace(&mut s2);
    let s3 = String::from_utf8(B64_STD.decode(s2.trim().as_bytes()).ok()?).ok()?;
    let json: Value = serde_json::from_str(&s3).ok()?;
    let o_val = json.get("o")?.as_str()?;
    let final_bytes = B64_STD.decode(o_val.trim().as_bytes()).ok()?;
    String::from_utf8(final_bytes).ok()
}

pub fn rot13_inplace(s: &mut str) {
    // Safety: rot13 only mutates ASCII bytes to ASCII bytes, preserving UTF-8 invariants.
    let bytes = unsafe { s.as_bytes_mut() };
    for b in bytes {
        match *b {
            b'a'..=b'm' | b'A'..=b'M' => *b += 13,
            b'n'..=b'z' | b'N'..=b'Z' => *b -= 13,
            _ => {}
        }
    }
}

pub fn normalize_mirror_url(raw_url: &str) -> Option<String> {
    if let Ok(u) = Url::parse(raw_url) {
        let host = u.host_str().unwrap_or("").to_ascii_lowercase();
        if (host == "pixeldrain.dev" || host == "pixeldrain.com") && !u.path().contains("/api/file/") {
            if let Some(seg) = u.path_segments().and_then(|mut s| s.next_back()) {
                if !seg.is_empty() && seg.len() < 64 {
                    return Some(format!("https://{host}/api/file/{seg}?download"));
                }
            }
        }
        if host.ends_with(".pages.dev") {
            for (k, v) in u.query_pairs() {
                if k == "u" && !v.is_empty() {
                    if let Ok(decoded) = B64_STD.decode(v.as_bytes()) {
                        if let Ok(text) = String::from_utf8(decoded) {
                            return Some(text);
                        }
                    }
                }
            }
        }
    }
    None
}

/// Strict SSRF guard for scraped playback URLs (HTTPS only, blocks loopback/LAN/IPv6/zip/auth endpoints).
pub fn validate_playback_url(raw_url: &str) -> bool {
    let Ok(u) = Url::parse(raw_url) else {
        return false;
    };
    if !u.scheme().eq_ignore_ascii_case("https") {
        return false;
    }
    let Some(host) = u.host_str() else {
        return false;
    };
    let lower_host = host.to_ascii_lowercase();
    if lower_host.starts_with('[') || lower_host.contains(':') {
        return false;
    }
    if lower_host == "localhost" || lower_host.ends_with(".local") {
        return false;
    }
    if let Ok(ip) = lower_host.parse::<Ipv4Addr>() {
        let oct = ip.octets();
        if ip.is_loopback()
            || ip.is_private()
            || ip.is_link_local()
            || ip.is_unspecified()
            || oct[0] == 100 && (oct[1] >= 64 && oct[1] <= 127)
        {
            return false;
        }
    }
    let lower_url = raw_url.to_ascii_lowercase();
    if lower_url.contains(".zip") || lower_url.contains("login.php") || lower_url.contains("logout") {
        return false;
    }
    true
}

/// Percent-encode literal brackets and spaces in media URLs without double-encoding existing `%XX` escapes.
/// Unencoded `[` and `]` break RFC 3986 parsers in ExoPlayer, webOS, AVPlayer, and curl.
pub fn sanitize_media_url(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 16);
    for ch in raw.chars() {
        match ch {
            '[' => out.push_str("%5B"),
            ']' => out.push_str("%5D"),
            ' ' => out.push_str("%20"),
            _ => out.push(ch),
        }
    }
    out
}

pub fn rank_cdn_host(url: &str) -> i32 {
    let lower = url.to_ascii_lowercase();
    if lower.contains("pixel.hubcloud.") {
        100
    } else if lower.contains("googleusercontent.com") || lower.contains("googlevideo.com") {
        95
    } else if lower.contains("r2.cloudflarestorage.com") || lower.contains("r2.dev") {
        90
    } else if lower.contains("gpdl.hubcloud.") {
        86
    } else if lower.contains("pixeldrain.") {
        84
    } else if lower.contains("storage.googleapis.com") {
        80
    } else if lower.contains("workers.dev") {
        // Cloudflare Workers Google Drive proxies hit downloadQuotaExceeded rapidly on popular titles.
        70
    } else {
        40
    }
}

pub struct ParsedReleaseMeta {
    pub height: u32,
    pub video_codec: String,
    pub audio_codec: String,
    pub audio_language: String,
    pub is_hindi: bool,
    pub is_dual_audio: bool,
    pub container: String,
    pub size_bytes: Option<u64>,
}

pub fn parse_release_metadata(title: &str, url: &str, size_bytes: Option<u64>) -> ParsedReleaseMeta {
    static RE_4K: OnceLock<Regex> = OnceLock::new();
    let re_4k = RE_4K.get_or_init(|| Regex::new(r"\b4k\b").unwrap());
    let lower = title.to_ascii_lowercase();
    let height = if lower.contains("2160p") || lower.contains("uhd") || re_4k.is_match(&lower) {
        2160
    } else if lower.contains("1080p") {
        1080
    } else if lower.contains("720p") {
        720
    } else if lower.contains("480p") {
        480
    } else {
        1080
    };

    let video_codec = if lower.contains("hevc") || lower.contains("x265") || lower.contains("h265") || lower.contains("h.265") {
        "HEVC".to_string()
    } else if lower.contains("av1") {
        "AV1".to_string()
    } else if lower.contains("vc-1") || lower.contains("vc1") {
        "VC-1".to_string()
    } else {
        "H.264".to_string()
    };

    let audio_codec = if lower.contains("truehd") {
        "TrueHD".to_string()
    } else if lower.contains("dts-hd") || lower.contains("dtshd") || lower.contains("dts") {
        "DTS".to_string()
    } else if lower.contains("eac3") || lower.contains("ddp") || lower.contains("dd+") {
        "EAC3".to_string()
    } else if lower.contains("ac3") || lower.contains("dd5.1") {
        "AC3".to_string()
    } else {
        "AAC".to_string()
    };

    let is_dual_audio = lower.contains("dual") || lower.contains("multi");
    let is_hindi = lower.contains("hindi") || lower.contains("hin-") || lower.contains("[hin]");
    let audio_language = if is_hindi && is_dual_audio {
        "Hindi + Dual-Audio".to_string()
    } else if is_hindi {
        "Hindi".to_string()
    } else if is_dual_audio {
        "Dual-Audio".to_string()
    } else {
        "English / Original".to_string()
    };

    let container = if url.to_ascii_lowercase().contains(".mkv") || lower.contains(".mkv") {
        "MKV".to_string()
    } else {
        "MP4".to_string()
    };

    ParsedReleaseMeta {
        height,
        video_codec,
        audio_codec,
        audio_language,
        is_hindi,
        is_dual_audio,
        container,
        size_bytes,
    }
}

pub fn parse_human_size(text: &str) -> Option<u64> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let cleaned = text.trim().to_ascii_uppercase();
    let re = RE.get_or_init(|| Regex::new(r"([0-9]+(?:\.[0-9]+)?)\s*(GB|GIB|MB|MIB|KB)").unwrap());
    let caps = re.captures(&cleaned)?;
    let num: f64 = caps.get(1)?.as_str().parse().ok()?;
    let unit = caps.get(2)?.as_str();
    let mult = match unit {
        "GB" | "GIB" => 1024.0 * 1024.0 * 1024.0,
        "MB" | "MIB" => 1024.0 * 1024.0,
        "KB" => 1024.0,
        _ => 1.0,
    };
    Some((num * mult) as u64)
}
