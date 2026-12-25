use anyhow::{anyhow, Result};
use chrono::Utc;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tracing::{info, warn};

use crate::config::{Config, StorageMode};
use crate::db::User;
use crate::policy::{self, Perm};

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug)]
pub enum StorageError {
    AccessDenied(String),
    NotFound(String),
    Other(String),
}

impl fmt::Display for StorageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AccessDenied(m) => write!(f, "Access denied: {}", m),
            Self::NotFound(m) => write!(f, "Not found: {}", m),
            Self::Other(m) => write!(f, "{}", m),
        }
    }
}

impl std::error::Error for StorageError {}

#[derive(Debug, Clone)]
pub struct S3Object {
    pub key: String,
    pub size: u64,
}

/// Ensures the configured NFS mount point is mounted when `storage_mode = nfs`.
pub fn ensure_nfs_mounted(config: &Config) -> Result<()> {
    if config.storage_mode != StorageMode::Nfs {
        return Ok(());
    }
    let (Some(ref server), Some(ref mount_point)) = (&config.nfs_server, &config.nfs_mount_point)
    else {
        warn!("storage_mode=nfs but nfs_server or nfs_mount_point is not configured");
        return Ok(());
    };

    if is_mount_point(mount_point) {
        info!("NFS already mounted at {}", mount_point.display());
        return Ok(());
    }

    fs::create_dir_all(mount_point)?;
    info!(
        "Mounting NFS {} -> {} (options: {})",
        server,
        mount_point.display(),
        config.nfs_options
    );
    let status = Command::new("mount")
        .args([
            "-t",
            "nfs",
            "-o",
            &config.nfs_options,
            server,
            &mount_point.to_string_lossy(),
        ])
        .status()?;
    if !status.success() {
        return Err(anyhow!(
            "Failed to mount NFS {} at {} (exit {:?})",
            server,
            mount_point.display(),
            status.code()
        ));
    }
    info!("NFS mounted successfully at {}", mount_point.display());
    Ok(())
}

pub fn is_mount_point(path: &Path) -> bool {
    let target = path.to_string_lossy();
    let target = target.trim_end_matches('/');
    let Ok(mounts) = fs::read_to_string("/proc/mounts") else {
        return false;
    };
    mounts.lines().any(|line| {
        let mut parts = line.split_whitespace();
        let _dev = parts.next();
        let mnt = parts.next().unwrap_or("").trim_end_matches('/');
        mnt == target
    })
}

