use crate::cache::CacheStore;
use crate::config::AppConfig;
use crate::providers::cinemeta::StremioContentId;
use crate::providers::ranking::{StremioStream, StremioSubtitle};
use crate::providers::ProviderHub;
use crate::proxy::{cors_preflight_response, infer_public_base, ProxyManager};
use crate::security::{constant_time_secret_eq, now_unix_secs, sanitize_path_for_log, TokenKind};
use crate::user_config::UserConfig;
use axum::extract::{Path, Request, State};
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Json, Redirect, Response};
use axum::routing::get;
use axum::Router;
use dashmap::DashMap;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Instant;
use tower_http::cors::{Any, CorsLayer};
use tracing::{info, warn};

const CONFIGURE_HTML: &str = include_str!("configure.html");

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<AppConfig>,
    pub cache: Arc<CacheStore>,
    pub hub: Arc<ProviderHub>,
    pub proxy: Arc<ProxyManager>,
}

/// Lock-free per-IP fixed-window rate limiter used in PUBLIC_MODE=true.
#[derive(Clone)]
struct PublicRateLimiter {
    buckets: Arc<DashMap<String, (u64, u32)>>,
    max_rpm: u32,
}

impl PublicRateLimiter {
    fn new(max_rpm: u32) -> Self {
        Self {
            buckets: Arc::new(DashMap::new()),
            max_rpm: max_rpm.max(1),
        }
    }

    fn check(&self, headers: &HeaderMap) -> bool {
        let now_min = now_unix_secs() / 60;
        if self.buckets.len() > 4096 {
            self.buckets.retain(|_, (min, _)| *min >= now_min);
        }
        let ip = extract_client_ip(headers);
        let mut entry = self.buckets.entry(ip).or_insert((now_min, 0));
        if entry.0 != now_min {
            entry.0 = now_min;
            entry.1 = 1;
            true
        } else if entry.1 < self.max_rpm {
            entry.1 += 1;
            true
        } else {
            false
        }
    }
}

