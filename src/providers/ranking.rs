use crate::cache::{CachedImdbMeta, ResolvedStream};
use crate::config::AppConfig;
use serde::{Deserialize, Serialize};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicU64, Ordering};
use tracing::debug;

static ENGLISH_FILTERED_DROPPED: AtomicU64 = AtomicU64::new(0);

const BANNED_NON_ENGLISH_TOKENS: &[&str] = &[
    // Indian regional audio keywords (matched case-insensitively)
    "hindi", "hin", "tamil", "tam", "telugu", "tel",
    "malayalam", "mal", "kannada", "kan", "bengali", "ben",
    "punjabi", "pan", "marathi", "mar", "gujarati", "guj", "urdu", "urd",
    // European & other non-English dub keywords (Japanese kept for anime subs)
    "french", "fre", "fra", "vf", "vff", "truefrench",
    "german", "ger", "deu", "deutsch",
    "spanish", "spa", "espanol", "latino", "castellano",
    "italian", "ita", "italiano",
    "portuguese", "por", "dublado",
    "russian", "rus",
    "turkish", "tur",
    "arabic", "ara",
    "polish", "pol",
    "dutch", "dut", "nld",
    "indonesian", "ind",
    "vietnamese", "vie",
    "thai", "tha",
    "korean", "kor",
    "chinese", "chi", "zho", "mandarin", "cantonese",
];

const BANNED_NON_ENGLISH_PHRASES: &[&str] = &[
    " hindi dub ",
    " hindi dubbed ",
    " tamil dub ",
    " tamil dubbed ",
    " telugu dub ",
    " telugu dubbed ",
    " french dub ",
    " german dub ",
    " spanish dub ",
];

const ENGLISH_EXPLICIT_TOKENS: &[&str] = &["en", "eng", "english"];
const ENGLISH_EXPLICIT_PHRASES: &[&str] = &[" eng dub ", " english dub ", " english audio "];

/// Total streams dropped by the regional-audio guard since startup.
pub fn english_filtered_dropped_count() -> u64 {
    ENGLISH_FILTERED_DROPPED.load(Ordering::Relaxed)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EnglishGuardClass {
    English,
    Unknown,
    Banned,
}

fn classify_for_english_guard(stream: &ResolvedStream) -> EnglishGuardClass {
    // Single O(m) lowercase ASCII token pass over fast in-memory metadata fields (zero regex).
    let mut padded = String::with_capacity(
        stream.audio_language.len()
            + stream.filename.as_deref().map_or(0, str::len)
            + stream.provider.len()
            + stream.format.len()
            + 8,
    );
    padded.push(' ');
    let mut has_banned_tok = stream.is_hindi;
    let mut has_english_tok = false;

    for field in [
        stream.audio_language.as_str(),
        stream.filename.as_deref().unwrap_or(""),
        stream.provider.as_str(),
        stream.format.as_str(),
    ] {
        for tok in field
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|t| !t.is_empty())
        {
            let low = tok.to_ascii_lowercase();
            if BANNED_NON_ENGLISH_TOKENS.contains(&low.as_str()) {
                has_banned_tok = true;
            }
            if ENGLISH_EXPLICIT_TOKENS.contains(&low.as_str()) {
                has_english_tok = true;
            }
            padded.push_str(&low);
            padded.push(' ');
        }
    }

    if has_english_tok || ENGLISH_EXPLICIT_PHRASES.iter().any(|p| padded.contains(p)) {
        return EnglishGuardClass::English;
    }
    if has_banned_tok || BANNED_NON_ENGLISH_PHRASES.iter().any(|p| padded.contains(p)) {
        return EnglishGuardClass::Banned;
    }
    EnglishGuardClass::Unknown
}

/// Pure synchronous metadata check for whether a stream passes the strict English-only audio guard.
/// Always rejects streams with explicit non-English markers (including Hindi+English dual audio).
pub fn is_english_audio_allowed(
    stream: &ResolvedStream,
    _meta: Option<&CachedImdbMeta>,
    config: &AppConfig,
) -> bool {
    if !config.english_audio_only {
        return true;
    }
    classify_for_english_guard(stream) != EnglishGuardClass::Banned
}