/// Tests connectivity & writability of the configured storage backend (Local, NFS, or S3A).
pub fn test_storage_connection(config: &Config) -> Result<String> {
    match config.storage_mode {
        StorageMode::Local => {
            let dir = config.uploads_dir();
            fs::create_dir_all(&dir)?;
            let probe = dir.join(".immich_rs_write_probe");
            fs::write(&probe, b"ok")?;
            let _ = fs::remove_file(&probe);
            Ok(format!("Local storage OK & writable: {}", dir.display()))
        }
        StorageMode::Nfs => {
            let mnt = config
                .nfs_mount_point
                .as_ref()
                .ok_or_else(|| anyhow!("NFS mount point is not configured"))?;
            if !mnt.exists() {
                return Err(anyhow!("NFS mount point does not exist: {}", mnt.display()));
            }
            let mounted = is_mount_point(mnt);
            let test_dir = config.uploads_dir();
            fs::create_dir_all(&test_dir)
                .map_err(|e| anyhow!("Cannot create/access uploads dir {}: {}", test_dir.display(), e))?;
            let probe = test_dir.join(".immich_rs_nfs_probe");
            fs::write(&probe, b"ok")
                .map_err(|e| anyhow!("NFS path is not writable ({}): {}", test_dir.display(), e))?;
            let _ = fs::remove_file(&probe);
            if mounted {
                Ok(format!(
                    "NFS OK (mounted at {}, writable: {})",
                    mnt.display(),
                    test_dir.display()
                ))
            } else {
                Ok(format!(
                    "NFS path writable ({}) [note: {} is not listed as an active mount in /proc/mounts]",
                    test_dir.display(),
                    mnt.display()
                ))
            }
        }
        StorageMode::S3a => {
            if config.s3_endpoint.trim().is_empty() || config.s3_bucket.trim().is_empty() {
                return Err(anyhow!("S3 endpoint and bucket are required"));
            }
            let creds = (config.s3_access_key.clone(), config.s3_secret_key.clone());
            let (url, host, uri_q) =
                build_s3_url_and_path(config, &config.s3_bucket, "", &[("list-type", "2"), ("max-keys", "1")]);
            let (canonical_uri, canonical_query) = uri_q.split_once('|').unwrap_or(("/", ""));
            let empty_hash = sha256_hex(b"");
            let (amz_date, auth) = sign_sigv4(
                "GET",
                canonical_uri,
                canonical_query,
                &host,
                &config.s3_region,
                &creds.0,
                &creds.1,
                &empty_hash,
                &[],
            );
            let resp = s3_agent()
                .get(&url)
                .set("Host", &host)
                .set("x-amz-date", &amz_date)
                .set("x-amz-content-sha256", &empty_hash)
                .set("Authorization", &auth)
                .call();
            match resp {
                Ok(r) => Ok(format!(
                    "S3A OK (HTTP {} from {} / bucket '{}')",
                    r.status(),
                    config.s3_endpoint,
                    config.s3_bucket
                )),
                Err(ureq::Error::Status(code, _)) => Err(anyhow!(
                    "S3A responded with HTTP {} from {} / bucket '{}'",
                    code,
                    config.s3_endpoint,
                    config.s3_bucket
                )),
                Err(e) => Err(anyhow!(
                    "S3A connection failed to {}: {}",
                    config.s3_endpoint,
                    e
                )),
            }
        }
    }
}

fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    hex::encode(h.finalize())
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC can take key of any size");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

