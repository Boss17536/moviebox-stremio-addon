use crate::cache::{CacheStore, RegisteredTarget};
use crate::config::AppConfig;
use crate::providers::moviebox::MOVIEBOX_USER_AGENT;
use crate::security::{now_unix_secs, sanitize_url_for_log, TokenError, TokenKind, TokenSigner};
use anyhow::{anyhow, Result};
use axum::body::Body;
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::Response;
use bytes::{Bytes, BytesMut};
use dashmap::{DashMap, DashSet};
use futures_util::StreamExt;
use regex::Regex;
use std::collections::{HashMap, VecDeque};
use std::io;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{watch, Mutex, Semaphore};
use tracing::{debug, warn};
use url::Url;

pub struct ProxyManager {
    pub config: Arc<AppConfig>,
    pub cache: Arc<CacheStore>,
    pub signer: TokenSigner,
    pub stream_client: reqwest::Client,
    sessions: DashMap<String, Arc<StreamSession>>,
    session_locks: DashMap<String, Arc<Mutex<()>>>,
    host_max_range: DashMap<String, Arc<AtomicUsize>>,
    host_semaphores: DashMap<String, Arc<Semaphore>>,
    no_head_hosts: DashSet<String>,
}

struct UpstreamProbe {
    final_url: String,
    total_size: u64,
    mime_type: String,
}

enum ChunkSlot {
    Fetching { epoch: u64 },
    Ready(Bytes),
    Failed(String),
}

struct RingState {
    cursor_chunk: u64,
    seek_epoch: u64,
    chunks: HashMap<u64, ChunkSlot>,
    lru_order: VecDeque<u64>,
}

pub struct StreamSession {
    id: String,
    target: RegisteredTarget,
    probe: UpstreamProbe,
    chunk_size: usize,
    max_chunks: usize,
    prefetch_workers: usize,
    client: reqwest::Client,
    ring: Mutex<RingState>,
    state_tx: watch::Sender<u64>,
    _state_keepalive: watch::Receiver<u64>,
    epoch_tx: watch::Sender<u64>,
    _epoch_keepalive: watch::Receiver<u64>,
    worker_sem: Arc<Semaphore>,
    host_sem: Arc<Semaphore>,
    head_cache: Mutex<Option<Bytes>>,
    tail_cache: Mutex<Option<(u64, Bytes)>>,
    head_prefetch_bytes: usize,
    tail_prefetch_bytes: usize,
    last_activity: AtomicU64,
    active_readers: AtomicUsize,
    max_upstream_range: Arc<AtomicUsize>,
}

impl ProxyManager {
    pub fn new(
        config: Arc<AppConfig>,
        cache: Arc<CacheStore>,
        signer: TokenSigner,
        stream_client: reqwest::Client,
    ) -> Arc<Self> {
        let mgr = Arc::new(Self {
            config,
            cache,
            signer,
            stream_client,
            sessions: DashMap::new(),
            session_locks: DashMap::new(),
            host_max_range: DashMap::new(),
            host_semaphores: DashMap::new(),
            no_head_hosts: DashSet::new(),
        });
        mgr.spawn_reaper();
        mgr
    }

