use axum::body::Body;
use axum::http::{header, HeaderMap, Method, Request, StatusCode};
use axum::response::Json;
use axum::routing::{get, post};
use axum::Router;
use base64::{engine::general_purpose::STANDARD as B64_STD, Engine};
use http_body_util::BodyExt;
use moviebox_stremio_addon::cache::{CacheStore, ResolvedStream};
use moviebox_stremio_addon::config::AppConfig;
use moviebox_stremio_addon::host_pool::HostPool;
use moviebox_stremio_addon::providers::dramachi::{
    extract_leading_season_number, extract_season_rips, parse_episode_number, parse_stream_url,
    thumb_url,
};
use moviebox_stremio_addon::providers::fourkhdhub::{
    decode_greenmotors, extract_greenmotors_payload, normalize_mirror_url, rank_cdn_host,
    rot13_inplace, validate_playback_url,
};
use moviebox_stremio_addon::providers::moviebox::{
    hmac_md5_bytes, is_deprecated_placeholder, md5_hex, resolve_dash_manifest_from_cookie,
    sign_request,
};
use moviebox_stremio_addon::providers::ranking::{
    filter_preferred_hindi_streams, rank_streams, score_stream_for_webos,
};
use moviebox_stremio_addon::providers::ProviderHub;
use moviebox_stremio_addon::proxy::{parse_http_range, ProxyManager};
use moviebox_stremio_addon::security::{
    now_unix_secs, sanitize_path_for_log, sanitize_url_for_log, TokenKind, TokenSigner,
};
use moviebox_stremio_addon::server::{build_router, AppState};
use serde_json::Value;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tower::ServiceExt;

fn test_db_path(name: &str) -> std::path::PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!("mb_addon_test_{name}_{}.db", rand::random::<u64>()));
    p
}

fn build_test_app(secret: &str, mut cfg_mut: impl FnMut(&mut AppConfig)) -> (Router, Arc<AppState>, std::path::PathBuf) {
    let db_path = test_db_path("app");
    let mut cfg = AppConfig::for_test(secret, db_path.clone());
    cfg_mut(&mut cfg);
    let config = Arc::new(cfg);
    let cache = Arc::new(CacheStore::open(&config.sqlite_path).unwrap());
    let signer = TokenSigner::new(&config.secret_key, config.stream_signing_secret.as_deref());
    let api_client = HostPool::build_api_client();
    let stream_client = HostPool::build_stream_client();
    let hub = Arc::new(ProviderHub::new(
        Arc::clone(&config),
        Arc::clone(&cache),
        signer.clone(),
        api_client,
    ));
    let proxy = ProxyManager::new(
        Arc::clone(&config),
        Arc::clone(&cache),
        signer,
        stream_client,
    );
    let state = Arc::new(AppState {
        config,
        cache,
        hub,
        proxy,
    });
    let router = build_router(Arc::clone(&state));
    (router, state, db_path)
}

