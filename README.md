# 🚨 PROJECT ARCHIVED — SHUT DOWN 🚨

**Some** are forcing me to shut this project down. That's all I will say.

I built something that was simply too fast, too free, and too self-hosted for comfort. And with where AI is heading, this project was on track to become something they really didn't want: a fully self-hosted, AI-powered Netflix-like experience running on your own hardware, your own IP, for $0.

So here we are. **Some** made it very clear this needs to stop. And I'm not going to fight a war I didn't ask for.

---

### What Made This Project Dangerous (The Features They Didn't Like)

Before it gets archived, let the record show what this thing could do:

- **Sub-Second Stream Resolution:** VidRock HLS lookups resolved in 400–900 ms. Miruro anime returned 19 streams + 57 subtitles in under 1 second. No buffering. No waiting. Just instant playback.
- **Two-Tier Caching (RAM + SQLite WAL):** Repeat lookups returned in ~1 ms. Stale-While-Revalidate refreshed streams silently in the background without ever blocking playback.
- **Zero-Copy HLS/DASH Proxy:** Rewrote playlists and proxied segments in pure RAM. No media ever touched disk. Adaptive parallel HTTP Range ring-buffer for smooth seeking on high-bitrate files.
- **Resolution-First Ranking + Audio Filtering:** 2160p > 1080p > 720p > 480p, always. Non-English dub blocklist with 30+ language keywords. Dual-Audio and Original tracks preserved automatically.
- **Netflix-Style Auto-Failover:** Ranked mirror groups with `bingeGroup` hints so Stremio automatically fell back to the next stream if a CDN died. EWMA latency-scored host pools.
- **One-Command Install, Any Platform:** Windows, macOS, Linux, Raspberry Pi, Android (Termux), Docker. SHA-256 verified binaries. 64-char secret key. HTTPS tunnel printed and ready to paste. Zero accounts. Zero telemetry. $0 forever.
- **Universal Nuvio Plugin (ES5 + QuickJS):** Ran on Android, Android TV, LG webOS, Samsung Tizen, and Desktop. Precomputed AES-256-CTR S-box. 5.6× faster crypto on cold TV CPUs. UTF-16 sort fix so #1 always stayed #1.
- **Self-Hosted on YOUR Residential IP:** No datacenter. No cloud billing. No rate limits. No single point of failure. Your laptop, your Pi, your phone. Your rules.

And with AI? This was heading toward **automated provider discovery, intelligent quality verification, and a fully self-hosted Netflix-like UI.** All free. All local. All yours.

**Some** decided that future shouldn't exist.

---

### What Happens Now

- **No more updates. No more fixes. No more providers.**
- Both repositories are **Archived (Read-Only).**
- The code stays **MIT Licensed.** Fork it. Study it. Build on it. The architecture docs, benchmarks, and tests are all still here.
- I will not be responding to issues, PRs, or DMs about reviving this project.

Thank you to every single person who starred, forked, tested, and believed in this. We proved that one person with Rust, Tokio, and a laptop could outperform entire server farms.

The house always wins. But for a few weeks, we played their game and we played it fast. 🍻

*— Boss17536*

---

<div align="center">

# Rust Media Resolver

**Self-hosted media resolution for Stremio & Nuvio**