    fn spawn_reaper(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(5));
            loop {
                ticker.tick().await;
                let Some(mgr) = weak.upgrade() else { break };
                mgr.reap_idle_sessions().await;
            }
        });
    }

    pub async fn reap_idle_sessions(&self) {
        let now = now_unix_secs();
        let timeout = self.config.idle_timeout_secs;
        let mut to_remove = Vec::new();
        for item in self.sessions.iter() {
            let s = item.value();
            let idle_for = now.saturating_sub(s.last_activity.load(Ordering::Relaxed));
            if s.active_readers.load(Ordering::Acquire) == 0 && idle_for >= timeout {
                to_remove.push(item.key().clone());
            }
        }
        for key in to_remove {
            let if_target_id = key.clone();
            if let Some((_, sess)) = self.sessions.remove(&key) {
                let _ = sess.epoch_tx.send(u64::MAX);
                let mut ring = sess.ring.lock().await;
                ring.chunks.clear();
                ring.lru_order.clear();
                *sess.head_cache.lock().await = None;
                *sess.tail_cache.lock().await = None;
                self.session_locks.remove(&if_target_id);
                debug!("Evicted idle stream session {}", sess.id);
            }
        }
    }

    pub fn active_session_count(&self) -> usize {
        self.sessions.len()
    }

    pub async fn get_session_buffer_bytes(&self, target_id: &str) -> usize {
        if let Some(s) = self.sessions.get(target_id) {
            let ring = s.ring.lock().await;
            ring.chunks
                .values()
                .map(|c| match c {
                    ChunkSlot::Ready(b) => b.len(),
                    _ => 0,
                })
                .sum()
        } else {
            0
        }
    }

    fn verify_and_resolve(
        &self,
        token: &str,
        kind: TokenKind,
    ) -> Result<RegisteredTarget, Response> {
        let claims = match self.signer.verify(token, kind) {
            Ok(c) => c,
            Err(TokenError::InvalidSignature) | Err(TokenError::WrongKind) => {
                return Err(error_response(StatusCode::FORBIDDEN, "Forbidden"));
            }
            Err(TokenError::Malformed) | Err(TokenError::Expired) => {
                return Err(error_response(StatusCode::UNAUTHORIZED, "Unauthorized"));
            }
        };

        self.cache
            .get_target(&claims.target_id)
            .ok_or_else(|| error_response(StatusCode::NOT_FOUND, "Stream expired or unknown"))
    }

    pub async fn handle_play(
        &self,
        method: Method,
        token: &str,
        headers: &HeaderMap,
        public_base: &str,
    ) -> Response {
        let target = match self.verify_and_resolve(token, TokenKind::Play) {
            Ok(t) => t,
            Err(resp) => return resp,
        };

        if target.is_dash {
            return self.handle_dash_manifest(&target, public_base).await;
        }

        let session = match self.get_or_create_session(&target).await {
            Ok(s) => s,
            Err(e) => {
                warn!("Upstream probe failed for {}: {e}", sanitize_url_for_log(&target.upstream_url));
                return error_response(StatusCode::BAD_GATEWAY, "Upstream probe failed");
            }
        };

        session.touch();
        let total = session.probe.total_size;
        let mime = session.probe.mime_type.clone();

        if total == 0 {
            return self.passthrough_unknown_size(&target, headers).await;
        }

        let range_hdr = headers
            .get(header::RANGE)
            .and_then(|v| v.to_str().ok());

        let (status, start, end) = match parse_http_range(range_hdr, total) {
            Ok(Some((s, e))) => (StatusCode::PARTIAL_CONTENT, s, e),
            Ok(None) => (StatusCode::OK, 0, total - 1),
            Err(()) => {
                return Response::builder()
                    .status(StatusCode::RANGE_NOT_SATISFIABLE)
                    .header(header::CONTENT_RANGE, format!("bytes */{total}"))
                    .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
                    .body(Body::empty())
                    .unwrap();
            }
        };

        let content_len = end - start + 1;
        let mut builder = Response::builder()
            .status(status)
            .header(header::CONTENT_TYPE, mime)
            .header(header::ACCEPT_RANGES, "bytes")
            .header(header::CONTENT_LENGTH, content_len.to_string())
            .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
            .header(
                header::ACCESS_CONTROL_EXPOSE_HEADERS,
                "Content-Length, Content-Range, Accept-Ranges",
            )
            .header(header::CACHE_CONTROL, "no-store");

        if status == StatusCode::PARTIAL_CONTENT {
            builder = builder.header(
                header::CONTENT_RANGE,
                format!("bytes {start}-{end}/{total}"),
            );
        }

        if method == Method::HEAD {
            return builder.body(Body::empty()).unwrap();
        }

        let stream = stream_session_range(session, start, end);
        builder.body(Body::from_stream(stream)).unwrap()
    }

    pub async fn handle_subtitle(&self, token: &str) -> Response {
        let target = match self.verify_and_resolve(token, TokenKind::Sub) {
            Ok(t) => t,
            Err(resp) => return resp,
        };

        match fetch_upstream_bytes_with_retry(&self.stream_client, &target, &target.upstream_url, None).await {
            Ok((bytes, upstream_ct)) => {
                let ct = upstream_ct.unwrap_or_else(|| target.mime_type.clone());
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, ct)
                    .header(header::CONTENT_LENGTH, bytes.len().to_string())
                    .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
                    .header(header::CACHE_CONTROL, "public, max-age=1800")
                    .body(Body::from(bytes))
                    .unwrap()
            }
            Err(e) => {
                warn!("Subtitle fetch failed for {}: {e}", sanitize_url_for_log(&target.upstream_url));
                error_response(StatusCode::BAD_GATEWAY, "Subtitle upstream error")
            }
        }
    }

    pub async fn handle_dash_asset(&self, token: &str, subpath: Option<&str>, headers: &HeaderMap) -> Response {
        let target = match self.verify_and_resolve(token, TokenKind::DashAsset) {
            Ok(t) => t,
            Err(resp) => return resp,
        };

        let upstream_url = match resolve_safe_dash_subpath(&target, subpath) {
            Ok(u) => u,
            Err(_) => return error_response(StatusCode::FORBIDDEN, "Invalid DASH asset path"),
        };

        let range_hdr = headers.get(header::RANGE).and_then(|v| v.to_str().ok());
        match fetch_upstream_bytes_with_retry(&self.stream_client, &target, &upstream_url, range_hdr).await {
            Ok((bytes, upstream_ct)) => {
                let status = if range_hdr.is_some() {
                    StatusCode::PARTIAL_CONTENT
                } else {
                    StatusCode::OK
                };
                let ct = upstream_ct.unwrap_or_else(|| "video/iso.segment".to_string());
                Response::builder()
                    .status(status)
                    .header(header::CONTENT_TYPE, ct)
                    .header(header::CONTENT_LENGTH, bytes.len().to_string())
                    .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
                    .body(Body::from(bytes))
                    .unwrap()
            }
            Err(_) => error_response(StatusCode::BAD_GATEWAY, "DASH segment upstream error"),
        }
    }

    async fn handle_dash_manifest(&self, target: &RegisteredTarget, public_base: &str) -> Response {
        let (bytes, _) = match fetch_upstream_bytes_with_retry(
            &self.stream_client,
            target,
            &target.upstream_url,
            None,
        )
        .await
        {
            Ok(v) => v,
            Err(e) => {
                warn!("DASH manifest fetch error for {}: {e}", sanitize_url_for_log(&target.upstream_url));
                return error_response(StatusCode::BAD_GATEWAY, "DASH manifest upstream error");
            }
        };

        let mpd_text = String::from_utf8_lossy(&bytes).to_string();
        let rewritten = self.rewrite_mpd_manifest(&mpd_text, target, public_base);

        Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/dash+xml")
            .header(header::CONTENT_LENGTH, rewritten.len().to_string())
            .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
            .header(header::CACHE_CONTROL, "no-store")
            .body(Body::from(rewritten))
            .unwrap()
    }

    fn rewrite_mpd_manifest(
        &self,
        mpd: &str,
        parent: &RegisteredTarget,
        public_base: &str,
    ) -> String {
        let base_dir = parent
            .upstream_url
            .rsplit_once('/')
            .map(|(dir, _)| format!("{dir}/"))
            .unwrap_or_else(|| parent.upstream_url.clone());

        let base_re = Regex::new(r"<BaseURL>([^<]+)</BaseURL>").unwrap();
        let mut replaced_any = false;

        let out = base_re.replace_all(mpd, |caps: &regex::Captures| {
            replaced_any = true;
            let raw_base = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            let resolved = Url::parse(&base_dir)
                .and_then(|u| u.join(raw_base))
                .map(|u| u.to_string())
                .unwrap_or_else(|_| base_dir.clone());
            let allowed_host = Url::parse(&resolved)
                .ok()
                .and_then(|u| u.host_str().map(|s| s.to_ascii_lowercase()))
                .unwrap_or_else(|| parent.allowed_host.clone());

            let asset_id = format!("{}_dash_{}", parent.id, rand::random::<u32>());
            self.cache.register_target(RegisteredTarget {
                id: asset_id.clone(),
                upstream_url: resolved,
                allowed_host,
                referer: parent.referer.clone(),
                user_agent: parent.user_agent.clone(),
                cookie: parent.cookie.clone(),
                mime_type: "video/iso.segment".to_string(),
                filename: None,
                is_dash: false,
                media_key: parent.media_key.clone(),
                season: parent.season,
                episode: parent.episode,
                expires_at: parent.expires_at,
                known_size: None,
            });
            let tok = self
                .signer
                .sign(TokenKind::DashAsset, &asset_id, self.config.stream_token_ttl_secs);
            format!(
                "<BaseURL>{}/dash/{tok}/</BaseURL>",
                public_base.trim_end_matches('/')
            )
        });

        if replaced_any {
            return out.into_owned();
        }

        let asset_id = format!("{}_dashbase", parent.id);
        self.cache.register_target(RegisteredTarget {
            id: asset_id.clone(),
            upstream_url: base_dir,
            allowed_host: parent.allowed_host.clone(),
            referer: parent.referer.clone(),
            user_agent: parent.user_agent.clone(),
            cookie: parent.cookie.clone(),
            mime_type: "video/iso.segment".to_string(),
            filename: None,
            is_dash: false,
            media_key: parent.media_key.clone(),
            season: parent.season,
            episode: parent.episode,
            expires_at: parent.expires_at,
            known_size: None,
        });
        let tok = self
            .signer
            .sign(TokenKind::DashAsset, &asset_id, self.config.stream_token_ttl_secs);
        let injected = format!(
            "<BaseURL>{}/dash/{tok}/</BaseURL>",
            public_base.trim_end_matches('/')
        );
        if let Some(pos) = mpd.find('>') {
            if mpd[..pos].contains("<MPD") {
                let mut res = String::with_capacity(mpd.len() + injected.len() + 4);
                res.push_str(&mpd[..=pos]);
                res.push_str(&injected);
                res.push_str(&mpd[pos + 1..]);
                return res;
            }
        }
        mpd.to_string()
    }

    /// Proactively warm up a registered target's session, initial chunks, and tail cues
    /// right when stream discovery completes so tapping Play starts instantaneously.
    pub async fn prewarm_target_id(&self, target_id: &str) {
        let Some(target) = self.cache.get_target(target_id) else {
            return;
        };
        if target.is_dash {
            return;
        }
        if let Err(e) = self.get_or_create_session(&target).await {
            debug!("Prewarm probe skipped for {target_id}: {e}");
        }
    }

    fn host_tuning(&self, host: &str, max_range_atomic: &AtomicUsize) -> (usize, usize, Arc<Semaphore>) {
        let learned = max_range_atomic.load(Ordering::Relaxed);
        let is_local = host == "127.0.0.1" || host == "localhost" || self.config.chunk_size_bytes <= 256 * 1024;
        let (chunk_size, workers, host_cap) = if is_local {
            (
                self.config.chunk_size_bytes.max(16 * 1024),
                self.config.prefetch_workers,
                self.config.prefetch_workers.saturating_add(2),
            )
        } else if host.ends_with(".workers.dev") || learned <= 512 * 1024 {
            (512 * 1024, self.config.prefetch_workers.clamp(6, 7), 7)
        } else if host.contains("pixeldrain.") {
            // Pixeldrain rate-limits >=8 concurrent range fetches with 403; 2MB x 4-5 yields ~1.9 MB/s reliably.
            (2 * 1024 * 1024, 4, 5)
        } else {
            // Fast range hosts (Dramachi, R2, GoogleUserContent): 2MB x 8 hits ~5.6 MB/s.
            (
                self.config.chunk_size_bytes.max(2 * 1024 * 1024),
                self.config.prefetch_workers.clamp(6, 10),
                self.config.prefetch_workers.clamp(6, 10) + 1,
            )
        };

        let host_sem = self
            .host_semaphores
            .entry(host.to_string())
            .or_insert_with(|| Arc::new(Semaphore::new(host_cap)))
            .clone();

        (chunk_size, workers, host_sem)
    }

    async fn get_or_create_session(&self, target: &RegisteredTarget) -> Result<Arc<StreamSession>> {
        if let Some(existing) = self.sessions.get(&target.id) {
            existing.touch();
            return Ok(existing.clone());
        }

        // Coalesce concurrent initial requests for the same target so only one upstream probe runs.
        let lock = self
            .session_locks
            .entry(target.id.clone())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone();
        let _guard = lock.lock().await;

        if let Some(existing) = self.sessions.get(&target.id) {
            existing.touch();
            return Ok(existing.clone());
        }

        let probe = probe_upstream(&self.stream_client, target, &self.no_head_hosts).await?;

        let host_key = Url::parse(&probe.final_url)
            .ok()
            .and_then(|u| u.host_str().map(|s| s.to_ascii_lowercase()))
            .unwrap_or_else(|| target.allowed_host.clone());

        let initial_max = if host_key.ends_with(".workers.dev") {
            512 * 1024
        } else {
            self.config.chunk_size_bytes.max(2 * 1024 * 1024)
        };
        let max_upstream_range = self
            .host_max_range
            .entry(host_key.clone())
            .or_insert_with(|| Arc::new(AtomicUsize::new(initial_max)))
            .clone();

        let (chunk_size, prefetch_workers, host_sem) = self.host_tuning(&host_key, &max_upstream_range);
        let max_chunks = (self.config.ring_buffer_bytes / chunk_size).max(1);
        let (epoch_tx, _epoch_keepalive) = watch::channel(0u64);
        let (state_tx, _state_keepalive) = watch::channel(0u64);

        let session = Arc::new(StreamSession {
            id: target.id.clone(),
            target: target.clone(),
            probe,
            chunk_size,
            max_chunks,
            prefetch_workers,
            client: self.stream_client.clone(),
            ring: Mutex::new(RingState {
                cursor_chunk: 0,
                seek_epoch: 0,
                chunks: HashMap::new(),
                lru_order: VecDeque::new(),
            }),
            state_tx,
            _state_keepalive,
            epoch_tx,
            _epoch_keepalive,
            worker_sem: Arc::new(Semaphore::new(prefetch_workers)),
            host_sem,
            head_cache: Mutex::new(None),
            tail_cache: Mutex::new(None),
            head_prefetch_bytes: self.config.head_prefetch_bytes.min(chunk_size),
            tail_prefetch_bytes: self.config.tail_prefetch_bytes,
            last_activity: AtomicU64::new(now_unix_secs()),
            active_readers: AtomicUsize::new(0),
            max_upstream_range,
        });

        let entry = self
            .sessions
            .entry(target.id.clone())
            .or_insert_with(|| session.clone());
        let created = entry.clone();
        drop(entry);
        created.spawn_initial_warmup().await;
        Ok(created)
    }

    async fn passthrough_unknown_size(&self, target: &RegisteredTarget, headers: &HeaderMap) -> Response {
        let range_hdr = headers.get(header::RANGE).and_then(|v| v.to_str().ok());
        match fetch_upstream_bytes_with_retry(&self.stream_client, target, &target.upstream_url, range_hdr).await {
            Ok((bytes, ct)) => Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, ct.unwrap_or_else(|| target.mime_type.clone()))
                .header(header::CONTENT_LENGTH, bytes.len().to_string())
                .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
                .body(Body::from(bytes))
                .unwrap(),
            Err(_) => error_response(StatusCode::BAD_GATEWAY, "Upstream stream error"),
        }
    }
}

