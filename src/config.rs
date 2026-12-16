use serde::{Deserialize, Serialize};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use thiserror::Error;

pub const DEFAULT_MOVIEBOX_HOSTS: &[&str] = &[
    "https://api6.aoneroom.com",
    "https://api5.aoneroom.com",
    "https://api4.aoneroom.com",
    "https://api4sg.aoneroom.com",
    "https://api3.aoneroom.com",
    "https://api6sg.aoneroom.com",
    "https://api.inmoviebox.com",
];

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("SECRET_KEY is required and must be at least 16 characters (set in .env, config.toml, or env)")]
    MissingOrWeakSecretKey,
    #[error("Invalid configuration value for {0}: {1}")]
    InvalidValue(&'static str, String),
    #[error("Failed to read config file {0}: {1}")]
    Io(String, std::io::Error),
    #[error("Failed to parse TOML config {0}: {1}")]
    Toml(String, toml::de::Error),
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
struct FileConfig {
    secret_key: Option<String>,
    stream_signing_secret: Option<String>,
    bind_addr: Option<String>,
    port: Option<u16>,
    public_base_url: Option<String>,
    prefetch_workers: Option<usize>,
    chunk_size_kb: Option<usize>,
    chunk_size_mb: Option<usize>,
    ring_buffer_mb: Option<usize>,
    head_prefetch_kb: Option<usize>,
    tail_prefetch_kb: Option<usize>,
    idle_timeout_secs: Option<u64>,
    stream_token_ttl_secs: Option<u64>,
    preferred_audio: Option<Vec<String>>,
    hindi_only: Option<bool>,
    english_subtitles_only: Option<bool>,
    max_file_size_gb: Option<f64>,
    prewarm_top_stream: Option<bool>,
    sqlite_path: Option<String>,
    cinemeta_base_url: Option<String>,
    moviebox_hosts: Option<Vec<String>>,
    fourkhdhub_url: Option<String>,
    dramachi_url: Option<String>,
    enable_fourkhdhub: Option<bool>,
    enable_dramachi: Option<bool>,
    hedge_delay_ms: Option<u64>,
    stream_cache_ttl_secs: Option<u64>,
    allow_insecure_test_upstream: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub secret_key: String,
    pub stream_signing_secret: Option<String>,
    pub bind_addr: String,
    pub port: u16,
    pub public_base_url: Option<String>,
    pub prefetch_workers: usize,
    pub chunk_size_bytes: usize,
    pub ring_buffer_bytes: usize,
    pub head_prefetch_bytes: usize,
    pub tail_prefetch_bytes: usize,
    pub idle_timeout_secs: u64,
    pub stream_token_ttl_secs: u64,
    pub preferred_audio: Vec<String>,
    pub hindi_only: bool,
    pub english_subtitles_only: bool,
    pub max_file_size_bytes: Option<u64>,
    pub prewarm_top_stream: bool,
    pub sqlite_path: PathBuf,
    pub cinemeta_base_url: String,
    pub moviebox_hosts: Vec<String>,
    pub fourkhdhub_url: String,
    pub dramachi_url: String,
    pub enable_fourkhdhub: bool,
    pub enable_dramachi: bool,
    pub hedge_delay_ms: u64,
    pub stream_cache_ttl_secs: u64,
    pub allow_insecure_test_upstream: bool,
}

impl AppConfig {
    /// Load configuration from `.env` (if present), optional `config.toml`, and environment variables.
    pub fn load() -> Result<Self, ConfigError> {
        let _ = dotenvy::dotenv();

        let config_path = env::var("CONFIG_PATH").unwrap_or_else(|_| "config.toml".to_string());
        let file_cfg = if Path::new(&config_path).exists() {
            let raw = fs::read_to_string(&config_path)
                .map_err(|e| ConfigError::Io(config_path.clone(), e))?;
            toml::from_str::<FileConfig>(&raw)
                .map_err(|e| ConfigError::Toml(config_path, e))?
        } else {
            FileConfig::default()
        };

        let secret_key = env_non_empty("SECRET_KEY")
            .or(file_cfg.secret_key)
            .unwrap_or_default()
            .trim()
            .to_string();

        if secret_key.len() < 16 || secret_key.eq_ignore_ascii_case("change_me_to_random_hex") {
            return Err(ConfigError::MissingOrWeakSecretKey);
        }
        if secret_key.contains('/') || secret_key.contains('?') || secret_key.contains('#') {
            return Err(ConfigError::InvalidValue(
                "SECRET_KEY",
                "must be URL-path safe (no /, ?, or #)".to_string(),
            ));
        }

        let stream_signing_secret = env_non_empty("STREAM_SIGNING_SECRET")
            .or(file_cfg.stream_signing_secret);

        let bind_addr = env_non_empty("BIND_ADDR")
            .or_else(|| env_non_empty("HOST"))
            .or(file_cfg.bind_addr)
            .unwrap_or_else(|| "127.0.0.1".to_string());

        let port = parse_env_u16("PORT")?
            .or(file_cfg.port)
            .unwrap_or(7000);

        let public_base_url = env_non_empty("PUBLIC_BASE_URL")
            .or(file_cfg.public_base_url)
            .map(|u| u.trim_end_matches('/').to_string());

        let prefetch_workers = parse_env_usize("PREFETCH_WORKERS")?
            .or(file_cfg.prefetch_workers)
            .unwrap_or(8)
            .clamp(1, 16);

        let chunk_size_kb = if let Some(kb) = parse_env_usize("CHUNK_SIZE_KB")?.or(file_cfg.chunk_size_kb) {
            kb.clamp(64, 16_384)
        } else if let Some(mb) = parse_env_usize("CHUNK_SIZE_MB")?.or(file_cfg.chunk_size_mb) {
            (mb.clamp(1, 16)) * 1024
        } else {
            1024
        };

        let ring_buffer_mb = parse_env_usize("RING_BUFFER_MB")?
            .or(file_cfg.ring_buffer_mb)
            .unwrap_or(64)
            .clamp(4, 512);

        let head_prefetch_kb = parse_env_usize("HEAD_PREFETCH_KB")?
            .or(file_cfg.head_prefetch_kb)
            .unwrap_or(512)
            .clamp(64, 8192);

        let tail_prefetch_kb = parse_env_usize("TAIL_PREFETCH_KB")?
            .or(file_cfg.tail_prefetch_kb)
            .unwrap_or(512)
            .clamp(64, 8192);

        let idle_timeout_secs = parse_env_u64("IDLE_TIMEOUT_SECS")?
            .or(file_cfg.idle_timeout_secs)
            .unwrap_or(45)
            .clamp(10, 600);

        let stream_token_ttl_secs = parse_env_u64("STREAM_TOKEN_TTL_SECS")?
            .or(file_cfg.stream_token_ttl_secs)
            .unwrap_or(14_400)
            .clamp(60, 86_400);

        let preferred_audio = if let Some(raw) = env_non_empty("PREFERRED_AUDIO") {
            raw.split(',')
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .collect()
        } else if let Some(list) = file_cfg.preferred_audio {
            list.into_iter()
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .collect()
        } else {
            vec!["hindi".to_string(), "en".to_string()]
        };

        let hindi_only = parse_env_bool("HINDI_ONLY")?
            .or(file_cfg.hindi_only)
            .unwrap_or(false);

        let english_subtitles_only = parse_env_bool("ENGLISH_SUBTITLES_ONLY")?
            .or(file_cfg.english_subtitles_only)
            .unwrap_or(true);

        let max_file_size_gb = parse_env_f64("MAX_FILE_SIZE_GB")?
            .or(file_cfg.max_file_size_gb)
            .unwrap_or(5.0);
        let max_file_size_bytes = if max_file_size_gb <= 0.0 {
            None
        } else {
            let clamped = max_file_size_gb.clamp(0.5, 50.0);
            Some((clamped * 1024.0 * 1024.0 * 1024.0) as u64)
        };

        let prewarm_top_stream = parse_env_bool("PREWARM_TOP_STREAM")?
            .or(file_cfg.prewarm_top_stream)
            .unwrap_or(true);

        let sqlite_path = env_non_empty("SQLITE_PATH")
            .or(file_cfg.sqlite_path)
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("./data/moviebox_addon.db"));

        let cinemeta_base_url = env_non_empty("CINEMETA_BASE_URL")
            .or(file_cfg.cinemeta_base_url)
            .unwrap_or_else(|| "https://v3-cinemeta.strem.io".to_string())
            .trim_end_matches('/')
            .to_string();

        let moviebox_hosts = if let Some(raw) = env_non_empty("MOVIEBOX_HOSTS") {
            raw.split(',')
                .map(|s| s.trim().trim_end_matches('/').to_string())
                .filter(|s| !s.is_empty())
                .collect()
        } else if let Some(hosts) = file_cfg.moviebox_hosts {
            hosts
                .into_iter()
                .map(|s| s.trim().trim_end_matches('/').to_string())
                .filter(|s| !s.is_empty())
                .collect()
        } else {
            DEFAULT_MOVIEBOX_HOSTS.iter().map(|s| (*s).to_string()).collect()
        };

        let fourkhdhub_url = env_non_empty("FOURKHDHUB_URL")
            .or_else(|| env_non_empty("MOVIEBOX_FOURKHDHUB_URL"))
            .or(file_cfg.fourkhdhub_url)
            .unwrap_or_else(|| "https://4khdhub.one".to_string())
            .trim_end_matches('/')
            .to_string();

        let dramachi_url = env_non_empty("DRAMACHI_URL")
            .or(file_cfg.dramachi_url)
            .unwrap_or_else(|| "https://api.nodeobjects.com".to_string())
            .trim_end_matches('/')
            .to_string();

        let enable_fourkhdhub = parse_env_bool("ENABLE_4KHDHUB")?
            .or(file_cfg.enable_fourkhdhub)
            .unwrap_or(true);

        let enable_dramachi = parse_env_bool("ENABLE_DRAMACHI")?
            .or(file_cfg.enable_dramachi)
            .unwrap_or(true);

        let hedge_delay_ms = parse_env_u64("HEDGE_DELAY_MS")?
            .or(file_cfg.hedge_delay_ms)
            .unwrap_or(450)
            .clamp(50, 5000);

        let stream_cache_ttl_secs = parse_env_u64("STREAM_CACHE_TTL_SECS")?
            .or(file_cfg.stream_cache_ttl_secs)
            .unwrap_or(1800)
            .clamp(30, 86_400);

        let allow_insecure_test_upstream = parse_env_bool("ALLOW_INSECURE_TEST_UPSTREAM")?
            .or(file_cfg.allow_insecure_test_upstream)
            .unwrap_or(false);

        Ok(Self {
            secret_key,
            stream_signing_secret,
            bind_addr,
            port,
            public_base_url,
            prefetch_workers,
            chunk_size_bytes: chunk_size_kb * 1024,
            ring_buffer_bytes: ring_buffer_mb * 1024 * 1024,
            head_prefetch_bytes: head_prefetch_kb * 1024,
            tail_prefetch_bytes: tail_prefetch_kb * 1024,
            idle_timeout_secs,
            stream_token_ttl_secs,
            preferred_audio,
            hindi_only,
            english_subtitles_only,
            max_file_size_bytes,
            prewarm_top_stream,
            sqlite_path,
            cinemeta_base_url,
            moviebox_hosts,
            fourkhdhub_url,
            dramachi_url,
            enable_fourkhdhub,
            enable_dramachi,
            hedge_delay_ms,
            stream_cache_ttl_secs,
            allow_insecure_test_upstream,
        })
    }

    /// Safe configuration constructor for automated tests.
    pub fn for_test(secret_key: impl Into<String>, sqlite_path: PathBuf) -> Self {
        Self {
            secret_key: secret_key.into(),
            stream_signing_secret: None,
            bind_addr: "127.0.0.1".to_string(),
            port: 0,
            public_base_url: Some("http://127.0.0.1:7000".to_string()),
            prefetch_workers: 4,
            chunk_size_bytes: 64 * 1024,
            ring_buffer_bytes: 512 * 1024,
            head_prefetch_bytes: 32 * 1024,
            tail_prefetch_bytes: 32 * 1024,
            idle_timeout_secs: 30,
            stream_token_ttl_secs: 3600,
            preferred_audio: vec!["hindi".to_string(), "en".to_string()],
            hindi_only: false,
            english_subtitles_only: true,
            max_file_size_bytes: Some(5 * 1024 * 1024 * 1024),
            prewarm_top_stream: false,
            sqlite_path,
            cinemeta_base_url: "https://v3-cinemeta.strem.io".to_string(),
            moviebox_hosts: DEFAULT_MOVIEBOX_HOSTS.iter().map(|s| (*s).to_string()).collect(),
            fourkhdhub_url: "https://4khdhub.one".to_string(),
            dramachi_url: "https://api.nodeobjects.com".to_string(),
            enable_fourkhdhub: true,
            enable_dramachi: true,
            hedge_delay_ms: 250,
            stream_cache_ttl_secs: 1800,
            allow_insecure_test_upstream: true,
        }
    }
}