#[test]
fn test_moviebox_signing_and_dash_vectors() {
    assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
    assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
    assert_eq!(
        hex::encode(hmac_md5_bytes(b"Jefe", b"what do ya want for nothing?")),
        "750c783e6ab0b503eaa86e310a5db738"
    );

    let ts = 1_734_000_000_123u64;
    let body = r#"{"keyword":"Jawan","page":1,"perPage":15,"subjectType":0}"#;
    let h1 = sign_request(
        "post",
        "/wefeed-mobile-bff/subject-api/search/v2?z=9&a=1",
        Some(body),
        ts,
        42,
        "0123456789abcdef0123456789abcdef",
        "11111111-2222-3333-4444-555555555555",
    );
    let expected_tok = format!("1734000000123,{}", md5_hex(b"3210000004371"));
    assert_eq!(h1.x_client_token, expected_tok);
    assert!(h1.x_client_build.starts_with("173400000012300042."));
    assert_eq!(h1.x_client_build.len(), 19 + 32);
    assert!(h1.x_client_info.contains(r#""package_name":"com.community.oneroom""#));
    assert!(h1.x_client_info.contains(&h1.x_client_build));
    assert!(h1.x_tr_signature.starts_with("1734000000123|2|"));
    assert_eq!(h1.x_tr_signature.len(), 16 + 24);

    let h2 = sign_request(
        "POST",
        "/wefeed-mobile-bff/subject-api/search/v2?a=1&z=9",
        Some(body),
        ts,
        42,
        "0123456789abcdef0123456789abcdef",
        "11111111-2222-3333-4444-555555555555",
    );
    assert_eq!(h1.x_tr_signature, h2.x_tr_signature);

    // CloudFront-Policy DASH extraction
    let policy_json = r#"{"Statement":[{"Resource":"https://cdn.example.com/media/12345/dash/*"}]}"#;
    let policy_b64 = B64_STD.encode(policy_json.as_bytes());
    let cookie = format!("CloudFront-Policy={policy_b64}; CloudFront-Key-Pair-Id=K123");
    assert_eq!(
        resolve_dash_manifest_from_cookie(&cookie).as_deref(),
        Some("https://cdn.example.com/media/12345/dash/index.mpd")
    );

    assert!(is_deprecated_placeholder("https://cdn.aoneroom.com/notice.mp4"));
    assert!(is_deprecated_placeholder("https://macdn.aoneroom.com/v1/other/clip.mp4"));
    assert!(is_deprecated_placeholder("https://cdn.aoneroom.com/1c7de0bd3393702d9191801f15f88f8d.mp4"));
    assert!(!is_deprecated_placeholder("https://cdn.aoneroom.com/movies/real_1080p.mp4"));
}

#[test]
fn test_dramachi_4khdhub_and_ssrf_guard() {
    assert_eq!(
        thumb_url("poster_42.jpg"),
        "https://static.nodeobjects.com/thumbnail/poster_42.jpg"
    );
    let gf: Value = serde_json::json!({
        "hostInfo": { "host": "cdn7.nodeobjects.com" },
        "fileInfo": [{ "url": "videos/hindi_ep1.mp4" }]
    });
    assert_eq!(
        parse_stream_url(&gf).as_deref(),
        Some("https://cdn7.nodeobjects.com/cdn/videos/hindi_ep1.mp4")
    );

    // 5-stage GreenMotors payload
    let target = "https://hubcloud.dad/drive/abc123xyz";
    let b0 = B64_STD.encode(target.as_bytes());
    let json = format!(r#"{{"o":"{b0}"}}"#);
    let mut b1 = B64_STD.encode(json.as_bytes());
    rot13_inplace(&mut b1);
    let b2 = B64_STD.encode(b1.as_bytes());
    let payload = B64_STD.encode(b2.as_bytes());
    let html = format!("<script>s('o','{payload}',180*1000);</script>");
    assert_eq!(extract_greenmotors_payload(&html).as_deref(), Some(payload.as_str()));
    assert_eq!(decode_greenmotors(&payload).as_deref(), Some(target));

    let seasons_json: Value = serde_json::json!({
        "seasons": {
            "Season 01": {
                "versions": [
                    { "version_name": "Original", "rip": "Season 01", "audio_languages": [] },
                    { "version_name": "Dub", "rip": "Season 01 DUB", "audio_languages": ["Hindi"] }
                ]
            },
            "Season 04": {
                "versions": [
                    { "version_name": "Original", "rip": "Season 04", "audio_languages": [] }
                ]
            }
        }
    });
    assert_eq!(extract_leading_season_number("Season 04"), Some(4));
    assert_eq!(parse_episode_number("Attack on Titan S01E25"), Some(25));
    let rips = extract_season_rips(&seasons_json, Some(1));
    assert_eq!(rips.len(), 2);
    assert_eq!(rips[0].rip, "Season 01");
    assert_eq!(rips[1].rip, "Season 01 DUB");
    assert!(rips[1].is_hindi);

    assert_eq!(
        normalize_mirror_url("https://pixeldrain.dev/u/AbCdEf12").as_deref(),
        Some("https://pixeldrain.dev/api/file/AbCdEf12?download")
    );
    let pages_u = B64_STD.encode(b"https://pub.r2.dev/movie_hindi.mkv");
    assert_eq!(
        normalize_mirror_url(&format!("https://mirror.pages.dev/go?u={pages_u}")).as_deref(),
        Some("https://pub.r2.dev/movie_hindi.mkv")
    );

    assert!(validate_playback_url("https://pixel.hubcloud.foo/video.mkv"));
    assert!(!validate_playback_url("http://pixel.hubcloud.foo/video.mkv"));
    assert!(!validate_playback_url("https://localhost/secret"));
    assert!(!validate_playback_url("https://192.168.1.37/tv"));
    assert!(!validate_playback_url("https://172.16.50.7/internal"));
    assert!(!validate_playback_url("https://[::1]/loopback"));
    assert!(!validate_playback_url("https://cdn.example.com/archive.zip"));
    assert!(!validate_playback_url("https://cdn.example.com/login.php"));
    assert!(
        rank_cdn_host("https://pixel.hubcloud.dad/x")
            > rank_cdn_host("https://pixeldrain.dev/api/file/x")
    );
}

#[test]
fn test_hindi_dub_and_webos_codec_ranking() {
    let pref = vec!["hindi".to_string(), "en".to_string()];
    let s_eng_4k_av1 = ResolvedStream {
        provider: "4KHDHub".to_string(),
        url: "https://cdn.example.com/4k_av1.mkv".to_string(),
        format: "MKV".to_string(),
        codec: "AV1".to_string(),
        audio_codec: "DTS".to_string(),
        audio_language: "English".to_string(),
        is_hindi: false,
        is_dual_audio: false,
        height: 2160,
        file_size: Some(8_000_000_000),
        filename: None,
        referer: None,
        user_agent: None,
        cookie: None,
        resource_id: None,
        is_dash: false,
        cdn_rank: 90,
        known_size: None,
    };
    let s_hindi_1080_h264 = ResolvedStream {
        provider: "MovieBox".to_string(),
        url: "https://cdn.example.com/hindi_1080.mp4".to_string(),
        format: "MP4".to_string(),
        codec: "H.264".to_string(),
        audio_codec: "AAC".to_string(),
        audio_language: "Hindi".to_string(),
        is_hindi: true,
        is_dual_audio: false,
        height: 1080,
        file_size: Some(2_100_000_000),
        filename: None,
        referer: None,
        user_agent: None,
        cookie: None,
        resource_id: None,
        is_dash: false,
        cdn_rank: 95,
        known_size: None,
    };
    let s_dual_hindi_1080 = ResolvedStream {
        is_dual_audio: true,
        audio_language: "Hindi + Dual-Audio".to_string(),
        ..s_hindi_1080_h264.clone()
    };

    assert!(
        score_stream_for_webos(&s_dual_hindi_1080, &pref)
            > score_stream_for_webos(&s_hindi_1080_h264, &pref)
    );
    assert!(
        score_stream_for_webos(&s_hindi_1080_h264, &pref)
            > score_stream_for_webos(&s_eng_4k_av1, &pref)
    );

    let ranked = rank_streams(vec![s_eng_4k_av1.clone(), s_hindi_1080_h264.clone(), s_dual_hindi_1080], &pref);
    assert!(ranked[0].is_dual_audio && ranked[0].is_hindi);
    assert!(ranked[1].is_hindi);
    assert_eq!(ranked[2].codec, "AV1");

    // Hindi-only filters out non-Hindi streams when Hindi is present
    let filtered = filter_preferred_hindi_streams(ranked.clone(), true);
    assert_eq!(filtered.len(), 2);
    assert!(filtered.iter().all(|s| s.is_hindi));

    // When no Hindi stream exists, Hindi-only falls back gracefully so English/Original titles still play
    let fallback = filter_preferred_hindi_streams(vec![s_eng_4k_av1], true);
    assert_eq!(fallback.len(), 1);
}

#[test]
fn test_log_redaction_and_range_parser() {
    let secret = "super_secret_path_token_12345";
    assert_eq!(
        sanitize_path_for_log(&format!("/{secret}/manifest.json"), secret),
        "/[SECRET]/manifest.json"
    );
    assert_eq!(
        sanitize_path_for_log("/play/eyJmb28iOiJiYXIifQ.sig123", secret),
        "/play/[TOKEN]"
    );
    assert_eq!(
        sanitize_url_for_log("https://cdn.example.com/private/movie.mp4?Policy=abc&Signature=xyz"),
        "https://cdn.example.com/<redacted>"
    );

    assert_eq!(parse_http_range(Some("bytes=0-99"), 1000), Ok(Some((0, 99))));
    assert_eq!(parse_http_range(Some("bytes=900-"), 1000), Ok(Some((900, 999))));
    assert_eq!(parse_http_range(Some("bytes=-100"), 1000), Ok(Some((900, 999))));
    assert_eq!(parse_http_range(Some("bytes=1000-1050"), 1000), Err(()));
}

#[tokio::test]
async fn test_stremio_manifest_auth_caching_prewarm_and_cors() {
    let cinemeta_hits = Arc::new(AtomicUsize::new(0));
    let mb_hits = Arc::new(AtomicUsize::new(0));

    let cm_hits = Arc::clone(&cinemeta_hits);
    let mb_hits_c = Arc::clone(&mb_hits);

    let mock_app = Router::new()
        .route(
            "/meta/series/tt9999999.json",
            get(move || {
                let cm_hits = Arc::clone(&cm_hits);
                async move {
                    cm_hits.fetch_add(1, Ordering::SeqCst);
                    Json(serde_json::json!({
                        "meta": {
                            "name": "Sacred Test Show",
                            "releaseInfo": "2024",
                            "videos": [
                                { "season": 1, "episode": 1, "title": "Ep 1" },
                                { "season": 1, "episode": 2, "title": "Ep 2" }
                            ]
                        }
                    }))
                }
            }),
        )
        .route(
            "/wefeed-mobile-bff/user-api/visitor-login",
            post(|| async { Json(serde_json::json!({ "data": { "token": "jwt_mock_123" } })) }),
        )
        .route(
            "/wefeed-mobile-bff/subject-api/search/v2",
            post(|headers: HeaderMap| async move {
                assert!(headers.contains_key("x-tr-signature"));
                assert!(headers.contains_key("x-client-token"));
                assert!(headers.contains_key("x-client-build"));
                assert!(headers.contains_key("x-client-info"));
                assert_eq!(
                    headers.get("authorization").and_then(|v| v.to_str().ok()),
                    Some("Bearer jwt_mock_123")
                );
                Json(serde_json::json!({
                    "data": {
                        "items": [{
                            "subjectId": "sub_orig_100",
                            "title": "Sacred Test Show",
                            "releaseDate": "2024-05-01",
                            "subjectType": 2
                        }]
                    }
                }))
            }),
        )
        .route(
            "/wefeed-mobile-bff/subject-api/get",
            get(|| async {
                Json(serde_json::json!({
                    "data": {
                        "subject": {
                            "subjectId": "sub_orig_100",
                            "dubs": [
                                { "subjectId": "sub_hindi_200", "lanName": "Hindi" }
                            ]
                        }
                    }
                }))
            }),
        )
        .route(
            "/wefeed-mobile-bff/subject-api/play-info/v2",
            get(move |axum::extract::Query(q): axum::extract::Query<std::collections::HashMap<String, String>>| {
                let mb_hits_c = Arc::clone(&mb_hits_c);
                async move {
                    mb_hits_c.fetch_add(1, Ordering::SeqCst);
                    let sid = q.get("subjectId").map(|s| s.as_str()).unwrap_or("");
                    let ep = q.get("ep").map(|s| s.as_str()).unwrap_or("1");
                    let (url, res, size) = if sid == "sub_hindi_200" {
                        (format!("https://cdn.example.com/hindi_ep{ep}_1080p.mp4"), 1080, 1_500_000_000u64)
                    } else {
                        (format!("https://cdn.example.com/orig_ep{ep}_720p.mp4"), 720, 800_000_000u64)
                    };
                    Json(serde_json::json!({
                        "data": {
                            "streams": [{
                                "id": format!("res_{sid}_{ep}"),
                                "url": url,
                                "resolutions": res,
                                "size": size,
                                "format": "MP4",
                                "codecName": "H.264",
                                "audioCodec": "AAC",
                                "signCookie": "CloudFront-Signature=abc"
                            }],
                            "captions": [{
                                "url": format!("https://cdn.example.com/sub_{ep}_en.srt"),
                                "lan": "eng",
                                "lanName": "English"
                            }]
                        }
                    }))
                }
            }),
        )
        .route(
            "/wefeed-mobile-bff/subject-api/resource/v2",
            get(|| async { Json(serde_json::json!({ "data": { "streams": [] } })) }),
        )
        .route(
            "/wefeed-mobile-bff/subject-api/get-ext-captions",
            get(|| async { Json(serde_json::json!({ "data": { "list": [] } })) }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = listener.local_addr().unwrap();
    let mock_base = format!("http://{mock_addr}");
    let srv_handle = tokio::spawn(async move {
        axum::serve(listener, mock_app).await.unwrap();
    });

    let secret = "my_private_high_entropy_secret_key_999";
    let (router, state, db_path) = build_test_app(secret, |cfg| {
        cfg.cinemeta_base_url = mock_base.clone();
        cfg.moviebox_hosts = vec![mock_base.clone()];
        cfg.enable_dramachi = false;
        cfg.enable_fourkhdhub = false;
    });

    // 1. Unauthenticated / wrong secret requests rejected with 404
    let r_unauth = router
        .clone()
        .oneshot(Request::builder().uri("/manifest.json").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(r_unauth.status(), StatusCode::NOT_FOUND);

    let r_bad_sec = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/wrong_secret_key/manifest.json")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r_bad_sec.status(), StatusCode::NOT_FOUND);

    // 2. Authenticated manifest.json returns valid Stremio schema + CORS
    let r_man = router
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/{secret}/manifest.json"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r_man.status(), StatusCode::OK);
    assert_eq!(
        r_man.headers().get(header::ACCESS_CONTROL_ALLOW_ORIGIN).and_then(|v| v.to_str().ok()),
        Some("*")
    );
    let man_body = r_man.into_body().collect().await.unwrap().to_bytes();
    let man_json: Value = serde_json::from_slice(&man_body).unwrap();
    assert_eq!(man_json["id"], "org.personal.moviebox.stremio");
    assert_eq!(man_json["resources"], serde_json::json!(["stream", "subtitles"]));
    assert_eq!(man_json["types"], serde_json::json!(["movie", "series"]));
    assert_eq!(man_json["idPrefixes"], serde_json::json!(["tt"]));

    // 3. Stream lookup resolves Hindi dub #1 and emits signed /play/{token} URLs
    let r_stream = router
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/{secret}/stream/series/tt9999999:1:1.json"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r_stream.status(), StatusCode::OK);
    let stream_bytes = r_stream.into_body().collect().await.unwrap().to_bytes();
    let stream_json: Value = serde_json::from_slice(&stream_bytes).unwrap();
    let streams = stream_json["streams"].as_array().unwrap();
    assert_eq!(streams.len(), 2);
    assert!(streams[0]["name"].as_str().unwrap().contains("Hindi"));
    assert!(streams[0]["description"].is_string());
    assert!(!streams[0].as_object().unwrap().contains_key("title"));
    assert!(streams[0]["url"].as_str().unwrap().contains("/play/"));
    assert!(!streams[0]["url"].as_str().unwrap().contains("cdn.example.com"));
    assert!(streams[0]["behaviorHints"]["bingeGroup"].is_string());
    assert_eq!(streams[0]["behaviorHints"]["videoSize"], 1_500_000_000u64);

    // 4. Subtitles endpoint returns signed /sub/{token}
    let r_sub = router
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/{secret}/subtitles/series/tt9999999:1:1.json"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r_sub.status(), StatusCode::OK);
    let sub_bytes = r_sub.into_body().collect().await.unwrap().to_bytes();
    let sub_json: Value = serde_json::from_slice(&sub_bytes).unwrap();
    let subs = sub_json["subtitles"].as_array().unwrap();
    assert_eq!(subs.len(), 1);
    assert!(subs[0]["url"].as_str().unwrap().contains("/sub/"));

    // Wait briefly for background S01E02 predictive prewarm to finish
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(state.cache.get_streams("tt9999999:1:2").is_some());

    // 5. Shut down mock server -> cached E1 and prewarmed E2 must both resolve in-memory/SQLite with 0 upstream calls!
    srv_handle.abort();
    let hits_before = cinemeta_hits.load(Ordering::SeqCst) + mb_hits.load(Ordering::SeqCst);

    let r_cached_e2 = router
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/{secret}/stream/series/tt9999999:1:2.json"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r_cached_e2.status(), StatusCode::OK);
    let e2_body = r_cached_e2.into_body().collect().await.unwrap().to_bytes();
    let e2_json: Value = serde_json::from_slice(&e2_body).unwrap();
    assert_eq!(e2_json["streams"].as_array().unwrap().len(), 2);
    assert!(e2_json["streams"][0]["name"].as_str().unwrap().contains("⚡"));
    assert_eq!(
        cinemeta_hits.load(Ordering::SeqCst) + mb_hits.load(Ordering::SeqCst),
        hits_before
    );

    drop(state);
    let _ = std::fs::remove_file(db_path);
}

#[tokio::test]
async fn test_range_proxy_206_stitching_seek_recovery_and_token_security() {
    // Build deterministic 512 KiB media payload
    let total_size = 512 * 1024usize;
    let payload: Vec<u8> = (0..total_size)
        .map(|i| ((i.wrapping_mul(31).wrapping_add(i >> 8)) & 0xFF) as u8)
        .collect();
    let payload_arc = Arc::new(payload);
    let drop_once = Arc::new(AtomicUsize::new(0));

    // Raw TCP mock upstream server that enforces Referer/Cookie headers, handles HEAD + Range 206,
    // and intentionally drops the TCP connection midway on chunk #2 once to verify exact-byte recovery!
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_addr = listener.local_addr().unwrap();
    let p_clone = Arc::clone(&payload_arc);
    let drop_clone = Arc::clone(&drop_once);

    let upstream_task = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { break };
            let data = Arc::clone(&p_clone);
            let drop_flag = Arc::clone(&drop_clone);
            tokio::spawn(async move {
                let mut req_buf = [0u8; 4096];
                let Ok(n) = sock.read(&mut req_buf).await else { return };
                if n == 0 { return; }
                let req_str = String::from_utf8_lossy(&req_buf[..n]);
                let first_line = req_str.lines().next().unwrap_or("");
                let mut parts = first_line.split_whitespace();
                let method = parts.next().unwrap_or("");
                let path = parts.next().unwrap_or("");

                if path == "/video/test.mp4" {
                    // Verify server-side injected upstream headers
                    let has_ref = req_str.to_ascii_lowercase().contains("referer: https://sportslive.wine");
                    let has_cookie = req_str.to_ascii_lowercase().contains("cookie: cf_sig=ok");
                    if !has_ref || !has_cookie {
                        let _ = sock.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n").await;
                        return;
                    }

                    if method == "HEAD" {
                        let hdr = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nAccept-Ranges: bytes\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            data.len()
                        );
                        let _ = sock.write_all(hdr.as_bytes()).await;
                        return;
                    }

                    let range_val = req_str
                        .lines()
                        .find(|l| l.to_ascii_lowercase().starts_with("range:"))
                        .and_then(|l| l.split_once(':').map(|(_, v)| v.trim()));

                    if let Ok(Some((s, e))) = parse_http_range(range_val, data.len() as u64) {
                        let s_u = s as usize;
                        let e_u = e as usize;
                        let slice = &data[s_u..=e_u];
                        let hdr = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Type: video/mp4\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {s}-{e}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            data.len(),
                            slice.len()
                        );
                        let _ = sock.write_all(hdr.as_bytes()).await;

                        // Simulate mid-stream drop on the first request touching offset 131072
                        if s_u == 131_072 && drop_flag.fetch_add(1, Ordering::SeqCst) == 0 {
                            let _ = sock.write_all(&slice[..8192]).await;
                            let _ = sock.shutdown().await;
                            return;
                        }
                        let _ = sock.write_all(slice).await;
                    } else {
                        let hdr = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nAccept-Ranges: bytes\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            data.len()
                        );
                        let _ = sock.write_all(hdr.as_bytes()).await;
                        let _ = sock.write_all(&data).await;
                    }
                } else if path == "/dash/index.mpd" {
                    let mpd = format!(
                        "<MPD><Period><BaseURL>http://{upstream_addr}/dash/</BaseURL><AdaptationSet><SegmentTemplate media=\"seg_$Number$.m4s\"/></AdaptationSet></Period></MPD>"
                    );
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/dash+xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        mpd.len()
                    );
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    let _ = sock.write_all(mpd.as_bytes()).await;
                } else if path == "/dash/seg_1.m4s" {
                    let seg = b"DASH_SEG_1_PAYLOAD";
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: video/iso.segment\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        seg.len()
                    );
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    let _ = sock.write_all(seg).await;
                } else {
                    let _ = sock.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n").await;
                }
            });
        }
    });

    let secret = "private_range_proxy_test_secret_777";
    let (router, state, db_path) = build_test_app(secret, |cfg| {
        cfg.chunk_size_bytes = 64 * 1024;
        cfg.ring_buffer_bytes = 256 * 1024; // 4 chunks max
        cfg.prefetch_workers = 4;
        cfg.head_prefetch_bytes = 32 * 1024;
        cfg.tail_prefetch_bytes = 32 * 1024;
    });

    // Register MP4 target & DASH target server-side
    let mp4_target_id = "play_mock_mp4_1";
    state.cache.register_target(moviebox_stremio_addon::cache::RegisteredTarget {
        id: mp4_target_id.to_string(),
        upstream_url: format!("http://{upstream_addr}/video/test.mp4"),
        allowed_host: upstream_addr.ip().to_string(),
        referer: Some("https://sportslive.wine".to_string()),
        user_agent: Some("TestAgent/1.0".to_string()),
        cookie: Some("cf_sig=ok".to_string()),
        mime_type: "video/mp4".to_string(),
        filename: Some("test.mp4".to_string()),
        is_dash: false,
        media_key: None,
        season: None,
        episode: None,
        expires_at: now_unix_secs() + 3600,
        known_size: None,
    });
    let play_token = state.hub.signer.sign(TokenKind::Play, mp4_target_id, 3600);

    // 1. Invalid / Tampered / Expired / Wrong-Kind token rejection (401/403)
    let r_bad = router
        .clone()
        .oneshot(Request::builder().uri("/play/not_a_valid_token").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(r_bad.status(), StatusCode::UNAUTHORIZED);

    let (p_b64, sig_b64) = play_token.split_once('.').unwrap();
    let tampered_sig = format!("{p_b64}.AAAA{}", &sig_b64[4..]);
    let r_tamper = router
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/play/{tampered_sig}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r_tamper.status(), StatusCode::FORBIDDEN);

    let expired_token = state.hub.signer.sign_at(TokenKind::Play, mp4_target_id, 1_000_000);
    let r_exp = router
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/play/{expired_token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r_exp.status(), StatusCode::UNAUTHORIZED);

    let sub_tok = state.hub.signer.sign(TokenKind::Sub, mp4_target_id, 3600);
    let r_wrong_kind = router
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/play/{sub_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r_wrong_kind.status(), StatusCode::FORBIDDEN);

    // 2. HEAD /play/{token} returns 200 + Accept-Ranges + exact Content-Length
    let r_head = router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::HEAD)
                .uri(format!("/play/{play_token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r_head.status(), StatusCode::OK);
    assert_eq!(
        r_head.headers().get(header::ACCEPT_RANGES).and_then(|v| v.to_str().ok()),
        Some("bytes")
    );
    assert_eq!(
        r_head.headers().get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()),
        Some(total_size.to_string().as_str())
    );

    // 3. Multi-chunk Range 206 stitching + mid-stream TCP drop recovery (spans chunks 0, 1, 2, 3)
    let range_req_a = tokio::time::timeout(
        Duration::from_secs(5),
        router
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/play/{play_token}"))
                    .header(header::RANGE, "bytes=1000-220000")
                    .body(Body::empty())
                    .unwrap(),
            ),
    )
    .await
    .expect("step 3 headers timed out")
    .unwrap();
    assert_eq!(range_req_a.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        range_req_a.headers().get(header::CONTENT_RANGE).and_then(|v| v.to_str().ok()),
        Some(format!("bytes 1000-220000/{total_size}").as_str())
    );
    let body_a = tokio::time::timeout(Duration::from_secs(5), range_req_a.into_body().collect())
        .await
        .expect("step 3 body timed out")
        .unwrap()
        .to_bytes();
    assert_eq!(body_a.as_ref(), &payload_arc[1000..=220000]);
    assert!(drop_once.load(Ordering::SeqCst) >= 1, "should have recovered from intentional drop");

    // 4. Out-of-order seek handling: tail moov probe, far forward seek, backward seek
    for (s, e) in [(510_000usize, 524_287usize), (410_000, 460_000), (65_000, 140_000)] {
        let r_seek = tokio::time::timeout(
            Duration::from_secs(5),
            router
                .clone()
                .oneshot(
                    Request::builder()
                        .uri(format!("/play/{play_token}"))
                        .header(header::RANGE, format!("bytes={s}-{e}"))
                        .body(Body::empty())
                        .unwrap(),
                ),
        )
        .await
        .expect("step 4 seek headers timed out")
        .unwrap();
        assert_eq!(r_seek.status(), StatusCode::PARTIAL_CONTENT);
        let bytes = tokio::time::timeout(Duration::from_secs(5), r_seek.into_body().collect())
            .await
            .expect("step 4 seek body timed out")
            .unwrap()
            .to_bytes();
        assert_eq!(bytes.as_ref(), &payload_arc[s..=e]);
    }

    // Verify ring buffer stays strictly bounded below RING_BUFFER_BYTES
    assert!(state.proxy.get_session_buffer_bytes(mp4_target_id).await <= state.config.ring_buffer_bytes);

    // 5. DASH .mpd rewriting + path traversal / open-proxy prevention on /dash/{token}
    let dash_id = "play_mock_dash_1";
    state.cache.register_target(moviebox_stremio_addon::cache::RegisteredTarget {
        id: dash_id.to_string(),
        upstream_url: format!("http://{upstream_addr}/dash/index.mpd"),
        allowed_host: upstream_addr.ip().to_string(),
        referer: Some("https://sportslive.wine".to_string()),
        user_agent: Some("TestAgent/1.0".to_string()),
        cookie: Some("cf_sig=ok".to_string()),
        mime_type: "application/dash+xml".to_string(),
        filename: None,
        is_dash: true,
        media_key: None,
        season: None,
        episode: None,
        expires_at: now_unix_secs() + 3600,
        known_size: None,
    });
    let dash_token = state.hub.signer.sign(TokenKind::Play, dash_id, 3600);
    let r_mpd = router
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/play/{dash_token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r_mpd.status(), StatusCode::OK);
    let mpd_str = String::from_utf8(r_mpd.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap();
    assert!(mpd_str.contains("/dash/"));
    assert!(!mpd_str.contains(&format!("http://{upstream_addr}/dash/")));

    let seg_base = mpd_str
        .split("<BaseURL>")
        .nth(1)
        .unwrap()
        .split("</BaseURL>")
        .next()
        .unwrap();
    let dash_path = seg_base.split("/dash/").nth(1).unwrap().trim_end_matches('/');

    let r_seg = router
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/dash/{dash_path}/seg_1.m4s"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r_seg.status(), StatusCode::OK);
    assert_eq!(
        r_seg.into_body().collect().await.unwrap().to_bytes().as_ref(),
        b"DASH_SEG_1_PAYLOAD"
    );

    let r_traversal = router
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/dash/{dash_path}/..%2F..%2Fetc%2Fpasswd"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r_traversal.status(), StatusCode::FORBIDDEN);

    upstream_task.abort();
    drop(state);
    let _ = std::fs::remove_file(db_path);
}

