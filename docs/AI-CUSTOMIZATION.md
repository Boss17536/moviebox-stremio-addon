# Customizing MovieBox Stremio Addon With AI (Beginner Guide)

Want Hindi, Spanish, Italian, or Portuguese streams ranked at the top? Want **4K/1080p only**? Want to plug in a local streaming API from your country? You do **not** need to know Rust — you can fork this repo, hand the right file to **ChatGPT**, **Claude**, or any coding AI, paste one of the prompts below, and compile your own custom binary.

> **Important: Customizing Does NOT Slow Down the Addon**
>
> Editing ranking weights (`src/providers/ranking.rs`), config/resolution filters (`src/config.rs`, `src/providers/mod.rs`), or adding a new provider module (`src/providers/<name>.rs`) **does NOT touch the core speed, caching, or async architecture**:
> - The lock-free `DashMap` RAM cache + SQLite backing (`src/cache.rs`) stays untouched.
> - Parallel `tokio::task::JoinSet` fan-out, soft-grace early exit, and circuit breakers (`src/providers/mod.rs`) stay untouched.
> - The parallel HTTP Range ring-buffer proxy and zero-copy HLS streamer (`src/proxy.rs`) stay untouched.
> - The SSRF & Anti-DNS-Rebinding Security Gateway (`src/security.rs`, `src/host_pool.rs`) stays untouched.
>
> Your custom build stays **sub-second and ultra-fast** — just don't ask the AI to remove `tokio`, `DashMap`, `AntiRebindResolver`, `strict_redirect_policy`, or `validate_playback_url`.

---

## Before You Start: Fork & Clone

