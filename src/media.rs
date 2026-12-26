use anyhow::{anyhow, Result};
use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use exif::{In, Tag};
use image::imageops::FilterType;
use image::ImageReader;
use serde::Serialize;
use sha1::Sha1;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use tracing::{info, warn};
use uuid::Uuid;
use walkdir::WalkDir;

use crate::config::Config;
use crate::db::{Asset, Database, User};

#[derive(Debug, Default, Serialize, Clone)]
pub struct ScanReport {
    pub scanned_files: usize,
    pub imported: usize,
    pub skipped_existing: usize,
    pub errors: usize,
}

pub fn classify_media(path: &Path) -> Option<(&'static str, String)> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())?;

    let media_type = match ext.as_str() {
        "jpg" | "jpeg" | "png" | "webp" | "gif" | "heic" | "heif" => "image",
        "mp4" | "mov" | "m4v" | "webm" | "mkv" | "avi" | "3gp" => "video",
        _ => return None,
    };

    let mime = mime_guess::from_ext(&ext)
        .first_or_octet_stream()
        .to_string();

    Some((media_type, mime))
}

pub fn bytes_to_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

pub fn compute_hashes(path: &Path) -> Result<(String, String)> {
    let mut file = File::open(path)?;
    let mut hasher256 = Sha256::new();
    let mut hasher1 = Sha1::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher256.update(&buf[..n]);
        hasher1.update(&buf[..n]);
    }
    let sha256_hex = hex::encode(hasher256.finalize());
    let sha1_b64 = bytes_to_base64(&hasher1.finalize());
    Ok((sha256_hex, sha1_b64))
}

struct ExifMeta {
    taken_at: Option<String>,
    camera_make: Option<String>,
    camera_model: Option<String>,
    latitude: Option<f64>,
    longitude: Option<f64>,
    orientation: u32,
}

fn read_exif(path: &Path) -> ExifMeta {
    let mut meta = ExifMeta {
        taken_at: None,
        camera_make: None,
        camera_model: None,
        latitude: None,
        longitude: None,
        orientation: 1,
    };

    let file = match File::open(path) {
        Ok(f) => f,
        Err(_) => return meta,
    };
    let mut reader = BufReader::new(file);
    let exif = match exif::Reader::new().read_from_container(&mut reader) {
        Ok(e) => e,
        Err(_) => return meta,
    };

    if let Some(field) = exif
        .get_field(Tag::DateTimeOriginal, In::PRIMARY)
        .or_else(|| exif.get_field(Tag::DateTimeDigitized, In::PRIMARY))
        .or_else(|| exif.get_field(Tag::DateTime, In::PRIMARY))
    {
        let raw = field.display_value().to_string();
        let cleaned = raw.trim().trim_matches('"').trim();
        if let Ok(ndt) = NaiveDateTime::parse_from_str(cleaned, "%Y-%m-%d %H:%M:%S")
            .or_else(|_| NaiveDateTime::parse_from_str(cleaned, "%Y:%m:%d %H:%M:%S"))
        {
            meta.taken_at = Some(DateTime::<Utc>::from_naive_utc_and_offset(ndt, Utc).to_rfc3339());
        }
    }

    if let Some(field) = exif.get_field(Tag::Make, In::PRIMARY) {
        let s = field.display_value().to_string().trim_matches('"').trim().to_string();
        if !s.is_empty() {
            meta.camera_make = Some(s);
        }
    }

    if let Some(field) = exif.get_field(Tag::Model, In::PRIMARY) {
        let s = field.display_value().to_string().trim_matches('"').trim().to_string();
        if !s.is_empty() {
            meta.camera_model = Some(s);
        }
    }

    if let Some(field) = exif.get_field(Tag::Orientation, In::PRIMARY) {
        if let Some(v) = field.value.get_uint(0) {
            meta.orientation = v;
        }
    }

    meta.latitude = parse_gps_coord(&exif, Tag::GPSLatitude, Tag::GPSLatitudeRef);
    meta.longitude = parse_gps_coord(&exif, Tag::GPSLongitude, Tag::GPSLongitudeRef);

    meta
}

fn parse_gps_coord(exif: &exif::Exif, coord_tag: Tag, ref_tag: Tag) -> Option<f64> {
    let coord = exif.get_field(coord_tag, In::PRIMARY)?;
    let ref_field = exif.get_field(ref_tag, In::PRIMARY)?;
    if let exif::Value::Rational(ref vals) = coord.value {
        if vals.len() >= 3 {
            let deg = vals[0].to_f64();
            let min = vals[1].to_f64();
            let sec = vals[2].to_f64();
            let mut decimal = deg + min / 60.0 + sec / 3600.0;
            let ref_str = ref_field.display_value().to_string();
            if ref_str.contains('S') || ref_str.contains('W') {
                decimal = -decimal;
            }
            if decimal.is_finite() {
                return Some(decimal);
            }
        }
    }
    None
}

/// Fallback date parser for filenames without EXIF/metadata (e.g. IMG-20240501-WA0001.jpg,
/// PXL_20240501_123456.mp4, 2024-05-01_12-34-56.png).
fn date_from_filename(filename: &str) -> Option<String> {
    let bytes = filename.as_bytes();
    // Try YYYY-MM-DD or YYYY_MM_DD
    for i in 0..bytes.len().saturating_sub(9) {
        let sep = bytes[i + 4];
        if (sep == b'-' || sep == b'_') && bytes[i + 7] == sep {
            if let Ok(s) = std::str::from_utf8(&bytes[i..i + 10]) {
                let norm = s.replace('_', "-");
                if let Ok(d) = NaiveDate::parse_from_str(&norm, "%Y-%m-%d") {
                    if (1990..=2100).contains(&d.format("%Y").to_string().parse::<i32>().unwrap_or(0)) {
                        let ndt = d.and_hms_opt(0, 0, 0)?;
                        return Some(DateTime::<Utc>::from_naive_utc_and_offset(ndt, Utc).to_rfc3339());
                    }
                }
            }
        }
    }
    // Try compact YYYYMMDD
    for i in 0..bytes.len().saturating_sub(7) {
        if bytes[i..i + 8].iter().all(|b| b.is_ascii_digit()) {
            let prev_digit = i > 0 && bytes[i - 1].is_ascii_digit();
            let next_digit = i + 8 < bytes.len() && bytes[i + 8].is_ascii_digit();
            if prev_digit || next_digit {
                continue;
            }
            if let Ok(s) = std::str::from_utf8(&bytes[i..i + 8]) {
                if let Ok(d) = NaiveDate::parse_from_str(s, "%Y%m%d") {
                    if (1990..=2100).contains(&d.format("%Y").to_string().parse::<i32>().unwrap_or(0)) {
                        let ndt = d.and_hms_opt(0, 0, 0)?;
                        return Some(DateTime::<Utc>::from_naive_utc_and_offset(ndt, Utc).to_rfc3339());
                    }
                }
            }
        }
    }
    None
}

fn apply_orientation(img: image::DynamicImage, orientation: u32) -> image::DynamicImage {
    match orientation {
        2 => img.fliph(),
        3 => img.rotate180(),
        4 => img.flipv(),
        5 => img.rotate90().fliph(),
        6 => img.rotate90(),
        7 => img.rotate270().fliph(),
        8 => img.rotate270(),
        _ => img,
    }
}

fn is_heic_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|s| matches!(s.to_ascii_lowercase().as_str(), "heic" | "heif"))
        .unwrap_or(false)
}

