use crate::cache::{
    CacheStore, CachedImdbMeta, CachedProviderMatch, ProviderDub, ResolvedStream, ResolvedSubtitle,
};
use crate::host_pool::{is_retryable_status, HostPool};
use crate::providers::cinemeta::first_4_digit_year;
use crate::security::{now_unix_ms, now_unix_secs, sanitize_url_for_log};
use anyhow::{anyhow, Result};
use base64::{engine::general_purpose::STANDARD as B64_STD, engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use hmac::{Hmac, Mac};
use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::Mutex;
use tracing::{debug, warn};
use uuid::Uuid;

pub const MOVIEBOX_USER_AGENT: &str = "com.community.oneroom/50020119 (Linux; U; Android 14; en_US; 23078RKD5C; Build/UKQ1.230804.001; Cronet/135.0.7012.3)";
pub const MOVIEBOX_REFERER: &str = "https://sportslive.wine";

const DEFAULT_SECRET_BYTES: [u8; 30] = [
    0xef, 0xa8, 0x91, 0x97, 0x4e, 0xec, 0xd3, 0x14, 0x8d, 0xf6, 0x3a, 0xa6, 0x11, 0x60, 0x2d,
    0xef, 0xd1, 0x01, 0x25, 0x9b, 0xa5, 0x21, 0x02, 0x2c, 0x57, 0xae, 0x05, 0x66, 0xbd, 0x8e,
];

const XFF_PREFIXES: &[&str] = &[
    "103.241", "49.36", "117.195", "106.198", "122.162", "157.32", "182.70", "103.58", "27.60",
    "59.90",
];

const BUILD_SALT_PREFIX: &str =
    "03d4b741632d136bc23e2de4c6adcdb7712f1980b619c183221801730bbd0410oneroom";

const DEPRECATION_MARKERS: &[&str] = &[
    "1c7de0bd3393702d9191801f15f88f8d",
    "9a0461bc39da389663bf3dbb17091d3f",
    "b164fbfb4347792950bdfbfb563d39d9",
    "/notice.mp4",
];

type HmacMd5 = Hmac<Md5>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MovieBoxSignedHeaders {
    pub user_agent: String,
    pub x_forwarded_for: String,
    pub x_client_token: String,
    pub x_client_build: String,
    pub x_client_info: String,
    pub x_tr_signature: String,
}

pub fn md5_hex(data: &[u8]) -> String {
    let mut h = Md5::new();
    h.update(data);
    hex::encode(h.finalize())
}

pub fn hmac_md5_bytes(key: &[u8], data: &[u8]) -> [u8; 16] {
    let mut mac = HmacMd5::new_from_slice(key).expect("HMAC-MD5 accepts any key size");
    mac.update(data);
    let res = mac.finalize().into_bytes();
    let mut out = [0u8; 16];
    out.copy_from_slice(&res);
    out
}

pub fn canonicalize_url(path_and_query: &str) -> String {
    let Some((path, query)) = path_and_query.split_once('?') else {
        return path_and_query.to_string();
    };
    if query.is_empty() {
        return path_and_query.to_string();
    }
    let mut pairs: Vec<(&str, &str)> = query
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|pair| {
            let key = pair.split('=').next().unwrap_or(pair);
            (key, pair)
        })
        .collect();
    pairs.sort_by(|a, b| a.0.cmp(b.0));

    let joined: Vec<&str> = pairs.into_iter().map(|(_, p)| p).collect();
    format!("{path}?{}", joined.join("&"))
}

