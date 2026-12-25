use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub const DEFAULT_CONFIG_PATH: &str = "/etc/immich-rs/config.conf";
pub const DEFAULT_ZILOG_POLICIES_PATH: &str = "/etc/zilog-fs/policies.toml";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StorageMode {
    Local,
    Nfs,
    S3a,
}

impl StorageMode {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "nfs" => Self::Nfs,
            "s3" | "s3a" => Self::S3a,
            _ => Self::Local,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Nfs => "nfs",
            Self::S3a => "s3a",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    pub config_file: PathBuf,
    pub host: String,
    pub port: u16,
    pub data_dir: PathBuf,
    pub storage_mode: StorageMode,
    pub ftp_dir_raw: String,
    pub library_dir_raw: String,
    pub thumbs_dir_raw: String,
    pub uploads_dir_raw: String,
    /// Local path for library scanning when in `local` or `nfs` mode (or staging in `s3a`).
    pub library_dir: PathBuf,
    // NFS settings
    pub nfs_server: Option<String>,
    pub nfs_mount_point: Option<PathBuf>,
    pub nfs_options: String,
    // S3 / S3A settings
    pub s3_endpoint: String,
    pub s3_region: String,
    pub s3_bucket: String,
    pub s3_access_key: String,
    pub s3_secret_key: String,
    pub s3_force_path_style: bool,
    pub s3_legacy_mount_prefix: Option<String>,
    // TLS / SSL settings
    pub tls_enabled: bool,
    pub tls_cert: Option<PathBuf>,
    pub tls_key: Option<PathBuf>,
    pub http_redirect_port: Option<u16>,
    // Zilog-FS Ranger policy integration
    pub zilog_policies_path: PathBuf,
    pub enforce_zilog_policies: bool,
    // Video streaming transcode settings (configurable without rebuild)
    pub video_transcode_enabled: bool,
    pub video_transcode_height: u32,
    pub video_transcode_crf: u8,
    pub video_transcode_preset: String,
    // Per-user background video proxy settings (saved in encoded-video/<user_id>/<YYYY>/<YYYY-MM-DD>/<id>.mp4)
    pub encoded_video_enabled: bool,
    pub encoded_video_dir_raw: String,
    pub encoded_video_min_mb: u64,
    pub encoded_video_height: u32,
    pub encoded_video_crf: u8,
    pub encoded_video_preset: String,
    // Runtime-configurable streaming buffers & cache (editable from UI without rebuild/restart)
    pub video_stream_buffer_kb: usize,
    pub thumb_stream_buffer_kb: usize,
    pub stream_cache_max_age_secs: u64,
    // Server intervals & limits
    pub scan_interval_secs: u64,
    pub max_upload_mb: usize,
    pub ftp_port: u16,
    pub ftp_scan_interval_secs: u64,
}

fn parse_config_file(path: &Path) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Ok(content) = std::fs::read_to_string(path) else {
        return map;
    };
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().trim_matches('"').trim_matches('\'').trim();
            if !key.is_empty() && !val.is_empty() {
                map.insert(key, val.to_string());
            }
        }
    }
    map
}

fn get_str(file_map: &HashMap<String, String>, env_key: &str, file_key: &str) -> Option<String> {
    if let Ok(v) = std::env::var(env_key) {
        let t = v.trim();
        if !t.is_empty() {
            return Some(t.to_string());
        }
    }
    file_map.get(file_key).cloned()
}

fn get_bool(
    file_map: &HashMap<String, String>,
    env_key: &str,
    file_key: &str,
    default: bool,
) -> bool {
    match get_str(file_map, env_key, file_key) {
        Some(v) => matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ),
        None => default,
    }
}

fn is_s3_uri(s: &str) -> bool {
    s.starts_with("s3a://") || s.starts_with("s3://")
}

/// Parses `s3a://<bucket>/<prefix>` or `s3://<bucket>/<prefix>`.
pub fn parse_s3_uri(uri: &str) -> Option<(String, String)> {
    let rest = uri
        .strip_prefix("s3a://")
        .or_else(|| uri.strip_prefix("s3://"))?;
    let trimmed = rest.trim_matches('/');
    if let Some((bucket, prefix)) = trimmed.split_once('/') {
        Some((bucket.to_string(), prefix.trim_matches('/').to_string()))
    } else if !trimmed.is_empty() {
        Some((trimmed.to_string(), String::new()))
    } else {
        None
    }
}

