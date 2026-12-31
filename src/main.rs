mod auth;
mod config;
mod db;
mod drive;
mod ftp;
mod immich_compat;
mod iphone;
mod media;
mod policy;
mod rbac;
mod routes;
mod storage;
mod webdav;

use axum::{
    extract::Host,
    http::{header, StatusCode, Uri},
    response::Redirect,
    routing::any,
    Router,
};
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::sync::{Mutex, Semaphore};
use tokio::time::{interval, Duration};
use tracing::{error, info, warn};

use crate::config::{Config, StorageMode};
use crate::db::Database;

#[derive(Clone)]
pub struct AppState {
    pub db: Database,
    pub config: Config,
    pub runtime_config: Arc<std::sync::RwLock<Config>>,
    pub scan_lock: Arc<Mutex<()>>,
    pub thumb_sem: Arc<Semaphore>,
}

fn main() -> anyhow::Result<()> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .max_blocking_threads(32)
        .enable_all()
        .build()?;
    let res = rt.block_on(async_main());
    rt.shutdown_timeout(Duration::from_secs(5));
    res
}

async fn async_main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "immich_rs=info,tower_http=warn".into()),
        )
        .init();

    let mut config = Config::from_env();
    info!(
        "Loaded config from {} (exists={}, storage_mode={}, tls_enabled={}, enforce_zilog_policies={})",
        config.config_file.display(),
        config.config_file.exists(),
        config.storage_mode.as_str(),
        config.tls_enabled,
        config.enforce_zilog_policies
    );

    // Always ensure data_dir exists and auto-generate SQLite DB (with Ranger RBAC seed) on first start
    std::fs::create_dir_all(&config.data_dir)?;
    let db_existed = config.db_path().exists();
    let db = Database::open(&config.db_path())?;
    if !db_existed {
        info!("First start: auto-generated database at {}", config.db_path().display());
    }

    // Apply any UI-configured connection & storage settings persisted in SQLite
    if let Ok(settings) = db.get_all_settings() {
        if !settings.is_empty() {
            info!("Applying {} UI-configured setting(s) from database", settings.len());
            config.apply_settings_map(&settings);
        }
    }

    if config.storage_mode == StorageMode::Nfs {
        if let Err(e) = storage::ensure_nfs_mounted(&config) {
            warn!("NFS mount check failed: {}", e);
        }
    }

    let _ = std::fs::create_dir_all(config.uploads_dir());
    let _ = std::fs::create_dir_all(config.thumbs_dir());
    let _ = std::fs::create_dir_all(&config.library_dir);
    if config.is_s3a() {
        let _ = std::fs::create_dir_all(config.s3_cache_dir());
        let _ = std::fs::create_dir_all(config.s3_staging_dir());
    }

    let state = AppState {
        db,
        config: config.clone(),
        runtime_config: Arc::new(std::sync::RwLock::new(config.clone())),
        scan_lock: Arc::new(Mutex::new(())),
        thumb_sem: Arc::new(Semaphore::new(1)),
    };

    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);

    // Gentle background backfill for any existing videos/HEIC missing thumbnails
    {
        let bf_db = state.db.clone();
        let bf_cfg = state.config.clone();
        let mut bf_rx = shutdown_rx.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(3)) => {}
                _ = bf_rx.changed() => return,
            }
            if *bf_rx.borrow() {
                return;
            }
            let _ = tokio::task::spawn_blocking(move || {
                media::cleanup_orphan_uploads(&bf_db, &bf_cfg);
                if !bf_cfg.is_s3a() {
                    if let Ok(users) = bf_db.list_users() {
                        let mut linked = 0usize;
                        for u in &users {
                            linked += media::backfill_sorted_paths(&bf_db, &bf_cfg, u);
                        }
                        if linked > 0 {
                            info!("Updated {} Photos/Videos DB index links", linked);
                        }
                    }
                    media::backfill_missing_thumbnails(&bf_db, &bf_cfg);
                }
            })
            .await;
        });
    }

    // Background periodic folder / S3A auto-scanner
    if config.scan_interval_secs > 0 {
        let bg_state = state.clone();
        let mut rx = shutdown_rx.clone();
        tokio::spawn(async move {
            let mut ticker = interval(Duration::from_secs(bg_state.config.scan_interval_secs));
            loop {
                tokio::select! {
                    _ = ticker.tick() => {}
                    _ = rx.changed() => break,
                }
                if *rx.borrow() {
                    break;
                }
                if let Ok(Some(admin_id)) = bg_state.db.get_first_admin_id() {
                    if let Ok(_guard) = bg_state.scan_lock.try_lock() {
                        let db = bg_state.db.clone();
                        let cfg = bg_state.config.clone();
                        let _ = tokio::task::spawn_blocking(move || {
                            media::scan_library_sync(&db, &cfg, &admin_id)
                        })
                        .await;
                    }
                }
            }
        });
    }

    // Built-in lightweight Rust FTP server (port 21 by default, supports PASV/EPSV & REST resume)
    if config.ftp_port > 0 {
        let ftp_state = state.clone();
        tokio::spawn(async move {
            ftp::run_ftp_server(ftp_state).await;
        });
    }

    // Background USB watcher: auto-sync remembered iPhones when plugged in
    {
        let watch_state = state.clone();
        tokio::spawn(async move {
            iphone::run_usb_auto_sync_watcher(watch_state).await;
        });
    }

    // Background per-user lightweight video proxy generator (720p H.264 +faststart)
    if config.encoded_video_enabled && !config.is_s3a() {
        let enc_state = state.clone();
        let mut rx = shutdown_rx.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(12)) => {}
                _ = rx.changed() => return,
            }
            loop {
                if *rx.borrow() {
                    break;
                }
                let db = enc_state.db.clone();
                let cfg = enc_state.config.clone();
                let did = tokio::task::spawn_blocking(move || {
                    media::encode_next_video_proxy(&db, &cfg)
                })
                .await
                .unwrap_or(0);
                let sleep_secs = if did > 0 { 5 } else { 60 };
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(sleep_secs)) => {}
                    _ = rx.changed() => break,
                }
            }
        });
    }

    // Continuously process files dropped into ftp/<user>/ by FTP managers or Samba
    if config.ftp_scan_interval_secs > 0 {
        let bg_state = state.clone();
        let mut rx = shutdown_rx.clone();
        tokio::spawn(async move {
            let mut ticker = interval(Duration::from_secs(
                bg_state.config.ftp_scan_interval_secs.max(5),
            ));
            loop {
                tokio::select! {
                    _ = ticker.tick() => {}
                    _ = rx.changed() => break,
                }
                if *rx.borrow() {
                    break;
                }
                let db = bg_state.db.clone();
                let cfg = bg_state.config.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    if let Ok(users) = db.list_users() {
                        for u in users {
                            let n = media::process_ftp_inbox(&db, &cfg, &u);
                            if n > 0 {
                                info!(
                                    "FTP inbox watcher processed {} file(s) for {}",
                                    n, u.username
                                );
                            }
                        }
                    }
                })
                .await;
            }
        });
    }

    // Keep the Documents (WebDAV home) index in sync with the disk (local/nfs mode)
    if !config.is_s3a() {
        let bg_state = state.clone();
        let mut rx = shutdown_rx.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(8)) => {}
                _ = rx.changed() => return,
            }
            let mut ticker = interval(Duration::from_secs(300));
            loop {
                tokio::select! {
                    _ = ticker.tick() => {}
                    _ = rx.changed() => break,
                }
                if *rx.borrow() {
                    break;
                }
                let db = bg_state.db.clone();
                let cfg = bg_state.config.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    if let Ok(users) = db.list_users() {
                        for u in users {
                            let (added, removed) = drive::reconcile(&db, &cfg, &u);
                            if added + removed > 0 {
                                info!(
                                    "Documents index for {}: {} updated, {} removed",
                                    u.username, added, removed
                                );
                            }
                            let (n_add, n_upd, n_rem, n_unch) =
                                routes::reconcile_notes_index(&db, &cfg, &u);
                            if n_add + n_upd + n_rem > 0 {
                                info!(
                                    "Notes index for {}: {} added, {} updated, {} removed ({} unchanged)",
                                    u.username, n_add, n_upd, n_rem, n_unch
                                );
                            }
                        }
                    }
                })
                .await;
            }
        });
    }

    let app = routes::build_router(state);
    let addr: SocketAddr = format!("{}:{}", config.host, config.port).parse()?;
    info!("Data dir: {}", config.data_dir.display());
    info!("Storage mode: {} (library: {})", config.storage_mode.as_str(), config.library_dir_raw);
    info!("Zilog-FS policies: {} (enforced={})", config.zilog_policies_path.display(), config.enforce_zilog_policies);

    // Optional HTTP -> HTTPS redirect listener
    if config.tls_enabled {
        if let Some(redirect_port) = config.http_redirect_port {
            let redirect_addr: SocketAddr = format!("{}:{}", config.host, redirect_port).parse()?;
            let https_port = config.port;
            tokio::spawn(async move {
                let redirect_app = Router::new()
                    .route("/rootca.crt", axum::routing::get(routes::serve_root_ca))
                    .route("/ca.cer", axum::routing::get(routes::serve_root_ca))
                    .fallback(any(move |Host(host): Host, uri: Uri| async move {
                    let hostname = host.split(':').next().unwrap_or(&host);
                    let location = if https_port == 443 {
                        format!("https://{}{}", hostname, uri.path_and_query().map(|pq| pq.as_str()).unwrap_or("/"))
                    } else {
                        format!("https://{}:{}{}", hostname, https_port, uri.path_and_query().map(|pq| pq.as_str()).unwrap_or("/"))
                    };
                    (
                        StatusCode::MOVED_PERMANENTLY,
                        [(header::LOCATION, location)],
                        Redirect::permanent("/"),
                    )
                }));
                match tokio::net::TcpListener::bind(redirect_addr).await {
                    Ok(listener) => {
                        info!("HTTP->HTTPS redirect listening on http://{}", redirect_addr);
                        let _ = axum::serve(listener, redirect_app).await;
                    }
                    Err(e) => {
                        error!("Failed to bind HTTP redirect port {}: {}", redirect_addr, e);
                    }
                }
            });
        }

        let (Some(cert_path), Some(key_path)) = (&config.tls_cert, &config.tls_key) else {
            return Err(anyhow::anyhow!(
                "tls_enabled=true requires tls_cert and tls_key"
            ));
        };
        let _ = rustls::crypto::ring::default_provider().install_default();
        let tls_config =
            axum_server::tls_rustls::RustlsConfig::from_pem_file(cert_path, key_path).await?;
        let handle = axum_server::Handle::new();
        let shutdown_handle = handle.clone();
        let tx = shutdown_tx.clone();
        tokio::spawn(async move {
            shutdown_signal().await;
            let _ = tx.send(true);
            shutdown_handle.graceful_shutdown(Some(Duration::from_secs(10)));
        });
        info!("immich-rs listening on https://{}", addr);
        axum_server::bind_rustls(addr, tls_config)
            .handle(handle)
            .serve(app.into_make_service())
            .await?;
    } else {
        info!("immich-rs listening on http://{}", addr);
        let listener = tokio::net::TcpListener::bind(addr).await?;
        let tx = shutdown_tx.clone();
        axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                shutdown_signal().await;
                let _ = tx.send(true);
            })
            .await?;
    }

    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    info!("Shutting down gracefully...");
}