fn extract_client_ip(headers: &HeaderMap) -> String {
    if let Some(ip) = headers
        .get("cf-connecting-ip")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return ip.to_string();
    }
    if let Some(xff) = headers
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return xff.to_string();
    }
    if let Some(xri) = headers
        .get("x-real-ip")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return xri.to_string();
    }
    "unknown".to_string()
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StremioManifest {
    pub id: String,
    pub version: String,
    pub name: String,
    pub description: String,
    pub resources: Vec<String>,
    pub types: Vec<String>,
    pub id_prefixes: Vec<String>,
    pub catalogs: Vec<serde_json::Value>,
    pub behavior_hints: serde_json::Value,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct StreamsResponse {
    pub streams: Vec<StremioStream>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SubtitlesResponse {
    pub subtitles: Vec<StremioSubtitle>,
}

pub fn build_router(state: Arc<AppState>) -> Router {
    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods([Method::GET, Method::HEAD, Method::OPTIONS])
        .allow_headers(Any)
        .allow_private_network(true)
        .expose_headers([
            header::CONTENT_LENGTH,
            header::CONTENT_RANGE,
            header::ACCEPT_RANGES,
        ]);

    let log_state = Arc::clone(&state);
    let rate_limiter = PublicRateLimiter::new(state.config.public_rate_limit_rpm);
    let rl_state = (Arc::clone(&state), rate_limiter);

    Router::new()
        // Public routes (strictly gated on PUBLIC_MODE=true; 404 in private mode)
        .route("/", get(public_root))
        .route("/configure", get(public_configure))
        .route("/c/{cfg}/configure", get(public_configure_with_cfg))
        .route("/manifest.json", get(public_manifest))
        .route("/c/{cfg}/manifest.json", get(public_manifest_with_cfg))
        .route("/stream/{media_type}/{id}", get(public_streams))
        .route(
            "/stream/{media_type}/{id}/{extra}",
            get(public_streams_with_extra),
        )
        .route("/c/{cfg}/stream/{media_type}/{id}", get(public_streams_cfg))
        .route(
            "/c/{cfg}/stream/{media_type}/{id}/{extra}",
            get(public_streams_cfg_with_extra),
        )
        .route("/subtitles/{media_type}/{id}", get(public_subtitles))
        .route(
            "/subtitles/{media_type}/{id}/{extra}",
            get(public_subtitles_with_extra),
        )
        .route(
            "/c/{cfg}/subtitles/{media_type}/{id}",
            get(public_subtitles_cfg),
        )
        .route(
            "/c/{cfg}/subtitles/{media_type}/{id}/{extra}",
            get(public_subtitles_cfg_with_extra),
        )
        .route("/health", get(public_health))
        // Private authenticated routes (require valid SECRET_KEY)
        .route("/{secret}/configure", get(private_configure))
        .route("/{secret}/c/{cfg}/configure", get(private_configure_with_cfg))
        .route("/{secret}/manifest.json", get(get_manifest))
        .route("/{secret}/c/{cfg}/manifest.json", get(get_manifest_with_cfg))
        .route("/{secret}/stream/{media_type}/{id}", get(get_streams))
        .route(
            "/{secret}/stream/{media_type}/{id}/{extra}",
            get(get_streams_with_extra),
        )
        .route(
            "/{secret}/c/{cfg}/stream/{media_type}/{id}",
            get(get_streams_cfg),
        )
        .route(
            "/{secret}/c/{cfg}/stream/{media_type}/{id}/{extra}",
            get(get_streams_cfg_with_extra),
        )
        .route("/{secret}/subtitles/{media_type}/{id}", get(get_subtitles))
        .route(
            "/{secret}/subtitles/{media_type}/{id}/{extra}",
            get(get_subtitles_with_extra),
        )
        .route(
            "/{secret}/c/{cfg}/subtitles/{media_type}/{id}",
            get(get_subtitles_cfg),
        )
        .route(
            "/{secret}/c/{cfg}/subtitles/{media_type}/{id}/{extra}",
            get(get_subtitles_cfg_with_extra),
        )
        .route("/{secret}/health", get(get_health))
        // Proxy routes (hard 403 Forbidden whenever PUBLIC_MODE=true)
        .route(
            "/play/{token}",
            get(play_handler)
                .head(play_handler)
                .options(|| async { cors_preflight_response() }),
        )
        .route(
            "/sub/{token}",
            get(sub_handler).options(|| async { cors_preflight_response() }),
        )
        .route(
            "/dash/{token}",
            get(dash_root_handler).options(|| async { cors_preflight_response() }),
        )
        .route(
            "/dash/{token}/{*subpath}",
            get(dash_subpath_handler).options(|| async { cors_preflight_response() }),
        )
        .route(
            "/hls/{token}",
            get(hls_handler)
                .head(hls_handler)
                .options(|| async { cors_preflight_response() }),
        )
        .fallback(not_found_handler)
        .layer(middleware::from_fn_with_state(rl_state, public_rate_limit_mw))
        .layer(middleware::from_fn_with_state(log_state, sanitized_access_log))
        .layer(cors)
        .with_state(state)
}

async fn public_rate_limit_mw(
    State((state, limiter)): State<(Arc<AppState>, PublicRateLimiter)>,
    req: Request,
    next: Next,
) -> Response {
    if state.config.public_mode && req.method() != Method::OPTIONS {
        let path = req.uri().path();
        let is_health = path == "/health";
        if !is_health && !limiter.check(req.headers()) {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                [(header::RETRY_AFTER, "60")],
                "Rate limit exceeded. Try again shortly.",
            )
                .into_response();
        }
    }
    next.run(req).await
}

async fn sanitized_access_log(
    State(state): State<Arc<AppState>>,
    req: Request,
    next: Next,
) -> Response {
    let start = Instant::now();
    let method = req.method().clone();
    let safe_path = sanitize_path_for_log(req.uri().path(), &state.config.secret_key);
    let resp = next.run(req).await;
    let status = resp.status().as_u16();
    let elapsed_ms = start.elapsed().as_millis();
    info!("{method} {safe_path} -> {status} ({elapsed_ms}ms)");
    resp
}

fn verify_secret_path(provided: &str, state: &AppState) -> Result<(), StatusCode> {
    if constant_time_secret_eq(provided, &state.config.secret_key) {
        Ok(())
    } else {
        Err(StatusCode::NOT_FOUND)
    }
}

fn require_public_mode(state: &AppState) -> Result<(), StatusCode> {
    if state.config.public_mode {
        Ok(())
    } else {
        Err(StatusCode::NOT_FOUND)
    }
}

fn parse_user_cfg(raw: &str) -> Result<UserConfig, StatusCode> {
    UserConfig::decode_b64url(raw).map_err(|_| StatusCode::BAD_REQUEST)
}

async fn not_found_handler() -> StatusCode {
    StatusCode::NOT_FOUND
}

fn manifest_response(public_mode: bool) -> Response {
    let name = if public_mode {
        "MovieBox Stremio Addon"
    } else {
        "MovieBox Private Debrid"
    };
    let manifest = StremioManifest {
        id: "org.personal.moviebox.stremio".to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        name: name.to_string(),
        description: "⚡ Ultra-Fast Rust Stremio & Nuvio Addon | Configurable Audio, Quality & Providers | Netflix Auto-Failover (bingeGroup) | Auto-Healing Domains"
            .to_string(),
        resources: vec!["stream".to_string(), "subtitles".to_string()],
        types: vec!["movie".to_string(), "series".to_string()],
        id_prefixes: vec!["tt".to_string()],
        catalogs: vec![],
        behavior_hints: serde_json::json!({
            "configurable": true,
            "configurationRequired": false
        }),
    };
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-cache, no-store, must-revalidate")],
        Json(manifest),
    )
        .into_response()
}