impl StreamSession {
    fn touch(&self) {
        self.last_activity.store(now_unix_secs(), Ordering::Relaxed);
    }

    async fn spawn_initial_warmup(self: &Arc<Self>) {
        if self.probe.total_size == 0 {
            return;
        }
        // Kick off initial sequential chunks immediately via the ring workers (no duplicate Chunk 0 fetch!)
        let total_chunks = self.probe.total_size.div_ceil(self.chunk_size as u64);
        let warm_chunks = (self.prefetch_workers as u64).min(self.max_chunks as u64).min(3);
        if warm_chunks > 0 {
            let mut ring = self.ring.lock().await;
            self.schedule_lookahead(&mut ring, 0, warm_chunks, total_chunks);
        }
        let s2 = Arc::clone(self);
        tokio::spawn(async move {
            let _ = s2.ensure_tail_cached().await;
        });
    }

    async fn ensure_head_cached(self: &Arc<Self>) -> Option<Bytes> {
        {
            let guard = self.head_cache.lock().await;
            if let Some(ref b) = *guard {
                return Some(b.clone());
            }
        }
        let len = (self.head_prefetch_bytes as u64).min(self.probe.total_size);
        if len == 0 {
            return None;
        }
        let c0 = self.get_or_fetch_chunk(0).await.ok()?;
        let take = (len as usize).min(c0.len());
        let sliced = c0.slice(..take);
        let mut guard = self.head_cache.lock().await;
        *guard = Some(sliced.clone());
        Some(sliced)
    }