fn uri_encode(input: &str, encode_slash: bool) -> String {
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        let unreserved = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~');
        if unreserved || (!encode_slash && b == b'/') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

fn endpoint_host_header(endpoint: &str) -> String {
    let stripped = endpoint
        .strip_prefix("https://")
        .or_else(|| endpoint.strip_prefix("http://"))
        .unwrap_or(endpoint);
    stripped.split('/').next().unwrap_or(stripped).to_string()
}

fn build_s3_url_and_path(
    config: &Config,
    bucket: &str,
    key: &str,
    query: &[(&str, &str)],
) -> (String, String, String) {
    let encoded_key = uri_encode(key.trim_start_matches('/'), false);
    let canonical_uri = if encoded_key.is_empty() {
        if config.s3_force_path_style {
            format!("/{}", uri_encode(bucket, true))
        } else {
            "/".to_string()
        }
    } else if config.s3_force_path_style {
        format!("/{}/{}", uri_encode(bucket, true), encoded_key)
    } else {
        format!("/{}", encoded_key)
    };

    let mut q_pairs: Vec<(String, String)> = query
        .iter()
        .map(|(k, v)| (uri_encode(k, true), uri_encode(v, true)))
        .collect();
    q_pairs.sort();
    let canonical_query = q_pairs
        .iter()
        .map(|(k, v)| format!("{}={}", k, v))
        .collect::<Vec<_>>()
        .join("&");

    let host = if config.s3_force_path_style {
        endpoint_host_header(&config.s3_endpoint)
    } else {
        format!("{}.{}", bucket, endpoint_host_header(&config.s3_endpoint))
    };

    let scheme = if config.s3_endpoint.starts_with("https://") {
        "https"
    } else {
        "http"
    };
    let url = if canonical_query.is_empty() {
        format!("{}://{}{}", scheme, host, canonical_uri)
    } else {
        format!("{}://{}{}?{}", scheme, host, canonical_uri, canonical_query)
    };

    (url, host, format!("{}|{}", canonical_uri, canonical_query))
}

fn sign_sigv4(
    method: &str,
    canonical_uri: &str,
    canonical_query: &str,
    host: &str,
    region: &str,
    access_key: &str,
    secret_key: &str,
    payload_hash: &str,
    extra_headers: &[(&str, &str)],
) -> (String, String) {
    let now = Utc::now();
    let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let date_stamp = now.format("%Y%m%d").to_string();

    let mut hdrs: Vec<(String, String)> = vec![
        ("host".to_string(), host.to_string()),
        ("x-amz-content-sha256".to_string(), payload_hash.to_string()),
        ("x-amz-date".to_string(), amz_date.clone()),
    ];
    for (k, v) in extra_headers {
        hdrs.push((k.to_ascii_lowercase(), v.trim().to_string()));
    }
    hdrs.sort_by(|a, b| a.0.cmp(&b.0));

    let canonical_headers = hdrs
        .iter()
        .map(|(k, v)| format!("{}:{}\n", k, v))
        .collect::<String>();
    let signed_headers = hdrs
        .iter()
        .map(|(k, _)| k.as_str())
        .collect::<Vec<_>>()
        .join(";");

    let canonical_request = format!(
        "{}\n{}\n{}\n{}\n{}\n{}",
        method, canonical_uri, canonical_query, canonical_headers, signed_headers, payload_hash
    );

    let scope = format!("{}/{}/s3/aws4_request", date_stamp, region);
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{}\n{}\n{}",
        amz_date,
        scope,
        sha256_hex(canonical_request.as_bytes())
    );

    let k_date = hmac_sha256(format!("AWS4{}", secret_key).as_bytes(), date_stamp.as_bytes());
    let k_region = hmac_sha256(&k_date, region.as_bytes());
    let k_service = hmac_sha256(&k_region, b"s3");
    let k_signing = hmac_sha256(&k_service, b"aws4_request");
    let signature = hex::encode(hmac_sha256(&k_signing, string_to_sign.as_bytes()));

    let auth = format!(
        "AWS4-HMAC-SHA256 Credential={}/{}, SignedHeaders={}, Signature={}",
        access_key, scope, signed_headers, signature
    );
    (amz_date, auth)
}

fn s3_agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(3))
            .timeout_read(Duration::from_secs(30))
            .timeout_write(Duration::from_secs(60))
            .max_idle_connections(32)
            .max_idle_connections_per_host(16)
            .build()
    })
}

fn s3_not_found_cache() -> &'static Mutex<HashMap<String, Instant>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

const NOT_FOUND_TTL: Duration = Duration::from_secs(30);

fn is_cached_not_found(bucket: &str, key: &str) -> bool {
    let cache_key = format!("{}/{}", bucket, key);
    if let Ok(mut guard) = s3_not_found_cache().lock() {
        if let Some(&ts) = guard.get(&cache_key) {
            if ts.elapsed() < NOT_FOUND_TTL {
                return true;
            }
            guard.remove(&cache_key);
        }
    }
    false
}

fn mark_not_found(bucket: &str, key: &str) {
    let cache_key = format!("{}/{}", bucket, key);
    if let Ok(mut guard) = s3_not_found_cache().lock() {
        if guard.len() > 10_000 {
            guard.clear();
        }
        guard.insert(cache_key, Instant::now());
    }
}

pub fn clear_not_found_entry(bucket: &str, key: &str) {
    let cache_key = format!("{}/{}", bucket, key);
    if let Ok(mut guard) = s3_not_found_cache().lock() {
        guard.remove(&cache_key);
    }
}

