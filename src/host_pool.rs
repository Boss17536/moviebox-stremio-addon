use crate::security::{strict_redirect_policy, AntiRebindResolver};
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MAX_SAFE_REDIRECTS: usize = 5;

#[derive(Debug, Clone)]
pub struct HostMetrics {
    pub base_url: String,
    pub ewma_ms: f64,
    pub consecutive_failures: u32,
    pub cooldown_until: Option<Instant>,
    pub successes: u64,
    pub failures: u64,
}

pub struct HostPool {
    hosts: Mutex<Vec<HostMetrics>>,
    hedge_delay: Duration,
}

impl HostPool {
    pub fn new(base_urls: Vec<String>, hedge_delay_ms: u64) -> Self {
        let hosts = base_urls
            .into_iter()
            .enumerate()
            .map(|(i, url)| HostMetrics {
                base_url: url.trim_end_matches('/').to_string(),
                ewma_ms: 220.0 + (i as f64) * 20.0,
                consecutive_failures: 0,
                cooldown_until: None,
                successes: 0,
                failures: 0,
            })
            .collect();
        Self {
            hosts: Mutex::new(hosts),
            hedge_delay: Duration::from_millis(hedge_delay_ms),
        }
    }

    /// Build a persistent warm HTTP/2 + keep-alive reqwest Client for API, metadata, probe, and HLS manifest calls.
    /// Hardened with `AntiRebindResolver` and `strict_redirect_policy` to prevent SSRF and DNS rebinding.
    pub fn build_api_client() -> reqwest::Client {
        reqwest::Client::builder()
            .dns_resolver(Arc::new(AntiRebindResolver))
            .pool_max_idle_per_host(32)
            .pool_idle_timeout(Duration::from_secs(120))
            .tcp_keepalive(Duration::from_secs(30))
            .tcp_nodelay(true)
            .http2_adaptive_window(true)
            .http2_keep_alive_interval(Some(Duration::from_secs(20)))
            .http2_keep_alive_timeout(Duration::from_secs(10))
            .http2_keep_alive_while_idle(true)
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(12))
            .redirect(strict_redirect_policy(MAX_SAFE_REDIRECTS))
            .build()
            .expect("reqwest client build failed")
    }

    /// Build a high-throughput streaming reqwest Client using multi-connection HTTP/1.1 + TCP_NODELAY
    /// so parallel Range workers each get an independent TCP congestion window instead of contending on one H2 flow.
    /// Hardened with `AntiRebindResolver` and `strict_redirect_policy` to prevent SSRF and DNS rebinding.
    pub fn build_stream_client() -> reqwest::Client {
        reqwest::Client::builder()
            .dns_resolver(Arc::new(AntiRebindResolver))
            .pool_max_idle_per_host(24)
            .pool_idle_timeout(Duration::from_secs(120))
            .tcp_keepalive(Duration::from_secs(30))
            .tcp_nodelay(true)
            .http1_only()
            .connect_timeout(Duration::from_secs(6))
            .read_timeout(Duration::from_secs(20))
            .redirect(strict_redirect_policy(MAX_SAFE_REDIRECTS))
            .build()
            .expect("reqwest stream client build failed")
    }

    /// Unhardened API client strictly for automated integration tests talking to `127.0.0.1` mock servers.
    /// Never call this in production code.
    pub fn build_api_client_for_test() -> reqwest::Client {
        reqwest::Client::builder()
            .pool_max_idle_per_host(32)
            .pool_idle_timeout(Duration::from_secs(120))
            .tcp_keepalive(Duration::from_secs(30))
            .tcp_nodelay(true)
            .http2_adaptive_window(true)
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(12))
            .redirect(reqwest::redirect::Policy::limited(5))
            .build()
            .expect("reqwest test client build failed")
    }

    /// Unhardened streaming client strictly for automated integration tests talking to `127.0.0.1` mock servers.
    /// Never call this in production code.
    pub fn build_stream_client_for_test() -> reqwest::Client {
        reqwest::Client::builder()
            .pool_max_idle_per_host(24)
            .pool_idle_timeout(Duration::from_secs(120))
            .tcp_keepalive(Duration::from_secs(30))
            .tcp_nodelay(true)
            .http1_only()
            .connect_timeout(Duration::from_secs(6))
            .read_timeout(Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::limited(5))
            .build()
            .expect("reqwest test stream client build failed")
    }

    /// Return host indices and base URLs sorted by health + lowest EWMA latency.
    pub fn ranked_hosts(&self) -> Vec<(usize, String)> {
        let now = Instant::now();
        let guard = self.hosts.lock().unwrap();
        let mut healthy = Vec::new();
        let mut cooling = Vec::new();

        for (idx, h) in guard.iter().enumerate() {
            match h.cooldown_until {
                Some(until) if until > now => cooling.push((idx, h.base_url.clone(), until, h.ewma_ms)),
                _ => healthy.push((idx, h.base_url.clone(), h.ewma_ms)),
            }
        }

        healthy.sort_by(|a, b| a.2.total_cmp(&b.2));
        cooling.sort_by(|a, b| a.2.cmp(&b.2).then_with(|| a.3.total_cmp(&b.3)));

        let mut out: Vec<(usize, String)> = healthy.into_iter().map(|(i, u, _)| (i, u)).collect();
        out.extend(cooling.into_iter().map(|(i, u, _, _)| (i, u)));
        out
    }

    pub fn record_success(&self, idx: usize, elapsed: Duration) {
        let ms = (elapsed.as_secs_f64() * 1000.0).max(1.0);
        let mut guard = self.hosts.lock().unwrap();
        if let Some(h) = guard.get_mut(idx) {
            h.ewma_ms = h.ewma_ms * 0.7 + ms * 0.3;
            h.consecutive_failures = 0;
            h.cooldown_until = None;
            h.successes += 1;
        }
    }

    pub fn record_failure(&self, idx: usize, retryable: bool) {
        let mut guard = self.hosts.lock().unwrap();
        if let Some(h) = guard.get_mut(idx) {
            h.failures += 1;
            if retryable {
                h.consecutive_failures = h.consecutive_failures.saturating_add(1);
                let backoff_secs = match h.consecutive_failures {
                    1 => 5,
                    2 => 15,
                    3 => 45,
                    _ => 120,
                };
                h.cooldown_until = Some(Instant::now() + Duration::from_secs(backoff_secs));
                h.ewma_ms = (h.ewma_ms + 400.0).min(10_000.0);
            }
        }
    }

    pub fn snapshot(&self) -> Vec<HostMetrics> {
        self.hosts.lock().unwrap().clone()
    }

    /// Dynamically replace the active host list in memory (used by remote config auto-heal),
    /// preserving health/EWMA metrics for hosts that remain in the list.
    pub fn replace_hosts(&self, new_base_urls: Vec<String>) -> bool {
        let mut cleaned = Vec::new();
        for raw in new_base_urls {
            let trimmed = raw.trim().trim_end_matches('/').to_string();
            if !trimmed.is_empty() && !cleaned.contains(&trimmed) {
                cleaned.push(trimmed);
            }
        }
        if cleaned.is_empty() {
            return false;
        }
        let mut guard = self.hosts.lock().unwrap();
        let mut next = Vec::with_capacity(cleaned.len());
        for (i, url) in cleaned.into_iter().enumerate() {
            if let Some(existing) = guard.iter().find(|h| h.base_url == url) {
                next.push(existing.clone());
            } else {
                next.push(HostMetrics {
                    base_url: url,
                    ewma_ms: 220.0 + (i as f64) * 20.0,
                    consecutive_failures: 0,
                    cooldown_until: None,
                    successes: 0,
                    failures: 0,
                });
            }
        }
        *guard = next;
        true
    }

    /// Execute an upstream host call with hedged timeout on the top-2 fastest healthy hosts,
    /// then sequential failover across any remaining hosts on retryable errors.
    pub async fn execute_hedged<T, E, F, Fut>(&self, make_req: F) -> Result<T, E>
    where
        F: Fn(String) -> Fut,
        Fut: Future<Output = Result<T, (E, bool)>>,
    {
        let candidates = self.ranked_hosts();
        if candidates.is_empty() {
            panic!("HostPool must contain at least one host");
        }

        let mut last_err: Option<E> = None;
        let mut tried_count = 0usize;

        // Stage 1: Hedged race between primary (idx 0) and secondary (idx 1) if >=2 hosts exist.
        if candidates.len() >= 2 {
            let (idx0, url0) = candidates[0].clone();
            let (idx1, url1) = candidates[1].clone();
            let t0 = Instant::now();
            let fut0 = Box::pin(make_req(url0));
            tokio::pin!(fut0);
            tried_count = 1;

            tokio::select! {
                res0 = &mut fut0 => {
                    match res0 {
                        Ok(val) => {
                            self.record_success(idx0, t0.elapsed());
                            return Ok(val);
                        }
                        Err((err, retryable)) => {
                            self.record_failure(idx0, retryable);
                            if !retryable {
                                return Err(err);
                            }
                            last_err = Some(err);
                        }
                    }
                }
                _ = tokio::time::sleep(self.hedge_delay) => {
                    tried_count = 2;
                    let t1 = Instant::now();
                    let fut1 = Box::pin(make_req(url1));
                    tokio::pin!(fut1);

                    let mut res0_done = false;
                    let mut res1_done = false;
                    while !res0_done || !res1_done {
                        tokio::select! {
                            res0 = &mut fut0, if !res0_done => {
                                res0_done = true;
                                match res0 {
                                    Ok(val) => {
                                        self.record_success(idx0, t0.elapsed());
                                        return Ok(val);
                                    }
                                    Err((err, retryable)) => {
                                        self.record_failure(idx0, retryable);
                                        if !retryable {
                                            return Err(err);
                                        }
                                        last_err = Some(err);
                                    }
                                }
                            }
                            res1 = &mut fut1, if !res1_done => {
                                res1_done = true;
                                match res1 {
                                    Ok(val) => {
                                        self.record_success(idx1, t1.elapsed());
                                        return Ok(val);
                                    }
                                    Err((err, retryable)) => {
                                        self.record_failure(idx1, retryable);
                                        if !retryable {
                                            return Err(err);
                                        }
                                        last_err = Some(err);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        // Stage 2: Failover through any remaining untried hosts.
        for (idx, url) in candidates.into_iter().skip(tried_count) {
            let t = Instant::now();
            match make_req(url).await {
                Ok(val) => {
                    self.record_success(idx, t.elapsed());
                    return Ok(val);
                }
                Err((err, retryable)) => {
                    self.record_failure(idx, retryable);
                    last_err = Some(err);
                    if !retryable {
                        break;
                    }
                }
            }
        }

        Err(last_err.expect("at least one candidate tried"))
    }
}

pub fn is_retryable_status(status: u16) -> bool {
    matches!(status, 403 | 406 | 407 | 429 | 451 | 500 | 502 | 503 | 504)
}