#[tokio::test]
async fn test_hedged_host_pool_failover_and_idle_reap() {
    use std::sync::atomic::AtomicBool;
    let slow_host_hit = Arc::new(AtomicBool::new(false));
    let sh_c = Arc::clone(&slow_host_hit);

    let pool = HostPool::new(
        vec![
            "https://slow.example".to_string(),
            "https://fast.example".to_string(),
        ],
        40,
    );
    let picked = pool
        .execute_hedged(|host| {
            let sh = Arc::clone(&sh_c);
            async move {
                if host == "https://slow.example" {
                    sh.store(true, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    Ok::<_, (anyhow::Error, bool)>(host)
                } else {
                    Ok::<_, (anyhow::Error, bool)>(host)
                }
            }
        })
        .await
        .unwrap();
    assert!(slow_host_hit.load(Ordering::SeqCst));
    assert_eq!(picked, "https://fast.example");

    // Idle session teardown test (timeout = 0s)
    let db_path = test_db_path("reap");
    let mut cfg = AppConfig::for_test("reap_secret_token_12345", db_path.clone());
    cfg.idle_timeout_secs = 0;
    let config = Arc::new(cfg);
    let cache = Arc::new(CacheStore::open(&config.sqlite_path).unwrap());
    let signer = TokenSigner::new(&config.secret_key, None);
    let proxy = ProxyManager::new(
        Arc::clone(&config),
        Arc::clone(&cache),
        signer.clone(),
        HostPool::build_stream_client(),
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 1024];
                let _ = sock.read(&mut buf).await;
                let _ = sock
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Length: 1024\r\nConnection: close\r\n\r\n")
                    .await;
            });
        }
    });

    cache.register_target(moviebox_stremio_addon::cache::RegisteredTarget {
        id: "reap_t1".to_string(),
        upstream_url: format!("http://{addr}/clip.mp4"),
        allowed_host: addr.ip().to_string(),
        referer: None,
        user_agent: None,
        cookie: None,
        mime_type: "video/mp4".to_string(),
        filename: None,
        is_dash: false,
        media_key: None,
        season: None,
        episode: None,
        expires_at: now_unix_secs() + 300,
        known_size: None,
    });
    let tok = signer.sign(TokenKind::Play, "reap_t1", 300);
    let resp = proxy
        .handle_play(Method::HEAD, &tok, &HeaderMap::new(), "http://127.0.0.1:7000")
        .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(proxy.active_session_count(), 1);

    proxy.reap_idle_sessions().await;
    assert_eq!(proxy.active_session_count(), 0);

    srv.abort();
    drop(proxy);
    drop(cache);
    let _ = std::fs::remove_file(db_path);
}