    async fn ensure_tail_cached(&self) -> Option<(u64, Bytes)> {
        {
            let guard = self.tail_cache.lock().await;
            if let Some(ref b) = *guard {
                return Some(b.clone());
            }
        }
        let total = self.probe.total_size;
        if total == 0 {
            return None;
        }
        let tail_len = (self.tail_prefetch_bytes as u64).min(total);
        let tail_start = total - tail_len;
        let _host_permit = self.host_sem.acquire().await.ok();
        let Ok(bytes) = fetch_chunk_exact_recovery(
            &self.client,
            &self.target,
            &self.probe.final_url,
            tail_start,
            total - 1,
            &self.max_upstream_range,
        )
        .await
        else {
            return None;
        };
        let mut guard = self.tail_cache.lock().await;
        let entry = (tail_start, bytes);
        *guard = Some(entry.clone());
        Some(entry)
    }

    /// Read `[start ..= end]` seamlessly from head cache, tail cache, or the bounded parallel ring buffer.
    pub async fn read_slice(self: &Arc<Self>, start: u64, end: u64) -> Result<Bytes> {
        self.touch();

        // 1. Fast path for header / moov-at-start reads
        if end < self.head_prefetch_bytes as u64 && end < self.probe.total_size {
            if let Some(head) = self.ensure_head_cached().await {
                let s = start as usize;
                let e = (end as usize) + 1;
                if e <= head.len() {
                    return Ok(head.slice(s..e));
                }
            }
        }

        // 2. Fast path for moov-at-end metadata reads (without disrupting sequential prefetch cursor)
        let tail_threshold = self.probe.total_size.saturating_sub(self.tail_prefetch_bytes as u64);
        if start >= tail_threshold && end < self.probe.total_size {
            if let Some((tail_start, tail_bytes)) = self.ensure_tail_cached().await {
                if start >= tail_start {
                    let s = (start - tail_start) as usize;
                    let e = (end - tail_start) as usize + 1;
                    if e <= tail_bytes.len() {
                        return Ok(tail_bytes.slice(s..e));
                    }
                }
            }
        }

        let chunk_idx = start / self.chunk_size as u64;
        let chunk_start = chunk_idx * self.chunk_size as u64;
        let in_chunk_start = (start - chunk_start) as usize;
        let chunk_end_abs = (chunk_start + self.chunk_size as u64 - 1).min(self.probe.total_size - 1);
        let slice_end_abs = end.min(chunk_end_abs);
        let in_chunk_end = (slice_end_abs - chunk_start) as usize + 1;

        let chunk_bytes = self.get_or_fetch_chunk(chunk_idx).await?;
        if in_chunk_end <= chunk_bytes.len() {
            Ok(chunk_bytes.slice(in_chunk_start..in_chunk_end))
        } else {
            Err(anyhow!("short upstream chunk {chunk_idx}"))
        }
    }