fn generate_image_thumbnail(
    src: &Path,
    thumb_dest: &Path,
    orientation: u32,
) -> Result<(i32, i32)> {
    let heic = is_heic_path(src);
    let (img, eff_orientation) = if heic {
        // Apple HEIC photos are stored as grids of 512x512 HEVC tiles.
        // ffmpeg only decodes the first tile (top-left crop); heif-dec stitches all tiles
        // and applies orientation properly.
        let tmp_jpg = std::env::temp_dir().join(format!("immich-heic-{}.jpg", Uuid::new_v4()));
        let status = Command::new("heif-dec")
            .args(["-q", "85", &src.to_string_lossy(), &tmp_jpg.to_string_lossy()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        let res = match status {
            Ok(s) if s.success() && tmp_jpg.exists() => ImageReader::open(&tmp_jpg)
                .map_err(anyhow::Error::from)
                .and_then(|r| r.with_guessed_format().map_err(anyhow::Error::from))
                .and_then(|r| r.decode().map_err(anyhow::Error::from)),
            Ok(s) => Err(anyhow::anyhow!("heif-dec failed (exit {:?})", s.code())),
            Err(e) => Err(anyhow::anyhow!("heif-dec exec error: {}", e)),
        };
        let _ = fs::remove_file(&tmp_jpg);
        (res?, 1u32)
    } else {
        let reader = ImageReader::open(src)?.with_guessed_format()?;
        (reader.decode()?, orientation)
    };
    let img = apply_orientation(img, eff_orientation);
    let w = img.width() as i32;
    let h = img.height() as i32;

    // HEIC falls back to thumbnail in browsers without native HEIC support (Chrome/Firefox/Edge),
    // so keep HEIC previews slightly larger (1024px) for sharp lightbox viewing.
    let max_dim = if heic { 1024 } else { 420 };
    let thumb = img.resize(max_dim, max_dim, FilterType::Triangle);
    let rgb = thumb.to_rgb8();
    let mut out = File::create(thumb_dest)?;
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 82);
    encoder.encode_image(&rgb)?;
    Ok((w, h))
}

pub struct VideoMeta {
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub taken_at: Option<String>,
    pub duration_ms: Option<i64>,
}

pub fn probe_video_meta(src: &Path) -> VideoMeta {
    let mut meta = VideoMeta {
        width: None,
        height: None,
        taken_at: None,
        duration_ms: None,
    };
    let out = match Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height:stream_side_data=rotation:format=duration:format_tags=creation_time,com.apple.quicktime.creationdate:stream_tags=creation_time",
            "-of",
            "default=noprint_wrappers=1",
            &src.to_string_lossy(),
        ])
        .output()
    {
        Ok(o) if o.status.success() => o,
        _ => return meta,
    };

    let text = String::from_utf8_lossy(&out.stdout);
    let mut rotation: i32 = 0;
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("width=") {
            meta.width = v.trim().parse().ok();
        } else if let Some(v) = line.strip_prefix("height=") {
            meta.height = v.trim().parse().ok();
        } else if let Some(v) = line.strip_prefix("duration=") {
            if let Ok(secs) = v.trim().parse::<f64>() {
                if secs.is_finite() && secs >= 0.0 {
                    meta.duration_ms = Some((secs * 1000.0).round() as i64);
                }
            }
        } else if let Some(v) = line.strip_prefix("rotation=") {
            rotation = v.trim().parse().unwrap_or(0);
        } else if let Some(v) = line
            .strip_prefix("TAG:creation_time=")
            .or_else(|| line.strip_prefix("TAG:com.apple.quicktime.creationdate="))
        {
            if meta.taken_at.is_none() {
                let trimmed = v.trim();
                if !trimmed.is_empty() {
                    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed)
                        .or_else(|_| DateTime::parse_from_str(trimmed, "%Y-%m-%dT%H:%M:%S%z"))
                    {
                        meta.taken_at = Some(dt.with_timezone(&Utc).to_rfc3339());
                    } else if let Ok(ndt) =
                        NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%d %H:%M:%S")
                    {
                        meta.taken_at =
                            Some(DateTime::<Utc>::from_naive_utc_and_offset(ndt, Utc).to_rfc3339());
                    }
                }
            }
        }
    }
    // Swap width/height for portrait rotated phone videos
    if rotation.abs() == 90 || rotation.abs() == 270 {
        std::mem::swap(&mut meta.width, &mut meta.height);
    }
    meta
}

pub fn generate_video_thumbnail(src: &Path, thumb_dest: &Path) -> bool {
    let status = Command::new("ffmpeg")
        .args([
            "-y",
            "-threads",
            "1",
            "-loglevel",
            "error",
            "-ss",
            "00:00:01",
            "-i",
            &src.to_string_lossy(),
            "-vframes",
            "1",
            "-vf",
            "thumbnail=n=15,scale='min(420,iw)':-2,format=yuvj420p",
            "-strict",
            "unofficial",
            "-q:v",
            "5",
            &thumb_dest.to_string_lossy(),
        ])
        .status();

    match status {
        Ok(s) if s.success() && thumb_dest.exists() => true,
        _ => {
            // Try frame 0 for very short videos or HEIC images
            let retry = Command::new("ffmpeg")
                .args([
                    "-y",
                    "-threads",
                    "1",
                    "-loglevel",
                    "error",
                    "-i",
                    &src.to_string_lossy(),
                    "-vframes",
                    "1",
                    "-vf",
                    "scale='min(420,iw)':-2,format=yuvj420p",
                    "-strict",
                    "unofficial",
                    "-q:v",
                    "5",
                    &thumb_dest.to_string_lossy(),
                ])
                .status();
            matches!(retry, Ok(s) if s.success() && thumb_dest.exists())
        }
    }
}

/// Probe & store real video duration (ms) once per video. Stores 0 if probe fails so we never retry forever.
pub fn ensure_video_duration(db: &Database, asset: &Asset) {
    if asset.media_type != "video" || db.asset_has_duration(&asset.id) {
        return;
    }
    let vm = probe_video_meta(Path::new(&asset.original_path));
    let _ = db.update_asset_duration(&asset.id, vm.duration_ms.unwrap_or(0));
}

/// Computes per-user dated lightweight video proxy destination:
/// `<encoded_video_dir>/<user_id>/<YYYY>/<YYYY-MM-DD>/<asset_id>.mp4`
pub fn per_user_encoded_video_dest(
    config: &Config,
    user_id: &str,
    taken_at: &str,
    asset_id: &str,
) -> PathBuf {
    let (year_str, day_str) = date_parts(taken_at);
    config
        .encoded_video_dir()
        .join(user_id)
        .join(&year_str)
        .join(&day_str)
        .join(format!("{}.mp4", asset_id))
}

fn is_hdr_video(path: &str) -> bool {
    let Ok(out) = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=color_transfer,color_space,pix_fmt",
            "-of",
            "default=noprint_wrappers=1:nokey=1",
            path,
        ])
        .output()
    else {
        return false;
    };
    let txt = String::from_utf8_lossy(&out.stdout).to_ascii_lowercase();
    txt.contains("arib-std-b67")
        || txt.contains("smpte2084")
        || txt.contains("bt2020")
        || txt.contains("10le")
}

/// Generates one lightweight 720p H.264 `+faststart` playback proxy in the background
/// (on NFS `encoded-video/<user_id>/<YYYY>/<YYYY-MM-DD>/<asset_id>.mp4`, 0 bytes on OS disk).
/// Uses HDR->SDR Hable tone-mapping (`zscale` + `tonemap`) for iPhone HDR/HLG/BT.2020 videos
/// so whites and highlights match the original video colors accurately.
/// Returns the number of proxies encoded in this pass (at most 1 to stay gentle on CPU).
fn failed_proxy_marker_path(config: &Config) -> PathBuf {
    config.data_dir.join("proxy_failed.txt")
}