pub fn s3_put_bytes(
    config: &Config,
    creds: &(String, String),
    bucket: &str,
    key: &str,
    data: &[u8],
    content_type: &str,
) -> std::result::Result<(), StorageError> {
    let (url, host, uri_q) = build_s3_url_and_path(config, bucket, key, &[]);
    let (canonical_uri, canonical_query) = uri_q.split_once('|').unwrap_or(("/", ""));
    let payload_hash = sha256_hex(data);
    let (amz_date, auth) = sign_sigv4(
        "PUT",
        canonical_uri,
        canonical_query,
        &host,
        &config.s3_region,
        &creds.0,
        &creds.1,
        &payload_hash,
        &[("content-type", content_type)],
    );

    let resp = s3_agent()
        .put(&url)
        .set("Host", &host)
        .set("Content-Type", content_type)
        .set("x-amz-date", &amz_date)
        .set("x-amz-content-sha256", &payload_hash)
        .set("Authorization", &auth)
        .send_bytes(data);

    match resp {
        Ok(_) => {
            clear_not_found_entry(bucket, key);
            Ok(())
        }
        Err(ureq::Error::Status(403, _)) => Err(StorageError::AccessDenied(format!(
            "S3 PUT denied for s3a://{}/{}",
            bucket, key
        ))),
        Err(ureq::Error::Status(code, r)) => Err(StorageError::Other(format!(
            "S3 PUT failed ({}) for {}/{}: {}",
            code,
            bucket,
            key,
            r.into_string().unwrap_or_default()
        ))),
        Err(e) => Err(StorageError::Other(format!("S3 PUT error: {}", e))),
    }
}

pub fn s3_put_file(
    config: &Config,
    creds: &(String, String),
    bucket: &str,
    key: &str,
    local_path: &Path,
    content_type: &str,
) -> std::result::Result<(), StorageError> {
    let data = fs::read(local_path)
        .map_err(|e| StorageError::Other(format!("read {}: {}", local_path.display(), e)))?;
    s3_put_bytes(config, creds, bucket, key, &data, content_type)
}

pub fn s3_get_bytes(
    config: &Config,
    creds: &(String, String),
    bucket: &str,
    key: &str,
    range: Option<(u64, Option<u64>)>,
) -> std::result::Result<(Vec<u8>, Option<String>), StorageError> {
    let (url, host, uri_q) = build_s3_url_and_path(config, bucket, key, &[]);
    let (canonical_uri, canonical_query) = uri_q.split_once('|').unwrap_or(("/", ""));
    let payload_hash = sha256_hex(&[]);
    let range_hdr = range.map(|(s, e)| match e {
        Some(end) => format!("bytes={}-{}", s, end),
        None => format!("bytes={}-", s),
    });
    let mut extra: Vec<(&str, &str)> = Vec::new();
    if let Some(ref rh) = range_hdr {
        extra.push(("range", rh.as_str()));
    }
    let (amz_date, auth) = sign_sigv4(
        "GET",
        canonical_uri,
        canonical_query,
        &host,
        &config.s3_region,
        &creds.0,
        &creds.1,
        &payload_hash,
        &extra,
    );

    let mut req = s3_agent()
        .get(&url)
        .set("Host", &host)
        .set("x-amz-date", &amz_date)
        .set("x-amz-content-sha256", &payload_hash)
        .set("Authorization", &auth);
    if let Some(ref rh) = range_hdr {
        req = req.set("Range", rh);
    }

    match req.call() {
        Ok(resp) => {
            let content_range = resp.header("content-range").map(|s| s.to_string());
            let mut buf = Vec::new();
            resp.into_reader()
                .read_to_end(&mut buf)
                .map_err(|e| StorageError::Other(format!("S3 read body: {}", e)))?;
            Ok((buf, content_range))
        }
        Err(ureq::Error::Status(403, _)) => Err(StorageError::AccessDenied(format!(
            "S3 GET denied for s3a://{}/{}",
            bucket, key
        ))),
        Err(ureq::Error::Status(404, _)) => Err(StorageError::NotFound(format!(
            "S3 object not found: s3a://{}/{}",
            bucket, key
        ))),
        Err(ureq::Error::Status(code, _)) => Err(StorageError::Other(format!(
            "S3 GET failed ({}) for {}/{}",
            code, bucket, key
        ))),
        Err(e) => Err(StorageError::Other(format!("S3 GET error: {}", e))),
    }
}

