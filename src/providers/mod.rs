pub mod cinemeta;
pub mod dramachi;
pub mod fourkhdhub;
pub mod moviebox;
pub mod ranking;

use crate::cache::{
    CacheStore, CachedImdbMeta, CachedStreamBundle, RegisteredTarget, ResolvedStream,
    ResolvedSubtitle,
};
use crate::config::AppConfig;
use crate::providers::cinemeta::{resolve_imdb_meta, StremioContentId};
use crate::providers::dramachi::DramachiClient;
use crate::providers::fourkhdhub::FourKhdHubClient;
use crate::providers::moviebox::MovieBoxClient;
use crate::providers::ranking::{
    filter_preferred_hindi_streams, format_stremio_stream, is_english_subtitle,
    rank_streams_with_cap, StremioStream, StremioSubtitle,
};
use crate::security::{now_unix_secs, TokenKind, TokenSigner};
use anyhow::Result;
use dashmap::{DashMap, DashSet};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use tracing::{debug, info, warn};
use url::Url;

pub struct ProviderHub {
    pub config: Arc<AppConfig>,
    pub cache: Arc<CacheStore>,
    pub signer: TokenSigner,
    pub api_client: reqwest::Client,
    pub moviebox: MovieBoxClient,
    pub dramachi: DramachiClient,
    pub fourkhdhub: FourKhdHubClient,
    prewarm_inflight: DashSet<String>,
    bundle_locks: DashMap<String, Arc<Mutex<()>>>,
}

impl ProviderHub {
    pub fn new(
        config: Arc<AppConfig>,
        cache: Arc<CacheStore>,
        signer: TokenSigner,
        api_client: reqwest::Client,
    ) -> Self {
        let moviebox = MovieBoxClient::new(
            api_client.clone(),
            config.moviebox_hosts.clone(),
            config.hedge_delay_ms,
            cache.clone(),
        );
        let dramachi = DramachiClient::new(
            api_client.clone(),
            config.dramachi_url.clone(),
            cache.clone(),
        );
        let fourkhdhub = FourKhdHubClient::new(
            api_client.clone(),
            config.fourkhdhub_url.clone(),
            cache.clone(),
        );
        Self {
            config,
            cache,
            signer,
            api_client,
            moviebox,
            dramachi,
            fourkhdhub,
            prewarm_inflight: DashSet::new(),
            bundle_locks: DashMap::new(),
        }
    }

    pub async fn resolve_streams_for_stremio(
        self: &Arc<Self>,
        content: &StremioContentId,
        base_url: &str,
    ) -> Result<(Vec<StremioStream>, bool)> {
        let (streams, cache_hit, _) = self.resolve_streams_with_top_target(content, base_url).await?;
        Ok((streams, cache_hit))
    }

    pub async fn resolve_streams_with_top_target(
        self: &Arc<Self>,
        content: &StremioContentId,
        base_url: &str,
    ) -> Result<(Vec<StremioStream>, bool, Option<String>)> {
        let (bundle, cache_hit) = self.resolve_bundle(content).await?;
        let ranked = filter_preferred_hindi_streams(
            rank_streams_with_cap(
                bundle.streams,
                &self.config.preferred_audio,
                self.config.max_file_size_bytes,
            ),
            self.config.hindi_only,
        );

        let mut out = Vec::with_capacity(ranked.len());
        let mut top_target_id: Option<String> = None;
        for stream in ranked {
            let (target_id, play_url) = self.register_and_sign_stream(&stream, content, base_url);
            if top_target_id.is_none() && !stream.is_dash {
                top_target_id = Some(target_id);
            }
            out.push(format_stremio_stream(&stream, play_url, cache_hit));
        }

        if let Some(next_ep) = content.next_episode() {
            self.trigger_next_episode_prewarm(next_ep);
        }

        Ok((out, cache_hit, top_target_id))
    }

    pub async fn resolve_subtitles_for_stremio(
        self: &Arc<Self>,
        content: &StremioContentId,
        base_url: &str,
    ) -> Result<Vec<StremioSubtitle>> {
        let (bundle, _) = self.resolve_bundle(content).await?;
        let mut out = Vec::with_capacity(bundle.subtitles.len());
        for (idx, sub) in bundle.subtitles.iter().enumerate() {
            if self.config.english_subtitles_only && !is_english_subtitle(&sub.language) {
                continue;
            }
            let sub_url = self.register_and_sign_subtitle(sub, base_url);
            out.push(StremioSubtitle {
                id: format!("mb-sub-{idx}"),
                url: sub_url,
                lang: sub.language.clone(),
            });
        }
        Ok(out)
    }