pub fn sign_request(
    method: &str,
    url_path_and_query: &str,
    body: Option<&str>,
    ts_ms: u64,
    build_rand_0_999: u32,
    device_id_hex32: &str,
    gaid_uuid: &str,
) -> MovieBoxSignedHeaders {
    let ts_str = ts_ms.to_string();
    let pfx_idx = (ts_ms as usize) % XFF_PREFIXES.len();
    let oct_c = ((ts_ms / 7 + build_rand_0_999 as u64) % 253) + 1;
    let oct_d = ((ts_ms / 13 + (build_rand_0_999 as u64) * 3) % 253) + 1;
    let x_forwarded_for = format!("{}.{}.{}", XFF_PREFIXES[pfx_idx], oct_c, oct_d);

    let rev_ts: String = ts_str.chars().rev().collect();
    let x_client_token = format!("{ts_str},{}", md5_hex(rev_ts.as_bytes()));

    let stamp = format!(
        "{}{:03}000{}",
        ts_ms / 1000,
        ts_ms % 1000,
        build_rand_0_999 % 1000
    );
    let build_hash = md5_hex(format!("{BUILD_SALT_PREFIX}{stamp}").as_bytes());
    let x_client_build = format!("{stamp}.{build_hash}");

    let x_client_info = format!(
        "{{\"package_name\":\"com.community.oneroom\",\"version_name\":\"4.0.01.0813.03\",\
         \"version_code\":50020119,\"os\":\"android\",\"os_version\":\"13\",\
         \"install_ch\":\"ps\",\"device_id\":\"{device_id_hex32}\",\"install_store\":\"ps\",\
         \"gaid\":\"{gaid_uuid}\",\"brand\":\"Redmi\",\"model\":\"23078RKD5C\",\
         \"system_language\":\"en\",\"net\":\"NETWORK_WIFI\",\"region\":\"US\",\
         \"timezone\":\"Asia/Kolkata\",\"sp_code\":\"40401\",\"X-Play-Mode\":\"2\",\
         \"X-Client-Build\":\"{x_client_build}\"}}"
    );

    let method_upper = method.to_ascii_uppercase();
    let (body_len_str, body_md5) = match body {
        Some(b) if !b.is_empty() => {
            let bytes = b.as_bytes();
            let slice_len = bytes.len().min(102_400);
            (bytes.len().to_string(), md5_hex(&bytes[..slice_len]))
        }
        _ => (String::new(), String::new()),
    };
    let canon_url = canonicalize_url(url_path_and_query);
    let canonical = format!(
        "{method_upper}\napplication/json\napplication/json\n{body_len_str}\n{ts_str}\n{body_md5}\n{canon_url}"
    );
    let mac = hmac_md5_bytes(&DEFAULT_SECRET_BYTES, canonical.as_bytes());
    let x_tr_signature = format!("{ts_str}|2|{}", B64_STD.encode(mac));

    MovieBoxSignedHeaders {
        user_agent: MOVIEBOX_USER_AGENT.to_string(),
        x_forwarded_for,
        x_client_token,
        x_client_build,
        x_client_info,
        x_tr_signature,
    }
}

pub fn resolve_dash_manifest_from_cookie(sign_cookie: &str) -> Option<String> {
    if sign_cookie.is_empty() {
        return None;
    }
    if let Some(rest) = sign_cookie.split("urlprefix=").nth(1) {
        let token = rest.split([';', ',', ' ', '\r', '\n']).next().unwrap_or("");
        if let Some(decoded) = decode_cloudfront_b64(token) {
            if let Some(mpd) = finalize_dash_url(&decoded) {
                return Some(mpd);
            }
        }
    }
    if let Some(rest) = sign_cookie.split("CloudFront-Policy=").nth(1) {
        let token = rest.split([';', ',', ' ', '\r', '\n']).next().unwrap_or("");
        if let Some(decoded) = decode_cloudfront_b64(token) {
            if let Ok(json) = serde_json::from_str::<Value>(&decoded) {
                if let Some(res) = json
                    .get("Statement")
                    .and_then(|s| s.get(0))
                    .and_then(|s| s.get("Resource"))
                    .and_then(|r| r.as_str())
                {
                    if let Some(mpd) = finalize_dash_url(res) {
                        return Some(mpd);
                    }
                }
            }
        }
    }
    None
}

