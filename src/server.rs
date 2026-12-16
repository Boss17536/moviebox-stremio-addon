use crate::cache::CacheStore;
use crate::config::AppConfig;
use crate::providers::cinemeta::StremioContentId;
use crate::providers::ranking::{StremioStream, StremioSubtitle};
use crate::providers::ProviderHub;
use crate::proxy::{cors_preflight_response, infer_public_base, ProxyManager};
use crate::security::{constant_time_secret_eq, sanitize_path_for_log, TokenKind};
use axum::extract::{Path, Request, State};
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Json, Response};
use axum::routing::get;
use axum::Router;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Instant;
use tower_http::cors::{Any, CorsLayer};
use tracing::{info, warn};

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<AppConfig>,
    pub cache: Arc<CacheStore>,
    pub hub: Arc<ProviderHub>,
    pub proxy: Arc<ProxyManager>,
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
        .expose_headers([
            header::CONTENT_LENGTH,
            header::CONTENT_RANGE,
            header::ACCEPT_RANGES,
        ]);

    let log_state = Arc::clone(&state);

    Router::new()
        .route("/{secret}/manifest.json", get(get_manifest))
        .route("/{secret}/stream/{media_type}/{id}", get(get_streams))
        .route("/{secret}/subtitles/{media_type}/{id}", get(get_subtitles))
        .route(
            "/{secret}/subtitles/{media_type}/{id}/{extra}",
            get(get_subtitles_with_extra),
        )
        .route("/{secret}/health", get(get_health))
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
        .fallback(not_found_handler)
        .layer(middleware::from_fn_with_state(log_state, sanitized_access_log))
        .layer(cors)
        .with_state(state)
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

async fn not_found_handler() -> StatusCode {
    StatusCode::NOT_FOUND
}

async fn get_manifest(
    State(state): State<Arc<AppState>>,
    Path(secret): Path<String>,
) -> Result<Response, StatusCode> {
    verify_secret_path(&secret, &state)?;
    let manifest = StremioManifest {
        id: "org.personal.moviebox.stremio".to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        name: "MovieBox Private Debrid".to_string(),
        description: "Personal high-speed MovieBox / Dramachi / 4KHDHub addon with parallel HTTP Range prefetching for LG webOS & Stremio."
            .to_string(),
        resources: vec!["stream".to_string(), "subtitles".to_string()],
        types: vec!["movie".to_string(), "series".to_string()],
        id_prefixes: vec!["tt".to_string()],
        catalogs: vec![],
        behavior_hints: serde_json::json!({
            "configurable": false,
            "configurationRequired": false
        }),
    };
    Ok((
        StatusCode::OK,
        [(header::CACHE_CONTROL, "public, max-age=300")],
        Json(manifest),
    )
        .into_response())
}

async fn get_streams(
    State(state): State<Arc<AppState>>,
    Path((secret, media_type, raw_id)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    verify_secret_path(&secret, &state)?;
    let Ok(content) = StremioContentId::parse(&media_type, &raw_id) else {
        return Ok(Json(StreamsResponse { streams: vec![] }).into_response());
    };
    let base_url = infer_public_base(&headers, state.config.public_base_url.as_deref());
    match state.hub.resolve_streams_with_top_target(&content, &base_url).await {
        Ok((streams, _cache_hit, top_target_id)) => {
            if state.config.prewarm_top_stream {
                if let Some(tid) = top_target_id {
                    let proxy = Arc::clone(&state.proxy);
                    tokio::spawn(async move {
                        proxy.prewarm_target_id(&tid).await;
                    });
                }
            }
            Ok((
                StatusCode::OK,
                [(header::CACHE_CONTROL, "public, max-age=120")],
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
    let hosts: Vec<serde_json::Value> = state
        .hub
        .moviebox
        .host_metrics()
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
        .collect();
    Ok(Json(serde_json::json!({
        "status": "ok",
        "activeSessions": state.proxy.active_session_count(),
        "movieboxHosts": hosts
    }))
    .into_response())
}

async fn play_handler(
    State(state): State<Arc<AppState>>,
    method: Method,
    Path(token): Path<String>,
    headers: HeaderMap,
) -> Response {
    if method == Method::GET {
        if let Ok(claims) = state.hub.signer.verify(&token, TokenKind::Play) {
            if let Some(target) = state.cache.get_target(&claims.target_id) {
                if let (Some(imdb), Some(s), Some(e)) = (target.media_key, target.season, target.episode) {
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
    state.proxy.handle_subtitle(&token).await
}

async fn dash_root_handler(
    State(state): State<Arc<AppState>>,
    Path(token): Path<String>,
    headers: HeaderMap,
) -> Response {
    state.proxy.handle_dash_asset(&token, None, &headers).await
}

async fn dash_subpath_handler(
    State(state): State<Arc<AppState>>,
    Path((token, subpath)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    state
        .proxy
        .handle_dash_asset(&token, Some(&subpath), &headers)
        .await
}
