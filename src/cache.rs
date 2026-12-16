use crate::security::now_unix_secs;
use anyhow::Result;
use dashmap::DashMap;
use lru::LruCache;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::num::NonZeroUsize;
use std::path::Path;
use std::sync::Mutex;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedImdbMeta {
    pub imdb_id: String,
    pub media_type: String,
    pub title: String,
    pub year: Option<u16>,
    pub episode_titles: HashMap<String, String>,
    pub updated_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderDub {
    pub subject_id: String,
    pub language: String,
    pub is_hindi: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedProviderMatch {
    pub imdb_id: String,
    pub provider: String,
    pub subject_id: String,
    pub title: String,
    pub year: Option<u16>,
    pub dubs: Vec<ProviderDub>,
    pub updated_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolvedStream {
    pub provider: String,
    pub url: String,
    pub format: String,
    pub codec: String,
    pub audio_codec: String,
    pub audio_language: String,
    pub is_hindi: bool,
    pub is_dual_audio: bool,
    pub height: u32,
    pub file_size: Option<u64>,
    pub filename: Option<String>,
    pub referer: Option<String>,
    pub user_agent: Option<String>,
    pub cookie: Option<String>,
    pub resource_id: Option<String>,
    pub is_dash: bool,
    pub cdn_rank: i32,
    #[serde(default)]
    pub known_size: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolvedSubtitle {
    pub provider: String,
    pub url: String,
    pub language: String,
    pub label: String,
    pub referer: Option<String>,
    pub user_agent: Option<String>,
    pub cookie: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedStreamBundle {
    pub cache_key: String,
    pub streams: Vec<ResolvedStream>,
    pub subtitles: Vec<ResolvedSubtitle>,
    pub expires_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegisteredTarget {
    pub id: String,
    pub upstream_url: String,
    pub allowed_host: String,
    pub referer: Option<String>,
    pub user_agent: Option<String>,
    pub cookie: Option<String>,
    pub mime_type: String,
    pub filename: Option<String>,
    pub is_dash: bool,
    pub media_key: Option<String>,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    pub expires_at: u64,
    #[serde(default)]
    pub known_size: Option<u64>,
}

pub struct CacheStore {
    conn: Mutex<Connection>,
    imdb_lru: Mutex<LruCache<String, CachedImdbMeta>>,
    mapping_lru: Mutex<LruCache<String, CachedProviderMatch>>,
    stream_lru: Mutex<LruCache<String, CachedStreamBundle>>,
    kv_lru: DashMap<String, (String, u64)>,
    targets: DashMap<String, RegisteredTarget>,
}

impl CacheStore {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let conn = Connection::open(path)?;
        conn.execute_batch(
            "
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA temp_store = MEMORY;
            PRAGMA busy_timeout = 5000;

            CREATE TABLE IF NOT EXISTS imdb_meta (
                imdb_id TEXT PRIMARY KEY,
                payload_json TEXT NOT NULL,
                updated_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS provider_mappings (
                mapping_key TEXT PRIMARY KEY,
                payload_json TEXT NOT NULL,
                updated_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS stream_cache (
                cache_key TEXT PRIMARY KEY,
                payload_json TEXT NOT NULL,
                expires_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS kv_store (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL,
                expires_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS registered_targets (
                id TEXT PRIMARY KEY,
                payload_json TEXT NOT NULL,
                expires_at INTEGER NOT NULL
            );
            ",
        )?;

        let mut store = Self {
            conn: Mutex::new(conn),
            imdb_lru: Mutex::new(LruCache::new(NonZeroUsize::new(2048).unwrap())),
            mapping_lru: Mutex::new(LruCache::new(NonZeroUsize::new(4096).unwrap())),
            stream_lru: Mutex::new(LruCache::new(NonZeroUsize::new(1024).unwrap())),
            kv_lru: DashMap::new(),
            targets: DashMap::new(),
        };
        store.ensure_schema_version("v2")?;
        Ok(store)
    }

    fn ensure_schema_version(&mut self, expected: &str) -> Result<()> {
        let conn = self.conn.get_mut().unwrap();
        let current: Option<String> = conn
            .query_row(
                "SELECT value FROM kv_store WHERE key = 'schema_version'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        if current.as_deref() != Some(expected) {
            conn.execute_batch(
                "DELETE FROM stream_cache; DELETE FROM provider_mappings; DELETE FROM registered_targets;",
            )?;
            let far_future = now_unix_secs().saturating_add(10 * 365 * 24 * 3600) as i64;
            conn.execute(
                "INSERT INTO kv_store (key, value, expires_at) VALUES ('schema_version', ?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value, expires_at = excluded.expires_at",
                params![expected, far_future],
            )?;
        }
        Ok(())
    }

    pub fn get_imdb_meta(&self, imdb_id: &str, max_age_secs: u64) -> Option<CachedImdbMeta> {
        let now = now_unix_secs();
        {
            let mut lru = self.imdb_lru.lock().unwrap();
            if let Some(hit) = lru.get(imdb_id) {
                if now.saturating_sub(hit.updated_at) <= max_age_secs {
                    return Some(hit.clone());
                }
            }
        }
        let conn = self.conn.lock().unwrap();
        let row: Option<(String, u64)> = conn
            .query_row(
                "SELECT payload_json, updated_at FROM imdb_meta WHERE imdb_id = ?1",
                params![imdb_id],
                |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64)),
            )
            .optional()
            .ok()
            .flatten();

        if let Some((json, updated_at)) = row {
            if now.saturating_sub(updated_at) <= max_age_secs {
                if let Ok(parsed) = serde_json::from_str::<CachedImdbMeta>(&json) {
                    self.imdb_lru
                        .lock()
                        .unwrap()
                        .put(imdb_id.to_string(), parsed.clone());
                    return Some(parsed);
                }
            }
        }
        None
    }

    pub fn put_imdb_meta(&self, meta: &CachedImdbMeta) {
        if let Ok(json) = serde_json::to_string(meta) {
            let conn = self.conn.lock().unwrap();
            let _ = conn.execute(
                "INSERT INTO imdb_meta (imdb_id, payload_json, updated_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(imdb_id) DO UPDATE SET payload_json = excluded.payload_json, updated_at = excluded.updated_at",
                params![meta.imdb_id, json, meta.updated_at as i64],
            );
        }
        self.imdb_lru
            .lock()
            .unwrap()
            .put(meta.imdb_id.clone(), meta.clone());
    }

    pub fn get_provider_mapping(
        &self,
        imdb_id: &str,
        provider: &str,
        max_age_secs: u64,
    ) -> Option<CachedProviderMatch> {
        let key = format!("{imdb_id}:{provider}");
        let now = now_unix_secs();
        {
            let mut lru = self.mapping_lru.lock().unwrap();
            if let Some(hit) = lru.get(&key) {
                if now.saturating_sub(hit.updated_at) <= max_age_secs {
                    return Some(hit.clone());
                }
            }
        }
        let conn = self.conn.lock().unwrap();
        let row: Option<(String, u64)> = conn
            .query_row(
                "SELECT payload_json, updated_at FROM provider_mappings WHERE mapping_key = ?1",
                params![key],
                |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64)),
            )
            .optional()
            .ok()
            .flatten();

        if let Some((json, updated_at)) = row {
            if now.saturating_sub(updated_at) <= max_age_secs {
                if let Ok(parsed) = serde_json::from_str::<CachedProviderMatch>(&json) {
                    self.mapping_lru.lock().unwrap().put(key, parsed.clone());
                    return Some(parsed);
                }
            }
        }
        None
    }

    pub fn put_provider_mapping(&self, mapping: &CachedProviderMatch) {
        let key = format!("{}:{}", mapping.imdb_id, mapping.provider);
        if let Ok(json) = serde_json::to_string(mapping) {
            let conn = self.conn.lock().unwrap();
            let _ = conn.execute(
                "INSERT INTO provider_mappings (mapping_key, payload_json, updated_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(mapping_key) DO UPDATE SET payload_json = excluded.payload_json, updated_at = excluded.updated_at",
                params![key, json, mapping.updated_at as i64],
            );
        }
        self.mapping_lru
            .lock()
            .unwrap()
            .put(key, mapping.clone());
    }

    pub fn get_streams(&self, cache_key: &str) -> Option<CachedStreamBundle> {
        let now = now_unix_secs();
        {
            let mut lru = self.stream_lru.lock().unwrap();
            if let Some(hit) = lru.get(cache_key) {
                if hit.expires_at > now {
                    return Some(hit.clone());
                }
            }
        }
        let conn = self.conn.lock().unwrap();
        let row: Option<(String, u64)> = conn
            .query_row(
                "SELECT payload_json, expires_at FROM stream_cache WHERE cache_key = ?1",
                params![cache_key],
                |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64)),
            )
            .optional()
            .ok()
            .flatten();

        if let Some((json, expires_at)) = row {
            if expires_at > now {
                if let Ok(parsed) = serde_json::from_str::<CachedStreamBundle>(&json) {
                    self.stream_lru
                        .lock()
                        .unwrap()
                        .put(cache_key.to_string(), parsed.clone());
                    return Some(parsed);
                }
            }
        }
        None
    }

    pub fn put_streams(&self, bundle: &CachedStreamBundle) {
        if let Ok(json) = serde_json::to_string(bundle) {
            let conn = self.conn.lock().unwrap();
            let _ = conn.execute(
                "INSERT INTO stream_cache (cache_key, payload_json, expires_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(cache_key) DO UPDATE SET payload_json = excluded.payload_json, expires_at = excluded.expires_at",
                params![bundle.cache_key, json, bundle.expires_at as i64],
            );
        }
        self.stream_lru
            .lock()
            .unwrap()
            .put(bundle.cache_key.clone(), bundle.clone());
    }

    pub fn get_kv(&self, key: &str) -> Option<String> {
        let now = now_unix_secs();
        if let Some(entry) = self.kv_lru.get(key) {
            if entry.value().1 > now {
                return Some(entry.value().0.clone());
            }
        }
        let conn = self.conn.lock().unwrap();
        let row: Option<(String, u64)> = conn
            .query_row(
                "SELECT value, expires_at FROM kv_store WHERE key = ?1",
                params![key],
                |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64)),
            )
            .optional()
            .ok()
            .flatten();

        if let Some((val, exp)) = row {
            if exp > now {
                self.kv_lru.insert(key.to_string(), (val.clone(), exp));
                return Some(val);
            }
        }
        None
    }

    pub fn put_kv(&self, key: &str, value: &str, ttl_secs: u64) {
        let exp = now_unix_secs().saturating_add(ttl_secs);
        self.kv_lru
            .insert(key.to_string(), (value.to_string(), exp));
        let conn = self.conn.lock().unwrap();
        let _ = conn.execute(
            "INSERT INTO kv_store (key, value, expires_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, expires_at = excluded.expires_at",
            params![key, value, exp as i64],
        );
    }

    pub fn register_target(&self, target: RegisteredTarget) {
        if self.targets.len() > 8192 {
            let now = now_unix_secs();
            self.targets.retain(|_, v| v.expires_at > now);
        }
        if let Ok(json) = serde_json::to_string(&target) {
            let conn = self.conn.lock().unwrap();
            let _ = conn.execute(
                "INSERT INTO registered_targets (id, payload_json, expires_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(id) DO UPDATE SET payload_json = excluded.payload_json, expires_at = excluded.expires_at",
                params![target.id, json, target.expires_at as i64],
            );
        }
        self.targets.insert(target.id.clone(), target);
    }

    pub fn get_target(&self, id: &str) -> Option<RegisteredTarget> {
        let now = now_unix_secs();
        if let Some(hit) = self.targets.get(id) {
            if hit.expires_at > now {
                return Some(hit.clone());
            }
        }
        let conn = self.conn.lock().unwrap();
        let row: Option<(String, u64)> = conn
            .query_row(
                "SELECT payload_json, expires_at FROM registered_targets WHERE id = ?1",
                params![id],
                |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64)),
            )
            .optional()
            .ok()
            .flatten();

        if let Some((json, exp)) = row {
            if exp > now {
                if let Ok(parsed) = serde_json::from_str::<RegisteredTarget>(&json) {
                    self.targets.insert(id.to_string(), parsed.clone());
                    return Some(parsed);
                }
            }
        }
        None
    }

    pub fn sweep_expired(&self) {
        let now = now_unix_secs() as i64;
        let now_u = now as u64;
        self.targets.retain(|_, v| v.expires_at > now_u);
        self.kv_lru.retain(|_, v| v.1 > now_u);
        let conn = self.conn.lock().unwrap();
        let _ = conn.execute("DELETE FROM stream_cache WHERE expires_at <= ?1", params![now]);
        let _ = conn.execute("DELETE FROM kv_store WHERE expires_at <= ?1", params![now]);
        let _ = conn.execute(
            "DELETE FROM registered_targets WHERE expires_at <= ?1",
            params![now],
        );
    }
}
