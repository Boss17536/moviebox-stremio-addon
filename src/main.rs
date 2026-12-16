use anyhow::Result;
use moviebox_stremio_addon::cache::CacheStore;
use moviebox_stremio_addon::config::AppConfig;
use moviebox_stremio_addon::host_pool::HostPool;
use moviebox_stremio_addon::providers::ProviderHub;
use moviebox_stremio_addon::proxy::ProxyManager;
use moviebox_stremio_addon::security::TokenSigner;
use moviebox_stremio_addon::server::{build_router, AppState};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tracing::{error, info};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<()> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .init();

    let config = match AppConfig::load() {
        Ok(c) => Arc::new(c),
        Err(e) => {
            error!("Configuration error: {e}");
            std::process::exit(1);
        }
    };

    let cache = Arc::new(CacheStore::open(&config.sqlite_path)?);
    let signer = TokenSigner::new(&config.secret_key, config.stream_signing_secret.as_deref());
    let api_client = HostPool::build_api_client();
    let stream_client = HostPool::build_stream_client();

    let hub = Arc::new(ProviderHub::new(
        Arc::clone(&config),
        Arc::clone(&cache),
        signer.clone(),
        api_client,
    ));
    let proxy = ProxyManager::new(
        Arc::clone(&config),
        Arc::clone(&cache),
        signer,
        stream_client,
    );

    // Periodic expired SQLite / memory cache sweep
    let sweep_cache = Arc::clone(&cache);
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(300));
        loop {
            ticker.tick().await;
            sweep_cache.sweep_expired();
        }
    });

    let state = Arc::new(AppState {
        config: Arc::clone(&config),
        cache,
        hub,
        proxy,
    });

    let app = build_router(state);
    let bind_ip: std::net::IpAddr = config.bind_addr.parse()?;
    let addr = SocketAddr::new(bind_ip, config.port);
    let listener = TcpListener::bind(addr).await?;

    info!(
        "MovieBox Stremio Addon listening on http://{addr} (prefetch_workers={}, chunk_kb={}, ring_mb={}, hindi_only={})",
        config.prefetch_workers,
        config.chunk_size_bytes / 1024,
        config.ring_buffer_bytes / (1024 * 1024),
        config.hindi_only,
    );
    if let Some(ref base) = config.public_base_url {
        info!("Stremio manifest URL configured under {base}/[SECRET_KEY]/manifest.json");
    }

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    info!("Shutdown signal received, draining active connections");
}
