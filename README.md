# MovieBox Stremio Addon

[![Rust](https://img.shields.io/badge/Rust-2021-orange?logo=rust)](https://www.rust-lang.org/)
[![Latest Release](https://img.shields.io/github/v/release/Boss17536/moviebox-stremio-addon?color=blue)](https://github.com/Boss17536/moviebox-stremio-addon/releases/latest)
[![Build & Release](https://github.com/Boss17536/moviebox-stremio-addon/actions/workflows/release.yml/badge.svg)](https://github.com/Boss17536/moviebox-stremio-addon/actions/workflows/release.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-green.svg)](LICENSE)

An ultra-fast, self-hostable **Rust** addon for **Stremio & Nuvio** built with `axum` and `tokio`. Paste **one command** on Windows, macOS, Linux (`x86_64` & `ARM64`), or Android (Termux)—or pull the multi-arch Docker image—to get a sub-second local server with a built-in **HTTPS tunnel**: your own residential IP, zero accounts, and zero hosting fees.

> **⚠️ Beta Notice**
>
> This project is currently in **Beta** and still lacks customization options such as **audio selection**, **quality selection**, and other preferences. These and many more features are planned for upcoming updates.
>
> - **Cloudflare Link Error:** If your `trycloudflare.com` link shows a DNS / "This site can't be reached" error, wait a few minutes without restarting — free Cloudflare Quick Tunnels can occasionally lag due to **Cloudflare server-side delays** (run `addon status` to re-check). If the error persists on the same Wi-Fi, use the **Home Wi-Fi LAN** URL printed by the installer (`http://<YOUR-LAN-IP>:7000/<YOUR_SECRET_KEY>/manifest.json` for Nuvio/HTTP clients on the same network, or `http://127.0.0.1:7000/<YOUR_SECRET_KEY>/manifest.json` on the same device).
> - **More Coming Soon:** Stay tuned for upcoming updates — faster performance and new features are on the way.

## Demo (Real-Time Playback Speed)

[![MovieBox Stremio Addon Speed Demo](assets/demo-preview.gif)](assets/demo.mp4)

> Click the preview above to watch the **[full 720p HD demo video with audio (`assets/demo.mp4`)](assets/demo.mp4)** — showing instant lookups & playback across Movies and Anime (*Inception*, *Caddo Lake*, *Black Clover*, *Split*, *Triangle*, *My Hero Academia*, and *Dr. Stone*).

## Features

- **One-Command Install + Auto HTTPS Tunnel**: Automatically downloads the prebuilt native binary and `cloudflared`, generates a private 64-character `SECRET_KEY`, installs the **`addon`** terminal command, and prints a ready-to-paste `https://` manifest URL that works on **Stremio** (Web, Desktop, Android, Android TV, LG webOS, iOS) and **Nuvio**.
- **Sub-Second Lookups & Stale-While-Revalidate (SWR)**: Lock-free in-memory `DashMap` RAM cache backed by SQLite, request coalescing, and automatic next-episode prewarming so binge-watching resolves in milliseconds.
- **Netflix-Style Auto-Failover (`bingeGroup`)**: Emits consistent `behaviorHints.bingeGroup` identifiers and multi-mirror CDN candidates so Stremio automatically falls over to the next stream if a host errors out.
- **Auto-Healing Domains**: Optional `REMOTE_CONFIG_URL` polls a JSON config at startup and every 12 hours to refresh upstream hosts without restarting your binary.
- **English-First Ranking & Hardened Security**: Prioritizes English/Dual-Audio and Original tracks, verifies your path `SECRET_KEY` in constant time, signs proxy URLs with HMAC-SHA256, and guards scraped URLs against SSRF.

---

## Quick Start (One Command)

### 1. Windows (PowerShell)

```powershell
irm https://raw.githubusercontent.com/Boss17536/moviebox-stremio-addon/main/scripts/install-windows.ps1 | iex
```

Downloads the latest prebuilt `.exe` and `cloudflared`, generates a random 64-character `SECRET_KEY`, starts both in the background, and prints your ready-to-paste **`https://...trycloudflare.com`** Stremio & Nuvio URL.
- **Video guide:** [Watch the Windows installation walkthrough (`assets/install-windows.mp4`)](assets/install-windows.mp4)
- Re-run the same command anytime to update without changing your `SECRET_KEY` (set `$env:DISABLE_TUNNEL='1'` to skip the tunnel).
- *Note*: Binaries are compiled transparently by GitHub Actions with verifiable [`SHA256SUMS.txt`](https://github.com/Boss17536/moviebox-stremio-addon/releases/latest).

### 2. macOS (Apple Silicon `arm64` & Intel `x86_64`)

```bash
curl -fsSL https://raw.githubusercontent.com/Boss17536/moviebox-stremio-addon/main/scripts/install-macos.sh | bash
```

Auto-detects Apple Silicon or Intel, downloads the prebuilt binary and `cloudflared` (verifying SHA-256 and clearing Gatekeeper quarantine), optionally installs `launchd` LaunchAgents to auto-start on login, and prints your universal **`https://...trycloudflare.com`** URL.

### 3. Linux (`x86_64` & `ARM64` — Oracle Free Tier / Raspberry Pi + Optional `systemd`)

```bash
curl -fsSL https://raw.githubusercontent.com/Boss17536/moviebox-stremio-addon/main/scripts/install-linux.sh | bash
```

Auto-detects `x86_64` or `aarch64`/`arm64`, downloads the static musl binary plus `cloudflared`, generates `.env`, optionally sets up `systemd --user` services, and prints your universal **`https://...trycloudflare.com`** Stremio & Nuvio URL (set `DISABLE_TUNNEL=1` to skip the tunnel).

### 4. Android (Termux)

Install [Termux from F-Droid](https://f-droid.org/packages/com.termux/) (not the outdated Play Store build), then run:

```bash
curl -fsSL https://raw.githubusercontent.com/Boss17536/moviebox-stremio-addon/main/scripts/install-termux.sh | bash
```

Acquires a wake lock, installs `cloudflared`, downloads the `aarch64-linux-android` binary, generates `.env`, sets up **Termux:Boot** auto-start + background watchdog, and prints your universal **`https://...trycloudflare.com`** URL.
- **Video guide:** [Watch the Phone / Android installation walkthrough (`assets/install-android.mp4`)](assets/install-android.mp4)

### 5. Docker (Multi-Arch `linux/amd64` & `linux/arm64` via GHCR)

```bash
docker run -d --name moviebox-addon --restart unless-stopped \
  -p 7000:7000 \
  -e SECRET_KEY="$(openssl rand -hex 32)" \
  -e DIRECT_LINK_MODE=false \
  -v moviebox_data:/app/data \
  ghcr.io/boss17536/moviebox-stremio-addon:latest
```

Set `-e DIRECT_LINK_MODE=true` for zero-egress cloud/VPS deployments. Print your manifest URL with `docker logs moviebox-addon`.

---

## Daily Command: `addon` (Start Anytime & Show Links)

After running the one-command installer once on **Windows (PowerShell / CMD)**, **Android (Termux)**, **Linux**, or **macOS**, you can type **`addon`** anytime if the server stops, after a reboot, or whenever you want your links again:

```bash
addon          # prints live links (starts server + tunnel if stopped)
addon fast     # toggles ULTRA_FAST_MODE=true / false (keeps your HTTPS URL intact)
addon status   # checks running state & links without restarting
addon stop     # stops addon + tunnel
addon          # brings both back up cleanly with fresh URLs
addon logs     # inspect recent server/tunnel logs
```

It starts the server (and Cloudflare HTTPS tunnel, if enabled) when stopped, then prints your **Universal HTTPS URL**, **Local/LAN URLs**, and **Health Check**.

| Command | What it does |
| :--- | :--- |
| `addon` *(or `addon start`)* | Starts the server + HTTPS tunnel (if not running) and prints your links |
| `addon fast` | Toggles `ULTRA_FAST_MODE` (`true` = VidRock + Vidora Prism + MovySX only; run again for `false` = all active providers) and restarts only the addon server |
| `addon status` *(or `addon url`)* | Shows whether the server/tunnel are running and prints current links |
| `addon restart` | Cleanly restarts the server + tunnel (use after editing `.env`) |
| `addon stop` | Stops the server and managed HTTPS tunnel |
| `addon logs` | Prints the latest server and tunnel log lines |

---

## Automatic HTTPS Tunnel, Home Wi-Fi (LAN) & Permanent URLs

### Built-In Cloudflare Quick Tunnel (Default — Works on Stremio & Nuvio Everywhere)

All four one-click installers automatically download and start `cloudflared` to create a free, zero-account **`https://xxxx.trycloudflare.com/<YOUR_SECRET_KEY>/manifest.json`** URL. Because it uses real **HTTPS**, it works immediately in **Stremio** (Web, Desktop, Android, Android TV, LG webOS, iOS) and **Nuvio** on any device—both on your home Wi-Fi and away from home.

> **Cloudflare link showing an error ("This site can't be reached" / DNS error)?**
> Wait a few minutes without restarting — free `trycloudflare.com` links can occasionally take a bit to activate due to **Cloudflare server-side delays**. Run `addon status` after a few minutes to check when it goes live.

- **Note on Quick Tunnel DNS & restarts**: Brand-new free Cloudflare Quick Tunnel subdomains (`*.trycloudflare.com`) can sometimes take **2–5+ minutes** for Cloudflare's DNS to activate — keep the tunnel running (restarting resets the timer). Re-running the installer keeps your existing tunnel alive unless you set `NEW_TUNNEL=1`. For an **instant, permanent** HTTPS URL that never resets, use **Tailscale Funnel** below.
- **Home Wi-Fi / LAN (`http://<LAN-IP>:7000`)**: The server also binds to `0.0.0.0:7000` by default, which works directly in **Nuvio** and other native HTTP clients on your home Wi-Fi (Stremio requires `https://` for non-`127.0.0.1` hosts).
- **Windows Firewall note**: If LAN HTTP clients on your Wi-Fi cannot reach port `7000`, run PowerShell as Administrator once:
  ```powershell
  New-NetFirewallRule -DisplayName "MovieBox Stremio Addon" -Direction Inbound -Protocol TCP -LocalPort 7000 -Profile Private -Action Allow
  ```

### Option A: Tailscale Funnel (Easiest — Permanent HTTPS URL)

1. Install [Tailscale](https://tailscale.com/download) on the machine running the addon and enable **Funnel** in your Tailscale admin console.
2. Expose local port `7000`:
   ```bash
   tailscale funnel 7000
   ```
3. Tailscale prints a permanent HTTPS URL like `https://<machine>.<tailnet>.ts.net`. Your Stremio install URL becomes:
   ```text
   https://<machine>.<tailnet>.ts.net/<YOUR_SECRET_KEY>/manifest.json
   ```

### Option B: Permanent Cloudflare Named Tunnel (With Your Own Domain)

Create a tunnel in the Cloudflare Zero Trust dashboard pointing `streams.yourdomain.com` to `http://127.0.0.1:7000`, and install:
```text
https://streams.yourdomain.com/<YOUR_SECRET_KEY>/manifest.json
```

---

## Configuration (`.env`)

See [`.env.example`](.env.example) for all options. Key toggles:

| Variable | Default | Purpose |
| :--- | :--- | :--- |
| `SECRET_KEY` | *(required)* | 16+ char URL-safe token protecting all addon routes |
| `BIND_ADDR` | `0.0.0.0` | Bind interface (`0.0.0.0` for LAN + tunnel; set `127.0.0.1` for local-only) |
| `PORT` | `7000` | HTTP listening port |
| `DIRECT_LINK_MODE` | `false` | `false` = full local proxy; `true` = zero-egress direct CDN links only |
| `ULTRA_FAST_MODE` | `false` | `false` = all active providers (4K/Remux/anime); `true` = only VidRock, Vidora Prism & MovySX |
| `REMOTE_CONFIG_URL` | *(unset)* | Optional HTTPS JSON URL polled every 12h for auto-healing host lists |
| `ANIWATCH_API_URLS` | *(unset)* | Comma-separated self-hosted `aniwatch-api` v2 URLs for 1080p HLS anime |

---

## Customize With AI (Beginner Guide)

Want Hindi, Spanish, Italian, or Portuguese ranked first, **4K/1080p only**, or your own local provider? Follow **[`docs/AI-CUSTOMIZATION.md`](docs/AI-CUSTOMIZATION.md)** for copy-pasteable AI prompts and build commands — customizing ranking weights, filters, or adding providers **does not slow down** the caching, async fan-out, or proxy architecture.

---

## Security, Verification & Build from Source

See [`SECURITY.md`](SECURITY.md) for the full security model. Every release binary is compiled transparently by GitHub Actions with **SHA-256 checksum verification** built into all four installers and **GitHub Build Provenance Attestations**.

### Safer / Local-Only Install (No Public Tunnel, Localhost Only)
If you only want to test locally on the same PC without opening a Cloudflare tunnel or LAN port:
```powershell
$env:LOCAL_ONLY = '1'; $env:DISABLE_TUNNEL = '1'
irm https://raw.githubusercontent.com/Boss17536/moviebox-stremio-addon/main/scripts/install-windows.ps1 | iex
```

### Inspect Before Running (Instead of Piping Directly)
```powershell
curl.exe -fSL https://raw.githubusercontent.com/Boss17536/moviebox-stremio-addon/main/scripts/install-windows.ps1 -o install-windows.ps1
notepad install-windows.ps1   # review the script first
.\install-windows.ps1
```

### Verify Binary Provenance (GitHub CLI)
```bash
gh attestation verify moviebox-stremio-addon-windows-x86_64.exe --repo Boss17536/moviebox-stremio-addon
```

### Build from Source (No Prebuilt Binaries)
```bash
git clone https://github.com/Boss17536/moviebox-stremio-addon.git
cd moviebox-stremio-addon
cargo run --release
```

---

## Uninstall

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

---

## Player & Codec Compatibility Disclaimer

Streams packaged as **`MKV`**, **`HEVC` (H.265)**, or **`EAC3` / `DTS` / `TrueHD`** are marked with `behaviorHints.notWebReady: true` (`Ext/HW` badge). They **will not play in Stremio Web's browser HTML5 player** and may fail on some Smart TV web players. Use **Stremio Desktop**, the **Stremio Android app**, or an external player (**VLC** / **mpv** / **ExoPlayer**) for full codec support.

## Disclaimer

This software is a self-hosted indexing and streaming proxy tool provided for educational and personal use. You are solely responsible for how you deploy and configure it in your jurisdiction.