    async fn get_or_fetch_chunk(self: &Arc<Self>, chunk_idx: u64) -> Result<Bytes> {
        let total_chunks = self.probe.total_size.div_ceil(self.chunk_size as u64);
        let lookahead = (self.prefetch_workers as u64).min(self.max_chunks as u64);
        let mut state_rx = self.state_tx.subscribe();

        loop {
            state_rx.mark_unchanged();
            {
                let mut ring = self.ring.lock().await;

                if let Some(ChunkSlot::Ready(bytes)) = ring.chunks.get(&chunk_idx) {
                    let out = bytes.clone();
                    if chunk_idx > ring.cursor_chunk {
                        ring.cursor_chunk = chunk_idx;
                    }
                    self.schedule_lookahead(&mut ring, chunk_idx, lookahead, total_chunks);
                    return Ok(out);
                }
                if let Some(ChunkSlot::Failed(msg)) = ring.chunks.get(&chunk_idx) {
                    return Err(anyhow!("{msg}"));
                }

                // Detect out-of-window seek and pivot prefetch workers cleanly
                let window_lo = ring.cursor_chunk.saturating_sub(2);
                let window_hi = ring.cursor_chunk.saturating_add(self.max_chunks as u64);
                let is_seek_jump = chunk_idx < window_lo || chunk_idx > window_hi;
                if is_seek_jump {
                    ring.seek_epoch = ring.seek_epoch.saturating_add(1);
                    let new_epoch = ring.seek_epoch;
                    ring.cursor_chunk = chunk_idx;
                    ring.chunks.retain(|idx, slot| match slot {
                        ChunkSlot::Ready(_) => {
                            *idx >= chunk_idx.saturating_sub(1) && *idx <= chunk_idx + lookahead
                        }
                        ChunkSlot::Fetching { epoch } => *epoch == new_epoch,
                        ChunkSlot::Failed(_) => false,
                    });
                    let RingState { chunks, lru_order, .. } = &mut *ring;
                    lru_order.retain(|idx| chunks.contains_key(idx));
                    self.epoch_tx.send_replace(new_epoch);
                } else if chunk_idx > ring.cursor_chunk {
                    ring.cursor_chunk = chunk_idx;
                }

                self.schedule_lookahead(&mut ring, chunk_idx, lookahead, total_chunks);

                match ring.chunks.get(&chunk_idx) {
                    Some(ChunkSlot::Ready(bytes)) => return Ok(bytes.clone()),
                    Some(ChunkSlot::Failed(msg)) => return Err(anyhow!("{msg}")),
                    _ => {}
                }
            }
            if state_rx.changed().await.is_err() {
                return Err(anyhow!("stream session closed"));
            }
        }
    }

    fn schedule_lookahead(
        self: &Arc<Self>,
        ring: &mut RingState,
        chunk_idx: u64,
        lookahead: u64,
        total_chunks: u64,
    ) {
        let cur_epoch = ring.seek_epoch;
        let end_prefetch = (chunk_idx + lookahead).min(total_chunks);
        for c in chunk_idx..end_prefetch {
            let should_spawn = match ring.chunks.get(&c) {
                None => true,
                Some(ChunkSlot::Fetching { epoch }) => *epoch != cur_epoch,
                _ => false,
            };
            if should_spawn {
                if !ring.chunks.contains_key(&c) {
                    evict_if_full(ring, self.max_chunks, chunk_idx);
                }
                ring.chunks.insert(c, ChunkSlot::Fetching { epoch: cur_epoch });
                if !ring.lru_order.contains(&c) {
                    ring.lru_order.push_back(c);
                }
                self.spawn_chunk_worker(c, cur_epoch);
            }
        }
    }