impl Config {
    pub fn from_env() -> Self {
        let config_file = PathBuf::from(
            std::env::var("IMMICH_RS_CONFIG")
                .unwrap_or_else(|_| DEFAULT_CONFIG_PATH.to_string()),
        );
        Self::from_file(&config_file)
    }

    pub fn from_file(config_file: &Path) -> Self {
        let fm = parse_config_file(config_file);

        let host = get_str(&fm, "IMMICH_RS_HOST", "host").unwrap_or_else(|| "0.0.0.0".to_string());
        let port = get_str(&fm, "IMMICH_RS_PORT", "port")
            .and_then(|v| v.parse().ok())
            .unwrap_or(2283);
        let data_dir = PathBuf::from(
            get_str(&fm, "IMMICH_RS_DATA_DIR", "data_dir")
                .unwrap_or_else(|| "/var/lib/immich-rs".to_string()),
        );

        let storage_mode = get_str(&fm, "IMMICH_RS_STORAGE_MODE", "storage_mode")
            .map(|s| StorageMode::parse(&s))
            .unwrap_or(StorageMode::Local);

        let default_uploads = data_dir.join("uploads").to_string_lossy().to_string();
        let default_thumbs = data_dir.join("thumbs").to_string_lossy().to_string();
        let default_library = data_dir.join("library").to_string_lossy().to_string();
        let default_ftp = data_dir.join("ftp").to_string_lossy().to_string();
        let default_encoded = data_dir.join("encoded-video").to_string_lossy().to_string();

        let uploads_dir_raw =
            get_str(&fm, "IMMICH_RS_UPLOADS_DIR", "uploads_dir").unwrap_or(default_uploads);
        let thumbs_dir_raw =
            get_str(&fm, "IMMICH_RS_THUMBS_DIR", "thumbs_dir").unwrap_or(default_thumbs);
        let library_dir_raw =
            get_str(&fm, "IMMICH_RS_LIBRARY_DIR", "library_dir").unwrap_or(default_library);
        let ftp_dir_raw = get_str(&fm, "IMMICH_RS_FTP_DIR", "ftp_dir").unwrap_or(default_ftp);
        let encoded_video_dir_raw =
            get_str(&fm, "IMMICH_RS_ENCODED_VIDEO_DIR", "encoded_video_dir")
                .unwrap_or_else(|| {
                    // Derive sibling `encoded-video` beside `uploads_dir` when configured on NFS
                    if !is_s3_uri(&uploads_dir_raw) {
                        if let Some(parent) = Path::new(&uploads_dir_raw).parent() {
                            return parent.join("encoded-video").to_string_lossy().to_string();
                        }
                    }
                    default_encoded
                });

        let library_dir = if is_s3_uri(&library_dir_raw) {
            data_dir.join("s3-staging").join("library")
        } else {
            PathBuf::from(&library_dir_raw)
        };

        let nfs_server = get_str(&fm, "IMMICH_RS_NFS_SERVER", "nfs_server");
        let nfs_mount_point =
            get_str(&fm, "IMMICH_RS_NFS_MOUNT_POINT", "nfs_mount_point").map(PathBuf::from);
        let nfs_options = get_str(&fm, "IMMICH_RS_NFS_OPTIONS", "nfs_options").unwrap_or_else(
            || "rw,noatime,vers=3,soft,nolock,timeo=50,retrans=2,lookupcache=none".to_string(),
        );

        let s3_endpoint = get_str(&fm, "IMMICH_RS_S3_ENDPOINT", "s3_endpoint")
            .unwrap_or_else(|| "http://127.0.0.1:9000".to_string())
            .trim_end_matches('/')
            .to_string();
        let s3_region = get_str(&fm, "IMMICH_RS_S3_REGION", "s3_region")
            .unwrap_or_else(|| "us-east-1".to_string());
        let s3_bucket = get_str(&fm, "IMMICH_RS_S3_BUCKET", "s3_bucket")
            .unwrap_or_else(|| "immich-rs".to_string());
        let s3_access_key =
            get_str(&fm, "IMMICH_RS_S3_ACCESS_KEY", "s3_access_key").unwrap_or_default();
        let s3_secret_key =
            get_str(&fm, "IMMICH_RS_S3_SECRET_KEY", "s3_secret_key").unwrap_or_default();
        let s3_force_path_style = get_bool(
            &fm,
            "IMMICH_RS_S3_FORCE_PATH_STYLE",
            "s3_force_path_style",
            true,
        );
        let s3_legacy_mount_prefix =
            get_str(&fm, "IMMICH_RS_S3_LEGACY_MOUNT_PREFIX", "s3_legacy_mount_prefix")
                .map(|s| s.trim_end_matches('/').to_string());

        let tls_enabled = get_bool(&fm, "IMMICH_RS_TLS_ENABLED", "tls_enabled", false);
        let tls_cert = get_str(&fm, "IMMICH_RS_TLS_CERT", "tls_cert").map(PathBuf::from);
        let tls_key = get_str(&fm, "IMMICH_RS_TLS_KEY", "tls_key").map(PathBuf::from);
        let http_redirect_port = get_str(&fm, "IMMICH_RS_HTTP_REDIRECT_PORT", "http_redirect_port")
            .and_then(|v| v.parse().ok());

        let zilog_policies_path = PathBuf::from(
            get_str(&fm, "IMMICH_RS_ZILOG_POLICIES_PATH", "zilog_policies_path")
                .unwrap_or_else(|| DEFAULT_ZILOG_POLICIES_PATH.to_string()),
        );
        let enforce_zilog_policies = get_bool(
            &fm,
            "IMMICH_RS_ENFORCE_ZILOG_POLICIES",
            "enforce_zilog_policies",
            true,
        );

        let video_transcode_enabled = get_bool(
            &fm,
            "IMMICH_RS_VIDEO_TRANSCODE",
            "video_transcode_enabled",
            false,
        );
        let video_transcode_height = get_str(&fm, "IMMICH_RS_VIDEO_TRANSCODE_HEIGHT", "video_transcode_height")
            .and_then(|v| v.parse().ok())
            .unwrap_or(720);
        let video_transcode_crf = get_str(&fm, "IMMICH_RS_VIDEO_TRANSCODE_CRF", "video_transcode_crf")
            .and_then(|v| v.parse().ok())
            .unwrap_or(28);
        let video_transcode_preset = get_str(&fm, "IMMICH_RS_VIDEO_TRANSCODE_PRESET", "video_transcode_preset")
            .unwrap_or_else(|| "ultrafast".to_string());

        let encoded_video_enabled = get_bool(
            &fm,
            "IMMICH_RS_ENCODED_VIDEO_ENABLED",
            "encoded_video_enabled",
            false,
        );
        let encoded_video_min_mb = get_str(&fm, "IMMICH_RS_ENCODED_VIDEO_MIN_MB", "encoded_video_min_mb")
            .and_then(|v| v.parse().ok())
            .unwrap_or(20);
        let encoded_video_height = get_str(&fm, "IMMICH_RS_ENCODED_VIDEO_HEIGHT", "encoded_video_height")
            .and_then(|v| v.parse().ok())
            .unwrap_or(720);
        let encoded_video_crf = get_str(&fm, "IMMICH_RS_ENCODED_VIDEO_CRF", "encoded_video_crf")
            .and_then(|v| v.parse().ok())
            .unwrap_or(28);
        let encoded_video_preset = get_str(&fm, "IMMICH_RS_ENCODED_VIDEO_PRESET", "encoded_video_preset")
            .unwrap_or_else(|| "veryfast".to_string());

        let video_stream_buffer_kb = get_str(
            &fm,
            "IMMICH_RS_VIDEO_STREAM_BUFFER_KB",
            "video_stream_buffer_kb",
        )
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(512)
        .clamp(4, 4096);
        let thumb_stream_buffer_kb = get_str(
            &fm,
            "IMMICH_RS_THUMB_STREAM_BUFFER_KB",
            "thumb_stream_buffer_kb",
        )
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(64)
        .clamp(4, 1024);
        let stream_cache_max_age_secs = get_str(
            &fm,
            "IMMICH_RS_STREAM_CACHE_MAX_AGE_SECS",
            "stream_cache_max_age_secs",
        )
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(86400)
        .min(2_592_000);

        let scan_interval_secs = get_str(&fm, "IMMICH_RS_SCAN_INTERVAL", "scan_interval_secs")
            .and_then(|v| v.parse().ok())
            .unwrap_or(300);
        let max_upload_mb = get_str(&fm, "IMMICH_RS_MAX_UPLOAD_MB", "max_upload_mb")
            .and_then(|v| v.parse().ok())
            .unwrap_or(512);
        let ftp_port = get_str(&fm, "IMMICH_RS_FTP_PORT", "ftp_port")
            .and_then(|v| v.parse().ok())
            .unwrap_or(21);
        let ftp_scan_interval_secs =
            get_str(&fm, "IMMICH_RS_FTP_SCAN_INTERVAL", "ftp_scan_interval_secs")
                .and_then(|v| v.parse().ok())
                .unwrap_or(30);

        Self {
            config_file: config_file.to_path_buf(),
            host,
            port,
            data_dir,
            storage_mode,
            ftp_dir_raw,
            library_dir_raw,
            thumbs_dir_raw,
            uploads_dir_raw,
            library_dir,
            nfs_server,
            nfs_mount_point,
            nfs_options,
            s3_endpoint,
            s3_region,
            s3_bucket,
            s3_access_key,
            s3_secret_key,
            s3_force_path_style,
            s3_legacy_mount_prefix,
            tls_enabled,
            tls_cert,
            tls_key,
            http_redirect_port,
            zilog_policies_path,
            enforce_zilog_policies,
            video_transcode_enabled,
            video_transcode_height,
            video_transcode_crf,
            video_transcode_preset,
            encoded_video_enabled,
            encoded_video_dir_raw,
            encoded_video_min_mb,
            encoded_video_height,
            encoded_video_crf,
            encoded_video_preset,
            video_stream_buffer_kb,
            thumb_stream_buffer_kb,
            stream_cache_max_age_secs,
            scan_interval_secs,
            max_upload_mb,
            ftp_port,
            ftp_scan_interval_secs,
        }
    }