#[tokio::test]
async fn test_zero_rtt_known_size_and_concurrent_probe_coalescing() {
    let head_hits = Arc::new(AtomicUsize::new(0));
    let range_hits = Arc::new(AtomicUsize::new(0));
    let payload: Vec<u8> = (0..(128 * 1024usize)).map(|i| (i & 0xFF) as u8).collect();
    let payload_arc = Arc::new(payload);

    let head_c = Arc::clone(&head_hits);
    let range_c = Arc::clone(&range_hits);
    let p_c = Arc::clone(&payload_arc);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let app = Router::new().route(
            "/media.mkv",
            axum::routing::get({
                let range_c = Arc::clone(&range_c);
                let p_c = Arc::clone(&p_c);
                move |headers: HeaderMap| {
                    let range_c = Arc::clone(&range_c);
                    let p_c = Arc::clone(&p_c);
                    async move {
                        range_c.fetch_add(1, Ordering::SeqCst);
                        let rh = headers.get(header::RANGE).and_then(|v| v.to_str().ok());
                        let (s, e) = parse_http_range(rh, p_c.len() as u64)
                            .unwrap()
                            .unwrap_or((0, p_c.len() as u64 - 1));
                        let slice = p_c[s as usize..=e as usize].to_vec();
                        (
                            StatusCode::PARTIAL_CONTENT,
                            [
                                (header::CONTENT_TYPE, "video/x-matroska".to_string()),
                                (header::CONTENT_RANGE, format!("bytes {s}-{e}/{}", p_c.len())),
                                (header::CONTENT_LENGTH, slice.len().to_string()),
                            ],
                            Body::from(slice),
                        )
                    }
                }
            })
            .head(move || {
                let head_c = Arc::clone(&head_c);
                async move {
                    head_c.fetch_add(1, Ordering::SeqCst);
                    (
                        StatusCode::OK,
                        [
                            (header::CONTENT_TYPE, "video/x-matroska"),
                            (header::CONTENT_LENGTH, "131072"),
                        ],
                        Body::empty(),
                    )
                }
            }),
        );
        axum::serve(listener, app).await.unwrap();
    });

    let secret = "coalesce_known_size_test_secret_999";
    let (router, state, db_path) = build_test_app(secret, |cfg| {
        cfg.chunk_size_bytes = 64 * 1024;
        cfg.ring_buffer_bytes = 256 * 1024;
        cfg.prefetch_workers = 4;
    });

    // Known size skips HEAD probe completely (0 HEAD requests) and coalesces parallel GETs into 1 session
    let tid = "play_known_size_1";
    state.cache.register_target(moviebox_stremio_addon::cache::RegisteredTarget {
        id: tid.to_string(),
        upstream_url: format!("http://{addr}/media.mkv"),
        allowed_host: addr.ip().to_string(),
        referer: None,
        user_agent: None,
        cookie: None,
        mime_type: "video/x-matroska".to_string(),
        filename: Some("ep.mkv".to_string()),
        is_dash: false,
        media_key: None,
        season: None,
        episode: None,
        expires_at: now_unix_secs() + 600,
        known_size: Some(128 * 1024),
    });
    let tok = state.hub.signer.sign(TokenKind::Play, tid, 600);

    let (r1, r2, r3) = tokio::join!(
        router.clone().oneshot(
            Request::builder()
                .uri(format!("/play/{tok}"))
                .header(header::RANGE, "bytes=0-1023")
                .body(Body::empty())
                .unwrap()
        ),
        router.clone().oneshot(
            Request::builder()
                .uri(format!("/play/{tok}"))
                .header(header::RANGE, "bytes=0-1023")
                .body(Body::empty())
                .unwrap()
        ),
        router.clone().oneshot(
            Request::builder()
                .uri(format!("/play/{tok}"))
                .header(header::RANGE, "bytes=0-1023")
                .body(Body::empty())
                .unwrap()
        )
    );
    for r in [r1, r2, r3] {
        let resp = r.unwrap();
        assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT);
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(bytes.as_ref(), &payload_arc[0..1024]);
    }
    assert_eq!(head_hits.load(Ordering::SeqCst), 0);
    assert_eq!(state.proxy.active_session_count(), 1);
    assert!(range_hits.load(Ordering::SeqCst) >= 1);

    srv.abort();
    drop(state);
    let _ = std::fs::remove_file(db_path);
}