    fn spawn_chunk_worker(self: &Arc<Self>, chunk_idx: u64, epoch: u64) {
        let session = Arc::clone(self);
        tokio::spawn(async move {
            let _permit = match session.worker_sem.acquire().await {
                Ok(p) => p,
                Err(_) => return,
            };
            let _host_permit = match session.host_sem.acquire().await {
                Ok(p) => p,
                Err(_) => return,
            };
            let mut epoch_rx = session.epoch_tx.subscribe();
            if *epoch_rx.borrow() != epoch {
                return;
            }

            let chunk_start = chunk_idx * session.chunk_size as u64;
            let chunk_end = (chunk_start + session.chunk_size as u64 - 1).min(session.probe.total_size - 1);
            let res = tokio::select! {
                r = fetch_chunk_exact_recovery(
                    &session.client,
                    &session.target,
                    &session.probe.final_url,
                    chunk_start,
                    chunk_end,
                    &session.max_upstream_range,
                ) => r,
                _ = async {
                    while epoch_rx.changed().await.is_ok() {
                        if *epoch_rx.borrow() != epoch {
                            break;
                        }
                    }
                } => {
                    return;
                }
            };

            let mut ring = session.ring.lock().await;
            if ring.seek_epoch != epoch && *epoch_rx.borrow() != ring.seek_epoch {
                return;
            }
            match res {
                Ok(bytes) => {
                    let anchor = ring.cursor_chunk;
                    if !ring.chunks.contains_key(&chunk_idx) {
                        evict_if_full(&mut ring, session.max_chunks, anchor);
                    }
                    ring.chunks.insert(chunk_idx, ChunkSlot::Ready(bytes));
                    if !ring.lru_order.contains(&chunk_idx) {
                        ring.lru_order.push_back(chunk_idx);
                    }
                }
                Err(e) => {
                    ring.chunks.insert(chunk_idx, ChunkSlot::Failed(e.to_string()));
                }
            }
            session.state_tx.send_modify(|v| *v = v.wrapping_add(1));
        });
    }
}

fn evict_if_full(ring: &mut RingState, max_chunks: usize, anchor: u64) {
    while ring.chunks.len() >= max_chunks {
        let victim = ring
            .chunks
            .keys()
            .copied()
            .filter(|k| *k != anchor)
            .max_by_key(|k| {
                if *k < anchor {
                    1_000_000 + (anchor - *k)
                } else {
                    *k - anchor
                }
            });
        if let Some(v) = victim {
            ring.chunks.remove(&v);
            ring.lru_order.retain(|x| *x != v);
        } else {
            break;
        }
    }
}

struct ReaderGuard(Arc<StreamSession>);
impl Drop for ReaderGuard {
    fn drop(&mut self) {
        self.0.active_readers.fetch_sub(1, Ordering::Release);
        self.0.touch();
    }
}

fn stream_session_range(
    session: Arc<StreamSession>,
    start: u64,
    end: u64,
) -> impl futures_util::Stream<Item = Result<Bytes, io::Error>> + Send + 'static {
    session.active_readers.fetch_add(1, Ordering::Acquire);
    let guard = ReaderGuard(Arc::clone(&session));
    let sub_step = (session.chunk_size as u64).min(256 * 1024);

    futures_util::stream::unfold((session, guard, start, end, sub_step), |(sess, guard, cur, end, step)| async move {
        if cur > end {
            return None;
        }
        let slice_end = (cur + step - 1).min(end);
        // Align slice_end to chunk boundary so read_slice never crosses chunks
        let chunk_sz = sess.chunk_size as u64;
        let chunk_boundary_end = ((cur / chunk_sz) + 1) * chunk_sz - 1;
        let aligned_end = slice_end.min(chunk_boundary_end).min(end);

        match sess.read_slice(cur, aligned_end).await {
            Ok(bytes) => {
                let next_cur = cur + bytes.len() as u64;
                Some((Ok(bytes), (sess, guard, next_cur, end, step)))
            }
            Err(e) => Some((
                Err(io::Error::new(io::ErrorKind::BrokenPipe, e.to_string())),
                (sess, guard, end + 1, end, step),
            )),
        }
    })
}

async fn probe_upstream(
    client: &reqwest::Client,
    target: &RegisteredTarget,
    no_head_hosts: &DashSet<String>,
) -> Result<UpstreamProbe> {
    if let Some(known) = target.known_size {
        if known > 0 && !target.is_dash {
            let ct = refine_mime_type(None, &target.mime_type, &target.upstream_url);
            return Ok(UpstreamProbe {
                final_url: target.upstream_url.clone(),
                total_size: known,
                mime_type: ct,
            });
        }
    }

    if !no_head_hosts.contains(&target.allowed_host) && !target.allowed_host.ends_with(".workers.dev") {
        let mut head_req = client.head(&target.upstream_url);
        head_req = apply_upstream_headers(head_req, target);
        if let Ok(resp) = head_req.send().await {
            let status = resp.status();
            if status.is_success() {
                let final_url = resp.url().to_string();
                let total_size = resp
                    .headers()
                    .get(header::CONTENT_LENGTH)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(0);
                let ct = refine_mime_type(
                    resp.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()),
                    &target.mime_type,
                    &final_url,
                );
                if total_size > 0 {
                    return Ok(UpstreamProbe {
                        final_url,
                        total_size,
                        mime_type: ct,
                    });
                }
            } else if status == StatusCode::FORBIDDEN || status == StatusCode::METHOD_NOT_ALLOWED {
                no_head_hosts.insert(target.allowed_host.clone());
            }
        }
    }

    // Fallback / default for workers.dev: single Range 0-0 GET probe
    let mut get_req = client
        .get(&target.upstream_url)
        .header(header::RANGE, "bytes=0-0");
    get_req = apply_upstream_headers(get_req, target);
    let resp = get_req.send().await?.error_for_status()?;
    let final_url = resp.url().to_string();
    let total_size = resp
        .headers()
        .get(header::CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|cr| cr.rsplit('/').next())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .or_else(|| {
            resp.headers()
                .get(header::CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse::<u64>().ok())
        })
        .unwrap_or(0);
    let ct = refine_mime_type(
        resp.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()),
        &target.mime_type,
        &final_url,
    );

    Ok(UpstreamProbe {
        final_url,
        total_size,
        mime_type: ct,
    })
}