    pub async fn resolve_bundle(&self, content: &StremioContentId) -> Result<(CachedStreamBundle, bool)> {
        let cache_key = content.cache_key();
        if let Some(cached) = self.cache.get_streams(&cache_key) {
            return Ok((cached, true));
        }

        // Coalesce concurrent requests (e.g. background prewarm + user click on S01E05)
        let lock = self
            .bundle_locks
            .entry(cache_key.clone())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone();
        let _guard = lock.lock().await;

        if let Some(cached) = self.cache.get_streams(&cache_key) {
            return Ok((cached, true));
        }

        let meta = resolve_imdb_meta(
            &self.api_client,
            &self.cache,
            &self.config.cinemeta_base_url,
            content,
        )
        .await?;

        let (streams, subtitles) = self.query_all_providers(&meta, content).await;
        let bundle = CachedStreamBundle {
            cache_key,
            streams,
            subtitles,
            expires_at: now_unix_secs().saturating_add(self.config.stream_cache_ttl_secs),
        };
        if !bundle.streams.is_empty() {
            self.cache.put_streams(&bundle);
        }
        Ok((bundle, false))
    }

    async fn query_all_providers(
        &self,
        meta: &CachedImdbMeta,
        content: &StremioContentId,
    ) -> (Vec<ResolvedStream>, Vec<ResolvedSubtitle>) {
        const PROVIDER_TIMEOUT: Duration = Duration::from_secs(7);

        let mb_fut = async {
            let t0 = Instant::now();
            let res = tokio::time::timeout(PROVIDER_TIMEOUT, async {
                match self.moviebox.resolve_match(meta).await {
                    Ok(m) => self
                        .moviebox
                        .fetch_streams_and_subs(&m, content.season, content.episode)
                        .await
                        .unwrap_or_default(),
                    Err(e) => {
                        debug!("MovieBox miss for {}: {e}", meta.imdb_id);
                        (Vec::new(), Vec::new())
                    }
                }
            })
            .await;
            match res {
                Ok(out) => {
                    debug!("MovieBox resolved {} streams in {}ms", out.0.len(), t0.elapsed().as_millis());
                    out
                }
                Err(_) => {
                    warn!("MovieBox timed out after {}ms for {}", t0.elapsed().as_millis(), meta.imdb_id);
                    (Vec::new(), Vec::new())
                }
            }
        };

        let dr_fut = async {
            if !self.config.enable_dramachi {
                return Vec::new();
            }
            let t0 = Instant::now();
            let res = tokio::time::timeout(PROVIDER_TIMEOUT, async {
                match self.dramachi.resolve_match(meta).await {
                    Ok(m) => self
                        .dramachi
                        .fetch_streams(&m, content.season, content.episode, self.config.hindi_only)
                        .await
                        .unwrap_or_default(),
                    Err(e) => {
                        debug!("Dramachi miss for {}: {e}", meta.imdb_id);
                        Vec::new()
                    }
                }
            })
            .await;
            match res {
                Ok(out) => {
                    debug!("Dramachi resolved {} streams in {}ms", out.len(), t0.elapsed().as_millis());
                    out
                }
                Err(_) => {
                    warn!("Dramachi timed out after {}ms for {}", t0.elapsed().as_millis(), meta.imdb_id);
                    Vec::new()
                }
            }
        };

        let hd_fut = async {
            if !self.config.enable_fourkhdhub {
                return Vec::new();
            }
            let t0 = Instant::now();
            let res = tokio::time::timeout(PROVIDER_TIMEOUT, async {
                match self.fourkhdhub.resolve_match(meta).await {
                    Ok(m) => self
                        .fourkhdhub
                        .fetch_streams(&m, content.season, content.episode, self.config.hindi_only)
                        .await
                        .unwrap_or_default(),
                    Err(e) => {
                        debug!("4KHDHub miss for {}: {e}", meta.imdb_id);
                        Vec::new()
                    }
                }
            })
            .await;
            match res {
                Ok(out) => {
                    debug!("4KHDHub resolved {} streams in {}ms", out.len(), t0.elapsed().as_millis());
                    out
                }
                Err(_) => {
                    warn!("4KHDHub timed out after {}ms for {}", t0.elapsed().as_millis(), meta.imdb_id);
                    Vec::new()
                }
            }
        };

        let t_all = Instant::now();
        let ((mb_streams, mb_subs), dr_streams, hd_streams) = tokio::join!(mb_fut, dr_fut, hd_fut);
        info!(
            "Providers for {}: mb={} dr={} 4kh={} ({}ms)",
            content.cache_key(),
            mb_streams.len(),
            dr_streams.len(),
            hd_streams.len(),
            t_all.elapsed().as_millis()
        );
        let mut streams = mb_streams;
        streams.extend(dr_streams);
        streams.extend(hd_streams);
        (streams, mb_subs)
    }