fn load_failed_proxies(config: &Config) -> std::collections::HashSet<String> {
    let path = failed_proxy_marker_path(config);
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect()
}

fn record_failed_proxy(config: &Config, key: &str) {
    let path = failed_proxy_marker_path(config);
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(path) {
        use std::io::Write;
        let _ = writeln!(f, "{}", key);
    }
}

pub fn encode_next_video_proxy(db: &Database, config: &Config) -> usize {
    if !config.encoded_video_enabled || config.is_s3a() {
        return 0;
    }
    let min_bytes = config.encoded_video_min_mb.saturating_mul(1024 * 1024) as i64;
    let Ok(users) = db.list_users() else {
        return 0;
    };
    let max_h = config.encoded_video_height.max(360);
    let crf = config.encoded_video_crf.to_string();
    let preset = config.encoded_video_preset.clone();
    let mut failed = load_failed_proxies(config);

    for user in users {
        let Ok(assets) = db.list_assets(&user.id, false, Some("video"), None, None, 2000, 0) else {
            continue;
        };
        for asset in assets {
            if asset.file_size < min_bytes {
                continue;
            }
            let fail_key = format!("{}:{}", asset.id, asset.file_size);
            if failed.contains(&fail_key) {
                continue;
            }
            let src = Path::new(&asset.original_path);
            if asset.original_path.starts_with("s3a://")
                || asset.original_path.starts_with("s3://")
                || !src.exists()
            {
                continue;
            }
            let dest = per_user_encoded_video_dest(config, &asset.user_id, &asset.taken_at, &asset.id);
            if dest.exists() {
                continue;
            }
            if let Some(parent) = dest.parent() {
                if fs::create_dir_all(parent).is_err() {
                    continue;
                }
            }
            let hdr = is_hdr_video(&asset.original_path);
            let vf = if hdr {
                format!(
                    "zscale=t=linear:npl=100,format=gbrpf32le,zscale=p=bt709,tonemap=tonemap=hable:desat=0,zscale=t=bt709:m=bt709:r=tv,format=yuv420p,scale=-2:'min({},ih)'",
                    max_h
                )
            } else {
                format!("scale=-2:'min({},ih)'", max_h)
            };
            let tmp = dest.with_extension("mp4.tmp");
            info!(
                "Encoding video proxy ({}p H.264, hdr_tonemap={}): {} ({:.1} MiB) -> {}",
                max_h,
                hdr,
                asset.filename,
                asset.file_size as f64 / (1024.0 * 1024.0),
                dest.display()
            );
            let status = Command::new("nice")
                .args([
                    "-n",
                    "10",
                    "ffmpeg",
                    "-v",
                    "error",
                    "-y",
                    "-i",
                    &asset.original_path,
                    "-vf",
                    &vf,
                    "-c:v",
                    "libx264",
                    "-threads",
                    "1",
                    "-preset",
                    &preset,
                    "-crf",
                    &crf,
                    "-pix_fmt",
                    "yuv420p",
                    "-colorspace",
                    "bt709",
                    "-color_primaries",
                    "bt709",
                    "-color_trc",
                    "bt709",
                    "-c:a",
                    "aac",
                    "-b:a",
                    "128k",
                    "-ac",
                    "2",
                    "-movflags",
                    "+faststart",
                    "-f",
                    "mp4",
                    &tmp.to_string_lossy(),
                ])
                .status();
            if matches!(status, Ok(s) if s.success() && tmp.exists()) {
                let sz = fs::metadata(&tmp).map(|m| m.len()).unwrap_or(0);
                if sz > 0 && fs::rename(&tmp, &dest).is_ok() {
                    info!(
                        "Encoded video proxy ready: {} ({:.1} MiB, {:.0}% of original)",
                        asset.filename,
                        sz as f64 / (1024.0 * 1024.0),
                        (sz as f64 / asset.file_size.max(1) as f64) * 100.0
                    );
                    return 1;
                }
            }
            let _ = fs::remove_file(&tmp);
            warn!(
                "Video proxy encode failed for {} ({}); skipping future retries until file changes",
                asset.filename, fail_key
            );
            record_failed_proxy(config, &fail_key);
            failed.insert(fail_key);
        }
    }
    0
}

/// Computes per-user dated thumbnail destination:
/// `<thumbs_dir>/<user_id>/<YYYY>/<YYYY-MM-DD>/<asset_id>.jpg`
pub fn per_user_thumb_dest(config: &Config, user_id: &str, taken_at: &str, asset_id: &str) -> PathBuf {
    let (year_str, day_str) = if let Ok(dt) = DateTime::parse_from_rfc3339(taken_at) {
        (dt.format("%Y").to_string(), dt.format("%Y-%m-%d").to_string())
    } else {
        let now = Utc::now();
        (now.format("%Y").to_string(), now.format("%Y-%m-%d").to_string())
    };
    let dir = config
        .thumbs_dir()
        .join(user_id)
        .join(&year_str)
        .join(&day_str);
    let _ = fs::create_dir_all(&dir);
    dir.join(format!("{}.jpg", asset_id))
}

/// Computes `(year, yyyy-mm-dd)` from an ISO timestamp or falls back to UTC now.
pub fn date_parts(taken_at: &str) -> (String, String) {
    if let Ok(dt) = DateTime::parse_from_rfc3339(taken_at) {
        (dt.format("%Y").to_string(), dt.format("%Y-%m-%d").to_string())
    } else {
        let now = Utc::now();
        (now.format("%Y").to_string(), now.format("%Y-%m-%d").to_string())
    }
}

/// In `s3a` mode, uploads a newly ingested asset (and its thumbnail) to Zilog-FS S3A
/// using the caller's per-user S3 credentials from `policies.toml` when configured.
/// Updates `original_path` / `thumb_path` in SQLite to `s3a://<bucket>/...` URIs.
pub fn sync_asset_to_s3a(
    db: &Database,
    config: &Config,
    username: &str,
    asset: &Asset,
) -> Result<Asset, crate::storage::StorageError> {
    if !config.is_s3a() {
        return Ok(asset.clone());
    }
    let creds = crate::policy::resolve_s3_creds(config, Some(username));
    let (year_str, day_str) = date_parts(&asset.taken_at);
    let (up_bucket, up_prefix) = config.s3_uploads_prefix();
    let (th_bucket, th_prefix) = config.s3_thumbs_prefix();

    let mut updated = asset.clone();
    let local_orig = Path::new(&asset.original_path);
    if !asset.original_path.starts_with("s3a://") && local_orig.exists() {
        let fname = local_orig
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&asset.filename);
        let obj_key = format!(
            "{}/{}/{}/{}/{}",
            up_prefix.trim_matches('/'),
            asset.user_id,
            year_str,
            day_str,
            fname
        );
        crate::storage::s3_put_file(
            config,
            &creds,
            &up_bucket,
            &obj_key,
            local_orig,
            &asset.mime_type,
        )?;
        let uri = format!("s3a://{}/{}", up_bucket, obj_key);
        let _ = db.update_asset_original_path(&asset.id, &uri);
        updated.original_path = uri;
        // Remove staging copy AND any hardlink inside s3-staging/ftp/ so the OS disk never fills up.
        let _ = fs::remove_file(local_orig);
        if let Some(ref sp) = asset.sorted_path {
            let staging_prefix = config.s3_staging_dir().to_string_lossy().to_string();
            if sp.starts_with(staging_prefix.as_str()) {
                let _ = fs::remove_file(sp);
            }
        }
    }

    if let Some(ref tp) = asset.thumb_path {
        let local_tp = Path::new(tp);
        if !tp.starts_with("s3a://") && local_tp.exists() {
            let thumb_key = format!(
                "{}/{}/{}/{}/{}.jpg",
                th_prefix.trim_matches('/'),
                asset.user_id,
                year_str,
                day_str,
                asset.id
            );
            crate::storage::s3_put_file(
                config,
                &creds,
                &th_bucket,
                &thumb_key,
                local_tp,
                "image/jpeg",
            )?;
            let thumb_uri = format!("s3a://{}/{}", th_bucket, thumb_key);
            let _ = db.update_asset_thumb(&asset.id, &thumb_uri);
            updated.thumb_path = Some(thumb_uri);
            let _ = fs::remove_file(local_tp);
        }
    }

    Ok(updated)
}