1. Click **Fork** on GitHub (`https://github.com/Boss17536/moviebox-stremio-addon`).
2. Install Rust (one time):
   - **Linux / macOS / Termux:** `curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh`
   - **Windows:** install from [rustup.rs](https://rustup.rs) (choose `x86_64-pc-windows-msvc` with Visual Studio C++ Build Tools, **or** `x86_64-pc-windows-gnu` with MinGW).
3. Clone **your** fork:
   ```bash
   git clone https://github.com/<YOUR-USERNAME>/moviebox-stremio-addon.git
   cd moviebox-stremio-addon
   ```

### Files Safe to Hand to AI

| File | What It Controls | Safe for AI Edits? |
| :--- | :--- | :--- |
| `src/providers/ranking.rs` | Language priority, codec/resolution scoring, Hindi/regional filters, `notWebReady` hints | Yes |
| `src/config.rs` | Env vars, defaults (`preferred_audio`, `hindi_only`, `max_file_size_gb`, `ultra_fast_mode`, `enable_*`) | Yes |
| `src/providers/<new>.rs` | New standalone provider module returning `Vec<ResolvedStream>` | Yes |
| `src/providers/mod.rs` | Registering/spawning providers inside `ProviderHub::query_all_providers` and post-cache filtering | Yes (keep `JoinSet` + timeouts) |
| `src/security.rs`, `src/host_pool.rs`, `src/proxy.rs` | Security Gateway, DNS rebinding protection, Range ring-buffer, HLS/DASH sanitizer | **Leave untouched** |

---

## Copy-Pasteable AI Prompts

Upload or paste the referenced file(s) along with the prompt into ChatGPT / Claude / Cursor / Codex.

### Prompt 1: Prioritize Hindi (or Italian / Spanish / Portuguese / French) Over English

> Replace `Hindi` below with your preferred language (`Italian`, `Spanish`, `Portuguese`, `French`, `German`, etc.) and adjust its tokens.

```text
Rewrite `src/providers/ranking.rs` in my Rust Stremio addon (`moviebox-stremio-addon`) to heavily prioritize Hindi audio over English.

Context from the codebase:
- `ResolvedStream` (in `src/cache.rs`) has: `provider`, `url`, `format`, `codec`, `audio_codec`, `audio_language`, `is_hindi`, `is_dual_audio`, `height`, `file_size`, `filename`, `is_hls`, `cdn_rank`.
- Existing functions that other modules import and MUST keep the exact same signatures:
  `AudioTier`, `classify_audio_tier`, `is_stream_web_ready`, `is_fast_english_1080p_hit`,
  `is_soft_grace_hit`, `build_binge_group`, `score_stream_for_webos`,
  `score_stream_for_webos_with_cap`, `rank_streams`, `rank_streams_with_cap`,
  `is_english_subtitle`, `filter_preferred_hindi_streams`,
  `sort_subtitles_english_first`, `format_stremio_stream`,
  `format_stremio_stream_for_content`, `format_stremio_stream_with_meta`,
  `synthesize_release_filename`.

Requirements:
1. Give confirmed Hindi streams (`stream.is_hindi` or tokens `hindi`, `hin`, `hi`, `bollywood`) the highest audio score (+2000), Dual-Audio Hindi+English slightly higher (+2050), English second (+1000), Original third (+800), Unknown fourth (+500), and keep other unrelated regional-only tracks lower.
2. In `filter_preferred_hindi_streams`, do NOT drop Hindi streams when `hindi_only` is `false`.
3. Do NOT change caching, async code, security checks, or proxy behavior.
4. Keep `cargo test --all-targets` compiling cleanly with zero warnings (update any unit test assertions in `tests/integration_tests.rs` only if they specifically asserted English > Hindi).
5. Return the full updated `src/providers/ranking.rs` (and any test diff needed).
```

---

### Prompt 2: ONLY Return 4K / 1080p Streams (Drop 720p & 480p)

```text
Modify `src/config.rs` and the post-cache filtering logic in `src/providers/mod.rs` so this addon ONLY returns 4K (2160p), 1440p, and 1080p streams and drops lower resolutions (720p, 480p, SD).

Requirements:
1. Add an optional env var `MIN_HEIGHT` (default `1080`, clamped `0..=2160`) to `FileConfig`, `AppConfig`, `AppConfig::load()`, and `AppConfig::for_test()` (default `0` in `for_test()` so existing unit tests stay green).
2. Filter streams with `s.height > 0 && s.height < self.config.min_height` STRICTLY post-cache inside `ProviderHub::resolve_streams_with_config` (in `src/providers/mod.rs`) so the shared `DashMap` + SQLite cache (`src/cache.rs`) is never fragmented or altered.
3. Also make sure `is_soft_grace_hit` / early-exit logic stays unchanged so fast 1080p+ discovery remains sub-second.
4. Keep all SSRF, DNS-rebinding, proxy, and caching code untouched.
5. Return only the minimal diffs for `src/config.rs` and `src/providers/mod.rs`.
```

> **Tip (zero code edit alternative):** If you don't want to drop lower resolutions permanently, use the built-in config path segment `/<SECRET_KEY>/c/<BASE64URL>/manifest.json` (`src/user_config.rs`), which filters `max_quality`, `audio`, `hide_not_web_ready`, and `providers` post-cache without recompiling.

---

### Prompt 3: Add a New Local Provider From Your Country's JSON API

```text
Write a new Rust provider module at `src/providers/my_provider.rs` for `moviebox-stremio-addon` and wire it into `src/providers/mod.rs` and `src/config.rs`.

Here is the API schema for my provider:
<PASTE EXAMPLE REQUEST URL(S) AND SAMPLE JSON RESPONSE HERE>

Codebase contracts (use these exact types — do NOT invent new crates or alter `Cargo.toml`):
- `CachedImdbMeta` (`src/cache.rs`): `imdb_id`, `media_type` ("movie" | "series"), `title`, `year: Option<u16>`, `tmdb_id: Option<u64>`, `anilist_id: Option<u64>`, `genres: Vec<String>`, `episode_titles`.
- `ResolvedStream` (`src/cache.rs`):
  `provider`, `url`, `format` ("HLS" | "MP4" | "MKV"), `codec` ("H.264" | "HEVC" | "AV1"),
  `audio_codec` ("AAC" | "AC3" | "EAC3" | "DTS" | "TrueHD"), `audio_language`, `is_hindi`,
  `is_dual_audio`, `height: u32`, `file_size: Option<u64>`, `filename: Option<String>`,
  `referer: Option<String>`, `origin: Option<String>`, `user_agent: Option<String>`,
  `cookie: Option<String>`, `resource_id: Option<String>`, `is_dash: bool`, `is_hls: bool`,
  `cdn_rank: i32`, `known_size: Option<u64>`.
- Use the shared `reqwest::Client` passed into `ProviderHub` (it already enforces `AntiRebindResolver` and `strict_redirect_policy`). Never build a bare `reqwest::Client::new()`.
- Validate EVERY scraped stream URL with `crate::providers::fourkhdhub::validate_playback_url(&url)` when `!allow_insecure_test_upstream`.
- Set a tight per-request timeout (3–4s) and return `Vec<ResolvedStream>` cleanly on misses.
- Spawn it concurrently inside the existing `JoinSet` in `ProviderHub::query_all_providers` behind `ENABLE_MY_PROVIDER` (default `true`) and `!self.metrics.is_provider_cooling("my_provider")`.
- Respect `ultra_fast_mode`: skip spawning when `self.config.ultra_fast_mode` is `true` unless I explicitly ask otherwise.
- Do NOT touch `src/security.rs`, `src/host_pool.rs`, `src/cache.rs`, or `src/proxy.rs`.
- Include 1 offline unit test parsing the sample JSON above.
```

---

## Check, Build & Run Your Custom Binary

After applying the AI's edits, always run tests first — if anything fails, paste the exact compiler error back into the AI chat.

### 1. Run Tests (Catches Mistakes Immediately)

```bash
# Linux / macOS / Termux
cargo test --all-targets
```

```powershell
# Windows (PowerShell, MinGW GNU toolchain)
cargo +stable-x86_64-pc-windows-gnu test --all-targets
```

### 2. Compile Optimized Release Binary

```bash
# Linux / macOS / Termux
cargo build --release
```

```powershell
# Windows (PowerShell, MSVC or GNU)
cargo build --release
# or if using GNU toolchain:
cargo +stable-x86_64-pc-windows-gnu build --release
```

Binary output path:
- **Linux / macOS / Termux:** `./target/release/moviebox-stremio-addon`
- **Windows:** `.\target\release\moviebox-stremio-addon.exe`

### 3. Run It

**Quick standalone run** (auto-creates `.env` with a fresh 64-char `SECRET_KEY` on first launch and prints your `http://127.0.0.1:7000/<SECRET_KEY>/manifest.json` URL):

```bash
# Linux / macOS / Termux
./target/release/moviebox-stremio-addon
```

```powershell
# Windows (PowerShell)
.\target\release\moviebox-stremio-addon.exe
```

**Replace your existing `addon` installer binary** (keeps your existing `.env`, `SECRET_KEY`, and `cloudflared` tunnel intact):

- **Windows (PowerShell):**
  ```powershell
  addon stop
  Copy-Item .\target\release\moviebox-stremio-addon.exe "$env:LOCALAPPDATA\moviebox-stremio-addon\moviebox-stremio-addon.exe" -Force
  addon
  ```
- **Linux:**
  ```bash
  addon stop
  cp ./target/release/moviebox-stremio-addon "$HOME/.local/share/moviebox-stremio-addon/moviebox-stremio-addon"
  addon
  ```
- **macOS:**
  ```bash
  addon stop
  cp ./target/release/moviebox-stremio-addon "$HOME/Library/Application Support/moviebox-stremio-addon/moviebox-stremio-addon"
  addon
  ```
- **Android (Termux):**
  ```bash
  addon stop
  cp ./target/release/moviebox-stremio-addon "$HOME/moviebox-stremio-addon/moviebox-stremio-addon"
  addon
  ```

---

## Safety Checklist Before Running AI-Generated Changes

- [ ] No new unreviewed crates added to `Cargo.toml`.
- [ ] `AntiRebindResolver` and `strict_redirect_policy` are still intact in `src/host_pool.rs` and `src/security.rs`.
- [ ] New provider validates every returned URL with `validate_playback_url`.
- [ ] Never commit `.env` or `data/` to your public fork (`git status` before `git push`).
- [ ] `cargo test --all-targets` passes with zero errors (including `test_security_gateway_blocks_ssrf_rebind_redirects_and_manifests`).
