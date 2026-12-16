# MovieBox Private Stremio Addon

A fast, private, self-hosted Stremio and Nuvio addon written in Rust, inspired by [MovieBox-TUI](https://github.com/mesamirh/MovieBox-TUI).

Host it however you like: on an Android phone (Termux), Windows, Linux, macOS, Raspberry Pi, Docker, or a VPS.

Watch on any device: LG webOS TV, Android TV, Fire TV, Samsung TV, Apple TV, desktop, mobile, or browser.

## What Makes It Fast and Flexible

- **Works with Stremio and Nuvio:** Standard addon protocol with clean stream formatting.
- **In-process Rust engine:** Runs directly in Rust with no slow browser or TUI subprocesses.
- **Parallel HTTP Range buffer:** Streams through a bounded RAM ring buffer for quick startup and smooth seeking.
- **Customizable audio and subtitles:** Set any language priority (for example `PREFERRED_AUDIO=hindi,en` or `en,es`) and optionally filter subtitles (`ENGLISH_SUBTITLES_ONLY=true`).
- **Smart file-size cap:** Demotes oversized files (over `MAX_FILE_SIZE_GB=5.0` by default) so TVs on Wi-Fi pick smooth streams first.
- **Multi-tier caching:** Uses SQLite + RAM so repeat lookups and next episodes load in milliseconds.
- **Private by default:** Protected by your own `SECRET_KEY` path and signed ephemeral stream tokens (no open proxy).

## Choose How You Host It

### Option 1: Android Phone (Termux)

1. Install **Termux** from F-Droid or GitHub (not the Play Store) and install the build tools:
```bash
pkg update && pkg upgrade -y
pkg install -y rust clang pkg-config make tmux curl tar git
```

2. Clone and configure:
```bash
git clone https://github.com/Boss17536/moviebox-stremio-addon.git ~/stremio-addon
cd ~/stremio-addon
cp .env.example .env
# Edit .env: set a random SECRET_KEY (16+ chars), BIND_ADDR=0.0.0.0, leave PUBLIC_BASE_URL= blank
```

3. Build and run:
```bash
cargo build --release --bin moviebox-stremio-addon -j 4
termux-wake-lock
tmux new -d -s stremio 'cd ~/stremio-addon && ./target/release/moviebox-stremio-addon'
```

### Option 2: Docker / VPS (Linux, Mini PC, Raspberry Pi)

```bash
git clone https://github.com/Boss17536/moviebox-stremio-addon.git
cd moviebox-stremio-addon
cp .env.example .env
# Edit .env and set your SECRET_KEY (and PUBLIC_BASE_URL if using a domain)
docker compose up -d --build
```

For built-in automatic HTTPS on a VPS with your own domain:
```bash
ADDON_DOMAIN=addon.yourdomain.com docker compose --profile https up -d --build
```

### Option 3: Windows (Local PC)

```powershell
.\run-local.ps1
```

## Choose How You Connect (HTTPS vs LAN)

- **For Stremio (TV, Web, Desktop, Mobile):** Stremio requires `https://` for non-localhost links. Pick any of these:
  - **Tailscale Funnel (free, permanent, no domain):** Run `tailscale funnel --bg 7000` to get `https://<device>.<tailnet>.ts.net/<SECRET_KEY>/manifest.json`.
  - **Cloudflare Tunnel (free):** Run `cloudflared tunnel` pointing to `http://127.0.0.1:7000` (quick tunnel for testing, or a named tunnel with your own domain for a permanent link).
  - **Caddy / Nginx on a VPS:** Reverse-proxy port `443` to `127.0.0.1:7000` (a ready `Caddyfile` is included).
- **For Nuvio on Home Wi-Fi:** You can also connect directly over LAN with `http://<YOUR_LAN_IP>:7000/<SECRET_KEY>/manifest.json`.
- **Tip:** Leave `PUBLIC_BASE_URL=` blank in `.env` so the server auto-detects `http://` or `https://` from incoming requests. That lets LAN and HTTPS links work at the same time.

## How to Stay Up to Date and Change URLs

Upstream domains or hosts can change over time. You can update them without editing code:

1. **Change provider URLs or hosts in `.env`:**
```env
FOURKHDHUB_URL=https://4khdhub.one
DRAMACHI_URL=https://api.nodeobjects.com
CINEMETA_BASE_URL=https://v3-cinemeta.strem.io
MOVIEBOX_HOSTS=https://api6.aoneroom.com,https://api5.aoneroom.com,https://api4.aoneroom.com
```

2. **Change your streaming preferences in `.env`:**
```env
PREFERRED_AUDIO=hindi,en
HINDI_ONLY=false
ENGLISH_SUBTITLES_ONLY=true
MAX_FILE_SIZE_GB=5.0
IDLE_TIMEOUT_SECS=300
```

3. **Pull code updates and rebuild:**
```bash
cd ~/stremio-addon
git pull
cargo build --release --bin moviebox-stremio-addon -j 4
# Restart your tmux session or docker container
```

4. **Check upstream changes in MovieBox-TUI:** If a provider changes its API format or mirrors, check the latest updates in [MovieBox-TUI](https://github.com/mesamirh/MovieBox-TUI) and update `.env` or the matching file in `src/providers/`.

## Let Your AI Set It Up or Update It For You

Paste this into any AI coding assistant:

```text
Clone https://github.com/Boss17536/moviebox-stremio-addon.git (inspired by https://github.com/mesamirh/MovieBox-TUI) and help me host it on [Termux / Windows / VPS / Docker].
Generate a strong random SECRET_KEY in .env, set PREFERRED_AUDIO and MAX_FILE_SIZE_GB to my preference, keep PUBLIC_BASE_URL blank, build the release binary, and expose it over HTTPS using [Tailscale Funnel / Cloudflare Tunnel / Caddy] so I can add it to Stremio or Nuvio on all my devices.
```

## Run Tests

```bash
cargo test --all-targets
```

## Credits

Inspired by [mesamirh/MovieBox-TUI](https://github.com/mesamirh/MovieBox-TUI).