/// Single-pass O(n) in-memory English-only audio guard run before ranking/formatting:
/// 1) Drops streams with explicit banned non-English markers (Hindi, Tamil, French, German, etc.).
/// 2) Keeps explicitly English AND clean Original/Unknown streams so high-res 1080p/4K streams
///    without an explicit "English" tag are not discarded when a 720p "English" stream exists.
/// 3) Fail-safe: on any unexpected panic, return the original unfiltered list untouched.
pub fn filter_english_audio_only(
    streams: Vec<ResolvedStream>,
    meta: Option<&CachedImdbMeta>,
    config: &AppConfig,
) -> Vec<ResolvedStream> {
    if !config.english_audio_only || streams.is_empty() {
        return streams;
    }
    let original_len = streams.len();
    let plan = catch_unwind(AssertUnwindSafe(|| {
        let mut keep_indices = Vec::with_capacity(streams.len());
        for (idx, s) in streams.iter().enumerate() {
            if !is_english_audio_allowed(s, meta, config) {
                continue;
            }
            if matches!(
                classify_for_english_guard(s),
                EnglishGuardClass::English | EnglishGuardClass::Unknown
            ) {
                keep_indices.push(idx);
            }
        }
        keep_indices
    }));

    match plan {
        Ok(keep_indices) => {
            let mut keep = vec![false; original_len];
            for idx in keep_indices {
                keep[idx] = true;
            }
            let out: Vec<ResolvedStream> = streams
                .into_iter()
                .enumerate()
                .filter_map(|(i, s)| if keep[i] { Some(s) } else { None })
                .collect();
            let dropped = original_len.saturating_sub(out.len());
            if dropped > 0 {
                let total = ENGLISH_FILTERED_DROPPED.fetch_add(dropped as u64, Ordering::Relaxed)
                    + dropped as u64;
                debug!(
                    "English-only guard dropped {dropped}/{original_len} streams (total={total})"
                );
            }
            out
        }
        Err(_) => {
            debug!("English-only guard recovered from unexpected panic; returning unfiltered list");
            streams
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StremioStream {
    pub name: String,
    pub description: String,
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub behavior_hints: Option<StremioBehaviorHints>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StremioBehaviorHints {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binge_group: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub video_size: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub not_web_ready: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StremioSubtitle {
    pub id: String,
    pub url: String,
    pub lang: String,
}

pub const DEFAULT_MAX_FILE_SIZE_BYTES: u64 = 5 * 1024 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioTier {
    English,
    Original,
    Unknown,
    BannedRegional,
}

/// Classify a stream into the global "English-First, Original-Second" audio matrix:
/// - Tier 1 (English / Dual-Audio English confirmed): +1000
/// - Tier 2 (Original: Japanese, Spanish, French, Korean, or Original): +800
/// - Tier 3 (Unknown / no metadata): +500
/// - Banned regional-only (Hindi, Tamil, Telugu without English): -1000
pub fn classify_audio_tier(stream: &ResolvedStream) -> AudioTier {
    let lang_lower = stream.audio_language.to_ascii_lowercase();
    let fname_lower = stream
        .filename
        .as_deref()
        .unwrap_or("")
        .to_ascii_lowercase();
    let combined = format!("{lang_lower} {fname_lower}");

    let has_token = |tokens: &[&str]| -> bool {
        combined
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|t| !t.is_empty() && tokens.contains(&t))
    };

    let is_english_confirmed = has_token(&["english", "eng", "en"])
        || combined.contains("eng dub")
        || combined.contains("english dub");
    let is_banned_regional = stream.is_hindi
        || has_token(&["hindi", "hin", "hi", "tamil", "tam", "telugu", "tel"]);
    let is_original = has_token(&[
        "japanese", "jpn", "ja", "spanish", "spa", "es", "french", "fre", "fr", "korean", "kor",
        "ko", "original", "sub",
    ]);

    if is_english_confirmed {
        // Tier 1: English or Dual/Multi-Audio with confirmed English track.
        AudioTier::English
    } else if is_banned_regional {
        // Pure regional-only track (no confirmed English).
        AudioTier::BannedRegional
    } else if is_original {
        AudioTier::Original
    } else {
        AudioTier::Unknown
    }
}

/// True when a stream uses browser/Smart-TV safe container + video + audio codecs.
pub fn is_stream_web_ready(stream: &ResolvedStream) -> bool {
    let fmt_upper = stream.format.to_ascii_uppercase();
    let vcodec_upper = stream.codec.to_ascii_uppercase();
    let acodec_upper = stream.audio_codec.to_ascii_uppercase();
    (stream.is_hls || matches!(fmt_upper.as_str(), "MP4" | "HLS" | "M3U8"))
        && (vcodec_upper.contains("H.264") || vcodec_upper.contains("AVC") || vcodec_upper.contains("X264"))
        && acodec_upper.contains("AAC")
}

/// True when a stream is a fast Tier-1 1080p+ English HLS/MP4 hit suitable for early-exit return.
pub fn is_fast_english_1080p_hit(stream: &ResolvedStream) -> bool {
    if classify_audio_tier(stream) != AudioTier::English || stream.height < 1080 {
        return false;
    }
    let fmt = stream.format.to_ascii_uppercase();
    stream.is_hls || fmt == "HLS" || fmt == "M3U8" || fmt == "MP4"
}

/// True when a stream qualifies to arm the 800ms soft-grace timer:
/// 1080p+ English (Tier 1) or Original (Tier 2) HLS/MP4 stream.
pub fn is_soft_grace_hit(stream: &ResolvedStream) -> bool {
    let tier = classify_audio_tier(stream);
    if !matches!(tier, AudioTier::English | AudioTier::Original) || stream.height < 1080 {
        return false;
    }
    let fmt = stream.format.to_ascii_uppercase();
    stream.is_hls || fmt == "HLS" || fmt == "M3U8" || fmt == "MP4"
}

/// Build the canonical Stremio `bingeGroup` identifier for automatic failover across streams:
/// - Movie:  `moviebox-addon|movie|{imdb_id}`
/// - Series: `moviebox-addon|series|{imdb_id}|{season}|{episode}`
pub fn build_binge_group(
    media_type: &str,
    imdb_id: &str,
    season: Option<u32>,
    episode: Option<u32>,
) -> String {
    match (season, episode) {
        (Some(s), Some(e)) if media_type.eq_ignore_ascii_case("series") => {
            format!("moviebox-addon|series|{imdb_id}|{s}|{e}")
        }
        _ => format!("moviebox-addon|{}|{imdb_id}", media_type.to_ascii_lowercase()),
    }
}

pub fn score_stream_for_webos(stream: &ResolvedStream, preferred_audio: &[String]) -> i32 {
    score_stream_for_webos_with_cap(stream, preferred_audio, Some(DEFAULT_MAX_FILE_SIZE_BYTES))
}

pub fn score_stream_for_webos_with_cap(
    stream: &ResolvedStream,
    _preferred_audio: &[String],
    max_file_size_bytes: Option<u64>,
) -> i32 {
    let tier = classify_audio_tier(stream);
    let mut score: i32 = match tier {
        AudioTier::English => 1000,
        AudioTier::Original => 800,
        AudioTier::Unknown => 500,
        AudioTier::BannedRegional => -1000,
    };

    // Aniwatch-API receives +1000 base tier priority across both English Dub and Sub anime streams.
    if stream.provider == "Aniwatch" && tier == AudioTier::Original {
        score += 200;
    }

    // Dual-audio with confirmed English gets a slight tie-break over single-track English.
    if tier == AudioTier::English && stream.is_dual_audio {
        score += 15;
    }

    // Hardware codec & container compatibility
    let vcodec = stream.codec.to_ascii_uppercase();
    let acodec = stream.audio_codec.to_ascii_uppercase();
    let fmt = stream.format.to_ascii_uppercase();

    if vcodec.contains("H.264") || vcodec.contains("AVC") || vcodec.contains("X264") {
        score += 80;
    } else if vcodec.contains("HEVC") || vcodec.contains("H.265") || vcodec.contains("X265") {
        score += 72;
    } else if vcodec.contains("AV1") {
        score -= 60;
    }

    if acodec.contains("AAC") || acodec.contains("AC3") || acodec.contains("EAC3") {
        score += 40;
    } else if acodec.contains("DTS") || acodec.contains("TRUEHD") {
        score -= 35;
    }

    if fmt == "MP4" {
        score += 45;
    } else if fmt == "HLS" || fmt == "M3U8" {
        score += 40;
    } else if fmt == "MKV" {
        score += 32;
    } else if fmt == "DASH" {
        score += 12;
    }

    // Resolution & smart max file-size cap (4K > 1440p > 1080p > 720p > SD, matching Nuvio plugin)
    score += match stream.height {
        2160.. => 120,
        1440..=2159 => 108,
        1080..=1439 => 96,
        720..=1079 => 64,
        _ => 24,
    };
    if let (Some(sz), Some(cap)) = (stream.file_size, max_file_size_bytes) {
        if sz > cap {
            score -= 220;
            if sz > cap.saturating_mul(2) {
                score -= 60;
            }
        } else if sz <= (cap * 7 / 10) && stream.height >= 720 {
            score += 20;
        }
    }

    // Upstream CDN rank
    score += stream.cdn_rank / 4;

    score
}

fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() {
        return true;
    }
    if h.len() < n.len() {
        return false;
    }
    h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

fn contains_token_ascii_ci(haystack: &str, needle: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() || h.len() < n.len() {
        return false;
    }
    for i in 0..=(h.len() - n.len()) {
        if h[i..i + n.len()].eq_ignore_ascii_case(n) {
            let left_ok = i == 0 || !h[i - 1].is_ascii_alphanumeric();
            let right_ok = i + n.len() == h.len() || !h[i + n.len()].is_ascii_alphanumeric();
            if left_ok && right_ok {
                return true;
            }
        }
    }
    false
}

/// Parse a human-readable file size like `"2.3GB"`, `"1500MB"`, `"800 MB"`, or `"10.5 Gb"`
/// into gigabytes (decimal: 1000 MB = 1 GB). Zero regex, zero heap allocations.
pub fn parse_file_size_gb(text: &str) -> Option<f64> {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        if bytes[i].is_ascii_digit() && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric()) {
            let num_start = i;
            while i < len && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if i < len && bytes[i] == b'.' && i + 1 < len && bytes[i + 1].is_ascii_digit() {
                i += 1;
                while i < len && bytes[i].is_ascii_digit() {
                    i += 1;
                }
            }
            let num_end = i;

            let mut j = i;
            while j < len && (bytes[j] == b' ' || bytes[j] == b'\t') {
                j += 1;
            }
            if j + 2 <= len {
                let unit = &bytes[j..j + 2];
                let unit_end = j + 2;
                let boundary_ok = unit_end == len || !bytes[unit_end].is_ascii_alphanumeric();
                if boundary_ok && (unit.eq_ignore_ascii_case(b"gb") || unit.eq_ignore_ascii_case(b"mb")) {
                    if let Ok(val) = text[num_start..num_end].parse::<f64>() {
                        if val.is_finite() && val > 0.0 {
                            let gb = if unit.eq_ignore_ascii_case(b"gb") {
                                val
                            } else {
                                val / 1000.0
                            };
                            return Some(gb);
                        }
                    }
                }
            }
        } else {
            i += 1;
        }
    }
    None
}

fn stream_parsed_size_gb(stream: &ResolvedStream) -> Option<f64> {
    stream
        .filename
        .as_deref()
        .and_then(parse_file_size_gb)
        .or_else(|| parse_file_size_gb(&stream.format))
        .or_else(|| parse_file_size_gb(&stream.provider))
}

fn is_fake_low_bitrate_1080p(stream: &ResolvedStream) -> bool {
    let fname = stream.filename.as_deref().unwrap_or("");
    contains_ascii_ci(fname, "1080p")
        && stream_parsed_size_gb(stream).is_some_and(|gb| gb < 0.8)
}

fn is_cam_or_ts_stream(stream: &ResolvedStream) -> bool {
    let fields = [
        stream.filename.as_deref().unwrap_or(""),
        stream.format.as_str(),
        stream.provider.as_str(),
    ];
    fields.iter().any(|f| {
        contains_token_ascii_ci(f, "cam")
            || contains_ascii_ci(f, "camrip")
            || contains_ascii_ci(f, "hdcam")
            || contains_ascii_ci(f, "hdts")
            || contains_ascii_ci(f, "telesync")
            || contains_ascii_ci(f, "telecine")
            || contains_ascii_ci(f, "screener")
    })
}

/// Pure in-memory metadata quality bonus/penalty inspecting only filename, format, and provider.
pub fn quality_score_bonus(stream: &ResolvedStream) -> i64 {
    let fields = [
        stream.filename.as_deref().unwrap_or(""),
        stream.format.as_str(),
        stream.provider.as_str(),
    ];
    let any_ci = |needles: &[&str]| -> bool {
        fields
            .iter()
            .any(|f| needles.iter().any(|n| contains_ascii_ci(f, n)))
    };

    let mut bonus: i64 = 0;

    if any_ci(&[
        "remux",
        "uhd",
        "hdr10",
        "hdr",
        "dolby vision",
        "dts-hd",
        "truehd",
        "atmos",
        "flac",
    ]) || fields.iter().any(|f| contains_token_ascii_ci(f, "dv"))
    {
        bonus += 300;
    }

    if any_ci(&["web-dl", "webdl", "bluray", "bdrip", "brrip"]) {
        bonus += 200;
    }

    if any_ci(&["hevc", "x265", "10bit"]) {
        bonus += 150;
    }

    if let Some(gb) = stream_parsed_size_gb(stream) {
        let whole_gb = (gb.floor() as i64).clamp(0, 10);
        bonus += whole_gb * 100;
    }

    if any_ci(&["ddp5.1", "dd5.1", "ddp 5.1"]) {
        bonus += 50;
    }

    if is_fake_low_bitrate_1080p(stream) {
        bonus -= 500;
    }

    if is_cam_or_ts_stream(stream) {
        bonus -= 300;
    }

    if any_ci(&["480p"]) {
        bonus -= 200;
    }

    bonus
}

/// When `QUALITY_FIRST=true`, hard-drop fake low-bitrate 1080p (< 0.8 GB) and CAM/TS streams
/// before ranking. When false (default), returns the list untouched.
pub fn filter_quality_first(
    streams: Vec<ResolvedStream>,
    config: &AppConfig,
) -> Vec<ResolvedStream> {
    if !config.quality_first || streams.is_empty() {
        return streams;
    }
    streams
        .into_iter()
        .filter(|s| !is_fake_low_bitrate_1080p(s) && !is_cam_or_ts_stream(s))
        .collect()
}

pub fn rank_streams(streams: Vec<ResolvedStream>, preferred_audio: &[String]) -> Vec<ResolvedStream> {
    rank_streams_with_cap(streams, preferred_audio, Some(DEFAULT_MAX_FILE_SIZE_BYTES))
}

pub fn rank_streams_with_cap(
    mut streams: Vec<ResolvedStream>,
    preferred_audio: &[String],
    max_file_size_bytes: Option<u64>,
) -> Vec<ResolvedStream> {
    streams.sort_by(|a, b| {
        let a_banned = classify_audio_tier(a) == AudioTier::BannedRegional;
        let b_banned = classify_audio_tier(b) == AudioTier::BannedRegional;
        let sb = score_stream_for_webos_with_cap(b, preferred_audio, max_file_size_bytes) as i64
            + quality_score_bonus(b);
        let sa = score_stream_for_webos_with_cap(a, preferred_audio, max_file_size_bytes) as i64
            + quality_score_bonus(a);
        a_banned
            .cmp(&b_banned)
            .then_with(|| b.height.cmp(&a.height))
            .then_with(|| sb.cmp(&sa))
            .then_with(|| b.cdn_rank.cmp(&a.cdn_rank))
    });
    streams
}

pub fn is_english_subtitle(lang: &str) -> bool {
    let l = lang.trim().to_ascii_lowercase();
    l == "en"
        || l == "eng"
        || l == "english"
        || l.starts_with("en-")
        || l.starts_with("en_")
        || l.contains("english")
}

/// Filter out banned regional-only streams when global English/Original/Unknown streams exist.
/// When `hindi_only` is explicitly false (global default), regional-only tracks stay out unless
/// nothing else is available; when `hindi_only` is explicitly true, keep Hindi if present.
pub fn filter_preferred_hindi_streams(
    streams: Vec<ResolvedStream>,
    hindi_only: bool,
) -> Vec<ResolvedStream> {
    if hindi_only {
        let has_hindi = streams.iter().any(|s| {
            s.is_hindi || s.audio_language.to_ascii_lowercase().contains("hindi")
        });
        if !has_hindi {
            return streams;
        }
        return streams
            .into_iter()
            .filter(|s| s.is_hindi || s.audio_language.to_ascii_lowercase().contains("hindi"))
            .collect();
    }

    let has_global = streams
        .iter()
        .any(|s| classify_audio_tier(s) != AudioTier::BannedRegional);
    if has_global {
        streams
            .into_iter()
            .filter(|s| classify_audio_tier(s) != AudioTier::BannedRegional)
            .collect()
    } else {
        streams
    }
}

/// Sort subtitles globally so English tracks always lead the Stremio subtitle array.
pub fn sort_subtitles_english_first(mut subs: Vec<StremioSubtitle>) -> Vec<StremioSubtitle> {
    subs.sort_by_key(|s| (!is_english_subtitle(&s.lang), s.lang.to_ascii_lowercase()));
    subs
}

pub fn format_stremio_stream(
    stream: &ResolvedStream,
    proxy_play_url: String,
    cache_hit: bool,
) -> StremioStream {
    format_stremio_stream_inner(stream, proxy_play_url, cache_hit, None, None)
}

pub fn format_stremio_stream_for_content(
    stream: &ResolvedStream,
    proxy_play_url: String,
    cache_hit: bool,
    media_type: &str,
    imdb_id: &str,
    season: Option<u32>,
    episode: Option<u32>,
) -> StremioStream {
    format_stremio_stream_with_meta(
        stream,
        proxy_play_url,
        cache_hit,
        media_type,
        imdb_id,
        season,
        episode,
        None,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn format_stremio_stream_with_meta(
    stream: &ResolvedStream,
    proxy_play_url: String,
    cache_hit: bool,
    media_type: &str,
    imdb_id: &str,
    season: Option<u32>,
    episode: Option<u32>,
    title: Option<&str>,
    year: Option<u16>,
) -> StremioStream {
    let binge = build_binge_group(media_type, imdb_id, season, episode);
    let release_filename = synthesize_release_filename(
        stream,
        media_type,
        season,
        episode,
        title,
        year,
    );
    format_stremio_stream_inner(stream, proxy_play_url, cache_hit, Some(binge), release_filename)
}

/// Build a PTT/AIOStreams-compatible release filename for `behaviorHints.filename`.
/// Keeps `stream.filename` when it already carries title/year (movies) or SxxExx (series),
/// and otherwise synthesizes a clean dot-separated name so AIOStreams Title/Year/Episode
/// matching does not filter out direct HTTP/HLS streams.
pub fn synthesize_release_filename(
    stream: &ResolvedStream,
    media_type: &str,
    season: Option<u32>,
    episode: Option<u32>,
    title: Option<&str>,
    year: Option<u16>,
) -> Option<String> {
    let is_series = media_type.eq_ignore_ascii_case("series") || (season.is_some() && episode.is_some());

    if let Some(existing) = stream.filename.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let lower = existing.to_ascii_lowercase();
        let has_episode = match (season, episode) {
            (Some(s), Some(e)) if is_series => {
                lower.contains(&format!("s{s:02}e{e:02}")) || lower.contains(&format!("{s}x{e:02}"))
            }
            _ => true,
        };
        let has_year = match year {
            Some(y) if !is_series => lower.contains(&y.to_string()),
            _ => true,
        };
        let has_title = match title {
            Some(t) => {
                let first_word = t
                    .split(|c: char| !c.is_ascii_alphanumeric())
                    .find(|w| w.len() >= 3)
                    .map(|w| w.to_ascii_lowercase());
                first_word.map(|w| lower.contains(&w)).unwrap_or(true)
            }
            None => true,
        };
        let has_resolution = lower.contains("2160p")
            || lower.contains("4k")
            || lower.contains("1080p")
            || lower.contains("720p")
            || lower.contains("480p");
        if has_episode && has_year && has_title && has_resolution {
            return Some(existing.to_string());
        }
    }

    let raw_title = title.map(str::trim).filter(|s| !s.is_empty())?;
    let clean_title: String = raw_title
        .split(|c: char| !c.is_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(".");
    if clean_title.is_empty() {
        return stream.filename.clone();
    }

    let mut parts: Vec<String> = vec![clean_title];
    if let Some(y) = year {
        parts.push(y.to_string());
    }
    if let (Some(s), Some(e)) = (season, episode) {
        if is_series {
            parts.push(format!("S{s:02}E{e:02}"));
        }
    }

    let res = match stream.height {
        2160.. => "2160p",
        1080..=2159 => "1080p",
        720..=1079 => "720p",
        h if h > 0 => "480p",
        _ => "1080p",
    };
    parts.push(res.to_string());
    parts.push("WEB-DL".to_string());

    let vcodec_upper = stream.codec.to_ascii_uppercase();
    let codec_tok = if vcodec_upper.contains("HEVC") || vcodec_upper.contains("H.265") || vcodec_upper.contains("X265") {
        "x265"
    } else if vcodec_upper.contains("AV1") {
        "AV1"
    } else {
        "x264"
    };
    parts.push(codec_tok.to_string());

    let acodec_upper = stream.audio_codec.to_ascii_uppercase();
    let audio_tok = if acodec_upper.contains("EAC3") {
        "DDP"
    } else if acodec_upper.contains("AC3") {
        "DD"
    } else if acodec_upper.contains("TRUEHD") {
        "TrueHD"
    } else if acodec_upper.contains("DTS") {
        "DTS"
    } else {
        "AAC"
    };
    parts.push(audio_tok.to_string());

    match classify_audio_tier(stream) {
        AudioTier::English if stream.is_dual_audio => {
            parts.push("Dual.Audio".to_string());
            parts.push("English".to_string());
        }
        AudioTier::English => parts.push("English".to_string()),
        AudioTier::Original | AudioTier::BannedRegional => {
            let lang_clean: String = stream
                .audio_language
                .split(|c: char| !c.is_alphanumeric())
                .filter(|p| !p.is_empty())
                .collect::<Vec<_>>()
                .join(".");
            if !lang_clean.is_empty() {
                parts.push(lang_clean);
            }
        }
        AudioTier::Unknown => {}
    }

    let fmt_upper = stream.format.to_ascii_uppercase();
    let ext = if fmt_upper == "MKV" {
        "mkv"
    } else if stream.is_hls || fmt_upper == "HLS" || fmt_upper == "M3U8" {
        "m3u8"
    } else {
        "mp4"
    };

    Some(format!("{}.{ext}", parts.join(".")))
}

fn format_stremio_stream_inner(
    stream: &ResolvedStream,
    proxy_play_url: String,
    cache_hit: bool,
    explicit_binge_group: Option<String>,
    explicit_filename: Option<String>,
) -> StremioStream {
    let res_badge = match stream.height {
        2160.. => "4K 2160p",
        1080..=2159 => "1080p",
        720..=1079 => "720p",
        h if h > 0 => "480p",
        _ => "HD",
    };

    let audio_badge = match classify_audio_tier(stream) {
        AudioTier::English if stream.is_dual_audio => "English • Dual-Audio",
        AudioTier::English => "English",
        AudioTier::Original => {
            if stream.audio_language.is_empty() {
                "Original"
            } else {
                stream.audio_language.as_str()
            }
        }
        AudioTier::Unknown => "Multi / Unknown",
        AudioTier::BannedRegional => stream.audio_language.as_str(),
    };

    let speed_icon = if cache_hit { "⚡" } else { "▶" };
    let short_prov = match stream.provider.as_str() {
        "MovieBox" => "MB",
        "Dramachi" => "DR",
        "4KHDHub" => "4KH",
        "OllyEmbed" => "OE",
        "Kari-MovySX" => "K-MX",
        "Kari-VidGold" => "K-VG",
        "EmbedSu" => "ES",
        "VidSrc" => "VS",
        "Aniwatch" => "AW",
        "SuperEmbed" => "SE",
        "SmashyStream" => "SM",
        "Consumet" => "CN",
        "Videasy" => "VE",
        "Vidora" => "VD",
        "VidRock" => "VR",
        "DahmerMovies" => "DM",
        "AnimeYubi" => "AY",
        "Catflix" => "CF",
        "Miruro" => "MR",
        other => other,
    };

    let name = format!(
        "{speed_icon} {short_prov} • {res_badge}\n{} • {audio_badge}",
        stream.codec
    );

    let size_part = stream
        .file_size
        .map(format_size_human)
        .map(|s| format!(" • 📦 {s}"))
        .unwrap_or_default();

    let vcodec_upper = stream.codec.to_ascii_uppercase();
    let acodec_upper = stream.audio_codec.to_ascii_uppercase();
    let is_web_ready = is_stream_web_ready(stream);
    let webos_ok = if is_web_ready {
        " • HW✓"
    } else if !vcodec_upper.contains("AV1")
        && !acodec_upper.contains("DTS")
        && !acodec_upper.contains("TRUEHD")
    {
        " • Ext/HW"
    } else {
        ""
    };

    let filename_line = stream
        .filename
        .as_deref()
        .map(|f| format!("\n📄 {f}"))
        .unwrap_or_default();

    let description = format!(
        "{} ({}) • {} + {}{size_part}{webos_ok}{filename_line}",
        stream.provider, stream.format, stream.codec, stream.audio_codec
    );

    let binge_group = explicit_binge_group.unwrap_or_else(|| {
        format!(
            "mb-{}-{}-{}",
            short_prov.to_ascii_lowercase(),
            res_badge.replace(' ', "").to_ascii_lowercase(),
            audio_badge
                .replace([' ', '•'], "")
                .to_ascii_lowercase()
        )
    });

    StremioStream {
        name,
        description,
        url: proxy_play_url,
        behavior_hints: Some(StremioBehaviorHints {
            binge_group: Some(binge_group),
            filename: explicit_filename.or_else(|| stream.filename.clone()),
            video_size: stream.file_size,
            not_web_ready: if is_web_ready { None } else { Some(true) },
        }),
    }
}

fn format_size_human(bytes: u64) -> String {
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.2} GB", b / GIB)
    } else {
        format!("{:.0} MB", b / MIB)
    }
}