pub fn ensure_asset_thumbnail(db: &Database, config: &Config, asset: &Asset) -> Option<String> {
    ensure_video_duration(db, asset);
    if let Some(ref tp) = asset.thumb_path {
        if Path::new(tp).exists() {
            return Some(tp.clone());
        }
    }
    let src = Path::new(&asset.original_path);
    if !src.exists() {
        return None;
    }
    let thumb_dest = per_user_thumb_dest(config, &asset.user_id, &asset.taken_at, &asset.id);
    let ok = if asset.media_type == "image" {
        let exif = read_exif(src);
        generate_image_thumbnail(src, &thumb_dest, exif.orientation).is_ok()
            || generate_video_thumbnail(src, &thumb_dest)
    } else {
        generate_video_thumbnail(src, &thumb_dest)
    };
    if ok {
        let tp_str = thumb_dest.to_string_lossy().to_string();
        let _ = db.update_asset_thumb(&asset.id, &tp_str);
        Some(tp_str)
    } else {
        None
    }
}

pub fn backfill_missing_thumbnails(db: &Database, config: &Config) {
    // Clean up any accidentally scanned Immich internal folders (thumbs, encoded-video, profile, backups)
    if let Ok(purged) = db.purge_immich_internal_duplicates() {
        if purged > 0 {
            info!("Cleaned up {} duplicate Immich internal files (thumbs/encoded-video)", purged);
        }
    }

    // Backfill real SHA-1 base64 checksums so Immich iPhone merges local + remote photos cleanly
    if let Ok(rows) = db.list_assets_missing_sha1(1000) {
        if !rows.is_empty() {
            info!("Computing SHA-1 checksums for {} existing assets...", rows.len());
            for (id, orig_path) in rows {
                if let Ok((_, sha1_b64)) = compute_hashes(Path::new(&orig_path)) {
                    let _ = db.update_asset_sha1(&id, &sha1_b64);
                }
            }
            info!("SHA-1 checksum backfill complete");
        }
    }

    // Backfill real video durations (ms) via ffprobe so apps can show 0:42 before playing
    if let Ok(rows) = db.list_videos_missing_duration(2000) {
        if !rows.is_empty() {
            info!("Probing durations for {} videos...", rows.len());
            for (id, path) in rows {
                let vm = probe_video_meta(Path::new(&path));
                let _ = db.update_asset_duration(&id, vm.duration_ms.unwrap_or(0));
            }
            info!("Video duration backfill complete");
        }
    }

    // Backfill video width/height/creation_time via ffprobe
    if let Ok(videos) = db.list_videos_missing_meta(500) {
        if !videos.is_empty() {
            info!("Probing metadata for {} videos...", videos.len());
            for v in &videos {
                let vm = probe_video_meta(Path::new(&v.original_path));
                let _ = db.update_asset_dimensions_and_date(
                    &v.id,
                    vm.width,
                    vm.height,
                    vm.taken_at.as_deref(),
                );
            }
        }
    }

    let missing = match db.list_assets_missing_thumbs(500) {
        Ok(v) => v,
        Err(_) => return,
    };
    if missing.is_empty() {
        return;
    }
    info!("Backfilling {} missing thumbnails...", missing.len());
    let mut generated = 0usize;
    for asset in &missing {
        if ensure_asset_thumbnail(db, config, asset).is_some() {
            generated += 1;
        }
    }
    info!("Backfill complete: generated {}/{} thumbnails", generated, missing.len());
}

fn file_mtime_iso(path: &Path) -> String {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .map(|st| DateTime::<Utc>::from(st).to_rfc3339())
        .unwrap_or_else(|_| Utc::now().to_rfc3339())
}

pub fn ingest_file(
    db: &Database,
    config: &Config,
    user_id: &str,
    file_path: &Path,
    filename: &str,
    source: &str,
) -> Result<Option<Asset>> {
    ingest_file_with_meta(db, config, user_id, file_path, filename, source, None, None, None, false)
}

#[allow(clippy::too_many_arguments)]
pub fn ingest_file_with_meta(
    db: &Database,
    config: &Config,
    user_id: &str,
    file_path: &Path,
    filename: &str,
    source: &str,
    device_asset_id: Option<String>,
    device_id: Option<String>,
    taken_at_override: Option<String>,
    is_favorite: bool,
) -> Result<Option<Asset>> {
    ingest_file_inner(
        db,
        config,
        user_id,
        file_path,
        filename,
        source,
        device_asset_id,
        device_id,
        taken_at_override,
        is_favorite,
        true,
    )
}

pub enum PrehashedIngest {
    Created(Asset),
    Duplicate(String),
}

/// Fast path used by the official Immich mobile app: file is already streamed to disk and hashed,
/// so we only index it and let background workers generate thumbnails/metadata.
#[allow(clippy::too_many_arguments)]
pub fn ingest_file_prehashed(
    db: &Database,
    user_id: &str,
    file_path: &Path,
    filename: &str,
    source: &str,
    device_asset_id: Option<String>,
    device_id: Option<String>,
    taken_at_override: Option<String>,
    is_favorite: bool,
    file_size: i64,
    sha256: String,
    sha1_b64: String,
) -> Result<PrehashedIngest> {
    let (media_type, mime_type) =
        classify_media(file_path).ok_or_else(|| anyhow!("Unsupported media file: {}", filename))?;

    if let Some(existing_id) = db.asset_exists_by_sha256(user_id, &sha256)? {
        return Ok(PrehashedIngest::Duplicate(existing_id));
    }
    if let Some(existing_id) = db.find_asset_id_by_sha1(user_id, &sha1_b64)? {
        return Ok(PrehashedIngest::Duplicate(existing_id));
    }

    let id = Uuid::new_v4().to_string();
    let exif = if media_type == "image" {
        read_exif(file_path)
    } else {
        ExifMeta {
            taken_at: None,
            camera_make: None,
            camera_model: None,
            latitude: None,
            longitude: None,
            orientation: 1,
        }
    };

    let taken_at = exif
        .taken_at
        .or(taken_at_override)
        .or_else(|| date_from_filename(filename))
        .unwrap_or_else(|| file_mtime_iso(file_path));

    let asset = Asset {
        id,
        user_id: user_id.to_string(),
        original_path: file_path.to_string_lossy().to_string(),
        thumb_path: None,
        filename: filename.to_string(),
        mime_type,
        media_type: media_type.to_string(),
        file_size,
        sha256,
        sha1_b64: Some(sha1_b64),
        width: None,
        height: None,
        taken_at,
        camera_make: exif.camera_make,
        camera_model: exif.camera_model,
        latitude: exif.latitude,
        longitude: exif.longitude,
        is_favorite,
        source: source.to_string(),
        device_asset_id,
        device_id,
        created_at: Utc::now().to_rfc3339(),
        sorted_path: None,
    };

    db.insert_asset(&asset)?;
    Ok(PrehashedIngest::Created(asset))
}