pub fn s3_head(
    config: &Config,
    creds: &(String, String),
    bucket: &str,
    key: &str,
) -> std::result::Result<Option<u64>, StorageError> {
    let (url, host, uri_q) = build_s3_url_and_path(config, bucket, key, &[]);
    let (canonical_uri, canonical_query) = uri_q.split_once('|').unwrap_or(("/", ""));
    let payload_hash = sha256_hex(&[]);
    let (amz_date, auth) = sign_sigv4(
        "HEAD",
        canonical_uri,
        canonical_query,
        &host,
        &config.s3_region,
        &creds.0,
        &creds.1,
        &payload_hash,
        &[],
    );

    match s3_agent()
        .head(&url)
        .set("Host", &host)
        .set("x-amz-date", &amz_date)
        .set("x-amz-content-sha256", &payload_hash)
        .set("Authorization", &auth)
        .call()
    {
        Ok(resp) => {
            let len = resp
                .header("content-length")
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0);
            Ok(Some(len))
        }
        Err(ureq::Error::Status(404, _)) => Ok(None),
        Err(ureq::Error::Status(403, _)) => Err(StorageError::AccessDenied(format!(
            "S3 HEAD denied for s3a://{}/{}",
            bucket, key
        ))),
        Err(ureq::Error::Status(code, _)) => Err(StorageError::Other(format!(
            "S3 HEAD failed ({}) for {}/{}",
            code, bucket, key
        ))),
        Err(e) => Err(StorageError::Other(format!("S3 HEAD error: {}", e))),
    }
}

pub fn s3_delete(
    config: &Config,
    creds: &(String, String),
    bucket: &str,
    key: &str,
) -> std::result::Result<(), StorageError> {
    let (url, host, uri_q) = build_s3_url_and_path(config, bucket, key, &[]);
    let (canonical_uri, canonical_query) = uri_q.split_once('|').unwrap_or(("/", ""));
    let payload_hash = sha256_hex(&[]);
    let (amz_date, auth) = sign_sigv4(
        "DELETE",
        canonical_uri,
        canonical_query,
        &host,
        &config.s3_region,
        &creds.0,
        &creds.1,
        &payload_hash,
        &[],
    );

    match s3_agent()
        .delete(&url)
        .set("Host", &host)
        .set("x-amz-date", &amz_date)
        .set("x-amz-content-sha256", &payload_hash)
        .set("Authorization", &auth)
        .call()
    {
        Ok(_) => Ok(()),
        Err(ureq::Error::Status(404, _)) => Ok(()),
        Err(ureq::Error::Status(403, _)) => Err(StorageError::AccessDenied(format!(
            "S3 DELETE denied for s3a://{}/{}",
            bucket, key
        ))),
        Err(ureq::Error::Status(code, _)) => Err(StorageError::Other(format!(
            "S3 DELETE failed ({}) for {}/{}",
            code, bucket, key
        ))),
        Err(e) => Err(StorageError::Other(format!("S3 DELETE error: {}", e))),
    }
}

pub fn s3_list_v2(
    config: &Config,
    creds: &(String, String),
    bucket: &str,
    prefix: &str,
) -> std::result::Result<Vec<S3Object>, StorageError> {
    let clean_prefix = prefix.trim_start_matches('/');
    let mut query = vec![("list-type", "2")];
    if !clean_prefix.is_empty() {
        query.push(("prefix", clean_prefix));
    }
    let (url, host, uri_q) = build_s3_url_and_path(config, bucket, "", &query);
    let (canonical_uri, canonical_query) = uri_q.split_once('|').unwrap_or(("/", ""));
    let payload_hash = sha256_hex(&[]);
    let (amz_date, auth) = sign_sigv4(
        "GET",
        canonical_uri,
        canonical_query,
        &host,
        &config.s3_region,
        &creds.0,
        &creds.1,
        &payload_hash,
        &[],
    );

    let resp = s3_agent()
        .get(&url)
        .set("Host", &host)
        .set("x-amz-date", &amz_date)
        .set("x-amz-content-sha256", &payload_hash)
        .set("Authorization", &auth)
        .call();

    match resp {
        Ok(r) => {
            let xml = r
                .into_string()
                .map_err(|e| StorageError::Other(format!("S3 list body: {}", e)))?;
            Ok(parse_list_v2_xml(&xml))
        }
        Err(ureq::Error::Status(403, _)) => Err(StorageError::AccessDenied(format!(
            "S3 LIST denied for s3a://{}/{}",
            bucket, clean_prefix
        ))),
        Err(ureq::Error::Status(code, _)) => Err(StorageError::Other(format!(
            "S3 LIST failed ({}) for s3a://{}/{}",
            code, bucket, clean_prefix
        ))),
        Err(e) => Err(StorageError::Other(format!("S3 LIST error: {}", e))),
    }
}

