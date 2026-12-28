use crate::providers::fourkhdhub::validate_playback_url;
use crate::providers::ProviderHub;
use crate::security::now_unix_secs;
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tracing::{info, warn};
use url::Url;

const REFRESH_INTERVAL: Duration = Duration::from_secs(12 * 3600);

#[derive(Debug, Clone, Deserialize, Default)]
pub struct RemoteConfigPayload {
    #[serde(default)]
    pub fourkhdhub_urls: Vec<String>,
    /// Compatibility with `phisher98/TVVVV` `domains.json` (`"4khdhub": "https://..."`).
    #[serde(default, rename = "4khdhub")]
    pub fourkhdhub_single: Option<String>,
    #[serde(default)]
    pub aniwatch_urls: Vec<String>,
    #[serde(default)]
    pub smashystream_urls: Vec<String>,
    #[serde(default)]
    pub moviebox_urls: Vec<String>,
    #[serde(default)]
    pub consumet_urls: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RemoteConfigStatus {
    pub configured: bool,
    pub last_sync_unix: Option<u64>,
    pub last_error: Option<String>,
    pub fourkhdhub_count: usize,
    pub aniwatch_count: usize,
    pub smashystream_count: usize,
}

#[derive(Debug, Clone, Default)]
pub struct RemoteConfigState(Arc<RwLock<RemoteConfigStatus>>);

impl RemoteConfigState {
    pub fn new(configured: bool) -> Self {
        Self(Arc::new(RwLock::new(RemoteConfigStatus {
            configured,
            ..Default::default()
        })))
    }

    pub fn snapshot(&self) -> RemoteConfigStatus {
        self.0.read().unwrap().clone()
    }

    fn record_success(&self, fkh: usize, aw: usize, sm: usize) {
        let mut st = self.0.write().unwrap();
        st.last_sync_unix = Some(now_unix_secs());
        st.last_error = None;
        st.fourkhdhub_count = fkh;
        st.aniwatch_count = aw;
        st.smashystream_count = sm;
    }

    fn record_error(&self, err: String) {
        let mut st = self.0.write().unwrap();
        st.last_error = Some(err);
    }
}

/// Filter remote-supplied base URLs strictly through HTTPS/SSRF validation in production
/// so a bad or modified Gist can never redirect requests to loopback or LAN targets.
pub fn filter_safe_base_urls(urls: &[String], allow_insecure_test_upstream: bool) -> Vec<String> {
    let mut out = Vec::new();
    for raw in urls {
        let trimmed = raw.trim().trim_end_matches('/');
        if trimmed.is_empty() {
            continue;
        }
        let ok = if allow_insecure_test_upstream {
            Url::parse(trimmed)
                .map(|u| matches!(u.scheme(), "http" | "https") && u.host_str().is_some())
                .unwrap_or(false)
        } else {
            validate_playback_url(trimmed)
        };
        if ok && !out.iter().any(|existing: &String| existing == trimmed) {
            out.push(trimmed.to_string());
        }
    }
    out
}

/// Apply a parsed `RemoteConfigPayload` to the live in-memory `HostPool`s.
pub fn apply_remote_config(
    hub: &ProviderHub,
    payload: &RemoteConfigPayload,
    allow_insecure_test_upstream: bool,
) -> (usize, usize, usize) {
    let mut fkh_raw = payload.fourkhdhub_urls.clone();
    if let Some(ref single) = payload.fourkhdhub_single {
        if !single.trim().is_empty() {
            fkh_raw.push(single.clone());
        }
    }
    let fkh = filter_safe_base_urls(&fkh_raw, allow_insecure_test_upstream);
    let aw = filter_safe_base_urls(&payload.aniwatch_urls, allow_insecure_test_upstream);
    let sm = filter_safe_base_urls(&payload.smashystream_urls, allow_insecure_test_upstream);
    let mb = filter_safe_base_urls(&payload.moviebox_urls, allow_insecure_test_upstream);
    let cn = filter_safe_base_urls(&payload.consumet_urls, allow_insecure_test_upstream);

    let fkh_applied = if !fkh.is_empty() && hub.fourkhdhub.update_hosts(fkh.clone()) {
        fkh.len()
    } else {
        0
    };
    let aw_applied = if !aw.is_empty() && hub.aniwatch.update_hosts(aw.clone()) {
        aw.len()
    } else {
        0
    };
    let sm_applied = if !sm.is_empty() && hub.smashystream.update_hosts(sm.clone()) {
        sm.len()
    } else {
        0
    };
    if !mb.is_empty() {
        let _ = hub.moviebox.update_hosts(mb);
    }
    if !cn.is_empty() {
        let _ = hub.consumet.update_hosts(cn);
    }
    hub.remote_config.record_success(fkh_applied, aw_applied, sm_applied);
    (fkh_applied, aw_applied, sm_applied)
}

/// Fetch and apply remote JSON configuration once. On failure, records the error and
/// preserves the existing local `.env` / in-memory defaults.
pub async fn sync_remote_config_once(
    client: &reqwest::Client,
    url: &str,
    hub: &ProviderHub,
    allow_insecure_test_upstream: bool,
) -> Result<(usize, usize, usize)> {
    let trimmed = url.trim();
    let valid_url = if allow_insecure_test_upstream {
        Url::parse(trimmed)
            .map(|u| matches!(u.scheme(), "http" | "https"))
            .unwrap_or(false)
    } else {
        validate_playback_url(trimmed)
    };
    if !valid_url {
        let err = anyhow!("REMOTE_CONFIG_URL rejected by HTTPS/SSRF guard");
        hub.remote_config.record_error(err.to_string());
        return Err(err);
    }

    let resp = client
        .get(trimmed)
        .timeout(Duration::from_secs(8))
        .send()
        .await
        .map_err(|e| {
            let msg = format!("remote config fetch error: {e}");
            hub.remote_config.record_error(msg.clone());
            anyhow!(msg)
        })?;
    if !resp.status().is_success() {
        let msg = format!("remote config HTTP {}", resp.status().as_u16());
        hub.remote_config.record_error(msg.clone());
        return Err(anyhow!(msg));
    }
    let payload: RemoteConfigPayload = resp.json().await.map_err(|e| {
        let msg = format!("remote config JSON error: {e}");
        hub.remote_config.record_error(msg.clone());
        anyhow!(msg)
    })?;

    Ok(apply_remote_config(hub, &payload, allow_insecure_test_upstream))
}

/// Spawn the background auto-heal refresher: runs immediately at startup and repeats every 12h.
pub fn spawn_remote_config_refresher(
    client: reqwest::Client,
    remote_config_url: Option<String>,
    hub: Arc<ProviderHub>,
    allow_insecure_test_upstream: bool,
) {
    let Some(url) = remote_config_url
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return;
    };

    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(REFRESH_INTERVAL);
        loop {
            ticker.tick().await;
            match sync_remote_config_once(&client, &url, &hub, allow_insecure_test_upstream).await {
                Ok((fkh, aw, sm)) => {
                    info!(
                        "Remote config synced (4khdhub={fkh}, aniwatch={aw}, smashystream={sm})"
                    );
                }
                Err(e) => {
                    warn!("Remote config sync failed (keeping local defaults): {e}");
                }
            }
        }
    });
}