/// Metadata used while organizing incoming media (FTP/WebDAV uploads and inbox watcher).
#[derive(Default, Clone)]
pub struct OrganizeOptions {
    pub device_asset_id: Option<String>,
    pub device_id: Option<String>,
    pub taken_at_override: Option<String>,
    pub is_favorite: bool,
    /// Run ffprobe synchronously. Disable for mobile uploads so a 500 MB video returns instantly;
    /// the background worker fills in width/height/duration afterwards.
    pub probe_video: bool,
}

fn same_inode(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let (Ok(ma), Ok(mb)) = (fs::metadata(a), fs::metadata(b)) {
            return ma.dev() == mb.dev() && ma.ino() == mb.ino();
        }
    }
    false
}

/// Pick a hardlink name inside the clean Photos/Videos folder without silently losing a file
/// when two different assets share the same original filename.
fn unique_link_path(sorted_dir: &Path, desired_name: &str, source: &Path) -> PathBuf {
    let candidate = sorted_dir.join(desired_name);
    if !candidate.exists() || same_inode(&candidate, source) {
        return candidate;
    }
    let stem = Path::new(desired_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("media");
    let ext = Path::new(desired_name)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    for _ in 0..32 {
        let short = &Uuid::new_v4().to_string()[..8];
        let name = if ext.is_empty() {
            format!("{}-{}", stem, short)
        } else {
            format!("{}-{}.{}", stem, short, ext)
        };
        let p = sorted_dir.join(name);
        if !p.exists() {
            return p;
        }
    }
    sorted_dir.join(format!("{}-{}", desired_name, Uuid::new_v4().simple()))
}

/// Immich-style processor for FTP / WebDAV / Samba inbox uploads:
/// 1. Deduplicates against user's existing assets.
/// 2. Extracts EXIF / ffprobe capture date (YYYY/YYYY-MM-DD).
/// 3. Moves file into private per-user dated storage: uploads/<user_id>/<YYYY>/<YYYY-MM-DD>/<filename>
///    and places a hardlink neatly into ftp/<username>/Photos/ or ftp/<username>/Videos/
///    so the FTP/WebDAV/Samba root stays clean while clients still see synced files.
/// 4. Indexes into SQLite under `user_id` and returns the created Asset for thumbnail generation.
#[allow(clippy::too_many_arguments)]
pub fn ingest_and_organize_dated(
    db: &Database,
    config: &Config,
    user_id: &str,
    ftp_root: &Path,
    incoming_path: &Path,
    filename: &str,
    prehashed: Option<(String, String)>,
) -> Result<PrehashedIngest> {
    ingest_and_organize_dated_opts(
        db,
        config,
        user_id,
        ftp_root,
        incoming_path,
        filename,
        prehashed,
        OrganizeOptions {
            probe_video: true,
            ..Default::default()
        },
    )
}

#[allow(clippy::too_many_arguments)]
pub fn ingest_and_organize_dated_opts(
    db: &Database,
    config: &Config,
    user_id: &str,
    ftp_root: &Path,
    incoming_path: &Path,
    filename: &str,
    prehashed: Option<(String, String)>,
    opts: OrganizeOptions,
) -> Result<PrehashedIngest> {
    let (media_type, mime_type) =
        classify_media(incoming_path).ok_or_else(|| anyhow!("Unsupported media: {}", filename))?;

    let file_size = fs::metadata(incoming_path)?.len() as i64;
    if file_size <= 0 {
        return Err(anyhow!("Empty file"));
    }

    let (sha256, sha1_b64) = match prehashed {
        Some(pair) => pair,
        None => compute_hashes(incoming_path)?,
    };

    let sub_folder = if media_type == "video" { "Videos" } else { "Photos" };
    let sorted_dir = ftp_root.join(sub_folder);
    let _ = fs::create_dir_all(&sorted_dir);

    // Check per-user duplicate first; if duplicate, place a hardlink in Photos/ or Videos/
    // and remove any stray copy from the user's private root.
    let existing_id = db
        .asset_exists_by_sha256(user_id, &sha256)?
        .or(db.find_asset_id_by_sha1(user_id, &sha1_b64)?);
    if let Some(eid) = existing_id {
        if let Ok(Some(mut existing)) = db.get_asset(&eid, user_id) {
            let existing_is_s3 = existing.original_path.starts_with("s3a://")
                || existing.original_path.starts_with("s3://");
            let existing_alive = if existing_is_s3 {
                if let Some((b, k)) = config.resolve_s3_key(&existing.original_path) {
                    let owner_uname = db
                        .list_users()
                        .ok()
                        .and_then(|us| us.into_iter().find(|u| u.id == user_id).map(|u| u.username));
                    let creds = crate::policy::resolve_s3_creds(config, owner_uname.as_deref());
                    matches!(crate::storage::s3_head(config, &creds, &b, &k), Ok(Some(_)))
                } else {
                    false
                }
            } else {
                Path::new(&existing.original_path).exists()
            };

            if existing_alive {
                let existing_path = Path::new(&existing.original_path);
                if existing_path != incoming_path {
                    let _ = fs::remove_file(incoming_path);
                }
                if !existing_is_s3 {
                    let link_path = match existing.sorted_path.as_deref() {
                        Some(sp) if Path::new(sp).exists() => PathBuf::from(sp),
                        _ => unique_link_path(&sorted_dir, filename, existing_path),
                    };
                    let linked =
                        fs::hard_link(existing_path, &link_path).is_ok() || link_path.exists();
                    if linked {
                        let _ = db.update_asset_sorted_path(
                            &eid,
                            Some(&link_path.to_string_lossy()),
                        );
                    }
                }
                return Ok(PrehashedIngest::Duplicate(eid));
            }

            // Existing DB row's physical file is MISSING (e.g. after storage reset).
            // Repair the file in place on the EXISTING row so ALL metadata
            // (id, is_favorite, taken_at, camera info, GPS, album_assets) stays 100% intact!
            let (year_str, day_str) = date_parts(&existing.taken_at);
            let dest_dir = config
                .uploads_dir()
                .join(user_id)
                .join(&year_str)
                .join(&day_str);
            fs::create_dir_all(&dest_dir)?;
            let mut dest_path = dest_dir.join(filename);
            if dest_path.exists() {
                let stem = Path::new(filename)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("media");
                let ext = Path::new(filename)
                    .extension()
                    .and_then(|s| s.to_str())
                    .unwrap_or("bin");
                let short_id = &Uuid::new_v4().to_string()[..8];
                dest_path = dest_dir.join(format!("{}-{}.{}", stem, short_id, ext));
            }
            fs::rename(incoming_path, &dest_path)?;
            let link_path = unique_link_path(&sorted_dir, filename, &dest_path);
            let linked = fs::hard_link(&dest_path, &link_path).is_ok() || link_path.exists();
            let sorted_path = if linked {
                Some(link_path.to_string_lossy().to_string())
            } else {
                None
            };
            let dest_str = dest_path.to_string_lossy().to_string();
            let _ = db.update_asset_original_path(&eid, &dest_str);
            let _ = db.update_asset_sorted_path(&eid, sorted_path.as_deref());
            existing.original_path = dest_str;
            existing.sorted_path = sorted_path;
            info!(
                "Repaired missing file for existing asset {} (preserving favorite/album metadata): {}",
                eid, existing.original_path
            );
            return Ok(PrehashedIngest::Created(existing));
        }
        return Ok(PrehashedIngest::Duplicate(eid));
    }

    // Extract capture date & dimensions
    let exif = if media_type == "image" {
        read_exif(incoming_path)
    } else {
        ExifMeta {
            taken_at: None,
            camera_make: None,
            camera_model: None,
            latitude: None,
            longitude: None,
            orientation: 1,
        }
    };

    let (width, height, video_taken_at) = if media_type == "video" && opts.probe_video {
        let vm = probe_video_meta(incoming_path);
        (vm.width, vm.height, vm.taken_at)
    } else {
        (None, None, None)
    };

    let taken_at = exif
        .taken_at
        .or(video_taken_at)
        .or(opts.taken_at_override)
        .or_else(|| date_from_filename(filename))
        .unwrap_or_else(|| file_mtime_iso(incoming_path));

    // Build Immich-style dated destination: uploads/<user_id>/<YYYY>/<YYYY-MM-DD>/<filename>
    let (year_str, day_str) = if let Ok(dt) = DateTime::parse_from_rfc3339(&taken_at) {
        (
            dt.format("%Y").to_string(),
            dt.format("%Y-%m-%d").to_string(),
        )
    } else {
        let now = Utc::now();
        (
            now.format("%Y").to_string(),
            now.format("%Y-%m-%d").to_string(),
        )
    };

    let dest_dir = config
        .uploads_dir()
        .join(user_id)
        .join(&year_str)
        .join(&day_str);
    fs::create_dir_all(&dest_dir)?;

    let mut dest_path = dest_dir.join(filename);
    if dest_path.exists() {
        let stem = Path::new(filename)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("media");
        let ext = Path::new(filename)
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("bin");
        let short_id = &Uuid::new_v4().to_string()[..8];
        dest_path = dest_dir.join(format!("{}-{}.{}", stem, short_id, ext));
    }

    // Move into dated storage, then place a hardlink neatly in ftp/<user>/(Photos|Videos)/
    fs::rename(incoming_path, &dest_path)?;
    let link_path = unique_link_path(&sorted_dir, filename, &dest_path);
    let linked = fs::hard_link(&dest_path, &link_path).is_ok() || link_path.exists();
    let sorted_path = if linked {
        Some(link_path.to_string_lossy().to_string())
    } else {
        None
    };

    let asset = Asset {
        id: Uuid::new_v4().to_string(),
        user_id: user_id.to_string(),
        original_path: dest_path.to_string_lossy().to_string(),
        thumb_path: None,
        filename: filename.to_string(),
        mime_type,
        media_type: media_type.to_string(),
        file_size,
        sha256,
        sha1_b64: Some(sha1_b64),
        width,
        height,
        taken_at,
        camera_make: exif.camera_make,
        camera_model: exif.camera_model,
        latitude: exif.latitude,
        longitude: exif.longitude,
        is_favorite: opts.is_favorite,
        source: "upload".to_string(),
        device_asset_id: opts.device_asset_id,
        device_id: opts.device_id,
        created_at: Utc::now().to_rfc3339(),
        sorted_path,
    };

    db.insert_asset(&asset)?;
    Ok(PrehashedIngest::Created(asset))
}

type BadSig = (u64, Option<std::time::SystemTime>);

fn bad_files() -> &'static Mutex<HashMap<PathBuf, BadSig>> {
    static BAD: OnceLock<Mutex<HashMap<PathBuf, BadSig>>> = OnceLock::new();
    BAD.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Cheap structural completeness check (no decoding). Unknown formats are assumed complete.
pub fn media_looks_complete(path: &Path) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let Ok(mut f) = fs::File::open(path) else {
        return false;
    };
    let Ok(len) = f.metadata().map(|m| m.len()) else {
        return false;
    };
    match ext.as_str() {
        "mp4" | "mov" | "m4v" | "3gp" | "3g2" => {
            // Walk top-level boxes: they must tile the file exactly and include moov + mdat.
            let (mut pos, mut moov, mut mdat) = (0u64, false, false);
            while pos < len {
                let mut h = [0u8; 8];
                if f.seek(SeekFrom::Start(pos)).is_err() || f.read_exact(&mut h).is_err() {
                    return false;
                }
                let mut size = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as u64;
                match &h[4..8] {
                    b"moov" => moov = true,
                    b"mdat" => mdat = true,
                    _ => {}
                }
                if size == 1 {
                    let mut e = [0u8; 8];
                    if f.read_exact(&mut e).is_err() {
                        return false;
                    }
                    size = u64::from_be_bytes(e);
                } else if size == 0 {
                    size = len - pos;
                }
                if size < 8 {
                    return false;
                }
                pos += size;
            }
            pos == len && moov && mdat
        }
        "jpg" | "jpeg" => {
            let tail = len.min(64);
            let mut buf = vec![0u8; tail as usize];
            if f.seek(SeekFrom::Start(len - tail)).is_err() || f.read_exact(&mut buf).is_err() {
                return false;
            }
            while buf.last() == Some(&0) {
                buf.pop();
            }
            buf.ends_with(&[0xFF, 0xD9])
        }
        "png" => {
            let tail = len.min(12);
            let mut buf = vec![0u8; tail as usize];
            if f.seek(SeekFrom::Start(len - tail)).is_err() || f.read_exact(&mut buf).is_err() {
                return false;
            }
            buf.windows(4).any(|w| w == b"IEND")
        }
        _ => true,
    }
}