fn decode_cloudfront_b64(raw: &str) -> Option<String> {
    let standard = raw
        .replace('-', "+")
        .replace('_', "/")
        .replace('~', "=");
    if let Ok(bytes) = B64_STD.decode(standard.as_bytes()) {
        return String::from_utf8(bytes).ok();
    }
    if let Ok(bytes) = URL_SAFE_NO_PAD.decode(raw.trim_end_matches(['=', '~']).as_bytes()) {
        return String::from_utf8(bytes).ok();
    }
    None
}

fn finalize_dash_url(resource: &str) -> Option<String> {
    if !resource.contains("/dash/") {
        return None;
    }
    let trimmed = resource.trim_end_matches(['*', '/']);
    Some(format!("{trimmed}/index.mpd"))
}

pub fn is_deprecated_placeholder(url: &str) -> bool {
    if DEPRECATION_MARKERS.iter().any(|m| url.contains(m)) {
        return true;
    }
    if let Some(pos) = url.find("macdn.aoneroom.com") {
        return url[pos..].contains("/other/");
    }
    false
}

pub struct MovieBoxClient {
    client: reqwest::Client,
    pool: HostPool,
    cache: Arc<CacheStore>,
    jwt_lock: Mutex<Option<String>>,
    device_id: String,
    gaid: String,
    cooldown_until: AtomicU64,
    is_local_mock: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SearchRequestBody<'a> {
    keyword: &'a str,
    page: u32,
    per_page: u32,
    subject_type: u32,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearchItem {
    subject_id: Option<String>,
    title: Option<String>,
    release_date: Option<String>,
    subject_type: Option<i64>,
}

impl MovieBoxClient {
    pub fn new(client: reqwest::Client, hosts: Vec<String>, hedge_delay_ms: u64, cache: Arc<CacheStore>) -> Self {
        let device_id = cache.get_kv("moviebox_device_id").unwrap_or_else(|| {
            let id = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
            let hex32: String = id.chars().take(32).collect();
            cache.put_kv("moviebox_device_id", &hex32, 365 * 24 * 3600);
            hex32
        });
        let gaid = cache.get_kv("moviebox_gaid").unwrap_or_else(|| {
            let id = Uuid::new_v4().to_string();
            cache.put_kv("moviebox_gaid", &id, 365 * 24 * 3600);
            id
        });
        let jwt = cache.get_kv("moviebox_jwt");
        let is_local_mock = hosts
            .first()
            .map(|h| h.contains("127.0.0.1") || h.contains("localhost"))
            .unwrap_or(false);
        Self {
            client,
            pool: HostPool::new(hosts, hedge_delay_ms),
            cache,
            jwt_lock: Mutex::new(jwt),
            device_id,
            gaid,
            cooldown_until: AtomicU64::new(0),
            is_local_mock,
        }
    }

    pub fn host_metrics(&self) -> Vec<crate::host_pool::HostMetrics> {
        self.pool.snapshot()
    }