async fn fetch_chunk_exact_recovery(
    client: &reqwest::Client,
    target: &RegisteredTarget,
    url: &str,
    start: u64,
    end: u64,
    max_upstream_range: &AtomicUsize,
) -> Result<Bytes> {
    let expected = (end - start + 1) as usize;
    let mut buf = BytesMut::with_capacity(expected);
    let mut attempts = 0u32;

    while buf.len() < expected {
        let before_len = buf.len();
        let cur_start = start + before_len as u64;
        let max_span = max_upstream_range.load(Ordering::Relaxed).max(64 * 1024) as u64;
        let sub_end = (cur_start + max_span - 1).min(end);
        let range_hdr = format!("bytes={cur_start}-{sub_end}");
        let mut req = client.get(url).header(header::RANGE, &range_hdr);
        req = apply_upstream_headers(req, target);

        let resp_res = req.send().await;
        match resp_res {
            Ok(resp) if resp.status() == StatusCode::PARTIAL_CONTENT || resp.status() == StatusCode::OK => {
                let status = resp.status();
                let is_full_200 = status == StatusCode::OK && cur_start > 0;
                if is_full_200 {
                    return Err(anyhow!("upstream ignored Range header during chunk recovery"));
                }
                let sub_expected = (sub_end - cur_start + 1) as usize;
                let target_len = (before_len + sub_expected).min(expected);
                let mut stream = resp.bytes_stream();
                while let Some(item) = stream.next().await {
                    match item {
                        Ok(chunk) => {
                            let need = target_len - buf.len();
                            if chunk.len() <= need {
                                buf.extend_from_slice(&chunk);
                            } else {
                                buf.extend_from_slice(&chunk[..need]);
                                break;
                            }
                            if buf.len() >= target_len {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
                if buf.len() >= expected {
                    break;
                }
                if buf.len() > before_len {
                    attempts = 0;
                    tokio::task::yield_now().await;
                    continue;
                }
                attempts += 1;
            }
            Ok(resp) => {
                let st = resp.status();
                let cur_span = (sub_end - cur_start + 1) as usize;
                // Adaptively step down Range span for CDNs/Workers that reject >512KiB single-range spans
                if (st == StatusCode::FORBIDDEN || st == StatusCode::PAYLOAD_TOO_LARGE)
                    && cur_span > 512 * 1024
                {
                    debug!("chunk fetch {range_hdr} -> {st}; stepping max_upstream_range down to 512KiB");
                    max_upstream_range.store(512 * 1024, Ordering::Relaxed);
                    continue;
                }
                if (st == StatusCode::FORBIDDEN || st == StatusCode::PAYLOAD_TOO_LARGE)
                    && cur_span > 256 * 1024
                {
                    debug!("chunk fetch {range_hdr} -> {st}; stepping max_upstream_range down to 256KiB");
                    max_upstream_range.store(256 * 1024, Ordering::Relaxed);
                    continue;
                }
                if (st == StatusCode::FORBIDDEN || st == StatusCode::PAYLOAD_TOO_LARGE)
                    && cur_span > 64 * 1024
                {
                    debug!("chunk fetch {range_hdr} -> {st}; stepping max_upstream_range down to 64KiB");
                    max_upstream_range.store(64 * 1024, Ordering::Relaxed);
                    continue;
                }
                debug!("chunk fetch {range_hdr} -> unexpected HTTP {st}");
                attempts += 1;
                if attempts >= 4 {
                    return Err(anyhow!("upstream chunk HTTP {st}"));
                }
            }
            Err(e) => {
                debug!("chunk fetch {range_hdr} -> transport err: {e}");
                attempts += 1;
                if attempts >= 4 {
                    return Err(anyhow!("upstream chunk transport error: {e}"));
                }
            }
        }

        if attempts >= 4 {
            return Err(anyhow!("exceeded chunk recovery retries at byte {cur_start}"));
        }
        let delay_ms = 100u64 * (1u64 << attempts.saturating_sub(1).min(3));
        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
    }

    Ok(buf.freeze())
}

async fn fetch_upstream_bytes_with_retry(
    client: &reqwest::Client,
    target: &RegisteredTarget,
    url: &str,
    range_hdr: Option<&str>,
) -> Result<(Bytes, Option<String>)> {
    let mut last_err = None;
    for attempt in 0..3u32 {
        let mut req = client.get(url);
        req = apply_upstream_headers(req, target);
        if let Some(r) = range_hdr {
            req = req.header(header::RANGE, r);
        }
        match req.send().await {
            Ok(resp) if resp.status().is_success() => {
                let st = resp.status();
                let ct = resp
                    .headers()
                    .get(header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .map(|s| s.to_string());
                match resp.bytes().await {
                    Ok(bytes) => {
                        debug!("bytes fetch range={range_hdr:?} -> HTTP {st} got={}B", bytes.len());
                        return Ok((bytes, ct));
                    }
                    Err(e) => {
                        debug!("bytes fetch range={range_hdr:?} -> body err: {e}");
                        last_err = Some(anyhow!("read body error: {e}"));
                    }
                }
            }
            Ok(resp) => {
                let st = resp.status();
                debug!("bytes fetch range={range_hdr:?} -> HTTP {st}");
                last_err = Some(anyhow!("upstream status {st}"));
            }
            Err(e) => {
                debug!("bytes fetch range={range_hdr:?} -> transport err: {e}");
                last_err = Some(anyhow!("upstream transport error: {e}"));
            }
        }
        tokio::time::sleep(Duration::from_millis(80 * (attempt as u64 + 1))).await;
    }
    Err(last_err.unwrap_or_else(|| anyhow!("upstream request failed")))
}

fn apply_upstream_headers(
    mut req: reqwest::RequestBuilder,
    target: &RegisteredTarget,
) -> reqwest::RequestBuilder {
    let ua = target
        .user_agent
        .as_deref()
        .unwrap_or(MOVIEBOX_USER_AGENT);
    req = req.header(header::USER_AGENT, ua);
    if let Some(ref referer) = target.referer {
        req = req.header(header::REFERER, referer);
    }
    if let Some(ref cookie) = target.cookie {
        if !cookie.is_empty() {
            req = req.header(header::COOKIE, cookie);
        }
    }
    req
}

fn refine_mime_type(upstream_ct: Option<&str>, fallback: &str, url: &str) -> String {
    if let Some(ct) = upstream_ct {
        let lower = ct.to_ascii_lowercase();
        if !lower.contains("octet-stream") && !lower.is_empty() {
            return ct.to_string();
        }
    }
    let lower_url = url.to_ascii_lowercase();
    if lower_url.contains(".mkv") {
        "video/x-matroska".to_string()
    } else if lower_url.contains(".mpd") {
        "application/dash+xml".to_string()
    } else if lower_url.contains(".webm") {
        "video/webm".to_string()
    } else if fallback.is_empty() {
        "video/mp4".to_string()
    } else {
        fallback.to_string()
    }
}

pub fn parse_http_range(range_header: Option<&str>, total_size: u64) -> Result<Option<(u64, u64)>, ()> {
    let Some(raw) = range_header else {
        return Ok(None);
    };
    let raw = raw.trim();
    let Some(spec) = raw.strip_prefix("bytes=") else {
        return Err(());
    };
    let first = spec.split(',').next().unwrap_or("").trim();
    let Some((s_str, e_str)) = first.split_once('-') else {
        return Err(());
    };

    if total_size == 0 {
        return Err(());
    }

    if s_str.is_empty() {
        // Suffix byte range: bytes=-500
        let suffix: u64 = e_str.parse().map_err(|_| ())?;
        if suffix == 0 {
            return Err(());
        }
        let start = total_size.saturating_sub(suffix);
        return Ok(Some((start, total_size - 1)));
    }

    let start: u64 = s_str.parse().map_err(|_| ())?;
    if start >= total_size {
        return Err(());
    }
    let end = if e_str.is_empty() {
        total_size - 1
    } else {
        let parsed_end: u64 = e_str.parse().map_err(|_| ())?;
        if parsed_end < start {
            return Err(());
        }
        parsed_end.min(total_size - 1)
    };
    Ok(Some((start, end)))
}

fn resolve_safe_dash_subpath(target: &RegisteredTarget, subpath: Option<&str>) -> Result<String> {
    let Some(sp) = subpath.filter(|s| !s.is_empty()) else {
        return Ok(target.upstream_url.clone());
    };
    if sp.contains("..") || sp.contains('\\') || sp.contains("://") || sp.contains('@') || sp.starts_with('/') {
        return Err(anyhow!("unsafe dash subpath"));
    }
    let base = Url::parse(&target.upstream_url)?;
    let joined = base.join(sp)?;
    let joined_host = joined.host_str().map(|s| s.to_ascii_lowercase()).unwrap_or_default();
    if joined_host != target.allowed_host {
        return Err(anyhow!("dash host escape blocked"));
    }
    Ok(joined.to_string())
}

fn error_response(status: StatusCode, msg: &str) -> Response {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .body(Body::from(msg.to_string()))
        .unwrap()
}

pub fn infer_public_base(headers: &HeaderMap, configured_base: Option<&str>) -> String {
    if let Some(b) = configured_base.filter(|s| !s.is_empty()) {
        return b.trim_end_matches('/').to_string();
    }
    let proto = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("http");
    let host = headers
        .get("x-forwarded-host")
        .or_else(|| headers.get(header::HOST))
        .and_then(|v| v.to_str().ok())
        .unwrap_or("127.0.0.1:7000");
    format!("{proto}://{host}")
}

pub fn cors_preflight_response() -> Response {
    Response::builder()
        .status(StatusCode::NO_CONTENT)
        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"))
        .header(header::ACCESS_CONTROL_ALLOW_METHODS, HeaderValue::from_static("GET, HEAD, OPTIONS"))
        .header(header::ACCESS_CONTROL_ALLOW_HEADERS, HeaderValue::from_static("Range, Content-Type"))
        .header(
            header::ACCESS_CONTROL_EXPOSE_HEADERS,
            HeaderValue::from_static("Content-Length, Content-Range, Accept-Ranges"),
        )
        .body(Body::empty())
        .unwrap()
}
