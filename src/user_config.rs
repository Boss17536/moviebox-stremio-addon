use crate::cache::ResolvedStream;
use crate::providers::ranking::is_stream_web_ready;
use base64::engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

pub const MAX_RAW_CONFIG_LEN: usize = 1024;
pub const MAX_DECODED_CONFIG_BYTES: usize = 768;
pub const MAX_PROVIDER_FILTERS: usize = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum AudioPref {
    #[default]
    English,
    Original,
    Portuguese,
    Spanish,
    French,
    Italian,
    Hindi,
    All,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum MaxQuality {
    #[default]
    #[serde(rename = "4k")]
    Uhd4k,
    #[serde(rename = "1080p")]
    Fhd1080,
    #[serde(rename = "720p")]
    Hd720,
}

impl MaxQuality {
    pub fn max_height(self) -> u32 {
        match self {
            MaxQuality::Uhd4k => 4320,
            MaxQuality::Fhd1080 => 1080,
            MaxQuality::Hd720 => 720,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderFilter {
    Moviebox,
    Fourkhdhub,
    Dramachi,
    Miruro,
    Aniwatch,
    Catflix,
    Consumet,
    Videasy,
    Vidora,
    Vidrock,
    Dahmermovies,
    Animeyubi,
    Ollyembed,
    Embedsu,
    Superembed,
    Smashystream,
    Kari,
}

impl ProviderFilter {
    pub fn matches_provider_name(self, provider: &str) -> bool {
        let p = provider.trim().to_ascii_lowercase();
        match self {
            ProviderFilter::Moviebox => p == "moviebox",
            ProviderFilter::Fourkhdhub => p == "4khdhub",
            ProviderFilter::Dramachi => p == "dramachi",
            ProviderFilter::Miruro => p == "miruro",
            ProviderFilter::Aniwatch => p == "aniwatch",
            ProviderFilter::Catflix => p == "catflix",
            ProviderFilter::Consumet => p == "consumet",
            ProviderFilter::Videasy => p == "videasy",
            ProviderFilter::Vidora => p == "vidora",
            ProviderFilter::Vidrock => p == "vidrock",
            ProviderFilter::Dahmermovies => p == "dahmermovies",
            ProviderFilter::Animeyubi => p == "animeyubi",
            ProviderFilter::Ollyembed => p == "ollyembed",
            ProviderFilter::Embedsu => p == "embedsu" || p == "vidsrc",
            ProviderFilter::Superembed => p == "superembed",
            ProviderFilter::Smashystream => p == "smashystream",
            ProviderFilter::Kari => p.starts_with("kari"),
        }
    }
}

/// Strictly allowlisted user preferences decoded from a URL-safe base64 path segment.
/// Never accepts arbitrary URLs, hostnames, or free-form strings (SSRF-proof by construction).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct UserConfig {
    pub audio: AudioPref,
    pub max_quality: MaxQuality,
    pub hide_not_web_ready: bool,
    pub providers: Vec<ProviderFilter>,
}

impl UserConfig {
    pub fn decode_b64url(raw: &str) -> Result<Self, &'static str> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.len() > MAX_RAW_CONFIG_LEN {
            return Err("config parameter empty or exceeds maximum length");
        }
        let decoded = URL_SAFE_NO_PAD
            .decode(trimmed)
            .or_else(|_| URL_SAFE.decode(trimmed))
            .map_err(|_| "invalid base64url config")?;
        if decoded.len() > MAX_DECODED_CONFIG_BYTES {
            return Err("decoded config exceeds maximum size");
        }
        let mut cfg: UserConfig =
            serde_json::from_slice(&decoded).map_err(|_| "invalid or disallowed config fields")?;
        if cfg.providers.len() > MAX_PROVIDER_FILTERS {
            return Err("too many provider filters");
        }
        let mut seen = HashSet::new();
        cfg.providers.retain(|p| seen.insert(*p));
        Ok(cfg)
    }

    pub fn encode_b64url(&self) -> Result<String, serde_json::Error> {
        let json = serde_json::to_vec(self)?;
        Ok(URL_SAFE_NO_PAD.encode(json))
    }

    /// Apply user preferences strictly post-cache so the shared IMDb/episode cache never fragments.
    pub fn filter_streams_post_cache(&self, streams: Vec<ResolvedStream>) -> Vec<ResolvedStream> {
        let max_h = self.max_quality.max_height();
        let has_provider_filter = !self.providers.is_empty();

        streams
            .into_iter()
            .filter(|s| {
                if has_provider_filter
                    && !self
                        .providers
                        .iter()
                        .any(|pf| pf.matches_provider_name(&s.provider))
                {
                    return false;
                }
                if s.height > 0 && s.height > max_h {
                    return false;
                }
                if self.hide_not_web_ready && !is_stream_web_ready(s) {
                    return false;
                }
                true
            })
            .collect()
    }

    /// Score bonus for user-selected audio language (applied post-cache during ranking).
    pub fn audio_bonus(&self, stream: &ResolvedStream) -> i32 {
        let combined = format!(
            "{} {}",
            stream.audio_language.to_ascii_lowercase(),
            stream.filename.as_deref().unwrap_or("").to_ascii_lowercase()
        );
        let has_tok = |tokens: &[&str]| -> bool {
            combined
                .split(|c: char| !c.is_ascii_alphanumeric())
                .any(|t| !t.is_empty() && tokens.contains(&t))
        };

        match self.audio {
            AudioPref::English | AudioPref::All => 0,
            AudioPref::Original => {
                if has_tok(&["original", "japanese", "jpn", "ja", "korean", "kor", "ko", "sub"]) {
                    400
                } else {
                    0
                }
            }
            AudioPref::Portuguese => {
                if has_tok(&["portuguese", "ptbr", "dublado", "por", "pt"])
                    || combined.contains("pt-br")
                    || combined.contains("pt_br")
                    || combined.contains("brazil")
                {
                    1200
                } else {
                    0
                }
            }
            AudioPref::Spanish => {
                if has_tok(&["spanish", "latino", "castellano", "esp", "spa", "es"]) {
                    1200
                } else {
                    0
                }
            }
            AudioPref::French => {
                if has_tok(&["french", "vf", "vff", "vostfr", "fre", "fra", "fr"]) {
                    1200
                } else {
                    0
                }
            }
            AudioPref::Italian => {
                if has_tok(&["italian", "ita", "it"]) {
                    1200
                } else {
                    0
                }
            }
            AudioPref::Hindi => {
                if stream.is_hindi || has_tok(&["hindi", "hin", "hi"]) {
                    2400
                } else {
                    0
                }
            }
        }
    }
}