    pub fn db_path(&self) -> PathBuf {
        self.data_dir.join("immich.db")
    }

    /// Applies UI-configured settings stored in SQLite `app_settings` on top of this Config.
    pub fn apply_settings_map(&mut self, map: &HashMap<String, String>) {
        if let Some(v) = map.get("storage_mode") {
            if !v.trim().is_empty() {
                self.storage_mode = StorageMode::parse(v);
            }
        }
        if let Some(v) = map.get("nfs_server") {
            self.nfs_server = if v.trim().is_empty() { None } else { Some(v.trim().to_string()) };
        }
        if let Some(v) = map.get("nfs_mount_point") {
            self.nfs_mount_point = if v.trim().is_empty() { None } else { Some(PathBuf::from(v.trim())) };
        }
        if let Some(v) = map.get("nfs_options") {
            if !v.trim().is_empty() {
                self.nfs_options = v.trim().to_string();
            }
        }
        if let Some(v) = map.get("library_dir") {
            if !v.trim().is_empty() {
                self.library_dir_raw = v.trim().to_string();
                self.library_dir = if is_s3_uri(&self.library_dir_raw) {
                    self.data_dir.join("s3-staging").join("library")
                } else {
                    PathBuf::from(&self.library_dir_raw)
                };
            }
        }
        if let Some(v) = map.get("uploads_dir") {
            if !v.trim().is_empty() {
                self.uploads_dir_raw = v.trim().to_string();
            }
        }
        if let Some(v) = map.get("thumbs_dir") {
            if !v.trim().is_empty() {
                self.thumbs_dir_raw = v.trim().to_string();
            }
        }
        if let Some(v) = map.get("ftp_dir") {
            if !v.trim().is_empty() {
                self.ftp_dir_raw = v.trim().to_string();
            }
        }
        if let Some(v) = map.get("encoded_video_dir") {
            if !v.trim().is_empty() {
                self.encoded_video_dir_raw = v.trim().to_string();
            }
        }
        if let Some(v) = map.get("s3_endpoint") {
            if !v.trim().is_empty() {
                self.s3_endpoint = v.trim().trim_end_matches('/').to_string();
            }
        }
        if let Some(v) = map.get("s3_region") {
            if !v.trim().is_empty() {
                self.s3_region = v.trim().to_string();
            }
        }
        if let Some(v) = map.get("s3_bucket") {
            if !v.trim().is_empty() {
                self.s3_bucket = v.trim().to_string();
            }
        }
        if let Some(v) = map.get("s3_access_key") {
            self.s3_access_key = v.trim().to_string();
        }
        if let Some(v) = map.get("s3_secret_key") {
            if !v.is_empty() {
                self.s3_secret_key = v.clone();
            }
        }
        if let Some(v) = map.get("s3_force_path_style") {
            self.s3_force_path_style = matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            );
        }
        if let Some(v) = map.get("video_stream_buffer_kb") {
            if let Ok(n) = v.trim().parse::<usize>() {
                self.video_stream_buffer_kb = n.clamp(4, 4096);
            }
        }
        if let Some(v) = map.get("thumb_stream_buffer_kb") {
            if let Ok(n) = v.trim().parse::<usize>() {
                self.thumb_stream_buffer_kb = n.clamp(4, 1024);
            }
        }
        if let Some(v) = map.get("stream_cache_max_age_secs") {
            if let Ok(n) = v.trim().parse::<u64>() {
                self.stream_cache_max_age_secs = n.min(2_592_000);
            }
        }
        if let Some(v) = map.get("enforce_zilog_policies") {
            self.enforce_zilog_policies = matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            );
        }
        if let Some(v) = map.get("zilog_policies_path") {
            if !v.trim().is_empty() {
                self.zilog_policies_path = PathBuf::from(v.trim());
            }
        }
    }

    pub fn s3_cache_dir(&self) -> PathBuf {
        self.data_dir.join("s3-cache")
    }

    pub fn s3_staging_dir(&self) -> PathBuf {
        self.data_dir.join("s3-staging")
    }

    /// Local filesystem directory for uploads (staging dir in `s3a` mode).
    pub fn uploads_dir(&self) -> PathBuf {
        if self.storage_mode == StorageMode::S3a || is_s3_uri(&self.uploads_dir_raw) {
            self.s3_staging_dir().join("uploads")
        } else {
            PathBuf::from(&self.uploads_dir_raw)
        }
    }

    /// Local filesystem directory for thumbnails (cache/staging dir in `s3a` mode).
    pub fn thumbs_dir(&self) -> PathBuf {
        if self.storage_mode == StorageMode::S3a || is_s3_uri(&self.thumbs_dir_raw) {
            self.s3_staging_dir().join("thumbs")
        } else {
            PathBuf::from(&self.thumbs_dir_raw)
        }
    }

    /// Root directory for lightweight per-user playback proxies:
    /// `<encoded_video_dir>/<user_id>/<YYYY>/<YYYY-MM-DD>/<asset_id>.mp4`
    pub fn encoded_video_dir(&self) -> PathBuf {
        if self.storage_mode == StorageMode::S3a || is_s3_uri(&self.encoded_video_dir_raw) {
            self.s3_staging_dir().join("encoded-video")
        } else {
            PathBuf::from(&self.encoded_video_dir_raw)
        }
    }

    pub fn ftp_root_dir(&self) -> PathBuf {
        if self.storage_mode == StorageMode::S3a || is_s3_uri(&self.ftp_dir_raw) {
            self.s3_staging_dir().join("ftp")
        } else {
            PathBuf::from(&self.ftp_dir_raw)
        }
    }

    pub fn ftp_user_dir(&self, username: &str, user_id: &str) -> PathBuf {
        let safe = safe_username(username, user_id);
        self.ftp_root_dir().join(safe)
    }

    pub fn is_s3a(&self) -> bool {
        self.storage_mode == StorageMode::S3a
    }

    /// S3 `(bucket, prefix)` for uploads, thumbs, library, or ftp.
    pub fn s3_uploads_prefix(&self) -> (String, String) {
        parse_s3_uri(&self.uploads_dir_raw)
            .unwrap_or_else(|| (self.s3_bucket.clone(), "uploads".to_string()))
    }

    pub fn s3_thumbs_prefix(&self) -> (String, String) {
        parse_s3_uri(&self.thumbs_dir_raw)
            .unwrap_or_else(|| (self.s3_bucket.clone(), "thumbs".to_string()))
    }

    pub fn s3_library_prefix(&self) -> (String, String) {
        parse_s3_uri(&self.library_dir_raw)
            .unwrap_or_else(|| (self.s3_bucket.clone(), "library".to_string()))
    }

    pub fn s3_ftp_prefix(&self) -> (String, String) {
        parse_s3_uri(&self.ftp_dir_raw)
            .unwrap_or_else(|| (self.s3_bucket.clone(), "ftp".to_string()))
    }

    /// Maps an `s3a://` URI, legacy NFS mount path (matching `s3_legacy_mount_prefix`),
    /// or `s3-staging/` path to `(bucket, object_key)`.
    pub fn resolve_s3_key(&self, raw_path: &str) -> Option<(String, String)> {
        if let Some((bucket, key)) = parse_s3_uri(raw_path) {
            if !key.is_empty() {
                return Some((bucket, key));
            }
            return None;
        }
        if let Some(ref prefix) = self.s3_legacy_mount_prefix {
            if !prefix.is_empty() {
                if let Some(rel) = raw_path.strip_prefix(prefix.as_str()) {
                    let key = rel.trim_start_matches('/');
                    if !key.is_empty() {
                        return Some((self.s3_bucket.clone(), key.to_string()));
                    }
                }
            }
        }
        let staging_str = self.s3_staging_dir().to_string_lossy().to_string();
        if let Some(rel) = raw_path.strip_prefix(staging_str.as_str()) {
            let key = rel.trim_start_matches('/');
            if !key.is_empty() {
                return Some((self.s3_bucket.clone(), key.to_string()));
            }
        }
        None
    }

    /// Derives a Zilog-FS virtual path (e.g. `immich-rs/ftp/alice` or `immich-rs/uploads/<uid>/...`)
    /// used when evaluating Apache Ranger policies in `/etc/zilog-fs/policies.toml`.
    pub fn zilog_vpath_for(&self, raw_path: &str) -> Option<String> {
        if let Some((bucket, key)) = self.resolve_s3_key(raw_path) {
            let k = key.trim_matches('/');
            return Some(if k.is_empty() {
                bucket
            } else {
                format!("{}/{}", bucket, k)
            });
        }
        if let Some(ref prefix) = self.s3_legacy_mount_prefix {
            if !prefix.is_empty() {
                if let Some(rel) = raw_path.strip_prefix(prefix.as_str()) {
                    let k = rel.trim_matches('/');
                    return Some(if k.is_empty() {
                        self.s3_bucket.clone()
                    } else {
                        format!("{}/{}", self.s3_bucket, k)
                    });
                }
            }
        }
        if let Some(ref mnt) = self.nfs_mount_point {
            let mnt_str = mnt.to_string_lossy();
            let mnt_trimmed = mnt_str.trim_end_matches('/');
            if let Some(rel) = raw_path.strip_prefix(mnt_trimmed) {
                let k = rel.trim_matches('/');
                if !k.is_empty() {
                    return Some(k.to_string());
                }
            }
        }
        // Fallback for local/test mode: strip known roots and prefix with s3_bucket
        for (raw_root, sub) in [
            (&self.uploads_dir_raw, "uploads"),
            (&self.thumbs_dir_raw, "thumbs"),
            (&self.ftp_dir_raw, "ftp"),
            (&self.library_dir_raw, "library"),
        ] {
            if is_s3_uri(raw_root) {
                continue;
            }
            let rt = raw_root.trim_end_matches('/');
            if let Some(rel) = raw_path.strip_prefix(rt) {
                let k = rel.trim_matches('/');
                return Some(if k.is_empty() {
                    format!("{}/{}", self.s3_bucket, sub)
                } else {
                    format!("{}/{}/{}", self.s3_bucket, sub, k)
                });
            }
        }
        None
    }
}

pub fn safe_username(username: &str, user_id: &str) -> String {
    let safe: String = username
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    if safe.is_empty() {
        user_id.to_string()
    } else {
        safe
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_s3_uri_and_legacy_mapping() {
        assert_eq!(
            parse_s3_uri("s3a://immich-rs/uploads/"),
            Some(("immich-rs".into(), "uploads".into()))
        );
        assert_eq!(
            parse_s3_uri("s3://my-bucket/a/b/c.jpg"),
            Some(("my-bucket".into(), "a/b/c.jpg".into()))
        );
        assert_eq!(StorageMode::parse("s3a"), StorageMode::S3a);
        assert_eq!(StorageMode::parse("nfs"), StorageMode::Nfs);
        assert_eq!(StorageMode::parse("local"), StorageMode::Local);
    }
}