    pub fn trigger_next_episode_prewarm(self: &Arc<Self>, next: StremioContentId) {
        let key = next.cache_key();
        if self.cache.get_streams(&key).is_some() || !self.prewarm_inflight.insert(key.clone()) {
            return;
        }
        let hub = Arc::clone(self);
        tokio::spawn(async move {
            let res = hub.resolve_bundle(&next).await;
            if let Err(e) = res {
                warn!("Prewarm failed for {key}: {e}");
            } else {
                debug!("Prewarmed next episode {key}");
            }
            hub.prewarm_inflight.remove(&key);
        });
    }

    fn register_and_sign_stream(
        &self,
        stream: &ResolvedStream,
        content: &StremioContentId,
        base_url: &str,
    ) -> (String, String) {
        let target_id = stable_target_id("play", &stream.url, stream.cookie.as_deref());
        let allowed_host = Url::parse(&stream.url)
            .ok()
            .and_then(|u| u.host_str().map(|s| s.to_ascii_lowercase()))
            .unwrap_or_default();

        let mime_type = if stream.is_dash {
            "application/dash+xml".to_string()
        } else if stream.format.eq_ignore_ascii_case("MKV") || stream.url.to_ascii_lowercase().contains(".mkv") {
            "video/x-matroska".to_string()
        } else {
            "video/mp4".to_string()
        };

        let target = RegisteredTarget {
            id: target_id.clone(),
            upstream_url: stream.url.clone(),
            allowed_host,
            referer: stream.referer.clone(),
            user_agent: stream.user_agent.clone(),
            cookie: stream.cookie.clone(),
            mime_type,
            filename: stream.filename.clone(),
            is_dash: stream.is_dash,
            media_key: Some(content.imdb_id.clone()),
            season: content.season,
            episode: content.episode,
            expires_at: now_unix_secs().saturating_add(self.config.stream_token_ttl_secs),
            known_size: stream.known_size,
        };
        self.cache.register_target(target);

        let token = self
            .signer
            .sign(TokenKind::Play, &target_id, self.config.stream_token_ttl_secs);
        (target_id, format!("{}/play/{token}", base_url.trim_end_matches('/')))
    }

    fn register_and_sign_subtitle(&self, sub: &ResolvedSubtitle, base_url: &str) -> String {
        let target_id = stable_target_id("sub", &sub.url, sub.cookie.as_deref());
        let allowed_host = Url::parse(&sub.url)
            .ok()
            .and_then(|u| u.host_str().map(|s| s.to_ascii_lowercase()))
            .unwrap_or_default();
        let mime_type = if sub.url.to_ascii_lowercase().contains(".vtt") {
            "text/vtt; charset=utf-8".to_string()
        } else {
            "application/x-subrip; charset=utf-8".to_string()
        };

        let target = RegisteredTarget {
            id: target_id.clone(),
            upstream_url: sub.url.clone(),
            allowed_host,
            referer: sub.referer.clone(),
            user_agent: sub.user_agent.clone(),
            cookie: sub.cookie.clone(),
            mime_type,
            filename: None,
            is_dash: false,
            media_key: None,
            season: None,
            episode: None,
            expires_at: now_unix_secs().saturating_add(self.config.stream_token_ttl_secs),
            known_size: None,
        };
        self.cache.register_target(target);

        let token = self
            .signer
            .sign(TokenKind::Sub, &target_id, self.config.stream_token_ttl_secs);
        format!("{}/sub/{token}", base_url.trim_end_matches('/'))
    }
}

pub fn stable_target_id(prefix: &str, url: &str, cookie: Option<&str>) -> String {
    let mut hasher = Sha256::new();
    hasher.update(prefix.as_bytes());
    hasher.update(b":");
    hasher.update(url.as_bytes());
    if let Some(c) = cookie {
        hasher.update(b":");
        hasher.update(c.as_bytes());
    }
    let hex_digest = hex::encode(hasher.finalize());
    format!("{prefix}_{}", &hex_digest[..24])
}