[![Rust](https://img.shields.io/badge/Rust-2021-orange?style=for-the-badge&logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![License: MIT](https://img.shields.io/badge/License-MIT-green?style=for-the-badge)](LICENSE)
[![Self-hosted](https://img.shields.io/badge/Self--hosted-Residential%20IP-2ea44f?style=for-the-badge)](docs/ARCHITECTURE.md)
[![Docker](https://img.shields.io/badge/Docker-Multi--Arch-2496ED?style=for-the-badge&logo=docker&logoColor=white)](https://github.com/Boss17536/moviebox-stremio-addon/pkgs/container/moviebox-stremio-addon)
[![ARM64](https://img.shields.io/badge/ARM64-Linux%20%7C%20macOS%20%7C%20Android-blueviolet?style=for-the-badge)](#quick-start)

[![Latest Release](https://img.shields.io/github/v/release/Boss17536/moviebox-stremio-addon?style=flat-square&color=blue)](https://github.com/Boss17536/moviebox-stremio-addon/releases/latest)
[![Build & Release](https://github.com/Boss17536/moviebox-stremio-addon/actions/workflows/release.yml/badge.svg)](https://github.com/Boss17536/moviebox-stremio-addon/actions/workflows/release.yml)

**Fast asynchronous lookups. Intelligent caching. Self-hosted deployment. Open-source customization.**

<sub>Repository slug remains <code>moviebox-stremio-addon</code>.</sub>

[Demo](#demo-real-time-playback-speed) • [Why This Project?](#why-this-project) • [Features](#features) • [Architecture](#architecture) • [Benchmarks](#performance-benchmarks) • [Quick Start](#quick-start) • [Developer Docs](#developer-documentation) • [Security & Contributing](#security-and-contributing)

</div>

---

## Demo (Real-Time Playback Speed)

[![Rust Media Resolver Speed Demo](assets/demo-preview.gif)](assets/demo.mp4)

> Click the preview above to watch the **[full 720p HD demo video with audio (`assets/demo.mp4`)](assets/demo.mp4)** — showing real-time lookups, automatic subtitles, and instant playback in Stremio (*Frisco King* and *Tulsa King*).

> [!WARNING]
> **Beta Notice**
>
> This project is currently in **Beta** and still lacks customization options such as **audio selection**, **quality selection**, and other preferences. These and many more features are planned for upcoming updates.
>
> - **Cloudflare Link Error:** If your `trycloudflare.com` link shows a DNS / "This site can't be reached" error, wait a few minutes without restarting — free Cloudflare Quick Tunnels can occasionally lag due to **Cloudflare server-side delays** (run `addon status` to re-check). If the error persists on the same Wi-Fi, use the **Home Wi-Fi LAN** URL printed by the installer (`http://<YOUR-LAN-IP>:7000/<YOUR_SECRET_KEY>/manifest.json` for Nuvio/HTTP clients on the same network, or `http://127.0.0.1:7000/<YOUR_SECRET_KEY>/manifest.json` on the same device).
> - **More Coming Soon:** Stay tuned for upcoming updates — faster performance and new features are on the way.

---

## Why This Project?

Publicly hosted Stremio addons routinely suffer from datacenter IP blocks, rate limits, cold starts, and single-server bottlenecks. **Rust Media Resolver** flips that model by running a tiny, compiled native binary on hardware you already own—a laptop, Raspberry Pi, home server, or Android phone:

- **Local Deployment & Residential IP**: Requests originate from your own network with zero accounts, zero telemetry, and zero hosting fees.
- **Async Rust Architecture**: Built on `tokio` and `axum`, concurrent provider fan-out resolves streams in parallel with hedged retries and an early-exit window (`800 ms` soft grace) instead of waiting for slow mirrors.
- **Two-Tier Intelligent Caching**: Hot lookups return in **~1 ms** from a lock-free `DashMap` RAM cache backed by persistent SQLite WAL storage and Stale-While-Revalidate (SWR) refreshes.
- **Full Control Over Your Instance**: Lean default setup (**VidRock** for movies/TV + **Miruro** for anime) for sub-second HLS playback, optional **4KHDHub** (`ENABLE_4KHDHUB=true`) for 1080p/4K BluRay MKVs, or `DIRECT_LINK_MODE` for zero-egress cloud hosting.

---

## Features

| Feature | What It Does | Technology Behind It |
| :--- | :--- | :--- |
| **One-Command Install + HTTPS Tunnel** | Installs the native binary, generates a 64-char `SECRET_KEY`, adds the `addon` CLI, and prints a ready-to-paste `https://` URL for Stremio & Nuvio. | Cross-platform shell/PowerShell installers + `cloudflared` quick tunnel + SHA-256 verification |
| **Sub-Second Cached Lookups** | Serves repeat lookups in ~1 ms and refreshes stale entries silently in the background without blocking playback. | Lock-free `DashMap` in-memory cache + bundled `rusqlite` (WAL mode) + Stale-While-Revalidate (SWR) |
| **Request Coalescing & Prewarming** | Deduplicates simultaneous lookups for the same title and prewarms the next episode while you watch. | Per-key async bundle locks + background `tokio::spawn` prewarm tasks |
| **Netflix-Style Auto-Failover** | Groups ranked mirrors so Stremio automatically falls back to the next stream if a CDN host fails. | Consistent `behaviorHints.bingeGroup` identifiers + EWMA latency-scored `HostPool` |
| **Adaptive Range & HLS/DASH Proxy** | Smooths playback and seeking on high-bitrate files and rewrites playlists without writing media to disk. | Parallel HTTP Range ring-buffer proxy (`/play`) + zero-copy RAM segment cache (`/hls`, `/dash`) |
| **Flexible Execution Modes** | Lean fast defaults (**VidRock** + **Miruro**), opt-in 1080p/4K BluRay (`ENABLE_4KHDHUB=true`), or zero-egress direct links. | Runtime `.env` flags: `ENABLE_4KHDHUB`, `SOFT_GRACE_MS` & `DIRECT_LINK_MODE` |
| **Auto-Healing Upstream Domains** | Refreshes upstream host lists at startup and every 12 hours without restarting or rebuilding the binary. | Optional `REMOTE_CONFIG_URL` JSON poller |
| **Hardened Security & Ranking** | Ranks higher resolutions first (`2160p > 1080p > 720p > 480p`) with a non-English audio keyword blocklist while locking down routes, proxy tokens, and outbound requests. | Constant-time `subtle` path auth, domain-separated HMAC-SHA256 tokens, SSRF IP guard, log redaction |

---

## Architecture

```mermaid
flowchart LR
    Client["Stremio / Nuvio Client"] -->|"HTTPS (Cloudflare / Tailscale) or LAN"| Router["Axum Router + Auth & Rate Limit"]
    Router -->|"1. Check Hot Cache (~1 ms)"| RAM["DashMap RAM Cache"]
    RAM -->|"Miss"| SQLite["SQLite WAL Cache (./data/)"]
    SQLite -->|"Miss / Stale SWR"| Hub["ProviderHub (Tokio JoinSet Fan-Out)"]
    Hub -->|"Hedged Requests + Circuit Breakers"| Providers["Active Providers (VidRock + Miruro; 4KHDHub opt-in)"]
    Providers --> Rank["Ranking & Deduplication (Resolution-first, Non-English Keyword Filter, bingeGroup)"]
    Rank -->|"Store & Coalesce"| RAM
    Rank -->|"DIRECT_LINK_MODE=false"| Proxy["HMAC-Signed Proxy (/play Range Ring-Buffer, /hls, /dash, /sub)"]
    Rank -->|"DIRECT_LINK_MODE=true"| Direct["Direct CDN URLs (Header-Free)"]
    Proxy --> Client
    Direct --> Client
```

For a complete breakdown of every module in `src/`, cache tables, circuit breakers, and proxy internals, see **[`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md)**.

---

## Performance Benchmarks

Measured live against **v0.2.3** (`release` profile: `opt-level = 3`, thin LTO, stripped) on Windows 11 (`x86_64`), localhost `127.0.0.1:7000`, `ULTRA_FAST_MODE=false`:

| Metric / Endpoint | Sample Size | Median | Min – Max | Notes |
| :--- | :--- | :--- | :--- | :--- |
| `GET /manifest.json` | 20 runs | **0.87 ms** | 0.78 – 1.38 ms | Static JSON response + constant-time key check |
| `GET /health` | 20 runs | **1.04 ms** | 0.78 – 32.68 ms | Live provider circuit-breaker & cache telemetry |
| Warm RAM cache hit (`/stream/movie/...`) | 20 runs | **1.10 ms** | 0.98 – 1.53 ms | Lock-free `DashMap` hit (zero upstream I/O) |
| Cold multi-provider lookup (default mode) | Live titles | **1.34 s – 5.24 s** | 1.34 – 5.24 s | Hard-capped at 7.0 s; `800 ms` soft-grace early exit |
| Process RAM footprint (Working Set) | Live server | **24.2 – 30.4 MB** | 24.2 MB idle | Includes Tokio runtime, `DashMap`, and SQLite WAL |
| Prebuilt binary size (v0.2.3) | 6 targets | **4.9 – 5.3 MiB** | 11.7 MiB `.exe` | Compressed `.tar.gz` (Linux/macOS/Android) / raw Windows `.exe` |

Full test conditions, methodology, and copy-pasteable reproduction scripts are published in **[`docs/BENCHMARKS.md`](docs/BENCHMARKS.md)**.

---

## Quick Start

Paste **one command** for your platform. Every installer verifies the release binary's SHA-256 checksum, creates your private `SECRET_KEY`, starts the server + HTTPS tunnel, and prints your ready-to-paste manifest URL.

| Platform | One-Command Install | Notes & Guides |
| :--- | :--- | :--- |
| **Windows** (`x86_64`, PowerShell) | `irm https://raw.githubusercontent.com/Boss17536/moviebox-stremio-addon/main/scripts/install-windows.ps1 \| iex` | [Video walkthrough (`assets/install-windows.mp4`)](assets/install-windows.mp4) • Re-run anytime to update without changing `SECRET_KEY` |
| **macOS** (`arm64` & `x86_64`) | `curl -fsSL https://raw.githubusercontent.com/Boss17536/moviebox-stremio-addon/main/scripts/install-macos.sh \| bash` | Auto-detects Apple Silicon/Intel, clears Gatekeeper quarantine, optional `launchd` auto-start |
| **Linux** (`x86_64` & `ARM64`) | `curl -fsSL https://raw.githubusercontent.com/Boss17536/moviebox-stremio-addon/main/scripts/install-linux.sh \| bash` | Static `musl` binary (Raspberry Pi / Oracle Free Tier), optional `systemd --user` service |
| **Android** (Termux) | `curl -fsSL https://raw.githubusercontent.com/Boss17536/moviebox-stremio-addon/main/scripts/install-termux.sh \| bash` | Install [Termux from F-Droid](https://f-droid.org/packages/com.termux/) first • [Video walkthrough (`assets/install-android.mp4`)](assets/install-android.mp4) |
| **Docker** (`amd64` & `arm64`) | `docker run -d --name moviebox-addon --restart unless-stopped -p 7000:7000 -e SECRET_KEY="$(openssl rand -hex 32)" -e DIRECT_LINK_MODE=false -v moviebox_data:/app/data ghcr.io/boss17536/moviebox-stremio-addon:latest` | Set `-e DIRECT_LINK_MODE=true` for zero-egress cloud/VPS • Print URL with `docker logs moviebox-addon` |

### Daily Command: `addon`

After running any one-command installer, type **`addon`** anytime to start the server, toggle speed mode, or reprint your links:

| Command | What It Does |
| :--- | :--- |
| `addon` *(or `addon start`)* | Starts the server + HTTPS tunnel (if stopped) and prints your live links |
| `addon fast` | Toggles `ULTRA_FAST_MODE` without changing your HTTPS URL |
| `addon status` *(or `addon url`)* | Checks running state and prints current Universal HTTPS & LAN links |
| `addon restart` | Cleanly restarts server + tunnel (use after editing `.env`) |
| `addon stop` | Stops the server and managed HTTPS tunnel |
| `addon logs` | Prints recent server and tunnel log lines |

<details>
<summary><strong>HTTPS Tunnels, Permanent URLs (Tailscale / Cloudflare), LAN & Firewall</strong></summary>

- **Built-in Cloudflare Quick Tunnel (Default)**: Works immediately in Stremio (Web, Desktop, Android, Android TV, LG webOS, iOS) and Nuvio anywhere. New `*.trycloudflare.com` subdomains can occasionally take **2–5 minutes** for DNS propagation—keep the tunnel running (restarting resets the timer) and run `addon status`. Re-running the installer keeps your existing tunnel alive unless `NEW_TUNNEL=1` is set.
- **Home Wi-Fi / LAN (`http://<LAN-IP>:7000`)**: Binds to `0.0.0.0:7000` by default for Nuvio and local HTTP clients. On Windows, if LAN clients cannot reach port `7000`, run once in an elevated PowerShell:
  ```powershell
  New-NetFirewallRule -DisplayName "MovieBox Stremio Addon" -Direction Inbound -Protocol TCP -LocalPort 7000 -Profile Private -Action Allow
  ```
- **Option A — Tailscale Funnel (Instant Permanent HTTPS URL)**:
  ```bash
  tailscale funnel 7000
  # Install URL: https://<machine>.<tailnet>.ts.net/<YOUR_SECRET_KEY>/manifest.json
  ```
- **Option B — Permanent Cloudflare Named Tunnel (Own Domain)**:
  Point `streams.yourdomain.com` to `http://127.0.0.1:7000` in Cloudflare Zero Trust, then install `https://streams.yourdomain.com/<YOUR_SECRET_KEY>/manifest.json`.

</details>

<details>
<summary><strong>Uninstall Commands (Windows, macOS, Linux, Termux)</strong></summary>

- **Windows (PowerShell):**
  ```powershell
  Get-Process moviebox-stremio-addon -ErrorAction SilentlyContinue | Stop-Process -Force
  Get-CimInstance Win32_Process -Filter "Name='cloudflared.exe'" | Where-Object { $_.CommandLine -like '*127.0.0.1:7000*' -or $_.ExecutablePath -like "$env:LOCALAPPDATA\moviebox-stremio-addon*" } | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
  Remove-Item "$env:APPDATA\Microsoft\Windows\Start Menu\Programs\Startup\MovieBox Stremio Addon.lnk" -ErrorAction SilentlyContinue
  Remove-Item -Recurse -Force "$env:LOCALAPPDATA\moviebox-stremio-addon"
  ```
- **macOS:**
  ```bash
  launchctl unload "$HOME/Library/LaunchAgents/com.moviebox.stremio-addon.plist" "$HOME/Library/LaunchAgents/com.moviebox.stremio-tunnel.plist" 2>/dev/null || true
  rm -f "$HOME/Library/LaunchAgents/com.moviebox.stremio-addon.plist" "$HOME/Library/LaunchAgents/com.moviebox.stremio-tunnel.plist"
  pkill -f "moviebox-stremio-addon" 2>/dev/null || true
  rm -rf "$HOME/Library/Application Support/moviebox-stremio-addon"
  ```
- **Linux:**
  ```bash
  systemctl --user disable --now moviebox-stremio-addon.service moviebox-stremio-tunnel.service 2>/dev/null || true
  rm -f "$HOME/.config/systemd/user/moviebox-stremio-addon.service" "$HOME/.config/systemd/user/moviebox-stremio-tunnel.service"
  systemctl --user daemon-reload 2>/dev/null || true
  pkill -f "moviebox-stremio-addon" 2>/dev/null || true
  rm -rf "$HOME/.local/share/moviebox-stremio-addon"
  ```
- **Android (Termux):**
  ```bash
  mbstop 2>/dev/null || pkill -f "moviebox-stremio-addon" 2>/dev/null || true
  rm -f "$HOME/.termux/boot/moviebox-stremio-addon.sh"
  rm -rf "$HOME/moviebox-stremio-addon"
  ```

</details>

---

## Developer Documentation

### Codebase Overview

The project is a single Rust 2021 crate (`Cargo.toml`) organized cleanly under `src/`:

- `src/main.rs` & `src/server.rs` — Tokio entrypoint, Axum router, CORS, constant-time auth, and log redaction.
- `src/cache.rs` — Two-tier `DashMap` + bundled `rusqlite` WAL cache, SWR grace logic, and per-key request coalescing.
- `src/providers/` — Modular provider adapters, `ProviderHub` fan-out (`mod.rs`), `cinemeta.rs` metadata resolver, and `ranking.rs` scoring engine.
- `src/proxy.rs` — Adaptive parallel HTTP Range ring-buffer (`/play`), zero-copy HLS/DASH rewriters (`/hls`, `/dash`), and subtitle passthrough (`/sub`).
- `src/security.rs`, `src/host_pool.rs`, `src/metrics.rs`, `src/remote_config.rs`, `src/config.rs` — HMAC-SHA256 signing, SSRF validation, hedged host pools, circuit breakers, 12-hour remote config poller, and `.env` loader.

### Key Configuration (`.env`)

See [`.env.example`](.env.example) for the complete list of variables:

| Variable | Default | Purpose |
| :--- | :--- | :--- |
| `SECRET_KEY` | *(required)* | 16+ char URL-safe token protecting all addon routes |
| `BIND_ADDR` | `0.0.0.0` | Bind interface (`0.0.0.0` for LAN + tunnel; `127.0.0.1` for localhost-only) |
| `PORT` | `7000` | HTTP listening port |
| `DIRECT_LINK_MODE` | `false` | `false` = full local proxy; `true` = zero-egress direct CDN links only |
| `ENABLE_4KHDHUB` | `false` | Opt-in permanent 1080p/4K BluRay MKVs (set `true` + `SOFT_GRACE_MS=5000`; note: large MKV filehosts can make lookups and buffering slower) |
| `SOFT_GRACE_MS` | `800` | Early-exit grace window in ms (`800` for fast VidRock/Miruro; raise to `5000` if enabling `ENABLE_4KHDHUB=true`) |
| `ENGLISH_AUDIO_ONLY` | `true` | Non-English audio keyword blocklist (drops pure Hindi/Tamil/Telugu/French/German/Spanish/etc. dubs; keeps English, Original, Unknown, Dual-Audio, and Japanese anime subs) |
| `MAX_FILE_SIZE_GB` | `0` | Optional file-size penalty cap in GB (`0` = no limit) |
| `REMOTE_CONFIG_URL` | *(unset)* | Optional HTTPS JSON URL polled every 12h for auto-healing host lists |
| `ANIWATCH_API_URLS` | *(unset)* | Comma-separated self-hosted `aniwatch-api` v2 URLs for 1080p HLS anime |

**Active Providers (`v0.2.5`):** **VidRock** (movies & TV, fast HLS) and **Miruro** (anime, HLS + subs) are enabled by default. **4KHDHub** is opt-in (`ENABLE_4KHDHUB=true`). Dead or upstream-blocked providers (`Vidora`, `MovieBox`, `Dramachi`, `OllyEmbed`, `Kari/MovySX`, `SuperEmbed`, `SmashyStream`, `DahmerMovies`, `AnimeYubi`) are disabled by default.

### Build from Source

```bash
git clone https://github.com/Boss17536/moviebox-stremio-addon.git
cd moviebox-stremio-addon
cp .env.example .env   # set SECRET_KEY
cargo test --all-targets
cargo run --release
```

### Documentation & AI Customization

- **[`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md)** — Deep dive into the async pipeline, caching layers, proxy, and provider orchestration.
- **[`docs/BENCHMARKS.md`](docs/BENCHMARKS.md)** — Measured performance numbers and reproducible benchmark scripts.
- **[`docs/AI-CUSTOMIZATION.md`](docs/AI-CUSTOMIZATION.md)** — Copy-pasteable AI prompts to rank Hindi/Spanish/Italian/Portuguese first, filter to 4K/1080p only, or add custom providers without slowing down the engine.

---

## Security and Contributing

### Security Model & Verification

Every release binary is compiled transparently by GitHub Actions with **automated SHA-256 checksum verification** in all installers and **GitHub Build Provenance Attestations**. Read [`SECURITY.md`](SECURITY.md) for the full threat model.

<details>
<summary><strong>Local-Only Install, Inspect Before Running & Provenance Verification</strong></summary>

- **Local-only install (no tunnel, localhost only):**
  ```powershell
  $env:LOCAL_ONLY = '1'; $env:DISABLE_TUNNEL = '1'
  irm https://raw.githubusercontent.com/Boss17536/moviebox-stremio-addon/main/scripts/install-windows.ps1 | iex
  ```
- **Inspect installer before running:**
  ```powershell
  curl.exe -fSL https://raw.githubusercontent.com/Boss17536/moviebox-stremio-addon/main/scripts/install-windows.ps1 -o install-windows.ps1
  notepad install-windows.ps1
  .\install-windows.ps1
  ```
- **Verify release binary provenance with GitHub CLI:**
  ```bash
  gh attestation verify moviebox-stremio-addon-windows-x86_64.exe --repo Boss17536/moviebox-stremio-addon
  ```

</details>

### Contributing

Contributions, bug reports, and performance PRs are welcome! Read **[`CONTRIBUTING.md`](CONTRIBUTING.md)** to get started, or browse open [Issues](https://github.com/Boss17536/moviebox-stremio-addon/issues) labeled `good first issue`, `help wanted`, `performance`, or `rust`.

### Compatibility, License & Disclaimer

- **Player & Codec Compatibility**: Streams packaged as **`MKV`**, **`HEVC` (H.265)**, or **`EAC3` / `DTS` / `TrueHD`** are tagged with `behaviorHints.notWebReady: true` (`Ext/HW` badge). They **will not play in Stremio Web's browser HTML5 player** and may fail on some Smart TV web players. Use **Stremio Desktop**, **Stremio Android**, or an external player (**VLC** / **mpv** / **ExoPlayer**) for full codec support.
- **License**: Released under the **[MIT License](LICENSE)**.
- **Disclaimer**: This software is a self-hosted indexing and streaming proxy tool provided for educational and personal use. You are solely responsible for how you deploy and configure it in your jurisdiction.
