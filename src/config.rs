use std::path::PathBuf;

#[derive(Clone, Debug)]
pub struct Config {
    pub host: String,
    pub port: u16,
    pub data_dir: PathBuf,
    pub library_dir: PathBuf,
    pub scan_interval_secs: u64,
    pub max_upload_mb: usize,
    pub ftp_port: u16,
    pub ftp_scan_interval_secs: u64,
}

impl Config {
    pub fn from_env() -> Self {
        let host = std::env::var("IMMICH_RS_HOST").unwrap_or_else(|_| "0.0.0.0".to_string());
        let port = std::env::var("IMMICH_RS_PORT")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(2283);
        let data_dir = PathBuf::from(
            std::env::var("IMMICH_RS_DATA_DIR")
                .unwrap_or_else(|_| "/var/lib/immich-rs".to_string()),
        );
        let library_dir = PathBuf::from(
            std::env::var("IMMICH_RS_LIBRARY_DIR")
                .unwrap_or_else(|_| data_dir.join("library").to_string_lossy().to_string()),
        );
        let scan_interval_secs = std::env::var("IMMICH_RS_SCAN_INTERVAL")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(300);
        let max_upload_mb = std::env::var("IMMICH_RS_MAX_UPLOAD_MB")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(512);
        let ftp_port = std::env::var("IMMICH_RS_FTP_PORT")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(21);
        // How often ftp/<user>/ is scanned for new files dropped in by FTP managers / Samba.
        // 0 disables the watcher. Default 30s keeps the Pi idle-friendly.
        let ftp_scan_interval_secs = std::env::var("IMMICH_RS_FTP_SCAN_INTERVAL")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(30);

        Self {
            host,
            port,
            data_dir,
            library_dir,
            scan_interval_secs,
            max_upload_mb,
            ftp_port,
            ftp_scan_interval_secs,
        }
    }

    pub fn db_path(&self) -> PathBuf {
        self.data_dir.join("immich.db")
    }

    pub fn uploads_dir(&self) -> PathBuf {
        self.data_dir.join("uploads")
    }

    pub fn thumbs_dir(&self) -> PathBuf {
        self.data_dir.join("thumbs")
    }

    pub fn ftp_user_dir(&self, username: &str, user_id: &str) -> PathBuf {
        let safe: String = username
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        let folder = if safe.is_empty() {
            user_id.to_string()
        } else {
            safe
        };
        self.data_dir.join("ftp").join(folder)
    }
}