fn is_partial_upload(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("~$")
        || lower.ends_with(".part")
        || lower.ends_with(".partial")
        || lower.ends_with(".tmp")
        || lower.ends_with(".download")
        || lower.ends_with(".crdownload")
        || lower.ends_with(".filepart")
        || lower.ends_with(".aria2")
        || lower.ends_with(".!qb")
}

/// Thumbnail + video metadata work shared by the FTP inbox watcher and upload paths.
pub fn finalize_ingested_asset(db: &Database, config: &Config, asset: &Asset) {
    if asset.media_type == "video" {
        let vm = probe_video_meta(Path::new(&asset.original_path));
        let _ = db.update_asset_dimensions_and_date(
            &asset.id,
            vm.width,
            vm.height,
            vm.taken_at.as_deref(),
        );
    }
    let _ = ensure_asset_thumbnail(db, config, asset);
}

/// Continuously watch the user's FTP/WebDAV/Samba inbox (`ftp/<user>/`, excluding the clean
/// Photos/Videos folders) and run the exact same pipeline as an Immich mobile backup:
/// hash -> dedup -> EXIF/date -> dated storage -> Photos/Videos hardlink -> SQLite index -> thumb.
///
/// Files that are still being written are skipped until their mtime is at least a few seconds old,
/// and the batch is capped so one huge sync cannot starve the rest of the server.
pub fn process_ftp_inbox(db: &Database, config: &Config, user: &User) -> usize {
    const MAX_PER_CYCLE: usize = 50;
    const SETTLE_SECS: u64 = 6;

    fn pending_sizes() -> &'static Mutex<HashMap<PathBuf, u64>> {
        static PENDING: OnceLock<Mutex<HashMap<PathBuf, u64>>> = OnceLock::new();
        PENDING.get_or_init(|| Mutex::new(HashMap::new()))
    }

    let root = config.ftp_user_dir(&user.username, &user.id);
    if !root.exists() {
        return 0;
    }

    {
        // Drop bookkeeping for aborted copies so the map cannot grow forever.
        let mut pending = pending_sizes().lock().unwrap();
        if pending.len() > 200 {
            pending.retain(|p, _| p.exists());
        }
    }

    let now = std::time::SystemTime::now();
    let mut processed = 0usize;

    for entry in WalkDir::new(&root)
        .min_depth(1)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            let name = e.file_name().to_string_lossy();
            if e.file_type().is_dir() {
                // Never re-ingest files that are already organized.
                !matches!(
                    name.as_ref(),
                    "Photos" | "Videos" | "Documents" | "Thumbnails" | "@Recycle" | "#recycle"
                )
            } else {
                !name.starts_with('.') && !is_partial_upload(&name)
            }
        })
        .filter_map(|e| e.ok())
    {
        if processed >= MAX_PER_CYCLE {
            break;
        }
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        if classify_media(path).is_none() {
            continue;
        }
        let meta = match entry.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };
        if meta.len() == 0 {
            continue;
        }
        let settled = meta
            .modified()
            .ok()
            .and_then(|m| now.duration_since(m).ok())
            .map(|d| d.as_secs() >= SETTLE_SECS)
            .unwrap_or(true);
        if !settled {
            continue;
        }

        // A file whose size changed since the previous cycle is still being copied; wait
        // until one full scan sees the same size before hashing/moving it.
        let key = path.to_path_buf();
        {
            let mut pending = pending_sizes().lock().unwrap();
            match pending.get(&key) {
                Some(prev) if *prev == meta.len() => {}
                _ => {
                    pending.insert(key.clone(), meta.len());
                    continue;
                }
            }
        }

        // Integrity gate: a truncated file (upload dropped mid-way) must not be moved into the
        // library. Leave it in the inbox untouched so the client can resume it; it is retried
        // as soon as its size/mtime changes and re-settles.
        if !media_looks_complete(path) {
            let sig = (meta.len(), meta.modified().ok());
            let mut bad = bad_files().lock().unwrap();
            if bad.get(&key) != Some(&sig) {
                warn!(
                    "FTP inbox: {} looks incomplete/corrupt ({} bytes); left in place until resumed",
                    path.display(),
                    meta.len()
                );
                bad.insert(key.clone(), sig);
            }
            pending_sizes().lock().unwrap().remove(&key);
            continue;
        }
        bad_files().lock().unwrap().remove(&key);

        let filename = entry.file_name().to_string_lossy().to_string();
        let outcome = ingest_and_organize_dated_opts(
            db,
            config,
            &user.id,
            &root,
            path,
            &filename,
            None,
            OrganizeOptions {
                probe_video: true,
                ..Default::default()
            },
        );
        pending_sizes().lock().unwrap().remove(&key);
        match outcome {
            Ok(PrehashedIngest::Created(asset)) => {
                info!(
                    "FTP inbox organized: {} -> {} (Photos/Videos)",
                    asset.filename, asset.original_path
                );
                finalize_ingested_asset(db, config, &asset);
                if config.is_s3a() {
                    if let Ok(Some(fresh)) = db.get_asset(&asset.id, &user.id) {
                        match sync_asset_to_s3a(db, config, &user.username, &fresh) {
                            Ok(synced) => info!(
                                "FTP inbox synced to S3A: {} -> {}",
                                synced.filename, synced.original_path
                            ),
                            Err(e) => warn!(
                                "FTP inbox S3A sync failed for {} (kept in local staging): {}",
                                asset.filename, e
                            ),
                        }
                    }
                }
                processed += 1;
            }
            Ok(PrehashedIngest::Duplicate(existing_id)) => {
                info!(
                    "FTP inbox duplicate deduplicated via hardlink: {} (existing={})",
                    filename, existing_id
                );
                processed += 1;
            }
            Err(e) => warn!("FTP inbox ingest failed for {}: {}", path.display(), e),
        }
    }

    processed
}

