# MovieBox Private Stremio Addon

A fast, private, self-hosted Stremio addon written in Rust.

It runs directly on an Android phone (via Termux), Windows, Linux, or Docker, and streams smoothly to LG webOS TV (Stremio Origin), Stremio Web, desktop, and mobile.

## Why It Feels Fast

- **In-process providers:** Calls MovieBox, Dramachi, and 4KHDHub directly in Rust without spawning slow browser or TUI subprocesses.
- **Parallel Range buffer:** Splits video downloads into parallel HTTP Range chunks in RAM so playback starts fast and seeks smoothly.
- **Smart stream ranking:** Prioritizes Hindi / Hindi Dub first, then English / English Dub, and prefers hardware-friendly codecs for LG webOS TVs.
- **Max file-size cap:** Demotes giant files (over 5 GB by default) so TVs over Wi-Fi pick buffer-free streams first.
- **English subtitles:** Filters subtitle results to English tracks when enabled.
- **Multi-tier cache:** Saves metadata and stream lookups in SQLite + RAM so repeat and next-episode loads take milliseconds.

## Quick Start on Android (Termux + Tailscale HTTPS)

Stremio Web, Stremio Desktop, and LG webOS TV block plain `http://` LAN links. Using Tailscale Funnel gives your phone a free, permanent `https://` link with no domain needed.

1. Install **Termux** (from F-Droid or GitHub, not the Play Store) and run:
```bash
pkg update && pkg upgrade -y
pkg install -y rust clang pkg-config make tmux curl tar
```

2. Clone this repo into your Termux home folder:
```bash
git clone https://github.com/Boss17536/moviebox-stremio-addon.git ~/stremio-addon
cd ~/stremio-addon
```

3. Create `.env` with your own random secret key:
```bash
cp .env.example .env
# Edit .env and replace SECRET_KEY with a long random hex string (at least 16 chars)
# Set BIND_ADDR=0.0.0.0 and leave PUBLIC_BASE_URL= blank
```

4. Build the release binary:
```bash
cargo build --release --bin moviebox-stremio-addon -j 4
```

5. Start the addon inside `tmux` with a wake-lock:
```bash
termux-wake-lock
tmux new -d -s stremio 'cd ~/stremio-addon && ./target/release/moviebox-stremio-addon'
```

6. Install Tailscale static ARM64 binaries in `~/.local/bin`, start `tailscaled --tun=userspace-networking`, sign in once, and turn on Funnel:
```bash
tailscale funnel --bg 7000
```

7. Paste your permanent HTTPS link into **Stremio -> Addons -> Add Addon**:
```text
https://<your-device>.<your-tailnet>.ts.net/<YOUR_SECRET_KEY>/manifest.json
```

## Quick Start on Windows / Docker

**Windows (PowerShell):**
```powershell
.\run-local.ps1
```

**Docker (VPS with optional Caddy HTTPS):**
```bash
cp .env.example .env
# Edit .env with your SECRET_KEY and PUBLIC_BASE_URL
docker compose up -d --build
```

## Using This With an AI Assistant

If you want your AI assistant to set this up for you on Termux, Windows, or a VPS, paste this prompt:

```text
Clone https://github.com/Boss17536/moviebox-stremio-addon.git and help me set it up.
Generate a strong random SECRET_KEY in .env, keep PUBLIC_BASE_URL blank, build the release binary, and put it behind HTTPS (Tailscale Funnel or Cloudflare Tunnel) so it works on Stremio Web and LG webOS TV.
```

## Verification

```bash
cargo test --all-targets
```