// --- Public Mode Handlers ---

async fn public_root(State(state): State<Arc<AppState>>) -> Result<Response, StatusCode> {
    require_public_mode(&state)?;
    Ok(Redirect::temporary("/configure").into_response())
}

async fn public_configure(State(state): State<Arc<AppState>>) -> Result<Response, StatusCode> {
    require_public_mode(&state)?;
    Ok(Html(CONFIGURE_HTML).into_response())
}

async fn public_configure_with_cfg(
    State(state): State<Arc<AppState>>,
    Path(cfg_raw): Path<String>,
) -> Result<Response, StatusCode> {
    require_public_mode(&state)?;
    let _ = parse_user_cfg(&cfg_raw)?;
    Ok(Html(CONFIGURE_HTML).into_response())
}

async fn public_manifest(State(state): State<Arc<AppState>>) -> Result<Response, StatusCode> {
    require_public_mode(&state)?;
    Ok(manifest_response(true))
}

async fn public_manifest_with_cfg(
    State(state): State<Arc<AppState>>,
    Path(cfg_raw): Path<String>,
) -> Result<Response, StatusCode> {
    require_public_mode(&state)?;
    let _ = parse_user_cfg(&cfg_raw)?;
    Ok(manifest_response(true))
}

async fn public_streams(
    State(state): State<Arc<AppState>>,
    Path((media_type, raw_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    require_public_mode(&state)?;
    resolve_streams_inner(&state, &media_type, &raw_id, &headers, None).await
}

async fn public_streams_with_extra(
    State(state): State<Arc<AppState>>,
    Path((media_type, raw_id, _extra)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    require_public_mode(&state)?;
    resolve_streams_inner(&state, &media_type, &raw_id, &headers, None).await
}

async fn public_streams_cfg(
    State(state): State<Arc<AppState>>,
    Path((cfg_raw, media_type, raw_id)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    require_public_mode(&state)?;
    let cfg = parse_user_cfg(&cfg_raw)?;
    resolve_streams_inner(&state, &media_type, &raw_id, &headers, Some(&cfg)).await
}

async fn public_streams_cfg_with_extra(
    State(state): State<Arc<AppState>>,
    Path((cfg_raw, media_type, raw_id, _extra)): Path<(String, String, String, String)>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    require_public_mode(&state)?;
    let cfg = parse_user_cfg(&cfg_raw)?;
    resolve_streams_inner(&state, &media_type, &raw_id, &headers, Some(&cfg)).await
}

async fn public_subtitles(
    State(state): State<Arc<AppState>>,
    Path((media_type, raw_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    require_public_mode(&state)?;
    resolve_subtitles_inner(&state, &media_type, &raw_id, &headers).await
}

async fn public_subtitles_with_extra(
    State(state): State<Arc<AppState>>,
    Path((media_type, raw_id, _extra)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    require_public_mode(&state)?;
    resolve_subtitles_inner(&state, &media_type, &raw_id, &headers).await
}

async fn public_subtitles_cfg(
    State(state): State<Arc<AppState>>,
    Path((cfg_raw, media_type, raw_id)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    require_public_mode(&state)?;
    let _ = parse_user_cfg(&cfg_raw)?;
    resolve_subtitles_inner(&state, &media_type, &raw_id, &headers).await
}

async fn public_subtitles_cfg_with_extra(
    State(state): State<Arc<AppState>>,
    Path((cfg_raw, media_type, raw_id, _extra)): Path<(String, String, String, String)>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    require_public_mode(&state)?;
    let _ = parse_user_cfg(&cfg_raw)?;
    resolve_subtitles_inner(&state, &media_type, &raw_id, &headers).await
}

/// Stripped public health check: exposes zero internal hosts, errors, or provider telemetry.
async fn public_health(State(state): State<Arc<AppState>>) -> Result<Response, StatusCode> {
    require_public_mode(&state)?;
    Ok(Json(serde_json::json!({
        "status": "ok",
        "version": env!("CARGO_PKG_VERSION"),
        "publicMode": true
    }))
    .into_response())
}

// --- Private Authenticated Handlers ---

async fn private_configure(
    State(state): State<Arc<AppState>>,
    Path(secret): Path<String>,
) -> Result<Response, StatusCode> {
    verify_secret_path(&secret, &state)?;
    Ok(Html(CONFIGURE_HTML).into_response())
}

async fn private_configure_with_cfg(
    State(state): State<Arc<AppState>>,
    Path((secret, cfg_raw)): Path<(String, String)>,
) -> Result<Response, StatusCode> {
    verify_secret_path(&secret, &state)?;
    let _ = parse_user_cfg(&cfg_raw)?;
    Ok(Html(CONFIGURE_HTML).into_response())
}

async fn get_manifest(
    State(state): State<Arc<AppState>>,
    Path(secret): Path<String>,
) -> Result<Response, StatusCode> {
    verify_secret_path(&secret, &state)?;
    Ok(manifest_response(state.config.public_mode))
}

async fn get_manifest_with_cfg(
    State(state): State<Arc<AppState>>,
    Path((secret, cfg_raw)): Path<(String, String)>,
) -> Result<Response, StatusCode> {
    verify_secret_path(&secret, &state)?;
    let _ = parse_user_cfg(&cfg_raw)?;
    Ok(manifest_response(state.config.public_mode))
}

async fn get_streams(
    State(state): State<Arc<AppState>>,
    Path((secret, media_type, raw_id)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    verify_secret_path(&secret, &state)?;
    resolve_streams_inner(&state, &media_type, &raw_id, &headers, None).await
}

async fn get_streams_with_extra(
    State(state): State<Arc<AppState>>,
    Path((secret, media_type, raw_id, _extra)): Path<(String, String, String, String)>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    verify_secret_path(&secret, &state)?;
    resolve_streams_inner(&state, &media_type, &raw_id, &headers, None).await
}

async fn get_streams_cfg(
    State(state): State<Arc<AppState>>,
    Path((secret, cfg_raw, media_type, raw_id)): Path<(String, String, String, String)>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    verify_secret_path(&secret, &state)?;
    let cfg = parse_user_cfg(&cfg_raw)?;
    resolve_streams_inner(&state, &media_type, &raw_id, &headers, Some(&cfg)).await
}

async fn get_streams_cfg_with_extra(
    State(state): State<Arc<AppState>>,
    Path((secret, cfg_raw, media_type, raw_id, _extra)): Path<(
        String,
        String,
        String,
        String,
        String,
    )>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    verify_secret_path(&secret, &state)?;
    let cfg = parse_user_cfg(&cfg_raw)?;
    resolve_streams_inner(&state, &media_type, &raw_id, &headers, Some(&cfg)).await
}

async fn resolve_streams_inner(
    state: &AppState,
    media_type: &str,
    raw_id: &str,
    headers: &HeaderMap,
    user_cfg: Option<&UserConfig>,
) -> Result<Response, StatusCode> {
    let Ok(content) = StremioContentId::parse(media_type, raw_id) else {
        return Ok(Json(StreamsResponse { streams: vec![] }).into_response());
    };
    let base_url = infer_public_base(headers, state.config.public_base_url.as_deref());
    match state
        .hub
        .resolve_streams_with_config(&content, &base_url, user_cfg)
        .await
    {
        Ok((streams, _cache_hit, top_target_id)) => {
            if state.config.prewarm_top_stream && !state.config.direct_link_mode {
                if let Some(tid) = top_target_id {
                    let proxy = Arc::clone(&state.proxy);
                    tokio::spawn(async move {
                        proxy.prewarm_target_id(&tid).await;
                    });
                }
            }
            let cache_control = if streams.is_empty() {
                "no-store"
            } else {
                "public, max-age=300, stale-while-revalidate=900"
            };
            Ok((
                StatusCode::OK,
                [(header::CACHE_CONTROL, cache_control)],
                Json(StreamsResponse { streams }),
            )
                .into_response())
        }
        Err(e) => {
            warn!("Stream lookup failed for {}: {e}", content.cache_key());
            Ok(Json(StreamsResponse { streams: vec![] }).into_response())
        }
    }
}

async fn get_subtitles(
    State(state): State<Arc<AppState>>,
    Path((secret, media_type, raw_id)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    verify_secret_path(&secret, &state)?;
    resolve_subtitles_inner(&state, &media_type, &raw_id, &headers).await
}

async fn get_subtitles_with_extra(
    State(state): State<Arc<AppState>>,
    Path((secret, media_type, raw_id, _extra)): Path<(String, String, String, String)>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    verify_secret_path(&secret, &state)?;
    resolve_subtitles_inner(&state, &media_type, &raw_id, &headers).await
}

async fn get_subtitles_cfg(
    State(state): State<Arc<AppState>>,
    Path((secret, cfg_raw, media_type, raw_id)): Path<(String, String, String, String)>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    verify_secret_path(&secret, &state)?;
    let _ = parse_user_cfg(&cfg_raw)?;
    resolve_subtitles_inner(&state, &media_type, &raw_id, &headers).await
}

async fn get_subtitles_cfg_with_extra(
    State(state): State<Arc<AppState>>,
    Path((secret, cfg_raw, media_type, raw_id, _extra)): Path<(
        String,
        String,
        String,
        String,
        String,
    )>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    verify_secret_path(&secret, &state)?;
    let _ = parse_user_cfg(&cfg_raw)?;
    resolve_subtitles_inner(&state, &media_type, &raw_id, &headers).await
}

async fn resolve_subtitles_inner(
    state: &AppState,
    media_type: &str,
    raw_id: &str,
    headers: &HeaderMap,
) -> Result<Response, StatusCode> {
    let Ok(content) = StremioContentId::parse(media_type, raw_id) else {
        return Ok(Json(SubtitlesResponse { subtitles: vec![] }).into_response());
    };
    let base_url = infer_public_base(headers, state.config.public_base_url.as_deref());
    match state.hub.resolve_subtitles_for_stremio(&content, &base_url).await {
        Ok(subtitles) => Ok((
            StatusCode::OK,
            [(header::CACHE_CONTROL, "public, max-age=300")],
            Json(SubtitlesResponse { subtitles }),
        )
            .into_response()),
        Err(_) => Ok(Json(SubtitlesResponse { subtitles: vec![] }).into_response()),
    }
}

async fn get_health(
    State(state): State<Arc<AppState>>,
    Path(secret): Path<String>,
) -> Result<Response, StatusCode> {
    verify_secret_path(&secret, &state)?;
    if state.config.public_mode {
        return Ok(Json(serde_json::json!({
            "status": "ok",
            "version": env!("CARGO_PKG_VERSION"),
            "publicMode": true
        }))
        .into_response());
    }
    let map_hosts = |metrics: Vec<crate::host_pool::HostMetrics>| -> Vec<serde_json::Value> {
        metrics
            .into_iter()
            .map(|m| {
                serde_json::json!({
                    "host": m.base_url,
                    "ewmaMs": m.ewma_ms.round(),
                    "successes": m.successes,
                    "failures": m.failures,
                    "cooling": m.cooldown_until.is_some()
                })
            })
            .collect()
    };
    let mb_hosts = map_hosts(state.hub.moviebox.host_metrics());
    let fkh_hosts = map_hosts(state.hub.fourkhdhub.host_metrics());
    let aniwatch_hosts = map_hosts(state.hub.aniwatch.host_metrics());
    let consumet_hosts = map_hosts(state.hub.consumet.host_metrics());
    let providers = state.hub.metrics.snapshot_providers();
    let proxy_hosts = state.proxy.metrics.snapshot_proxy_hosts();
    Ok(Json(serde_json::json!({
        "status": "ok",
        "directLinkMode": state.config.direct_link_mode,
        "publicMode": state.config.public_mode,
        "remoteConfig": state.hub.remote_config.snapshot(),
        "activeSessions": state.proxy.active_session_count(),
        "hlsMaxConcurrentSegs": state.config.hls_max_concurrent_segs,
        "hlsAvailablePermits": state.proxy.hls_available_permits(),
        "softGraceMs": state.config.soft_grace_ms,
        "providerCooldownSecs": state.config.provider_cooldown_secs,
        "providers": providers,
        "proxyHosts": proxy_hosts,
        "movieboxHosts": mb_hosts,
        "fourkhdhubHosts": fkh_hosts,
        "aniwatchHosts": aniwatch_hosts,
        "consumetHosts": consumet_hosts,
    }))
    .into_response())
}

// --- Proxy Handlers (Hard 403 Forbidden in PUBLIC_MODE=true) ---

async fn play_handler(
    State(state): State<Arc<AppState>>,
    method: Method,
    Path(token): Path<String>,
    headers: HeaderMap,
) -> Response {
    if state.config.public_mode {
        return StatusCode::FORBIDDEN.into_response();
    }
    if method == Method::GET {
        if let Ok(claims) = state.hub.signer.verify(&token, TokenKind::Play) {
            if let Some(target) = state.cache.get_target(&claims.target_id) {
                if let (Some(imdb), Some(s), Some(e)) =
                    (target.media_key, target.season, target.episode)
                {
                    let next = StremioContentId {
                        media_type: "series".to_string(),
                        imdb_id: imdb,
                        season: Some(s),
                        episode: Some(e + 1),
                    };
                    state.hub.trigger_next_episode_prewarm(next);
                }
            }
        }
    }
    let public_base = infer_public_base(&headers, state.config.public_base_url.as_deref());
    state
        .proxy
        .handle_play(method, &token, &headers, &public_base)
        .await
}

async fn sub_handler(
    State(state): State<Arc<AppState>>,
    Path(token): Path<String>,
) -> Response {
    if state.config.public_mode {
        return StatusCode::FORBIDDEN.into_response();
    }
    state.proxy.handle_subtitle(&token).await
}

async fn dash_root_handler(
    State(state): State<Arc<AppState>>,
    Path(token): Path<String>,
    headers: HeaderMap,
) -> Response {
    if state.config.public_mode {
        return StatusCode::FORBIDDEN.into_response();
    }
    state.proxy.handle_dash_asset(&token, None, &headers).await
}

async fn dash_subpath_handler(
    State(state): State<Arc<AppState>>,
    Path((token, subpath)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    if state.config.public_mode {
        return StatusCode::FORBIDDEN.into_response();
    }
    state
        .proxy
        .handle_dash_asset(&token, Some(&subpath), &headers)
        .await
}

async fn hls_handler(
    State(state): State<Arc<AppState>>,
    method: Method,
    Path(token): Path<String>,
    headers: HeaderMap,
) -> Response {
    if state.config.public_mode {
        return StatusCode::FORBIDDEN.into_response();
    }
    let public_base = infer_public_base(&headers, state.config.public_base_url.as_deref());
    state
        .proxy
        .handle_hls_asset(method, &token, &headers, &public_base)
        .await
}
