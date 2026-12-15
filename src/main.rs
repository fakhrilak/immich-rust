mod auth;
mod config;
mod db;
mod drive;
mod ftp;
mod immich_compat;
mod media;
mod routes;
mod webdav;

use std::net::SocketAddr;
use std::sync::Arc;
use tokio::sync::{Mutex, Semaphore};
use tokio::time::{interval, Duration};
use tracing::info;

use crate::config::Config;
use crate::db::Database;

#[derive(Clone)]
pub struct AppState {
    pub db: Database,
    pub config: Config,
    pub scan_lock: Arc<Mutex<()>>,
    pub thumb_sem: Arc<Semaphore>,
}

fn main() -> anyhow::Result<()> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(4)
        .enable_all()
        .build()?;
    rt.block_on(async_main())
}

async fn async_main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "immich_rs=info,tower_http=warn".into()),
        )
        .init();

    let config = Config::from_env();
    std::fs::create_dir_all(&config.data_dir)?;
    std::fs::create_dir_all(config.uploads_dir())?;
    std::fs::create_dir_all(config.thumbs_dir())?;
    std::fs::create_dir_all(&config.library_dir)?;

    let db = Database::open(&config.db_path())?;
    let state = AppState {
        db,
        config: config.clone(),
        scan_lock: Arc::new(Mutex::new(())),
        thumb_sem: Arc::new(Semaphore::new(1)),
    };

    // Gentle background backfill for any existing videos/HEIC missing thumbnails
    {
        let bf_db = state.db.clone();
        let bf_cfg = state.config.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(3)).await;
            let _ = tokio::task::spawn_blocking(move || {
                media::cleanup_orphan_uploads(&bf_db, &bf_cfg);
                // Attach existing Photos/Videos hardlinks to DB rows once, so FTP/WebDAV
                // listings can be served straight from SQLite.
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
            })
            .await;
        });
    }

    // Background periodic folder auto-scanner
    if config.scan_interval_secs > 0 {
        let bg_state = state.clone();
        tokio::spawn(async move {
            let mut ticker = interval(Duration::from_secs(bg_state.config.scan_interval_secs));
            loop {
                ticker.tick().await;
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
    {
        let ftp_state = state.clone();
        tokio::spawn(async move {
            ftp::run_ftp_server(ftp_state).await;
        });
    }

    // Continuously process files dropped into ftp/<user>/ by FTP managers or Samba,
    // using the same pipeline as an Immich mobile backup.
    if config.ftp_scan_interval_secs > 0 {
        let bg_state = state.clone();
        tokio::spawn(async move {
            let mut ticker = interval(Duration::from_secs(
                bg_state.config.ftp_scan_interval_secs.max(5),
            ));
            loop {
                ticker.tick().await;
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

    // Keep the Documents (WebDAV home) index in sync with the disk for files that were
    // changed outside WebDAV (FTP, Samba, shell). WebDAV itself updates the index inline.
    {
        let bg_state = state.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(8)).await;
            let mut ticker = interval(Duration::from_secs(300));
            loop {
                ticker.tick().await;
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
                        }
                    }
                })
                .await;
            }
        });
    }

    let app = routes::build_router(state);
    let addr: SocketAddr = format!("{}:{}", config.host, config.port).parse()?;
    info!("immich-rs listening on http://{}", addr);
    info!("Data dir: {}", config.data_dir.display());
    info!("Local auto-scan library dir: {}", config.library_dir.display());

    let listener = tokio::net::TcpListener::bind(addr).await?;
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