fn parse_list_v2_xml(xml: &str) -> Vec<S3Object> {
    let mut out = Vec::new();
    let mut pos = 0;
    while let Some(start) = xml[pos..].find("<Contents>") {
        let abs_start = pos + start + "<Contents>".len();
        let Some(end) = xml[abs_start..].find("</Contents>") else {
            break;
        };
        let block = &xml[abs_start..abs_start + end];
        if let Some(key) = extract_xml_tag(block, "Key") {
            let size = extract_xml_tag(block, "Size")
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);
            let decoded = xml_unescape(&key);
            if !decoded.ends_with('/') {
                out.push(S3Object { key: decoded, size });
            }
        }
        pos = abs_start + end + "</Contents>".len();
    }
    out
}

fn extract_xml_tag(block: &str, tag: &str) -> Option<String> {
    let open = format!("<{}>", tag);
    let close = format!("</{}>", tag);
    let s = block.find(&open)? + open.len();
    let e = block[s..].find(&close)?;
    Some(block[s..s + e].to_string())
}

fn xml_unescape(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

/// Returns the cache file path inside `<data_dir>/s3-cache/<bucket>/<key>`.
pub fn s3_cache_path(config: &Config, bucket: &str, key: &str) -> PathBuf {
    config
        .s3_cache_dir()
        .join(bucket)
        .join(key.trim_start_matches('/'))
}

/// Streams an S3 object directly to a local cache file (zero RAM bloat) with a per-key lock
/// so concurrent browser/mobile Range probes download the video only ONCE.
/// Prunes oldest cached video files when `s3-cache/<bucket>/uploads` exceeds `max_cache_bytes`.
pub fn ensure_s3_video_cached(
    config: &Config,
    user: &User,
    raw_path: &str,
    max_cache_bytes: u64,
) -> std::result::Result<PathBuf, StorageError> {
    if !policy::check_user_raw_path(config, user, raw_path, Perm::Read) {
        return Err(StorageError::AccessDenied(format!(
            "Policy denied read access for '{}' on {}",
            user.username, raw_path
        )));
    }
    let Some((bucket, key)) = config.resolve_s3_key(raw_path) else {
        return Err(StorageError::NotFound(format!("Invalid S3 path: {}", raw_path)));
    };
    let dest = s3_cache_path(config, &bucket, &key);
    if dest.exists() {
        return Ok(dest);
    }

    // Per-key mutex so concurrent Range probes (0-1, 0-, end-) wait for the single download.
    static LOCKS: OnceLock<Mutex<HashMap<String, std::sync::Arc<Mutex<()>>>>> = OnceLock::new();
    let lock_map = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let key_lock = {
        let mut guard = lock_map.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .entry(format!("{}/{}", bucket, key))
            .or_insert_with(|| std::sync::Arc::new(Mutex::new(())))
            .clone()
    };
    let _per_key = key_lock.lock().unwrap_or_else(|e| e.into_inner());

    if dest.exists() {
        return Ok(dest);
    }
    if is_cached_not_found(&bucket, &key) {
        return Err(StorageError::NotFound(format!(
            "S3 object cached 404: s3a://{}/{}",
            bucket, key
        )));
    }

    let (url, host, uri_q) = build_s3_url_and_path(config, &bucket, &key, &[]);
    let (canonical_uri, canonical_query) = uri_q.split_once('|').unwrap_or(("/", ""));
    let payload_hash = sha256_hex(&[]);
    let creds = policy::resolve_s3_creds(config, Some(&user.username));
    let (amz_date, auth) = sign_sigv4(
        "GET",
        canonical_uri,
        canonical_query,
        &host,
        &config.s3_region,
        &creds.0,
        &creds.1,
        &payload_hash,
        &[],
    );

    let resp = s3_agent()
        .get(&url)
        .set("Host", &host)
        .set("x-amz-date", &amz_date)
        .set("x-amz-content-sha256", &payload_hash)
        .set("Authorization", &auth)
        .call();

    match resp {
        Ok(r) => {
            if let Some(parent) = dest.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let tmp = dest.with_extension("part");
            let mut out = fs::File::create(&tmp)
                .map_err(|e| StorageError::Other(format!("cache create: {}", e)))?;
            let copy_res = std::io::copy(&mut r.into_reader(), &mut out);
            drop(out);
            if let Err(e) = copy_res {
                let _ = fs::remove_file(&tmp);
                return Err(StorageError::Other(format!("cache stream: {}", e)));
            }
            fs::rename(&tmp, &dest)
                .map_err(|e| StorageError::Other(format!("cache rename: {}", e)))?;
            prune_s3_upload_cache(config, &bucket, max_cache_bytes);
            Ok(dest)
        }
        Err(ureq::Error::Status(403, _)) => Err(StorageError::AccessDenied(format!(
            "S3 GET denied for s3a://{}/{}",
            bucket, key
        ))),
        Err(ureq::Error::Status(404, _)) => {
            mark_not_found(&bucket, &key);
            Err(StorageError::NotFound(format!(
                "S3 object not found: s3a://{}/{}",
                bucket, key
            )))
        }
        Err(ureq::Error::Status(code, _)) => Err(StorageError::Other(format!(
            "S3 GET failed ({}) for {}/{}",
            code, bucket, key
        ))),
        Err(e) => Err(StorageError::Other(format!("S3 GET error: {}", e))),
    }
}

fn prune_s3_upload_cache(config: &Config, bucket: &str, max_bytes: u64) {
    let dir = config.s3_cache_dir().join(bucket).join("uploads");
    if !dir.exists() {
        return;
    }
    let mut entries: Vec<(PathBuf, u64, std::time::SystemTime)> = Vec::new();
    let mut total: u64 = 0;
    for e in walkdir::WalkDir::new(&dir).into_iter().filter_map(|e| e.ok()) {
        if !e.file_type().is_file() {
            continue;
        }
        if let Ok(m) = e.metadata() {
            let sz = m.len();
            let mt = m.modified().unwrap_or(std::time::UNIX_EPOCH);
            total = total.saturating_add(sz);
            entries.push((e.path().to_path_buf(), sz, mt));
        }
    }
    if total <= max_bytes {
        return;
    }
    entries.sort_by_key(|(_, _, mt)| *mt);
    for (p, sz, _) in entries {
        if total <= max_bytes {
            break;
        }
        if fs::remove_file(&p).is_ok() {
            total = total.saturating_sub(sz);
        }
    }
}

/// Reads an object/file for `user`, checking Zilog-FS Ranger policy first.
/// Supports local paths, NFS paths, `s3a://` URIs, and `s3_legacy_mount_prefix`.
pub fn fetch_file_bytes_for_user(
    config: &Config,
    user: &User,
    raw_path: &str,
    range: Option<(u64, Option<u64>)>,
) -> std::result::Result<(Vec<u8>, Option<String>), StorageError> {
    if !policy::check_user_raw_path(config, user, raw_path, Perm::Read) {
        return Err(StorageError::AccessDenied(format!(
            "Policy denied read access for '{}' on {}",
            user.username, raw_path
        )));
    }

    // Direct local file hit (fast path for local/nfs or staging files).
    // In S3A mode, skip local `stat()` for legacy NFS mount paths so we never block on NFS.
    let is_legacy_nfs_in_s3a = config.is_s3a()
        && config
            .s3_legacy_mount_prefix
            .as_deref()
            .filter(|p| !p.is_empty())
            .map(|p| raw_path.starts_with(p))
            .unwrap_or(false);
    let local = Path::new(raw_path);
    if !raw_path.starts_with("s3a://")
        && !raw_path.starts_with("s3://")
        && !is_legacy_nfs_in_s3a
        && local.exists()
    {
        return read_local_range(local, range);
    }

    // In S3A mode, resolve URI or legacy mount prefix -> serve from local thumb cache or Zilog-FS S3A
    if let Some((bucket, key)) = config.resolve_s3_key(raw_path) {
        let is_thumb = range.is_none() && (key.starts_with("thumbs/") || key.contains("/thumbs/"));
        if is_thumb {
            let cp = s3_cache_path(config, &bucket, &key);
            if cp.exists() {
                if let Ok(bytes) = fs::read(&cp) {
                    return Ok((bytes, None));
                }
            }
        }
        if is_cached_not_found(&bucket, &key) {
            return Err(StorageError::NotFound(format!(
                "S3 object cached 404: s3a://{}/{}",
                bucket, key
            )));
        }
        let creds = policy::resolve_s3_creds(config, Some(&user.username));
        let res = s3_get_bytes(config, &creds, &bucket, &key, range);
        match res {
            Ok((bytes, cr)) => {
                if is_thumb {
                    let cp = s3_cache_path(config, &bucket, &key);
                    if let Some(parent) = cp.parent() {
                        let _ = fs::create_dir_all(parent);
                    }
                    let tmp = cp.with_extension("tmp");
                    if fs::write(&tmp, &bytes).is_ok() {
                        let _ = fs::rename(&tmp, &cp);
                    }
                }
                Ok((bytes, cr))
            }
            Err(StorageError::NotFound(m)) => {
                mark_not_found(&bucket, &key);
                Err(StorageError::NotFound(m))
            }
            Err(e) => Err(e),
        }
    } else {
        Err(StorageError::NotFound(format!(
            "File not found: {}",
            raw_path
        )))
    }
}

fn read_local_range(
    path: &Path,
    range: Option<(u64, Option<u64>)>,
) -> std::result::Result<(Vec<u8>, Option<String>), StorageError> {
    use std::io::{Seek, SeekFrom};
    let mut f = fs::File::open(path).map_err(|e| StorageError::NotFound(e.to_string()))?;
    let total = f.metadata().map(|m| m.len()).unwrap_or(0);
    if let Some((start, end_opt)) = range {
        let end = end_opt.unwrap_or_else(|| total.saturating_sub(1)).min(total.saturating_sub(1));
        if start > end || start >= total {
            return Err(StorageError::Other("Range not satisfiable".to_string()));
        }
        let len = (end - start + 1) as usize;
        f.seek(SeekFrom::Start(start))
            .map_err(|e| StorageError::Other(e.to_string()))?;
        let mut buf = vec![0u8; len];
        f.read_exact(&mut buf)
            .map_err(|e| StorageError::Other(e.to_string()))?;
        return Ok((buf, Some(format!("bytes {}-{}/{}", start, end, total))));
    }
    let mut buf = Vec::new();
    f.read_to_end(&mut buf)
        .map_err(|e| StorageError::Other(e.to_string()))?;
    Ok((buf, None))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_list_v2_xml() {
        let xml = r#"<ListBucketResult><Contents><Key>uploads/u1/a.jpg</Key><Size>1234</Size></Contents><Contents><Key>uploads/u1/</Key><Size>0</Size></Contents></ListBucketResult>"#;
        let objs = parse_list_v2_xml(xml);
        assert_eq!(objs.len(), 1);
        assert_eq!(objs[0].key, "uploads/u1/a.jpg");
        assert_eq!(objs[0].size, 1234);
    }
}
