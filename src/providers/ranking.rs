use crate::cache::ResolvedStream;
use serde::{Deserialize, Serialize};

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

pub fn score_stream_for_webos(stream: &ResolvedStream, preferred_audio: &[String]) -> i32 {
    score_stream_for_webos_with_cap(stream, preferred_audio, Some(DEFAULT_MAX_FILE_SIZE_BYTES))
}

pub fn score_stream_for_webos_with_cap(
    stream: &ResolvedStream,
    preferred_audio: &[String],
    max_file_size_bytes: Option<u64>,
) -> i32 {
    let mut score: i32 = 0;

    // 1. Audio language preference (Hindi / Hindi Dub first, then English / English Dub)
    let lang_lower = stream.audio_language.to_ascii_lowercase();
    let fname_lower = stream
        .filename
        .as_deref()
        .unwrap_or("")
        .to_ascii_lowercase();
    let is_hindi_audio = stream.is_hindi
        || lang_lower.contains("hindi")
        || fname_lower.contains("hindi")
        || fname_lower.contains("hin dub")
        || fname_lower.contains("hindi dub");
    let is_english_audio = lang_lower.contains("english")
        || lang_lower == "en"
        || lang_lower == "eng"
        || lang_lower.contains("original")
        || fname_lower.contains("english")
        || fname_lower.contains("eng dub")
        || fname_lower.contains("english dub");

    let mut matched_idx: Option<usize> = None;
    for (idx, pref) in preferred_audio.iter().enumerate() {
        let p = pref.trim().to_ascii_lowercase();
        let hit = match p.as_str() {
            "hindi" | "hi" | "hin" => is_hindi_audio || (stream.is_dual_audio && !is_english_audio),
            "en" | "eng" | "english" => is_english_audio || stream.is_dual_audio,
            other => lang_lower.contains(other) || fname_lower.contains(other),
        };
        if hit {
            matched_idx = Some(idx);
            break;
        }
    }
    if let Some(idx) = matched_idx {
        score += 500 - (idx as i32) * 120;
        if is_hindi_audio && stream.is_dual_audio {
            score += 40;
        } else if is_hindi_audio {
            score += 25;
        } else if is_english_audio {
            score += 15;
        }
    } else if is_hindi_audio {
        score += 200;
    }

    // 2. LG webOS 22 (32LQ570BPSA) hardware codec & container compatibility
    let vcodec = stream.codec.to_ascii_uppercase();
    let acodec = stream.audio_codec.to_ascii_uppercase();
    let fmt = stream.format.to_ascii_uppercase();

    if vcodec.contains("H.264") || vcodec.contains("AVC") || vcodec.contains("X264") {
        score += 80;
    } else if vcodec.contains("HEVC") || vcodec.contains("H.265") || vcodec.contains("X265") {
        score += 72;
    } else if vcodec.contains("AV1") {
        // Older 32LQ570BPSA SoCs lack hardware AV1; demote below H.264/HEVC
        score -= 60;
    }

    if acodec.contains("AAC") || acodec.contains("AC3") || acodec.contains("EAC3") {
        score += 40;
    } else if acodec.contains("DTS") || acodec.contains("TRUEHD") {
        score -= 35;
    }

    if fmt == "MP4" {
        score += 45;
    } else if fmt == "MKV" {
        score += 32;
    } else if fmt == "DASH" {
        score += 12;
    }

    // 3. Resolution & smart max file-size cap (strongly demote oversized >cap remuxes over Wi-Fi)
    score += match stream.height {
        2160.. => 120,
        1080..=2159 => 96,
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

    // 4. Upstream CDN rank
    score += stream.cdn_rank / 4;

    score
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
        let sb = score_stream_for_webos_with_cap(b, preferred_audio, max_file_size_bytes);
        let sa = score_stream_for_webos_with_cap(a, preferred_audio, max_file_size_bytes);
        sb.cmp(&sa)
            .then_with(|| b.height.cmp(&a.height))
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

/// When Hindi-only preference is active, keep only Hindi/Dual-Audio streams whenever
/// at least one Hindi stream is available; otherwise fall back to the full list so
/// non-Hindi titles still play cleanly.
pub fn filter_preferred_hindi_streams(
    streams: Vec<ResolvedStream>,
    hindi_only: bool,
) -> Vec<ResolvedStream> {
    if !hindi_only {
        return streams;
    }
    let has_hindi = streams.iter().any(|s| {
        s.is_hindi || s.is_dual_audio || s.audio_language.to_ascii_lowercase().contains("hindi")
    });
    if !has_hindi {
        return streams;
    }
    streams
        .into_iter()
        .filter(|s| {
            s.is_hindi
                || s.is_dual_audio
                || s.audio_language.to_ascii_lowercase().contains("hindi")
        })
        .collect()
}

pub fn format_stremio_stream(
    stream: &ResolvedStream,
    proxy_play_url: String,
    cache_hit: bool,
) -> StremioStream {
    let res_badge = match stream.height {
        2160.. => "4K 2160p",
        1080..=2159 => "1080p",
        720..=1079 => "720p",
        h if h > 0 => "480p",
        _ => "HD",
    };

    let audio_badge = if stream.is_hindi && stream.is_dual_audio {
        "Hindi + Dual-Audio"
    } else if stream.is_hindi {
        "Hindi"
    } else if stream.is_dual_audio {
        "Dual-Audio"
    } else {
        stream.audio_language.as_str()
    };

    let speed_icon = if cache_hit { "⚡" } else { "▶" };
    let short_prov = match stream.provider.as_str() {
        "MovieBox" => "MB",
        "Dramachi" => "DR",
        "4KHDHub" => "4KH",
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

    let webos_ok = if !stream.codec.eq_ignore_ascii_case("AV1")
        && !stream.audio_codec.eq_ignore_ascii_case("DTS")
        && !stream.audio_codec.eq_ignore_ascii_case("TRUEHD")
    {
        " • webOS HW✓"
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

    let binge_group = format!(
        "mb-{}-{}-{}",
        short_prov.to_ascii_lowercase(),
        res_badge.replace(' ', "").to_ascii_lowercase(),
        audio_badge.replace(' ', "").to_ascii_lowercase()
    );

    StremioStream {
        name,
        description,
        url: proxy_play_url,
        behavior_hints: Some(StremioBehaviorHints {
            binge_group: Some(binge_group),
            filename: stream.filename.clone(),
            video_size: stream.file_size,
            not_web_ready: None,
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