/// One-time (startup) pass that attaches existing Photos/Videos hardlinks to their SQLite rows,
/// so FTP/WebDAV listings can be answered from the DB for libraries created before this feature.
pub fn backfill_sorted_paths(db: &Database, config: &Config, user: &User) -> usize {
    let root = config.ftp_user_dir(&user.username, &user.id);
    let mut updated = 0usize;
    info!("Checking Photos/Videos index for {} at {}", user.username, root.display());

    for (folder, media_type) in [("Photos", "image"), ("Videos", "video")] {
        let dir = root.join(folder);
        let Ok(read_dir) = fs::read_dir(&dir) else {
            continue;
        };
        let rows = match db.list_assets_for_linking(&user.id, media_type) {
            Ok(rows) => rows,
            Err(e) => {
                warn!("Photos/Videos index backfill query failed: {}", e);
                Vec::new()
            }
        };

        // Match hardlinks to their DB rows by inode (dev+ino), so two different photos that
        // happen to share a filename are never mixed up. One stat per row, then one per file.
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;

            // Some bind-mount layer (Docker Desktop, network shares) reports synthetic inodes
            // and hides hardlink identity; filename+size is a safe fallback there.
            let mut by_inode: HashMap<(u64, u64), Vec<usize>> = HashMap::new();
            let mut by_name_size: HashMap<(String, u64), Vec<usize>> = HashMap::new();
            let mut row_state: Vec<(String, Option<String>)> = Vec::with_capacity(rows.len());
            for (id, filename, original_path, sorted_path) in rows {
                if let Ok(m) = fs::metadata(&original_path) {
                    let idx = row_state.len();
                    by_inode
                        .entry((m.dev(), m.ino()))
                        .or_default()
                        .push(idx);
                    by_name_size
                        .entry((filename, m.len()))
                        .or_default()
                        .push(idx);
                    row_state.push((id, sorted_path));
                }
            }

            for entry in read_dir.filter_map(|e| e.ok()) {
                let Ok(meta) = entry.metadata() else {
                    continue;
                };
                if !meta.is_file() {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().to_string();
                let candidates = by_inode
                    .get(&(meta.dev(), meta.ino()))
                    .or_else(|| by_name_size.get(&(name, meta.len())));
                let Some(candidates) = candidates else {
                    continue;
                };
                let full = entry.path().to_string_lossy().to_string();
                let pick = candidates.iter().copied().find(|i| {
                    let sp = &row_state[*i].1;
                    sp.is_none()
                        || sp
                            .as_deref()
                            .map(|p| !Path::new(p).exists())
                            .unwrap_or(false)
                });
                let Some(idx) = pick else {
                    continue;
                };
                let (id, sp) = &mut row_state[idx];
                if sp.as_deref() != Some(full.as_str())
                    && db.update_asset_sorted_path(id, Some(&full)).is_ok()
                {
                    *sp = Some(full.clone());
                    updated += 1;
                }
            }
        }
    }

    // Forget hardlinks removed outside the app (Samba delete, manual rm) so listings do not
    // keep showing files that are gone.
    match db.list_linked_paths(&user.id) {
        Ok(linked) => {
            for (id, path) in linked {
                if !Path::new(&path).exists() && db.update_asset_sorted_path(&id, None).is_ok() {
                    updated += 1;
                }
            }
        }
        Err(e) => warn!("Photos/Videos stale-link check failed: {}", e),
    }

    updated
}

