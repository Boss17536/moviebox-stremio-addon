use anyhow::Result;
use moviebox_stremio_addon::cache::CacheStore;
use moviebox_stremio_addon::config::AppConfig;
use moviebox_stremio_addon::host_pool::HostPool;
use moviebox_stremio_addon::metrics::ProviderMetrics;
use moviebox_stremio_addon::providers::ProviderHub;
use moviebox_stremio_addon::proxy::ProxyManager;
use moviebox_stremio_addon::remote_config::spawn_remote_config_refresher;
use moviebox_stremio_addon::security::TokenSigner;
use moviebox_stremio_addon::server::{build_router, AppState};
use std::io::{self, IsTerminal};
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tracing::{error, info};
use tracing_subscriber::EnvFilter;

fn pause_if_interactive_windows() {
    #[cfg(windows)]
    {
        if io::stdin().is_terminal() && io::stdout().is_terminal() {
            println!("\nPress Enter to exit...");
            let mut buf = String::new();
            let _ = io::stdin().read_line(&mut buf);
        }
    }
}

/// Zero-friction bootstrap when a user double-clicks the binary without running an installer.
/// Creates `./data/` and `./.env` with a fresh 64-char hex SECRET_KEY if no config exists yet.
fn ensure_local_env_if_missing() {
    let public_mode_env = std::env::var("PUBLIC_MODE")
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
        .unwrap_or(false);
    if public_mode_env
        || std::env::var("SECRET_KEY").is_ok()
        || Path::new(".env").exists()
        || Path::new("config.toml").exists()
    {
        return;
    }

    let mut bytes = [0u8; 32];
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut bytes);
    let secret_key = hex::encode(bytes);
    let _ = std::fs::create_dir_all("data");
    let env_body = format!(
        "SECRET_KEY={secret_key}\nBIND_ADDR=0.0.0.0\nPORT=7000\nDIRECT_LINK_MODE=false\nSQLITE_PATH=./data/moviebox_addon.db\nRUST_LOG=info\n"
    );
    match std::fs::write(".env", env_body) {
        Ok(()) => {
            info!("First run detected: created .env with a new 64-character SECRET_KEY");
        }
        Err(e) => {
            error!("Could not auto-create .env in current directory: {e}");
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .init();

    ensure_local_env_if_missing();

    let config = match AppConfig::load() {
        Ok(c) => Arc::new(c),
        Err(e) => {
            error!("Configuration error: {e}");
            pause_if_interactive_windows();
            std::process::exit(1);
        }
    };

    let cache = match CacheStore::open(&config.sqlite_path) {
        Ok(c) => Arc::new(c),
        Err(e) => {
            error!(
                "Failed to open SQLite cache at {}: {e}",
                config.sqlite_path.display()
            );
            pause_if_interactive_windows();
            std::process::exit(1);
        }
    };
    let signer = TokenSigner::new(&config.secret_key, config.stream_signing_secret.as_deref());
    let api_client = HostPool::build_api_client();
    let stream_client = HostPool::build_stream_client();

    let metrics = Arc::new(ProviderMetrics::new(config.provider_cooldown_secs));
    let hub = Arc::new(ProviderHub::new_with_metrics(
        Arc::clone(&config),
        Arc::clone(&cache),
        signer.clone(),
        api_client.clone(),
        Arc::clone(&metrics),
    ));
    spawn_remote_config_refresher(
        api_client.clone(),
        config.remote_config_url.clone(),
        Arc::clone(&hub),
        config.allow_insecure_test_upstream,
    );
    let proxy = ProxyManager::new_with_clients(
        Arc::clone(&config),
        Arc::clone(&cache),
        signer,
        stream_client,
        api_client,
        metrics,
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
    // Read PORT dynamically from env so PaaS reverse proxies (Render, Railway, Fly) route cleanly.
    let port: u16 = std::env::var("PORT")
        .ok()
        .and_then(|v| v.trim().parse::<u16>().ok())
        .unwrap_or(config.port);
    let bind_ip: std::net::IpAddr = config.bind_addr.parse()?;
    let addr = SocketAddr::new(bind_ip, port);
    let listener = match TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(e) => {
            if e.kind() == io::ErrorKind::AddrInUse {
                error!(
                    "Port {port} is already in use — MovieBox Stremio Addon may already be running in the background!"
                );
            } else {
                error!("Failed to bind to {addr}: {e}");
            }
            pause_if_interactive_windows();
            std::process::exit(1);
        }
    };

    info!(
        "MovieBox Stremio Addon listening on http://{addr} (public_mode={}, direct_link={}, max_lookups={}, prefetch_workers={}, chunk_kb={}, ring_mb={}, hls_max_segs={}, soft_grace_ms={}, cooldown_s={}, hindi_only={})",
        config.public_mode,
        config.direct_link_mode,
        config.max_concurrent_lookups,
        config.prefetch_workers,
        config.chunk_size_bytes / 1024,
        config.ring_buffer_bytes / (1024 * 1024),
        config.hls_max_concurrent_segs,
        config.soft_grace_ms,
        config.provider_cooldown_secs,
        config.hindi_only,
    );
    if let Some(ref base) = config.public_base_url {
        if config.public_mode {
            info!("Stremio manifest URL configured under {base}/manifest.json");
        } else {
            info!("Stremio manifest URL configured under {base}/[SECRET_KEY]/manifest.json");
        }
    }

    if io::stdout().is_terminal() {
        println!();
        println!("============================================================");
        println!(" MovieBox Stremio Addon is running! (http://{addr})");
        if config.public_mode {
            println!(
                " Public URL (Stremio/Nuvio) : http://127.0.0.1:{port}/manifest.json"
            );
            println!(" Health Check               : http://127.0.0.1:{port}/health");
        } else {
            println!(
                " This PC URL (Stremio/Nuvio): http://127.0.0.1:{port}/{}/manifest.json",
                config.secret_key
            );
            println!(
                " Health Check               : http://127.0.0.1:{port}/{}/health",
                config.secret_key
            );
        }
        println!();
        println!(" Keep this window open while watching (Ctrl+C to stop).");
        println!(" For automatic HTTPS on phones & TVs, run the 1-line installer:");
        println!(" https://github.com/Boss17536/moviebox-stremio-addon#quick-start-one-command");
        println!("============================================================");
        println!();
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