    async fn ensure_jwt(&self) -> Option<String> {
        {
            let guard = self.jwt_lock.lock().await;
            if let Some(tok) = guard.as_ref() {
                return Some(tok.clone());
            }
        }
        let mut guard = self.jwt_lock.lock().await;
        if let Some(tok) = guard.as_ref() {
            return Some(tok.clone());
        }
        match self
            .call_raw_api("POST", "/wefeed-mobile-bff/user-api/visitor-login", Some("{}"), None)
            .await
        {
            Ok(val) => {
                let token = val
                    .pointer("/data/token")
                    .or_else(|| val.get("token"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                if let Some(ref t) = token {
                    self.cache.put_kv("moviebox_jwt", t, 6 * 24 * 3600);
                    *guard = Some(t.clone());
                }
                token
            }
            Err(e) => {
                warn!("MovieBox visitor-login failed: {e}");
                None
            }
        }
    }

    async fn call_api(&self, method: &str, path_and_query: &str, body: Option<&str>) -> Result<Value> {
        if !self.is_local_mock {
            let until = self.cooldown_until.load(Ordering::Relaxed);
            if until > now_unix_secs() {
                return Err(anyhow!("MovieBox hosts in cooldown"));
            }
        }
        let Some(jwt) = self.ensure_jwt().await else {
            if !self.is_local_mock {
                self.cooldown_until
                    .store(now_unix_secs().saturating_add(300), Ordering::Relaxed);
            }
            return Err(anyhow!("MovieBox visitor-login unavailable"));
        };
        let res = self
            .call_raw_api(method, path_and_query, body, Some(&jwt))
            .await;
        match &res {
            Ok(val) if !self.is_local_mock => {
                let code = val.get("code").and_then(|v| v.as_i64()).unwrap_or(0);
                if code != 0 {
                    self.cooldown_until
                        .store(now_unix_secs().saturating_add(300), Ordering::Relaxed);
                }
            }
            Err(e) if !self.is_local_mock => {
                if e.to_string().contains("HTTP 406") || e.to_string().contains("HTTP 403") {
                    self.cooldown_until
                        .store(now_unix_secs().saturating_add(300), Ordering::Relaxed);
                }
            }
            _ => {}
        }
        res
    }

    async fn call_raw_api(
        &self,
        method: &str,
        path_and_query: &str,
        body: Option<&str>,
        jwt: Option<&str>,
    ) -> Result<Value> {
        let method_owned = method.to_string();
        let path_owned = path_and_query.to_string();
        let body_owned = body.map(|s| s.to_string());
        let jwt_owned = jwt.map(|s| s.to_string());

        self.pool
            .execute_hedged(|base_url| {
                let client = self.client.clone();
                let method = method_owned.clone();
                let path = path_owned.clone();
                let body = body_owned.clone();
                let jwt = jwt_owned.clone();
                let device_id = self.device_id.clone();
                let gaid = self.gaid.clone();
                let cache = self.cache.clone();

                async move {
                    let ts = now_unix_ms();
                    let rand_999 = (ts % 997) as u32;
                    let signed = sign_request(
                        &method,
                        &path,
                        body.as_deref(),
                        ts,
                        rand_999,
                        &device_id,
                        &gaid,
                    );
                    let url = format!("{base_url}{path}");
                    let mut req = match method.as_str() {
                        "POST" => client.post(&url),
                        _ => client.get(&url),
                    };
                    req = req
                        .header("Accept", "application/json")
                        .header("Content-Type", "application/json")
                        .header("x-client-status", "0")
                        .header("User-Agent", signed.user_agent)
                        .header("x-forwarded-for", signed.x_forwarded_for)
                        .header("x-client-token", signed.x_client_token)
                        .header("x-client-build", signed.x_client_build)
                        .header("x-client-info", signed.x_client_info)
                        .header("x-tr-signature", signed.x_tr_signature);

                    if let Some(ref tok) = jwt {
                        req = req.header("Authorization", format!("Bearer {tok}"));
                    }
                    if let Some(ref b) = body {
                        req = req.body(b.clone());
                    }

                    let resp = req.send().await.map_err(|e| {
                        debug!("MovieBox transport error on {}: {e}", sanitize_url_for_log(&url));
                        (anyhow!("MovieBox request error: {e}"), true)
                    })?;

                    let status = resp.status().as_u16();
                    if let Some(x_user) = resp.headers().get("x-user").and_then(|v| v.to_str().ok()) {
                        if let Ok(parsed) = serde_json::from_str::<Value>(x_user) {
                            if let Some(tok) = parsed.get("token").and_then(|v| v.as_str()) {
                                if !tok.is_empty() {
                                    cache.put_kv("moviebox_jwt", tok, 6 * 24 * 3600);
                                }
                            }
                        }
                    }

                    if status != 200 {
                        let retryable = is_retryable_status(status);
                        return Err((anyhow!("MovieBox HTTP {status}"), retryable));
                    }

                    let json: Value = resp
                        .json()
                        .await
                        .map_err(|e| (anyhow!("MovieBox JSON parse error: {e}"), true))?;
                    Ok(json)
                }
            })
            .await
    }

    pub async fn resolve_match(&self, meta: &CachedImdbMeta) -> Result<CachedProviderMatch> {
        if let Some(cached) = self
            .cache
            .get_provider_mapping(&meta.imdb_id, "moviebox", 7 * 24 * 3600)
        {
            return Ok(cached);
        }

        let body = serde_json::to_string(&SearchRequestBody {
            keyword: &meta.title,
            page: 1,
            per_page: 15,
            subject_type: 0,
        })?;

        let search_json = self
            .call_api("POST", "/wefeed-mobile-bff/subject-api/search/v2", Some(&body))
            .await?;

        let items_val = match search_json
            .pointer("/data/items")
            .or_else(|| search_json.get("items"))
            .and_then(|v| v.as_array())
        {
            Some(arr) => arr,
            None => {
                if !self.is_local_mock {
                    self.cooldown_until
                        .store(now_unix_secs().saturating_add(300), Ordering::Relaxed);
                }
                return Err(anyhow!("MovieBox search returned no items array"));
            }
        };

        let want_series = meta.media_type == "series";
        let mut best: Option<(i32, SearchItem)> = None;

        for raw in items_val {
            if let Ok(item) = serde_json::from_value::<SearchItem>(raw.clone()) {
                let Some(ref title) = item.title else { continue };
                if item.subject_id.as_deref().unwrap_or("").is_empty() {
                    continue;
                }
                let mut score = title_similarity_score(&meta.title, title);
                let is_series = item.subject_type == Some(2);
                if is_series == want_series {
                    score += 30;
                } else {
                    score -= 40;
                }
                if let (Some(wy), Some(ry)) = (
                    meta.year,
                    item.release_date.as_deref().and_then(first_4_digit_year),
                ) {
                    if wy == ry {
                        score += 25;
                    } else if wy.abs_diff(ry) <= 1 {
                        score += 10;
                    } else {
                        score -= 15;
                    }
                }
                if best.as_ref().map(|(s, _)| score > *s).unwrap_or(true) {
                    best = Some((score, item));
                }
            }
        }

        let (_, chosen) = best.ok_or_else(|| anyhow!("No MovieBox candidate matched {}", meta.title))?;
        let subject_id = chosen.subject_id.unwrap_or_default();
        let chosen_title = chosen.title.unwrap_or_else(|| meta.title.clone());
        let chosen_year = chosen.release_date.as_deref().and_then(first_4_digit_year);

        let details_path = format!("/wefeed-mobile-bff/subject-api/get?subjectId={subject_id}");
        let mut dubs = Vec::new();
        if let Ok(details) = self.call_api("GET", &details_path, None).await {
            let dubs_arr = details
                .pointer("/data/subject/dubs")
                .or_else(|| details.pointer("/data/dubs"))
                .or_else(|| details.get("dubs"))
                .and_then(|v| v.as_array());
            if let Some(arr) = dubs_arr {
                for d in arr {
                    let sid = d
                        .get("subjectId")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string();
                    let lang = d
                        .get("lanName")
                        .or_else(|| d.get("language"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("Unknown")
                        .to_string();
                    if !sid.is_empty() && sid != subject_id {
                        let lower = lang.to_ascii_lowercase();
                        let is_hindi = lower.contains("hindi") || lower == "hi";
                        dubs.push(ProviderDub {
                            subject_id: sid,
                            language: lang,
                            is_hindi,
                        });
                    }
                }
            }
        }

        let mapped = CachedProviderMatch {
            imdb_id: meta.imdb_id.clone(),
            provider: "moviebox".to_string(),
            subject_id,
            title: chosen_title,
            year: chosen_year,
            dubs,
            updated_at: now_unix_secs(),
        };
        self.cache.put_provider_mapping(&mapped);
        Ok(mapped)
    }

    pub async fn fetch_streams_and_subs(
        &self,
        matched: &CachedProviderMatch,
        season: Option<u32>,
        episode: Option<u32>,
    ) -> Result<(Vec<ResolvedStream>, Vec<ResolvedSubtitle>)> {
        let mut targets: Vec<(String, String, bool)> =
            vec![(matched.subject_id.clone(), "Original".to_string(), false)];
        let mut seen_sids = HashSet::new();
        seen_sids.insert(matched.subject_id.clone());

        for dub in &matched.dubs {
            if seen_sids.insert(dub.subject_id.clone()) {
                targets.push((dub.subject_id.clone(), dub.language.clone(), dub.is_hindi));
            }
        }

        let futs = targets
            .into_iter()
            .map(|(sid, lang_label, is_hindi)| async move {
                self.fetch_subject_streams(&sid, &lang_label, is_hindi, season, episode)
                    .await
            });
        let results = futures_util::future::join_all(futs).await;

        let mut all_streams = Vec::new();
        let mut all_subs = Vec::new();
        let mut seen_urls = HashSet::new();
        let mut seen_sub_urls = HashSet::new();

        for res in results.into_iter().flatten() {
            for s in res.0 {
                if seen_urls.insert(s.url.clone()) {
                    all_streams.push(s);
                }
            }
            for sub in res.1 {
                if seen_sub_urls.insert(sub.url.clone()) {
                    all_subs.push(sub);
                }
            }
        }

        Ok((all_streams, all_subs))
    }

    async fn fetch_subject_streams(
        &self,
        subject_id: &str,
        lang_label: &str,
        is_hindi: bool,
        season: Option<u32>,
        episode: Option<u32>,
    ) -> Result<(Vec<ResolvedStream>, Vec<ResolvedSubtitle>)> {
        let (play_path, res_v2_path) = match (season, episode) {
            (Some(se), Some(ep)) => (
                format!("/wefeed-mobile-bff/subject-api/play-info/v2?subjectId={subject_id}&se={se}&ep={ep}"),
                format!(
                    "/wefeed-mobile-bff/subject-api/resource/v2?subjectId={subject_id}&page=1&perPage=20&all=0&startPosition=1&endPosition=1&pagerMode=2&resolution=0&se={se}&epFrom={ep}&epTo={ep}&isVip=true"
                ),
            ),
            _ => (
                format!("/wefeed-mobile-bff/subject-api/play-info/v2?subjectId={subject_id}"),
                format!(
                    "/wefeed-mobile-bff/subject-api/resource/v2?subjectId={subject_id}&page=1&perPage=20&all=0&startPosition=1&endPosition=1&pagerMode=2&resolution=0&isVip=true"
                ),
            ),
        };

        let (play_res, res_v2_res) = tokio::join!(
            self.call_api("GET", &play_path, None),
            self.call_api("GET", &res_v2_path, None),
        );

        let mut streams = Vec::new();
        let mut subs = Vec::new();
        let mut resource_ids = Vec::new();

        if let Ok(ref play_json) = play_res {
            self.extract_streams_from_json(
                subject_id,
                lang_label,
                is_hindi,
                play_json,
                &mut streams,
                &mut subs,
                &mut resource_ids,
            )
            .await;
        }
        if let Ok(ref rv2_json) = res_v2_res {
            self.extract_streams_from_json(
                subject_id,
                lang_label,
                is_hindi,
                rv2_json,
                &mut streams,
                &mut subs,
                &mut resource_ids,
            )
            .await;
        }

        if streams.is_empty() {
            let fallback_path = match (season, episode) {
                (Some(se), Some(ep)) => format!(
                    "/wefeed-mobile-bff/subject-api/resource?subjectId={subject_id}&se={se}&ep={ep}&page=1&perPage=20"
                ),
                _ => format!(
                    "/wefeed-mobile-bff/subject-api/resource?subjectId={subject_id}&page=1&perPage=20"
                ),
            };
            if let Ok(fb_json) = self.call_api("GET", &fallback_path, None).await {
                self.extract_streams_from_json(
                    subject_id,
                    lang_label,
                    is_hindi,
                    &fb_json,
                    &mut streams,
                    &mut subs,
                    &mut resource_ids,
                )
                .await;
            }
        }

        if let Some(rid) = resource_ids.first() {
            let cap_path = format!(
                "/wefeed-mobile-bff/subject-api/get-ext-captions?subjectId={subject_id}&resourceId={rid}"
            );
            if let Ok(cap_json) = self.call_api("GET", &cap_path, None).await {
                extract_captions(&cap_json, &mut subs);
            }
        }

        Ok((streams, subs))
    }

    #[allow(clippy::too_many_arguments)]
    async fn extract_streams_from_json(
        &self,
        subject_id: &str,
        lang_label: &str,
        is_hindi: bool,
        payload: &Value,
        out_streams: &mut Vec<ResolvedStream>,
        out_subs: &mut Vec<ResolvedSubtitle>,
        out_rids: &mut Vec<String>,
    ) {
        extract_captions(payload, out_subs);

        let arr = payload
            .pointer("/data/streams")
            .or_else(|| payload.pointer("/data/list"))
            .or_else(|| payload.get("streams"))
            .and_then(|v| v.as_array());

        let Some(items) = arr else {
            return;
        };

        for item in items {
            let mut url = item
                .get("url")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .trim()
                .to_string();
            let sign_cookie = item
                .get("signCookie")
                .and_then(|v| v.as_str())
                .map(clean_cookie_header)
                .filter(|s| !s.is_empty());
            let rid = item
                .get("id")
                .or_else(|| item.get("resourceId"))
                .and_then(|v| {
                    v.as_str()
                        .map(|s| s.to_string())
                        .or_else(|| v.as_i64().map(|n| n.to_string()))
                })
                .unwrap_or_default();
            if !rid.is_empty() && !out_rids.contains(&rid) {
                out_rids.push(rid.clone());
            }

            if !url.is_empty() && is_deprecated_placeholder(&url) && !rid.is_empty() {
                let rec_path = format!(
                    "/wefeed-mobile-bff/subject-api/resource-position/v2?subjectId={subject_id}&resourceId={rid}&failUrl={}&failCode=404&resourceNum=0&isVip=true",
                    urlencoding_simple(&url)
                );
                if let Ok(rec) = self.call_api("GET", &rec_path, None).await {
                    if let Some(new_url) = rec
                        .pointer("/data/url")
                        .or_else(|| rec.get("url"))
                        .and_then(|v| v.as_str())
                    {
                        if !new_url.is_empty() {
                            url = new_url.to_string();
                        }
                    }
                }
            }

            let height = item
                .get("resolutions")
                .or_else(|| item.get("resolution"))
                .and_then(|v| {
                    v.as_u64()
                        .or_else(|| v.as_str().and_then(|s| s.trim_end_matches('p').parse().ok()))
                })
                .unwrap_or(1080) as u32;

            let file_size = item
                .get("size")
                .or_else(|| item.get("fileSize"))
                .and_then(|v| {
                    v.as_u64()
                        .or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
                });

            let codec = item
                .get("codecName")
                .or_else(|| item.get("codec"))
                .and_then(|v| v.as_str())
                .unwrap_or("H.264")
                .to_string();

            let audio_codec = item
                .get("audioCodec")
                .and_then(|v| v.as_str())
                .unwrap_or("AAC")
                .to_string();

            let format_str = item
                .get("format")
                .and_then(|v| v.as_str())
                .unwrap_or("MP4")
                .to_ascii_uppercase();

            let lang_lower = lang_label.to_ascii_lowercase();
            let dual_audio = lang_lower.contains("dual") || lang_lower.contains("multi");
            let hindi = is_hindi || lang_lower.contains("hindi");

            if !url.is_empty() && !is_deprecated_placeholder(&url) {
                let is_dash = url.contains(".mpd");
                out_streams.push(ResolvedStream {
                    provider: "MovieBox".to_string(),
                    url: url.clone(),
                    format: if is_dash { "DASH".to_string() } else { format_str.clone() },
                    codec: codec.clone(),
                    audio_codec: audio_codec.clone(),
                    audio_language: lang_label.to_string(),
                    is_hindi: hindi,
                    is_dual_audio: dual_audio,
                    height,
                    file_size,
                    filename: None,
                    referer: Some(MOVIEBOX_REFERER.to_string()),
                    user_agent: Some(MOVIEBOX_USER_AGENT.to_string()),
                    cookie: sign_cookie.clone(),
                    resource_id: if rid.is_empty() { None } else { Some(rid.clone()) },
                    is_dash,
                    cdn_rank: 95,
                    known_size: None,
                });
            }

            if let Some(ref cookie) = sign_cookie {
                if let Some(mpd_url) = resolve_dash_manifest_from_cookie(cookie) {
                    if mpd_url != url {
                        out_streams.push(ResolvedStream {
                            provider: "MovieBox".to_string(),
                            url: mpd_url,
                            format: "DASH".to_string(),
                            codec,
                            audio_codec,
                            audio_language: lang_label.to_string(),
                            is_hindi: hindi,
                            is_dual_audio: dual_audio,
                            height,
                            file_size,
                            filename: None,
                            referer: Some(MOVIEBOX_REFERER.to_string()),
                            user_agent: Some(MOVIEBOX_USER_AGENT.to_string()),
                            cookie: Some(cookie.clone()),
                            resource_id: if rid.is_empty() { None } else { Some(rid) },
                            is_dash: true,
                            cdn_rank: 82,
                            known_size: None,
                        });
                    }
                }
            }
        }
    }
}

fn clean_cookie_header(raw: &str) -> String {
    raw.split(';')
        .map(|part| part.trim())
        .filter(|part| {
            let lower = part.to_ascii_lowercase();
            !part.is_empty()
                && !lower.starts_with("path=")
                && !lower.starts_with("domain=")
                && !lower.starts_with("expires=")
                && !lower.starts_with("max-age=")
                && lower != "httponly"
                && lower != "secure"
        })
        .collect::<Vec<_>>()
        .join("; ")
}

fn extract_captions(payload: &Value, out_subs: &mut Vec<ResolvedSubtitle>) {
    let arr = payload
        .pointer("/data/captions")
        .or_else(|| payload.pointer("/data/list"))
        .or_else(|| payload.get("captions"))
        .and_then(|v| v.as_array());
    let Some(items) = arr else {
        return;
    };
    for c in items {
        let Some(url) = c.get("url").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) else {
            continue;
        };
        let lang = c
            .get("lan")
            .or_else(|| c.get("lanName"))
            .or_else(|| c.get("lang"))
            .and_then(|v| v.as_str())
            .unwrap_or("en")
            .to_string();
        let label = c
            .get("lanName")
            .or_else(|| c.get("label"))
            .and_then(|v| v.as_str())
            .unwrap_or(&lang)
            .to_string();
        out_subs.push(ResolvedSubtitle {
            provider: "MovieBox".to_string(),
            url: url.to_string(),
            language: lang,
            label,
            referer: Some(MOVIEBOX_REFERER.to_string()),
            user_agent: Some(MOVIEBOX_USER_AGENT.to_string()),
            cookie: None,
        });
    }
}

pub fn title_similarity_score(query: &str, candidate: &str) -> i32 {
    let q_norm = normalize_title(query);
    let c_norm = normalize_title(candidate);
    if q_norm.is_empty() || c_norm.is_empty() {
        return 0;
    }
    if q_norm == c_norm {
        return 100;
    }
    if c_norm.contains(&q_norm) || q_norm.contains(&c_norm) {
        return 75;
    }
    let q_words: HashSet<&str> = q_norm.split_whitespace().collect();
    let c_words: HashSet<&str> = c_norm.split_whitespace().collect();
    let overlap = q_words.intersection(&c_words).count() as i32;
    let total = q_words.len().max(c_words.len()).max(1) as i32;
    (overlap * 70) / total
}

pub fn normalize_title(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn urlencoding_simple(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}