/// Remove orphaned/aborted partial upload files older than 10 minutes that are not in SQLite.
pub fn cleanup_orphan_uploads(db: &Database, config: &Config) {
    if config.is_s3a() {
        return;
    }
    let known = match db.list_all_original_paths() {
        Ok(s) => s,
        Err(_) => return,
    };
    let uploads_root = config.uploads_dir();
    let now = std::time::SystemTime::now();
    let mut removed_count: u64 = 0;
    let mut freed_bytes: u64 = 0;

    for entry in WalkDir::new(&uploads_root).into_iter().filter_map(|e| e.ok()) {
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        let path_str = path.to_string_lossy();
        if known.contains(path_str.as_ref()) {
            continue;
        }
        if let Ok(meta) = entry.metadata() {
            let age_ok = meta
                .modified()
                .ok()
                .and_then(|m| now.duration_since(m).ok())
                .map(|d| d.as_secs() > 600)
                .unwrap_or(false);
            if age_ok && fs::remove_file(path).is_ok() {
                removed_count += 1;
                freed_bytes += meta.len();
            }
        }
    }

    if removed_count > 0 {
        info!(
            "Cleaned up {} orphaned partial uploads ({:.1} MB freed)",
            removed_count,
            freed_bytes as f64 / (1024.0 * 1024.0)
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn ingest_file_inner(
    db: &Database,
    config: &Config,
    user_id: &str,
    file_path: &Path,
    filename: &str,
    source: &str,
    device_asset_id: Option<String>,
    device_id: Option<String>,
    taken_at_override: Option<String>,
    is_favorite: bool,
    sync_thumbnail: bool,
) -> Result<Option<Asset>> {
    let (media_type, mime_type) =
        classify_media(file_path).ok_or_else(|| anyhow!("Unsupported media file: {}", filename))?;

    let meta = fs::metadata(file_path)?;
    let file_size = meta.len() as i64;
    let (sha256, sha1_b64) = compute_hashes(file_path)?;

    if db.asset_exists_by_sha256(user_id, &sha256)?.is_some()
        || db.find_asset_id_by_sha1(user_id, &sha1_b64)?.is_some()
    {
        return Ok(None);
    }

    let id = Uuid::new_v4().to_string();

    let mut width = None;
    let mut height = None;
    let mut thumb_path: Option<String> = None;

    let exif = if media_type == "image" {
        read_exif(file_path)
    } else {
        ExifMeta {
            taken_at: None,
            camera_make: None,
            camera_model: None,
            latitude: None,
            longitude: None,
            orientation: 1,
        }
    };

    let mut video_taken_at = None;
    let mut taken_at_hint = exif
        .taken_at
        .clone()
        .or(taken_at_override.clone())
        .or_else(|| date_from_filename(filename))
        .unwrap_or_else(|| file_mtime_iso(file_path));
    let thumb_path_buf = per_user_thumb_dest(config, user_id, &taken_at_hint, &id);

    if sync_thumbnail {
        if media_type == "image" {
            match generate_image_thumbnail(file_path, &thumb_path_buf, exif.orientation) {
                Ok((w, h)) => {
                    width = Some(w);
                    height = Some(h);
                    thumb_path = Some(thumb_path_buf.to_string_lossy().to_string());
                }
                Err(e) => {
                    warn!("Thumbnail failed for {}: {}", filename, e);
                    if generate_video_thumbnail(file_path, &thumb_path_buf) {
                        thumb_path = Some(thumb_path_buf.to_string_lossy().to_string());
                    }
                }
            }
        } else {
            let vm = probe_video_meta(file_path);
            width = vm.width;
            height = vm.height;
            video_taken_at = vm.taken_at;
            if let Some(ref vt) = video_taken_at {
                taken_at_hint = vt.clone();
            }
            if generate_video_thumbnail(file_path, &thumb_path_buf) {
                thumb_path = Some(thumb_path_buf.to_string_lossy().to_string());
            }
        }
    }

    let taken_at = exif
        .taken_at
        .or(video_taken_at)
        .or(taken_at_override)
        .or_else(|| date_from_filename(filename))
        .unwrap_or(taken_at_hint);

    let asset = Asset {
        id,
        user_id: user_id.to_string(),
        original_path: file_path.to_string_lossy().to_string(),
        thumb_path,
        filename: filename.to_string(),
        mime_type,
        media_type: media_type.to_string(),
        file_size,
        sha256,
        sha1_b64: Some(sha1_b64),
        width,
        height,
        taken_at,
        camera_make: exif.camera_make,
        camera_model: exif.camera_model,
        latitude: exif.latitude,
        longitude: exif.longitude,
        is_favorite,
        source: source.to_string(),
        device_asset_id,
        device_id,
        created_at: Utc::now().to_rfc3339(),
        sorted_path: None,
    };

    db.insert_asset(&asset)?;
    Ok(Some(asset))
}

pub fn scan_library_sync(db: &Database, config: &Config, owner_user_id: &str) -> ScanReport {
    let mut report = ScanReport::default();
    if config.is_s3a() {
        let (bucket, prefix) = config.s3_library_prefix();
        let uri_prefix = format!("s3a://{}/{}/", bucket, prefix.trim_matches('/'));
        info!("Scanning S3A library: {}", uri_prefix);
        let owner_username = db
            .list_users()
            .ok()
            .and_then(|users| users.into_iter().find(|u| u.id == owner_user_id).map(|u| u.username));
        let creds = crate::policy::resolve_s3_creds(config, owner_username.as_deref());
        match crate::storage::s3_list_v2(config, &creds, &bucket, &prefix) {
            Ok(objs) => {
                for obj in objs {
                    let obj_path = Path::new(&obj.key);
                    if classify_media(obj_path).is_none() {
                        continue;
                    }
                    report.scanned_files += 1;
                    let uri = format!("s3a://{}/{}", bucket, obj.key);
                    match db.asset_exists_by_path(&uri) {
                        Ok(true) => report.skipped_existing += 1,
                        Ok(false) => {
                            // Also check legacy mount path if configured
                            if let Some(ref legacy) = config.s3_legacy_mount_prefix {
                                let legacy_path = format!("{}/{}", legacy, obj.key);
                                if matches!(db.asset_exists_by_path(&legacy_path), Ok(true)) {
                                    report.skipped_existing += 1;
                                    continue;
                                }
                            }
                            report.skipped_existing += 1;
                        }
                        Err(_) => report.errors += 1,
                    }
                }
            }
            Err(e) => {
                warn!("S3A list failed for {}: {}", uri_prefix, e);
                report.errors += 1;
            }
        }
        info!(
            "S3A scan complete: scanned={}, imported={}, skipped={}, errors={}",
            report.scanned_files, report.imported, report.skipped_existing, report.errors
        );
        return report;
    }

    if !config.library_dir.exists() {
        return report;
    }

    info!("Scanning local library: {}", config.library_dir.display());
    for entry in WalkDir::new(&config.library_dir)
        .follow_links(true)
        .into_iter()
        .filter_entry(|e| {
            // Skip Immich internal directories so we never index duplicate thumbs or transcoded videos
            if e.file_type().is_dir() {
                if let Some(name) = e.file_name().to_str() {
                    if matches!(name, "thumbs" | "encoded-video" | "profile" | "backups" | ".immich") {
                        return false;
                    }
                }
            }
            true
        })
        .filter_map(|e| e.ok())
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let path: PathBuf = entry.path().to_path_buf();
        if classify_media(&path).is_none() {
            continue;
        }
        report.scanned_files += 1;

        let path_str = path.to_string_lossy().to_string();
        match db.asset_exists_by_path(&path_str) {
            Ok(true) => {
                report.skipped_existing += 1;
                continue;
            }
            Ok(false) => {}
            Err(e) => {
                warn!("DB path check failed for {}: {}", path_str, e);
                report.errors += 1;
                continue;
            }
        }

        let filename = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("unknown")
            .to_string();

        match ingest_file(db, config, owner_user_id, &path, &filename, "scan") {
            Ok(Some(_)) => report.imported += 1,
            Ok(None) => report.skipped_existing += 1,
            Err(e) => {
                warn!("Failed to ingest {}: {}", path_str, e);
                report.errors += 1;
            }
        }
    }

    info!(
        "Scan complete: scanned={}, imported={}, skipped={}, errors={}",
        report.scanned_files, report.imported, report.skipped_existing, report.errors
    );
    report
}