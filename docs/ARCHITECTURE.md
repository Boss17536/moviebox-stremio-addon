# Architecture Overview

This document explains how **Rust Media Resolver** (`moviebox-stremio-addon`) processes Stremio and Nuvio requests, caches metadata and streams, fans out to upstream providers, and proxies media bytes safely with minimal RAM usage.

---

## 1. High-Level Request Flow

```mermaid
sequenceDiagram
    participant Client as Stremio / Nuvio
    participant Axum as Axum Router (server.rs)
    participant Auth as Security (security.rs)
    participant Cache as Cache Layer (cache.rs)
    participant Hub as ProviderHub (providers/mod.rs)
    participant Proxy as Media Proxy (proxy.rs)

    Client->>Axum: GET /{SECRET_KEY}/stream/{type}/{id}.json
    Axum->>Auth: Constant-time SECRET_KEY check
    Axum->>Cache: Lookup RAM (DashMap) -> SQLite WAL
    alt Cache Hit (Fresh)
        Cache-->>Axum: Return ranked streams (~1 ms)
    else Cache Hit (Stale within SWR window)
        Cache-->>Axum: Return stale streams immediately
        Cache->>Hub: Spawn background SWR refresh
    else Cache Miss
        Cache->>Hub: Acquire per-key coalescing lock
        Hub->>Hub: Tokio JoinSet parallel fan-out (800 ms soft grace / 7 s hard cap)
        Hub->>Cache: Rank, deduplicate & persist to RAM + SQLite
        Cache-->>Axum: Return ranked streams
    end
    Axum-->>Client: JSON stream list (signed proxy URLs or direct links)
    opt DIRECT_LINK_MODE = false
        Client->>Proxy: GET /play/{hmac_token} (HTTP Range)
        Proxy-->>Client: Ring-buffer prefetched media stream
    end
```

---

## 2. Core Modules (`src/`)

| Module | Responsibility |
| :--- | :--- |
| `src/main.rs` | Loads `.env` / `config.toml`, initializes `tracing`, opens SQLite WAL, starts the optional 12h remote config poller, and binds the Axum server. |
| `src/server.rs` | Defines Stremio-compatible endpoints (`/manifest.json`, `/stream/:type/:id`, `/subtitles/:type/:id`, `/health`), CORS middleware, constant-time path auth, and secret/token log redaction. |
| `src/config.rs` | Parses environment variables (`SECRET_KEY`, `DIRECT_LINK_MODE`, `ULTRA_FAST_MODE`, proxy ring-buffer budgets, provider toggles, and timeouts). |
| `src/user_config.rs` | Parses optional allowlisted Base64URL per-request configuration overrides (`/c/{cfg}/...`) with strict size limits and `deny_unknown_fields`. |
| `src/cache.rs` | Two-tier cache: lock-free `DashMap` + `lru` in RAM backed by bundled `rusqlite` in WAL mode (`spawn_blocking`). Implements SWR grace periods, per-key request coalescing locks, and a 5-minute background sweeper. |
| `src/providers/mod.rs` | `ProviderHub` orchestrator. Resolves IMDb/TMDB metadata via `cinemeta.rs`, runs concurrent `tokio::task::JoinSet` lookups, applies `SOFT_GRACE_MS` early exit, and triggers next-episode prewarming. |
| `src/providers/ranking.rs` | Applies a case-insensitive non-English audio keyword blocklist (`ENGLISH_AUDIO_ONLY`), ranks higher resolutions first (`2160p > 1080p > 720p > 480p`) with quality/codec/language tie-breakers, tags `notWebReady` for MKV/HEVC/DTS/TrueHD, and assigns consistent `behaviorHints.bingeGroup` values. |
| `src/host_pool.rs` | Tracks mirror health using EWMA latency and issues hedged backup requests after `HEDGE_DELAY_MS` when primary hosts stall. |
| `src/metrics.rs` | Per-provider circuit breakers (`PROVIDER_COOLDOWN_SECS` cooldown on repeated failures) and live telemetry surfaced by `/health`. |
| `src/remote_config.rs` | Optional `REMOTE_CONFIG_URL` poller that refreshes upstream host pools at startup and every 12 hours without restarting. |
| `src/proxy.rs` | Adaptive parallel HTTP Range ring-buffer proxy (`/play`), zero-copy RAM HLS/DASH playlist rewriters and segment caches (`/hls`, `/dash`), and subtitle passthrough (`/sub`). |
| `src/security.rs` | Domain-separated HMAC-SHA256 `TokenSigner` for expiring proxy URLs and SSRF URL validator (`validate_playback_url`). |

---

## 3. Caching & Request Coalescing

1. **Tier 1 — Lock-Free RAM (`DashMap`)**: Hot stream responses, subtitle bundles, and ephemeral HLS/DASH segment targets live strictly in memory. Repeat hits complete in **~1 ms** with zero disk or network I/O.
2. **Tier 2 — Persistent SQLite (`./data/moviebox_addon.db`)**: Uses bundled SQLite in Write-Ahead Logging (WAL) mode executed on Tokio's blocking pool (`spawn_blocking`). Survives restarts without losing metadata mappings or cached stream lookups.
3. **Stale-While-Revalidate (SWR)**: If an entry is past its fresh TTL (`STREAM_CACHE_TTL_SECS`) but inside its SWR grace window, the resolver returns the cached result immediately and refreshes upstream in the background.
4. **Request Coalescing**: Concurrent requests for the same media ID share a single per-key async lock so identical lookups never trigger duplicate upstream fan-outs.

---

## 4. Provider Orchestration & Modes

- **Default Mode (`v0.2.5`)**: Runs **VidRock** (movies & TV) and **Miruro** (anime) by default with a **7-second hard cap** and an **800 ms soft-grace** early exit for fast HLS playback. Dead/blocked providers (`Vidora`, `MovieBox`, `Dramachi`, `OllyEmbed`, `Kari/MovySX`, `SuperEmbed`, `SmashyStream`, `DahmerMovies`, `AnimeYubi`) are disabled by default.
- **Opt-In 1080p/4K BluRay (`ENABLE_4KHDHUB=true`)**: Enables **4KHDHub** MKV resolution (recommended with `SOFT_GRACE_MS=5000`); note that large multi-GB MKV filehosts can make lookups and stream buffering slower.
- **Direct Link Mode (`DIRECT_LINK_MODE=true`)**: Bypasses `/play` and `/hls` proxy routes entirely, filtering out sources that require custom `Referer`/`Origin`/`Cookie` headers so free-tier cloud deployments incur zero media egress.

---

## 5. Proxy & Security Model

- **Ring-Buffer Range Proxy (`/play`)**: Splits large MP4/MKV reads into adaptive parallel HTTP Range chunks inside a bounded RAM ring buffer (`RING_BUFFER_MB`, default `64 MB`) with head/tail prefetch for instant seeking and zero disk writes.
- **Zero-Copy HLS/DASH (`/hls`, `/dash`)**: Rewrites manifests on the fly and streams segments directly through RAM under a global concurrency cap (`HLS_MAX_CONCURRENT_SEGS`, default `8`) to stay lightweight on Android/Termux and Raspberry Pi.
- **Defense in Depth**:
  - Path authentication uses constant-time comparison (`subtle::ConstantTimeEq`).
  - Proxy tokens use domain-separated HMAC-SHA256 signatures with expiration (`STREAM_TOKEN_TTL_SECS`).
  - Outbound media/subtitle URLs pass an SSRF guard rejecting non-HTTPS schemes (where required) and private, loopback, link-local, CGNAT, and `.local` addresses.