fn env_non_empty(name: &str) -> Option<String> {
    env::var(name).ok().and_then(|v| {
        let t = v.trim().to_string();
        if t.is_empty() { None } else { Some(t) }
    })
}

fn parse_env_u16(name: &'static str) -> Result<Option<u16>, ConfigError> {
    match env_non_empty(name) {
        Some(v) => v.parse::<u16>().map(Some).map_err(|_| ConfigError::InvalidValue(name, v)),
        None => Ok(None),
    }
}

fn parse_env_usize(name: &'static str) -> Result<Option<usize>, ConfigError> {
    match env_non_empty(name) {
        Some(v) => v.parse::<usize>().map(Some).map_err(|_| ConfigError::InvalidValue(name, v)),
        None => Ok(None),
    }
}

fn parse_env_u64(name: &'static str) -> Result<Option<u64>, ConfigError> {
    match env_non_empty(name) {
        Some(v) => v.parse::<u64>().map(Some).map_err(|_| ConfigError::InvalidValue(name, v)),
        None => Ok(None),
    }
}

fn parse_env_f64(name: &'static str) -> Result<Option<f64>, ConfigError> {
    match env_non_empty(name) {
        Some(v) => v.parse::<f64>().map(Some).map_err(|_| ConfigError::InvalidValue(name, v)),
        None => Ok(None),
    }
}

fn parse_env_bool(name: &'static str) -> Result<Option<bool>, ConfigError> {
    match env_non_empty(name) {
        Some(v) => match v.to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => Ok(Some(true)),
            "0" | "false" | "no" | "off" => Ok(Some(false)),
            _ => Err(ConfigError::InvalidValue(name, v)),
        },
        None => Ok(None),
    }
}
