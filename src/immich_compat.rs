use axum::{
    body::Body,
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        DefaultBodyLimit, Multipart, Path, Query, State,
    },
    http::{header, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;
use tokio::fs::File;
use tokio::io::{AsyncWriteExt, BufWriter};
use tracing::{info, warn};
use uuid::Uuid;

use crate::auth::AuthUser;
use crate::db::{Album, Asset, User};
use crate::media::{
    bytes_to_base64, classify_media, ensure_asset_thumbnail, ingest_file_prehashed,
    probe_video_meta, PrehashedIngest,
};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use crate::routes::{read_linux_system_stats, serve_original, serve_thumb, serve_video_playback};
use crate::AppState;

pub fn compat_router(state: &AppState) -> Router<AppState> {
    let max_bytes = state.config.max_upload_mb * 1024 * 1024;

    Router::new()
        // Server info
        .route("/.well-known/immich", get(well_known_immich))
        .route("/api/.well-known/immich", get(well_known_immich))
        .route("/api/server/ping", get(server_ping))
        .route("/api/server/version", get(server_version))
        .route("/api/server/about", get(server_about))
        .route("/api/server/config", get(server_config))
        .route("/api/public/config", get(server_config))
        .route("/api/server/features", get(server_features))
        .route("/api/server/storage", get(server_storage))
        .route("/api/server/theme", get(server_theme))
        .route("/api/server/media-types", get(server_media_types))
        .route("/api/server/statistics", get(server_statistics))
        .route("/api/server/version-history", get(empty_array))
        .route("/api/server/license", get(not_found_json))
        // Auth & Users
        .route("/api/auth/validateToken", post(validate_token))
        .route("/api/auth/status", get(auth_status))
        .route("/api/users/me", get(users_me))
        .route(
            "/api/users/me/preferences",
            get(users_me_preferences).put(update_users_me_preferences),
        )
        .route(
            "/api/users/profile-image",
            post(upload_profile_image)
                .layer(DefaultBodyLimit::max(max_bytes))
                .delete(delete_profile_image),
        )
        .route("/api/users/:id/profile-image", get(serve_profile_image))
        .route("/api/users", get(immich_list_users))
        .route("/api/sessions", get(empty_array))
        // Socket.IO / Engine.IO v4 WebSocket for Immich mobile online status
        .route("/api/socket.io/", get(socketio_ws))
        .route("/api/socket.io", get(socketio_ws))
        // Assets (Immich mobile upload, dedup, view, playback)
        .route(
            "/api/assets",
            post(immich_upload_asset)
                .layer(DefaultBodyLimit::max(max_bytes))
                .put(immich_bulk_update_assets)
                .delete(immich_bulk_delete_assets),
        )
        .route("/api/assets/exist", post(assets_exist))
        .route("/api/assets/bulk-upload-check", post(bulk_upload_check))
        .route("/api/assets/metadata", axum::routing::put(empty_array))
        .route("/api/assets/device/:device_id", get(assets_by_device))
        .route("/api/assets/:id", get(immich_get_asset).put(immich_update_asset))
        .route("/api/assets/:id/thumbnail", get(immich_serve_thumbnail))
        .route("/api/assets/:id/video/playback", get(serve_video_playback))
        // Timeline (v1) & Sync Stream (v2)
        .route("/api/timeline/buckets", get(timeline_buckets))
        .route("/api/timeline/bucket", get(timeline_bucket))
        .route("/api/sync/stream", post(sync_stream))
        .route(
            "/api/sync/ack",
            get(empty_array).post(no_content).delete(no_content),
        )
        .route("/api/sync/full-sync", post(no_content))
        // Albums (Immich mobile)
        .route("/api/albums", get(immich_list_albums).post(immich_create_album))
        .route("/api/albums/assets", axum::routing::put(immich_add_assets_to_albums))
        .route(
            "/api/albums/:id",
            get(immich_get_album)
                .patch(immich_update_album)
                .delete(immich_delete_album),
        )
        .route(
            "/api/albums/:id/assets",
            axum::routing::put(immich_add_album_assets).delete(immich_remove_album_assets),
        )
        .route("/api/albums/:id/users", axum::routing::put(immich_add_album_users))
        .route(
            "/api/albums/:id/user/:user_id",
            axum::routing::delete(immich_remove_album_user),
        )
        // Folders view (Immich mobile)
        .route("/api/view/folder/unique-paths", get(view_folder_unique_paths))
        .route("/api/view/folder", get(view_folder_assets))
        // Memories, Search, Activities
        .route("/api/memories", get(immich_memories))
        .route("/api/people", get(empty_people))
        .route("/api/partners", get(empty_array))
        .route("/api/shared-links", get(empty_array))
        .route("/api/tags", get(empty_array))
        .route("/api/stacks", get(empty_array))
        .route("/api/notifications", get(empty_array))
        .route(
            "/api/activities",
            get(immich_list_activities).post(immich_create_activity),
        )
        .route("/api/activities/statistics", get(immich_activity_stats))
        .route(
            "/api/activities/:id",
            axum::routing::delete(immich_delete_activity),
        )
        .route("/api/libraries", get(empty_array))
        .route("/api/search/metadata", post(immich_search_metadata))
        .route("/api/search/suggestions", get(immich_search_suggestions))
        .route("/api/search/random", get(immich_search_random).post(immich_search_random))
        .route("/api/api-keys/me", get(not_found_json))
}

pub async fn api_fallback(method: Method, uri: Uri) -> impl IntoResponse {
    warn!("Unmatched Immich API request: {} {}", method, uri);
    (
        StatusCode::NOT_FOUND,
        Json(json!({
            "message": format!("Endpoint not implemented in immich-rs: {} {}", method, uri),
            "error": "Not Found",
            "statusCode": 404
        })),
    )
}

fn compat_version_tuple() -> (u32, u32, u32) {
    let raw = std::env::var("IMMICH_RS_COMPAT_VERSION").unwrap_or_else(|_| "3.4.2".to_string());
    let parts: Vec<u32> = raw.split('.').filter_map(|p| p.parse().ok()).collect();
    if parts.len() == 3 {
        (parts[0], parts[1], parts[2])
    } else {
        (3, 4, 2)
    }
}

pub fn user_email(u: &User) -> String {
    if u.username.contains('@') {
        u.username.clone()
    } else {
        format!("{}@immich.local", u.username)
    }
}

fn user_profile_info(u: &User) -> (bool, String, String) {
    let profile_path = format!("/var/lib/immich-rs/profiles/{}.jpg", u.id);
    if let Ok(meta) = std::fs::metadata(&profile_path) {
        let changed = meta
            .modified()
            .map(|st| chrono::DateTime::<chrono::Utc>::from(st).to_rfc3339())
            .unwrap_or_else(|_| u.created_at.clone());
        (true, profile_path, changed)
    } else {
        (false, String::new(), u.created_at.clone())
    }
}

pub fn user_to_immich_dto(u: &User) -> Value {
    let (_has_profile, profile_path, changed_at) = user_profile_info(u);
    json!({
        "id": u.id,
        "email": user_email(u),
        "name": u.username,
        "profileImagePath": profile_path,
        "avatarColor": "primary",
        "profileChangedAt": changed_at,
        "clusterGroupId": u.id,
        "isAdmin": u.role == "admin",
        "shouldChangePassword": false,
        "createdAt": u.created_at,
        "updatedAt": u.created_at,
        "deletedAt": Value::Null,
        "oauthId": "",
        "storageLabel": u.username,
        "quotaSizeInBytes": Value::Null,
        "quotaUsageInBytes": 0,
        "status": "active",
        "license": Value::Null
    })
}

/// Immich v1 duration string "H:MM:SS.fffff" (parsed by mobile via toDuration())
fn fmt_duration_v1(ms: i64) -> String {
    let ms = ms.max(0);
    let h = ms / 3_600_000;
    let m = (ms % 3_600_000) / 60_000;
    let s = (ms % 60_000) / 1000;
    let frac = (ms % 1000) * 100;
    format!("{}:{:02}:{:02}.{:05}", h, m, s, frac)
}

fn asset_to_immich_dto(a: &Asset, dur_ms: i64) -> Value {
    let asset_type = if a.media_type == "video" {
        "VIDEO"
    } else {
        "IMAGE"
    };
    let duration_str = if a.media_type == "video" {
        fmt_duration_v1(dur_ms)
    } else {
        "0:00:00.00000".to_string()
    };
    json!({
        "id": a.id,
        "deviceAssetId": a.device_asset_id.clone().unwrap_or_else(|| a.id.clone()),
        "ownerId": a.user_id,
        "deviceId": a.device_id.clone().unwrap_or_else(|| "immich-rs".to_string()),
        "libraryId": Value::Null,
        "type": asset_type,
        "originalPath": a.original_path,
        "originalFileName": a.filename,
        "originalMimeType": a.mime_type,
        "thumbhash": Value::Null,
        "fileCreatedAt": a.taken_at,
        "fileModifiedAt": a.taken_at,
        "localDateTime": a.taken_at,
        "updatedAt": a.created_at,
        "isFavorite": a.is_favorite,
        "isArchived": false,
        "isTrashed": false,
        "visibility": "timeline",
        "duration": duration_str,
        "checksum": a.sha1_b64.clone().unwrap_or_else(|| sha256_hex_to_immich_checksum(&a.sha256)),
        "livePhotoVideoId": Value::Null,
        "stack": Value::Null,
        "hasMetadata": true,
        "duplicateId": Value::Null,
        "resized": a.thumb_path.is_some(),
        "exifInfo": {
            "make": a.camera_make,
            "model": a.camera_model,
            "exifImageWidth": a.width,
            "exifImageHeight": a.height,
            "fileSizeInByte": a.file_size,
            "dateTimeOriginal": a.taken_at,
            "modifyDate": a.taken_at,
            "latitude": a.latitude,
            "longitude": a.longitude,
            "city": Value::Null,
            "state": Value::Null,
            "country": Value::Null,
            "description": "",
            "orientation": "1",
            "timeZone": "UTC"
        }
    })
}

fn album_to_immich_dto_with_users(
    al: &Album,
    owner: &User,
    shared_users: &[(User, String)],
    assets: Vec<Value>,
) -> Value {
    let su_json: Vec<Value> = shared_users.iter().map(|(u, _)| user_to_immich_dto(u)).collect();
    let au_json: Vec<Value> = shared_users
        .iter()
        .map(|(u, role)| {
            json!({
                "role": role,
                "user": user_to_immich_dto(u)
            })
        })
        .collect();
    json!({
        "id": al.id,
        "albumName": al.name,
        "description": "",
        "createdAt": al.created_at,
        "updatedAt": al.created_at,
        "albumThumbnailAssetId": al.cover_asset_id,
        "shared": !shared_users.is_empty(),
        "sharedUsers": su_json,
        "albumUsers": au_json,
        "hasSharedLink": false,
        "ownerId": al.user_id,
        "owner": user_to_immich_dto(owner),
        "assetCount": al.asset_count,
        "assets": assets,
        "isActivityEnabled": false,
        "order": "desc"
    })
}

fn album_to_immich_dto(al: &Album, owner: &User, assets: Vec<Value>) -> Value {
    album_to_immich_dto_with_users(al, owner, &[], assets)
}

#[derive(Deserialize)]
struct ThumbQuery {
    size: Option<String>,
}

async fn immich_serve_thumbnail(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<ThumbQuery>,
    headers: axum::http::HeaderMap,
) -> Result<Response, (StatusCode, &'static str)> {
    // Only serve the raw original when `size=fullsize` is explicitly requested.
    // For `size=preview` (used by Immich mobile when viewing/swiping photos), serve the
    // generated JPEG preview (`serve_thumb`) so mobile apps never fail decoding raw HEIC
    // or stall downloading multi-MB originals — matching what the web browser displays.
    let want_full = matches!(q.size.as_deref(), Some("fullsize"));
    if want_full {
        if let Ok(Some(asset)) = state.db.get_asset_accessible(&id, &user.id) {
            if asset.media_type == "image" {
                return serve_original(AuthUser(user), State(state), Path(id), headers).await;
            }
        }
    }
    match serve_thumb(
        AuthUser(user.clone()),
        State(state.clone()),
        Path(id.clone()),
        headers.clone(),
    )
    .await
    {
        Ok(resp) => Ok(resp),
        Err(_) => {
            // Fallback to original image if thumbnail file doesn't exist
            if let Ok(Some(asset)) = state.db.get_asset_accessible(&id, &user.id) {
                if asset.media_type == "image" {
                    return serve_original(AuthUser(user), State(state), Path(id), headers).await;
                }
            }
            Err((StatusCode::NOT_FOUND, "Thumbnail not found"))
        }
    }
}

async fn well_known_immich() -> impl IntoResponse {
    Json(json!({ "api": { "endpoint": "/api" } }))
}

async fn server_ping() -> impl IntoResponse {
    Json(json!({ "res": "pong" }))
}

async fn server_version() -> impl IntoResponse {
    let (major, minor, patch) = compat_version_tuple();
    Json(json!({
        "major": major,
        "minor": minor,
        "patch": patch,
        "prerelease": Value::Null,
        "featureLevel": 2
    }))
}

async fn server_about() -> impl IntoResponse {
    let (major, minor, patch) = compat_version_tuple();
    Json(json!({
        "version": format!("v{}.{}.{} zilog.build.34", major, minor, patch),
        "versionUrl": "",
        "licensed": false,
        "build": "zilog.build.34",
        "buildUrl": "",
        "repository": "zilog-cloud",
        "repositoryUrl": "",
        "sourceRef": "main",
        "sourceCommit": "",
        "sourceUrl": "",
        "thirdPartyBugFeatureUrl": "",
        "thirdPartyDocumentationUrl": "",
        "thirdPartySourceUrl": "",
        "thirdPartySupportUrl": "",
        "nodejs": "rust",
        "ffmpeg": "",
        "imagemagick": "",
        "libvips": "",
        "exiftool": "kamadak-exif"
    }))
}

async fn server_config(State(state): State<AppState>) -> impl IntoResponse {
    let is_init = state.db.user_count().unwrap_or(0) > 0;
    Json(json!({
        "loginPageMessage": "Zilog Cloud",
        "trashDays": 30,
        "oauthButtonText": "Login with OAuth",
        "isInitialized": is_init,
        "isOnboarded": is_init,
        "externalDomain": "",
        "publicUsers": false,
        "mapDarkStyleUrl": "",
        "mapLightStyleUrl": ""
    }))
}

async fn server_features() -> impl IntoResponse {
    Json(json!({
        "smartSearch": false,
        "facialRecognition": false,
        "duplicateDetection": false,
        "map": false,
        "reverseGeocoding": false,
        "importFaces": false,
        "sidecar": false,
        "search": true,
        "trash": false,
        "oauth": false,
        "oauthAutoLaunch": false,
        "passwordLogin": true,
        "configFile": false,
        "email": false
    }))
}

fn format_storage_size(bytes: u64) -> String {
    const TIB: f64 = 1024.0 * 1024.0 * 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let f = bytes as f64;
    if f >= TIB {
        format!("{:.2} TiB", f / TIB)
    } else {
        format!("{:.1} GiB", f / GIB)
    }
}

fn read_disk_stats(path: &std::path::Path) -> (u64, u64, u64) {
    if let Ok(out) = std::process::Command::new("df")
        .args(["-B1", "--output=size,used,avail", &path.to_string_lossy()])
        .output()
    {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            if let Some(line) = text.lines().nth(1) {
                let nums: Vec<u64> = line
                    .split_whitespace()
                    .filter_map(|s| s.parse::<u64>().ok())
                    .collect();
                if nums.len() >= 3 {
                    return (nums[0], nums[1], nums[2]);
                }
            }
        }
    }
    (63350767616, 3221225472, 59055800320)
}

fn parse_human_size(val: &str, unit: &str) -> Option<u64> {
    let n: f64 = val.parse().ok()?;
    let mult: f64 = match unit {
        "B" => 1.0,
        "KiB" | "KB" | "K" => 1024.0,
        "MiB" | "MB" | "M" => 1024.0 * 1024.0,
        "GiB" | "GB" | "G" => 1024.0 * 1024.0 * 1024.0,
        "TiB" | "TB" | "T" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        "PiB" | "PB" | "P" => 1024.0 * 1024.0 * 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    Some((n * mult).round() as u64)
}

/// Reads aggregated capacity from `zilog-fs df`: returns (total_bytes, used_bytes, avail_bytes, active_disks).
fn read_zilog_fs_df() -> Option<(u64, u64, u64, usize)> {
    let out = std::process::Command::new("/usr/local/bin/zilog-fs")
        .arg("df")
        .output()
        .or_else(|_| std::process::Command::new("zilog-fs").arg("df").output())
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut total = 0u64;
    let mut avail = 0u64;
    let mut disks = 0usize;
    for line in text.lines().skip(1) {
        let toks: Vec<&str> = line.split_whitespace().collect();
        // Format: <Disk> <State> <blk_val> <blk_unit> <tot_val> <tot_unit> <avail_val> <avail_unit> <pct%> <host:path>
        if toks.len() >= 8 && toks[1].eq_ignore_ascii_case("active") {
            if let (Some(t), Some(a)) = (
                parse_human_size(toks[4], toks[5]),
                parse_human_size(toks[6], toks[7]),
            ) {
                total = total.saturating_add(t);
                avail = avail.saturating_add(a);
                disks += 1;
            }
        }
    }
    if disks > 0 && total > 0 {
        Some((total, total.saturating_sub(avail), avail, disks))
    } else {
        None
    }
}

fn fmt_comma(n: i64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, ch) in s.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

async fn server_storage(AuthUser(user): AuthUser, State(state): State<AppState>) -> impl IntoResponse {
    let (disk_size_raw, disk_use_raw, disk_avail_raw, disk_label) =
        if let Some((t, u, a, n)) = read_zilog_fs_df() {
            (t, u, a, format!("zilog-fs · {} disks", n))
        } else {
            let storage_path = if std::path::Path::new("/mnt/zilog-fs").exists() {
                std::path::PathBuf::from("/mnt/zilog-fs")
            } else {
                state.config.library_dir.clone()
            };
            let (t, u, a) = read_disk_stats(&storage_path);
            (t, u, a, "zilog-fs".to_string())
        };
    let pct = if disk_size_raw > 0 {
        ((disk_use_raw as f64 / disk_size_raw as f64) * 1000.0).round() / 10.0
    } else {
        0.0
    };

    let (_app_rss, mem_total, mem_avail, cpu_temp, cpu_pct) = read_linux_system_stats();
    let mem_used = mem_total.saturating_sub(mem_avail);
    let mem_pct = if mem_total > 0 {
        ((mem_used as f64 / mem_total as f64) * 100.0).round() as u64
    } else {
        0
    };

    // Only show THIS logged-in user's own usage
    let my_stats = state.db.get_stats(&user.id).ok();
    let my_photos = my_stats.as_ref().map(|s| s.total_images).unwrap_or(0);
    let my_videos = my_stats.as_ref().map(|s| s.total_videos).unwrap_or(0);
    let my_bytes = my_stats
        .as_ref()
        .map(|s| s.total_bytes.max(0) as u64)
        .unwrap_or(0);

    // Latest / active iPhone USB sync status for THIS user
    let mut jobs: Vec<_> = crate::iphone::recent_jobs_snapshot()
        .into_iter()
        .filter(|j| j.user_id == user.id)
        .collect();
    jobs.sort_by(|a, b| b.started_at.cmp(&a.started_at));
    let latest_job = jobs
        .iter()
        .find(|j| j.state == "running")
        .cloned()
        .or_else(|| jobs.into_iter().next());

    let sync_line = if let Some(j) = latest_job {
        match j.state.as_str() {
            "running" => {
                let done = j.copied + j.skipped + j.errors;
                format!(
                    "🔄 Sync    {}/{} · Err {}",
                    fmt_comma(done as i64),
                    fmt_comma(j.total_files as i64),
                    j.errors
                )
            }
            "done" => format!(
                "✅ Sync    Done (+{} · Err {})",
                fmt_comma(j.copied as i64),
                j.errors
            ),
            "failed" => format!(
                "❌ Sync    Failed ({}/{} · Err {})",
                fmt_comma(j.copied as i64),
                fmt_comma(j.total_files as i64),
                j.errors
            ),
            "cancelled" => "⏹ Sync    Cancelled".to_string(),
            other => format!("🔄 Sync    {}", other.to_uppercase()),
        }
    } else {
        let usb_connected = std::process::Command::new("idevice_id")
            .arg("-l")
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .filter(|l| !l.trim().is_empty())
                    .count()
            })
            .unwrap_or(0);
        if usb_connected > 0 {
            format!("📱 Sync    Ready ({} iPhone USB)", usb_connected)
        } else {
            "📱 Sync    Idle".to_string()
        }
    };

    let mut lines = vec![
        format_storage_size(disk_size_raw),
        "────────────────────".to_string(),
        format!(
            "💾 RAM     {} / {} ({}%)",
            format_storage_size(mem_used),
            format_storage_size(mem_total),
            mem_pct
        ),
    ];
    match (cpu_pct, cpu_temp) {
        (Some(c), Some(t)) => lines.push(format!("⚡ CPU     {:.0}%  ·  🌡 {:.1}°C", c, t)),
        (Some(c), None) => lines.push(format!("⚡ CPU     {:.0}%", c)),
        (None, Some(t)) => lines.push(format!("🌡 Temp    {:.1}°C", t)),
        (None, None) => {}
    }
    lines.push("────────────────────".to_string());
    lines.push(format!(
        "👤 {}  ·  {}",
        user.username,
        format_storage_size(my_bytes)
    ));
    lines.push(format!("📷 Photos  {}", fmt_comma(my_photos)));
    lines.push(format!("🎬 Videos  {}", fmt_comma(my_videos)));
    lines.push(sync_line);
    lines.push("────────────────────".to_string());
    lines.push(format!("📊 {:.1}%  ·  {}", pct, disk_label));

    private_no_store(json!({
        "diskSize": lines.join("\n"),
        "diskUse": format_storage_size(disk_use_raw),
        "diskAvailable": format_storage_size(disk_avail_raw),
        "diskSizeRaw": disk_size_raw as i64,
        "diskUseRaw": disk_use_raw as i64,
        "diskAvailableRaw": disk_avail_raw as i64,
        "diskUsagePercentage": pct
    }))
}

async fn server_theme() -> impl IntoResponse {
    Json(json!({ "customCss": "" }))
}

async fn server_media_types() -> impl IntoResponse {
    Json(json!({
        "video": [".mp4", ".mov", ".m4v", ".webm", ".mkv", ".avi", ".3gp"],
        "image": [".jpg", ".jpeg", ".png", ".webp", ".gif"],
        "sidecar": []
    }))
}

fn private_no_store(val: Value) -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CACHE_CONTROL, "private, no-store")
        .header(header::VARY, "Authorization, Cookie")
        .body(Body::from(val.to_string()))
        .unwrap()
}

async fn server_statistics(AuthUser(user): AuthUser, State(state): State<AppState>) -> Response {
    let rows = state.db.list_user_usage_stats().unwrap_or_default();
    let mine = rows.into_iter().find(|r| r.0 == user.id);
    let (photos, videos, pb, vb, tb) = mine
        .as_ref()
        .map(|r| (r.2, r.3, r.4, r.5, r.6))
        .unwrap_or((0, 0, 0, 0, 0));
    private_no_store(json!({
        "photos": photos,
        "videos": videos,
        "usage": tb,
        "usagePhotos": pb,
        "usageVideos": vb,
        "usageByUser": [{
            "userId": user.id,
            "userName": user.username,
            "photos": photos,
            "videos": videos,
            "usage": tb,
            "usagePhotos": pb,
            "usageVideos": vb,
            "quotaSizeInBytes": Value::Null
        }]
    }))
}

async fn validate_token(AuthUser(_user): AuthUser) -> impl IntoResponse {
    Json(json!({ "authStatus": true }))
}

async fn auth_status() -> impl IntoResponse {
    Json(json!({ "password": true, "pinCode": false }))
}

async fn users_me(AuthUser(user): AuthUser) -> Response {
    private_no_store(user_to_immich_dto(&user))
}

fn default_user_preferences() -> Value {
    json!({
        "download": { "archiveSize": 4294967296_i64, "includeEmbeddedVideos": false },
        "emailNotifications": { "enabled": false, "albumInvite": false, "albumUpdate": false },
        "folders": { "enabled": true, "sidebarWeb": true },
        "memories": { "enabled": true, "duration": 5, "sidebarWeb": true },
        "people": { "enabled": false, "sidebarWeb": false, "minimumFaces": 3, "updateStrategy": "self" },
        "purchase": { "hideBuyButtonUntil": "", "showSupportBadge": false },
        "ratings": { "enabled": false },
        "sharedLinks": { "enabled": false, "sidebarWeb": false },
        "tags": { "enabled": false, "sidebarWeb": false },
        "cast": { "gCastEnabled": false },
        "albums": { "defaultAssetOrder": "desc" },
        "recentlyAdded": { "sidebarWeb": false }
    })
}

fn merge_json_object(base: &mut Value, patch: &Value) {
    if let (Some(b), Some(p)) = (base.as_object_mut(), patch.as_object()) {
        for (k, v) in p {
            if v.is_object() {
                if let Some(existing) = b.get_mut(k) {
                    if existing.is_object() {
                        merge_json_object(existing, v);
                        continue;
                    }
                }
            }
            b.insert(k.clone(), v.clone());
        }
    }
}

async fn users_me_preferences(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
) -> Response {
    let mut prefs = default_user_preferences();
    let key = format!("immich_prefs:{}", user.id);
    if let Ok(Some(saved)) = state.db.get_setting(&key) {
        if let Ok(parsed) = serde_json::from_str::<Value>(&saved) {
            merge_json_object(&mut prefs, &parsed);
        }
    }
    private_no_store(prefs)
}

async fn update_users_me_preferences(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
    Json(patch): Json<Value>,
) -> Response {
    let mut prefs = default_user_preferences();
    let key = format!("immich_prefs:{}", user.id);
    if let Ok(Some(saved)) = state.db.get_setting(&key) {
        if let Ok(parsed) = serde_json::from_str::<Value>(&saved) {
            merge_json_object(&mut prefs, &parsed);
        }
    }
    merge_json_object(&mut prefs, &patch);
    if let Ok(serialized) = serde_json::to_string(&prefs) {
        let _ = state.db.set_setting(&key, &serialized);
    }
    private_no_store(prefs)
}

async fn immich_list_users(AuthUser(user): AuthUser, State(state): State<AppState>) -> Response {
    let users = state.db.list_users().unwrap_or_else(|_| vec![user]);
    let arr: Vec<Value> = users.iter().map(user_to_immich_dto).collect();
    private_no_store(Value::Array(arr))
}

async fn immich_upload_asset(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
    mut multipart: Multipart,
) -> Result<Response, (StatusCode, String)> {
    let (_, up_prefix) = state.config.s3_uploads_prefix();
    let upload_vpath = format!(
        "{}/{}/{}",
        state.config.s3_bucket,
        up_prefix.trim_matches('/'),
        user.id
    );
    if !crate::policy::check_user_vpath(
        &state.config,
        &user,
        &upload_vpath,
        crate::policy::Perm::Write,
    ) {
        return Err((
            StatusCode::FORBIDDEN,
            format!("Policy denied write access on {}", upload_vpath),
        ));
    }

    let user_upload_dir = state.config.uploads_dir().join(&user.id);
    tokio::fs::create_dir_all(&user_upload_dir)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let mut device_asset_id: Option<String> = None;
    let mut device_id: Option<String> = None;
    let mut file_created_at: Option<String> = None;
    let mut is_favorite = false;
    let mut saved_path: Option<PathBuf> = None;
    let mut original_filename = String::from("upload.jpg");
    let mut uploaded_size: i64 = 0;
    let mut sha256_hex = String::new();
    let mut sha1_b64 = String::new();

    let started = std::time::Instant::now();
    loop {
        let next_res = multipart.next_field().await;
        let mut field = match next_res {
            Ok(Some(f)) => f,
            Ok(None) => break,
            Err(e) => {
                if let Some(ref p) = saved_path {
                    let _ = tokio::fs::remove_file(p).await;
                }
                warn!("Mobile upload multipart error ({}): {}", original_filename, e);
                return Err((StatusCode::BAD_REQUEST, e.to_string()));
            }
        };
        let name = field.name().unwrap_or("").to_string();
        match name.as_str() {
            "deviceAssetId" => {
                if let Ok(v) = field.text().await {
                    if !v.is_empty() {
                        device_asset_id = Some(v);
                    }
                }
            }
            "deviceId" => {
                if let Ok(v) = field.text().await {
                    if !v.is_empty() {
                        device_id = Some(v);
                    }
                }
            }
            "fileCreatedAt" => {
                if let Ok(v) = field.text().await {
                    if !v.is_empty() {
                        file_created_at = Some(v);
                    }
                }
            }
            "isFavorite" => {
                if let Ok(v) = field.text().await {
                    is_favorite = v == "true" || v == "1";
                }
            }
            "assetData" | "file" => {
                let raw_name = field
                    .file_name()
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| format!("mobile-{}.jpg", Uuid::new_v4()));
                let clean_name = PathBuf::from(&raw_name)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("mobile.jpg")
                    .to_string();
                original_filename = clean_name.clone();

                let ext = PathBuf::from(&clean_name)
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|s| s.to_ascii_lowercase())
                    .unwrap_or_else(|| "jpg".to_string());

                let dest_path = user_upload_dir.join(format!("{}.{}", Uuid::new_v4(), ext));
                let out_file = File::create(&dest_path)
                    .await
                    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
                // 256 KB buffer avoids thousands of tiny blocking write() syscalls on RPi microSD
                let mut writer = BufWriter::with_capacity(256 * 1024, out_file);

                // Compute SHA-256 & SHA-1 on the fly while streaming chunks to disk
                // so large 500MB+ videos return 201 Created immediately with zero re-read!
                let mut h256 = Sha256::new();
                let mut h1 = Sha1::new();
                let mut total: i64 = 0;
                loop {
                    match field.chunk().await {
                        Ok(Some(chunk)) => {
                            h256.update(&chunk);
                            h1.update(&chunk);
                            total += chunk.len() as i64;
                            if let Err(e) = writer.write_all(&chunk).await {
                                drop(writer);
                                let _ = tokio::fs::remove_file(&dest_path).await;
                                return Err((StatusCode::INTERNAL_SERVER_ERROR, e.to_string()));
                            }
                        }
                        Ok(None) => break,
                        Err(e) => {
                            drop(writer);
                            let _ = tokio::fs::remove_file(&dest_path).await;
                            warn!(
                                "Mobile upload stream aborted for {} after {:.1} MB ({:.1}s): {}",
                                original_filename,
                                total as f64 / (1024.0 * 1024.0),
                                started.elapsed().as_secs_f64(),
                                e
                            );
                            return Err((StatusCode::BAD_REQUEST, e.to_string()));
                        }
                    }
                }
                if let Err(e) = writer.flush().await {
                    drop(writer);
                    let _ = tokio::fs::remove_file(&dest_path).await;
                    return Err((StatusCode::INTERNAL_SERVER_ERROR, e.to_string()));
                }
                uploaded_size = total;
                sha256_hex = hex::encode(h256.finalize());
                sha1_b64 = bytes_to_base64(&h1.finalize());
                saved_path = Some(dest_path);
            }
            _ => {}
        }
    }

    let dest_path = saved_path.ok_or((StatusCode::BAD_REQUEST, "Missing assetData field".into()))?;
    if classify_media(&dest_path).is_none() {
        let _ = tokio::fs::remove_file(&dest_path).await;
        return Err((
            StatusCode::BAD_REQUEST,
            format!("Unsupported media type: {}", original_filename),
        ));
    }

    let db = state.db.clone();
    let uid = user.id.clone();
    let p = dest_path.clone();
    let fname = original_filename.clone();

    let ingested = tokio::task::spawn_blocking(move || {
        ingest_file_prehashed(
            &db,
            &uid,
            &p,
            &fname,
            "upload",
            device_asset_id,
            device_id,
            file_created_at,
            is_favorite,
            uploaded_size,
            sha256_hex,
            sha1_b64,
        )
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let elapsed = started.elapsed().as_secs_f64();
    let size_mb = uploaded_size as f64 / (1024.0 * 1024.0);

    match ingested {
        Ok(PrehashedIngest::Created(asset)) => {
            info!(
                "Mobile upload created: {} ({:.1} MB in {:.1}s, id={})",
                asset.filename, size_mb, elapsed, asset.id
            );
            // Generate thumbnail & video metadata asynchronously so mobile upload never times out
            let bg_db = state.db.clone();
            let bg_cfg = state.config.clone();
            let bg_sem = state.thumb_sem.clone();
            let bg_asset = asset.clone();
            tokio::spawn(async move {
                if let Ok(_permit) = bg_sem.acquire().await {
                    let _ = tokio::task::spawn_blocking(move || {
                        if bg_asset.media_type == "video" {
                            let vm = probe_video_meta(std::path::Path::new(&bg_asset.original_path));
                            let _ = bg_db.update_asset_dimensions_and_date(
                                &bg_asset.id,
                                vm.width,
                                vm.height,
                                vm.taken_at.as_deref(),
                            );
                        }
                        let _ = ensure_asset_thumbnail(&bg_db, &bg_cfg, &bg_asset);
                    })
                    .await;
                }
            });
            Ok((
                StatusCode::CREATED,
                Json(json!({ "id": asset.id, "status": "created" })),
            )
                .into_response())
        }
        Ok(PrehashedIngest::Duplicate(existing_id)) => {
            let _ = tokio::fs::remove_file(&dest_path).await;
            info!(
                "Mobile upload duplicate: {} ({:.1} MB in {:.1}s, existing_id={})",
                original_filename, size_mb, elapsed, existing_id
            );
            Ok((
                StatusCode::OK,
                Json(json!({ "id": existing_id, "status": "duplicate" })),
            )
                .into_response())
        }
        Err(e) => {
            let _ = tokio::fs::remove_file(&dest_path).await;
            Err((StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AssetsExistRequest {
    device_asset_ids: Vec<String>,
    device_id: String,
}

async fn assets_exist(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
    Json(req): Json<AssetsExistRequest>,
) -> impl IntoResponse {
    let existing = state
        .db
        .get_existing_device_asset_ids(&user.id, &req.device_id, &req.device_asset_ids)
        .unwrap_or_default();
    Json(json!({ "existingIds": existing }))
}

#[derive(Deserialize)]
struct BulkUploadCheckItem {
    id: String,
    #[allow(dead_code)]
    checksum: Option<String>,
}

#[derive(Deserialize)]
struct BulkUploadCheckRequest {
    assets: Vec<BulkUploadCheckItem>,
}

async fn bulk_upload_check(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
    Json(req): Json<BulkUploadCheckRequest>,
) -> impl IntoResponse {
    let results: Vec<Value> = req
        .assets
        .into_iter()
        .map(|a| {
            if let Some(ref csum) = a.checksum {
                if let Ok(Some(existing_id)) = state.db.find_asset_id_by_sha1(&user.id, csum) {
                    return json!({
                        "id": a.id,
                        "action": "reject",
                        "reason": "duplicate",
                        "assetId": existing_id
                    });
                }
            }
            json!({ "id": a.id, "action": "accept" })
        })
        .collect();
    Json(json!({ "results": results }))
}

async fn assets_by_device(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
    Path(device_id): Path<String>,
) -> impl IntoResponse {
    let ids = state
        .db
        .list_device_asset_ids(&user.id, &device_id)
        .unwrap_or_default();
    Json(ids)
}

async fn immich_get_asset(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, StatusCode> {
    let asset = state
        .db
        .get_asset_accessible(&id, &user.id)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::NOT_FOUND)?;
    let dmap = state.db.duration_map(&asset.user_id).unwrap_or_default();
    let dur = dmap.get(&asset.id).copied().unwrap_or(0);
    Ok(Json(asset_to_immich_dto(&asset, dur)))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SingleUpdateAssetReq {
    is_favorite: Option<bool>,
}

async fn immich_update_asset(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<SingleUpdateAssetReq>,
) -> Result<impl IntoResponse, StatusCode> {
    if let Some(fav) = req.is_favorite {
        let _ = state.db.set_favorite(&id, &user.id, fav);
    }
    let asset = state
        .db
        .get_asset_accessible(&id, &user.id)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::NOT_FOUND)?;
    let dmap = state.db.duration_map(&asset.user_id).unwrap_or_default();
    let dur = dmap.get(&asset.id).copied().unwrap_or(0);
    Ok(Json(asset_to_immich_dto(&asset, dur)))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BulkUpdateAssetsReq {
    ids: Vec<String>,
    is_favorite: Option<bool>,
}

async fn immich_bulk_update_assets(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
    Json(req): Json<BulkUpdateAssetsReq>,
) -> impl IntoResponse {
    if let Some(fav) = req.is_favorite {
        for id in req.ids {
            let _ = state.db.set_favorite(&id, &user.id, fav);
        }
    }
    StatusCode::NO_CONTENT
}

#[derive(Deserialize)]
struct BulkDeleteAssetsReq {
    ids: Vec<String>,
}

async fn immich_bulk_delete_assets(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
    Json(req): Json<BulkDeleteAssetsReq>,
) -> impl IntoResponse {
    for id in req.ids {
        if let Ok(Some(deleted)) = state.db.delete_asset(&id, &user.id) {
            if let Some(tp) = deleted.thumb_path {
                let _ = tokio::fs::remove_file(tp).await;
            }
            if deleted.source == "upload" {
                let _ = tokio::fs::remove_file(deleted.original_path).await;
            }
        }
    }
    StatusCode::NO_CONTENT
}

// Timeline v1 buckets
async fn timeline_buckets(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
) -> impl IntoResponse {
    let assets = state
        .db
        .list_assets(&user.id, false, None, None, None, 10000, 0)
        .unwrap_or_default();

    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for a in assets {
        let ym = if a.taken_at.len() >= 7 {
            format!("{}-01T00:00:00.000Z", &a.taken_at[..7])
        } else {
            "2026-01-01T00:00:00.000Z".to_string()
        };
        *counts.entry(ym).or_insert(0) += 1;
    }

    let buckets: Vec<Value> = counts
        .into_iter()
        .rev()
        .map(|(time_bucket, count)| json!({ "timeBucket": time_bucket, "count": count }))
        .collect();
    Json(buckets)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TimelineBucketQuery {
    time_bucket: String,
}

async fn timeline_bucket(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
    Query(q): Query<TimelineBucketQuery>,
) -> impl IntoResponse {
    let prefix = if q.time_bucket.len() >= 7 {
        &q.time_bucket[..7]
    } else {
        ""
    };
    let assets = state
        .db
        .list_assets(&user.id, false, None, None, None, 10000, 0)
        .unwrap_or_default();
    let dmap = state.db.duration_map(&user.id).unwrap_or_default();

    let mut id = Vec::new();
    let mut city = Vec::new();
    let mut country = Vec::new();
    let mut duration = Vec::new();
    let mut file_created_at = Vec::new();
    let mut is_favorite = Vec::new();
    let mut is_image = Vec::new();
    let mut is_trashed = Vec::new();
    let mut live_photo_video_id = Vec::new();
    let mut local_offset_hours = Vec::new();
    let mut owner_id = Vec::new();
    let mut projection_type = Vec::new();
    let mut ratio = Vec::new();
    let mut stack = Vec::new();
    let mut thumbhash = Vec::new();
    let mut visibility = Vec::new();

    for a in assets {
        if !prefix.is_empty() && !a.taken_at.starts_with(prefix) {
            continue;
        }
        let dur_ms_for_asset = dmap.get(&a.id).copied().unwrap_or(0);
        id.push(a.id);
        city.push(Value::Null);
        country.push(Value::Null);
        duration.push(if a.media_type == "video" {
            json!(fmt_duration_v1(dur_ms_for_asset))
        } else {
            Value::Null
        });
        file_created_at.push(a.taken_at);
        is_favorite.push(a.is_favorite);
        is_image.push(a.media_type == "image");
        is_trashed.push(false);
        live_photo_video_id.push(Value::Null);
        local_offset_hours.push(0);
        owner_id.push(a.user_id);
        projection_type.push(Value::Null);
        let r = match (a.width, a.height) {
            (Some(w), Some(h)) if h > 0 => (w as f64) / (h as f64),
            _ => 1.0,
        };
        ratio.push(r);
        stack.push(Value::Null);
        thumbhash.push(Value::Null);
        visibility.push("timeline");
    }

    Json(json!({
        "id": id,
        "city": city,
        "country": country,
        "duration": duration,
        "fileCreatedAt": file_created_at,
        "isFavorite": is_favorite,
        "isImage": is_image,
        "isTrashed": is_trashed,
        "livePhotoVideoId": live_photo_video_id,
        "localOffsetHours": local_offset_hours,
        "ownerId": owner_id,
        "projectionType": projection_type,
        "ratio": ratio,
        "stack": stack,
        "thumbhash": thumbhash,
        "visibility": visibility
    }))
}

// Immich v2 Sync Stream (JSON Lines)
#[derive(Deserialize)]
struct SyncStreamRequest {
    types: Option<Vec<String>>,
    #[serde(default)]
    reset: Option<bool>,
}

fn to_base64(input: &[u8]) -> String {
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

fn sha256_hex_to_immich_checksum(hex_str: &str) -> String {
    match hex::decode(hex_str) {
        Ok(bytes) if bytes.len() >= 20 => to_base64(&bytes[..20]),
        Ok(bytes) => to_base64(&bytes),
        Err(_) => to_base64(hex_str.as_bytes()),
    }
}

async fn sync_stream(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
    Json(req): Json<SyncStreamRequest>,
) -> Response {
    let requested = req.types.unwrap_or_default();
    info!("Sync stream requested types: {:?}", requested);
    let wants = |name: &str| requested.is_empty() || requested.iter().any(|t| t == name);

    let mut lines = String::new();

    if req.reset == Some(true) {
        let reset_ev = json!({
            "type": "SyncResetV1",
            "data": {},
            "ack": format!("reset-{}", user.id)
        });
        lines.push_str(&reset_ev.to_string());
        lines.push('\n');
    }

    let (has_profile, _profile_path, profile_changed_at) = user_profile_info(&user);

    if wants("AuthUsersV1") || wants("AuthUsersV2") {
        let ev_type = if wants("AuthUsersV2") {
            "AuthUserV2"
        } else {
            "AuthUserV1"
        };
        let ev = json!({
            "type": ev_type,
            "data": {
                "id": user.id,
                "email": user_email(&user),
                "name": user.username,
                "avatarColor": "primary",
                "profileChangedAt": profile_changed_at,
                "hasProfileImage": has_profile,
                "isAdmin": user.role == "admin",
                "deletedAt": Value::Null,
                "oauthId": "",
                "storageLabel": user.username,
                "quotaSizeInBytes": Value::Null,
                "quotaUsageInBytes": 0,
                "pinCode": Value::Null
            },
            "ack": format!("auth-user-{}", user.id)
        });
        lines.push_str(&ev.to_string());
        lines.push('\n');
    }

    let albums = state.db.list_albums(&user.id).unwrap_or_default();

    if wants("UsersV1") {
        // Emit current user plus all owners & members of albums accessible to this user
        // so Immich mobile's foreign keys (Album.ownerId, AlbumUser.userId, Asset.ownerId) succeed.
        let mut related_user_ids = std::collections::HashSet::new();
        related_user_ids.insert(user.id.clone());
        for al in &albums {
            related_user_ids.insert(al.user_id.clone());
            if let Ok(shared_users) = state.db.list_album_users(&al.id) {
                for (su, _) in shared_users {
                    related_user_ids.insert(su.id);
                }
            }
        }
        let all_users = state.db.list_users().unwrap_or_default();
        for u in all_users {
            if !related_user_ids.contains(&u.id) {
                continue;
            }
            let (u_has_profile, _, u_profile_changed_at) = user_profile_info(&u);
            let ev = json!({
                "type": "UserV1",
                "data": {
                    "id": u.id,
                    "email": user_email(&u),
                    "name": u.username,
                    "avatarColor": "primary",
                    "profileChangedAt": u_profile_changed_at,
                    "hasProfileImage": u_has_profile,
                    "deletedAt": Value::Null
                },
                "ack": format!("user-{}-{}", user.id, u.id)
            });
            lines.push_str(&ev.to_string());
            lines.push('\n');
        }
    }

    let want_own_assets = wants("AssetsV1") || wants("AssetsV2") || wants("AssetExifsV1");
    let want_album_assets = wants("AlbumAssetsV1") || wants("AlbumAssetsV2") || wants("AlbumAssetExifsV1");
    if want_own_assets || want_album_assets {
        let mut raw_assets = if want_own_assets {
            state
                .db
                .list_assets(&user.id, false, None, None, None, 10000, 0)
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        if want_album_assets {
            let shared_assets = state
                .db
                .list_shared_album_assets(&user.id)
                .unwrap_or_default();
            raw_assets.extend(shared_assets);
        }

        // Collect video duration map for all involved asset owners.
        let mut owner_ids = std::collections::HashSet::new();
        for a in &raw_assets {
            owner_ids.insert(a.user_id.clone());
        }
        let mut dmap = std::collections::HashMap::new();
        for oid in owner_ids {
            if let Ok(m) = state.db.duration_map(&oid) {
                dmap.extend(m);
            }
        }

        // Deduplicate by (owner_id, checksum) so Immich mobile's UNIQUE(owner_id, checksum) & FK(remote_exif_entity -> remote_asset_entity) never fail
        let mut seen_keys = std::collections::HashSet::new();
        let mut assets = Vec::with_capacity(raw_assets.len());
        for a in raw_assets {
            let csum = a
                .sha1_b64
                .clone()
                .unwrap_or_else(|| sha256_hex_to_immich_checksum(&a.sha256));
            if seen_keys.insert((a.user_id.clone(), csum)) {
                assets.push(a);
            }
        }

        if wants("AssetsV1") || wants("AssetsV2") || wants("AlbumAssetsV1") || wants("AlbumAssetsV2") {
            let is_v2 = wants("AssetsV2") || wants("AlbumAssetsV2");
            let ev_type = if is_v2 { "AssetV2" } else { "AssetV1" };
            for a in &assets {
                let real_ms = dmap.get(&a.id).copied().unwrap_or(0);
                let duration_val = if a.media_type == "video" {
                    if is_v2 {
                        // AssetV2 duration is integer MILLISECONDS (mobile: durationMs)
                        json!(real_ms)
                    } else {
                        json!(fmt_duration_v1(real_ms))
                    }
                } else {
                    Value::Null
                };
                let ev = json!({
                    "type": ev_type,
                    "data": {
                        "id": a.id,
                        "ownerId": a.user_id,
                        "originalFileName": a.filename,
                        "thumbhash": Value::Null,
                        "checksum": a.sha1_b64.clone().unwrap_or_else(|| sha256_hex_to_immich_checksum(&a.sha256)),
                        "fileCreatedAt": a.taken_at,
                        "fileModifiedAt": a.taken_at,
                        "createdAt": a.created_at,
                        "localDateTime": a.taken_at,
                        "duration": duration_val,
                        "type": if a.media_type == "video" { "VIDEO" } else { "IMAGE" },
                        "deletedAt": Value::Null,
                        "isFavorite": a.is_favorite,
                        "visibility": "timeline",
                        "livePhotoVideoId": Value::Null,
                        "stackId": Value::Null,
                        "libraryId": Value::Null,
                        "width": a.width,
                        "height": a.height,
                        "isEdited": false
                    },
                    "ack": format!("asset-{}-{}", user.id, a.id)
                });
                lines.push_str(&ev.to_string());
                lines.push('\n');
            }
        }

        if wants("AssetExifsV1") || wants("AlbumAssetExifsV1") {
            for a in &assets {
                let ev = json!({
                    "type": "AssetExifV1",
                    "data": {
                        "assetId": a.id,
                        "description": "",
                        "exifImageWidth": a.width,
                        "exifImageHeight": a.height,
                        "fileSizeInByte": a.file_size,
                        "orientation": "1",
                        "dateTimeOriginal": a.taken_at,
                        "modifyDate": a.taken_at,
                        "timeZone": "UTC",
                        "latitude": a.latitude,
                        "longitude": a.longitude,
                        "projectionType": Value::Null,
                        "city": Value::Null,
                        "state": Value::Null,
                        "country": Value::Null,
                        "make": a.camera_make,
                        "model": a.camera_model,
                        "lensModel": Value::Null,
                        "fNumber": Value::Null,
                        "focalLength": Value::Null,
                        "iso": Value::Null,
                        "exposureTime": Value::Null,
                        "profileDescription": Value::Null,
                        "rating": Value::Null,
                        "fps": Value::Null
                    },
                    "ack": format!("exif-{}-{}", user.id, a.id)
                });
                lines.push_str(&ev.to_string());
                lines.push('\n');
            }
        }
    }

    if wants("AlbumsV1") || wants("AlbumsV2") || wants("AlbumsV3") {
        let ev_type = if wants("AlbumsV3") {
            "AlbumV3"
        } else if wants("AlbumsV2") {
            "AlbumV2"
        } else {
            "AlbumV1"
        };
        for al in &albums {
            let shared_users = state.db.list_album_users(&al.id).unwrap_or_default();
            let updated_at = state.db.album_updated_at(&al.id, &al.created_at);
            let ev = json!({
                "type": ev_type,
                "data": {
                    "id": al.id,
                    "ownerId": al.user_id,
                    "name": al.name,
                    "description": "",
                    "createdAt": al.created_at,
                    "updatedAt": updated_at,
                    "thumbnailAssetId": al.cover_asset_id,
                    "isActivityEnabled": false,
                    "isPinned": false,
                    "order": "desc",
                    "shared": !shared_users.is_empty()
                },
                "ack": format!("album-{}-{}", user.id, al.id)
            });
            lines.push_str(&ev.to_string());
            lines.push('\n');
        }
    }

    if wants("AlbumUsersV1") {
        for al in &albums {
            // In Immich Sync v2+, AlbumV2/V3 has no ownerId column: ownership MUST be emitted
            // via AlbumUserV1 with role="owner", otherwise the mobile app hides the album!
            let ev_owner = json!({
                "type": "AlbumUserV1",
                "data": {
                    "albumId": al.id,
                    "userId": al.user_id,
                    "role": "owner"
                },
                "ack": format!("au-owner-{}-{}-{}", user.id, al.id, al.user_id)
            });
            lines.push_str(&ev_owner.to_string());
            lines.push('\n');

            if let Ok(shared_users) = state.db.list_album_users(&al.id) {
                for (su, role) in shared_users {
                    if su.id == al.user_id {
                        continue;
                    }
                    let ev_u = json!({
                        "type": "AlbumUserV1",
                        "data": {
                            "albumId": al.id,
                            "userId": su.id,
                            "role": role
                        },
                        "ack": format!("au-{}-{}-{}", user.id, al.id, su.id)
                    });
                    lines.push_str(&ev_u.to_string());
                    lines.push('\n');
                }
            }
        }
    }

    if wants("AlbumAssetsV1") || wants("AlbumToAssetsV1") {
        for al in &albums {
            if let Ok(aids) = state.db.list_album_asset_ids(&al.id) {
                for aid in aids {
                    let ev2 = json!({
                        "type": "AlbumToAssetV1",
                        "data": {
                            "albumId": al.id,
                            "assetId": aid
                        },
                        "ack": format!("aa-{}-{}-{}", user.id, al.id, aid)
                    });
                    lines.push_str(&ev2.to_string());
                    lines.push('\n');
                }
            }
        }
    }

    // Clean up legacy virtual "System Monitor" album/asset from mobile clients if previously synced.
    let del_al = json!({
        "type": "AlbumDeleteV1",
        "data": { "albumId": "00000000-0000-4000-8000-000000000001" },
        "ack": format!("del-sysmon-al-{}", user.id)
    });
    lines.push_str(&del_al.to_string());
    lines.push('\n');
    let del_as = json!({
        "type": "AssetDeleteV1",
        "data": { "assetId": "00000000-0000-4000-8000-000000000002" },
        "ack": format!("del-sysmon-as-{}", user.id)
    });
    lines.push_str(&del_as.to_string());
    lines.push('\n');

    let complete = json!({ "type": "SyncCompleteV1", "data": {}, "ack": format!("complete-{}", user.id) });
    lines.push_str(&complete.to_string());
    lines.push('\n');

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/jsonlines+json")
        .header(header::CACHE_CONTROL, "private, no-store")
        .header(header::VARY, "Authorization, Cookie")
        .body(Body::from(lines))
        .unwrap()
}

async fn immich_list_albums(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
) -> Response {
    let albums = state.db.list_albums(&user.id).unwrap_or_default();
    let all_users = state.db.list_users().unwrap_or_default();
    let out: Vec<Value> = albums
        .iter()
        .map(|al| {
            let owner = all_users
                .iter()
                .find(|u| u.id == al.user_id)
                .unwrap_or(&user);
            let shared_users = state.db.list_album_users(&al.id).unwrap_or_default();
            album_to_immich_dto_with_users(al, owner, &shared_users, vec![])
        })
        .collect();
    private_no_store(Value::Array(out))
}

async fn immich_get_album(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Response, StatusCode> {
    let albums = state
        .db
        .list_albums(&user.id)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let al = albums
        .into_iter()
        .find(|a| a.id == id)
        .ok_or(StatusCode::NOT_FOUND)?;
    let all_users = state.db.list_users().unwrap_or_default();
    let owner = all_users
        .iter()
        .find(|u| u.id == al.user_id)
        .unwrap_or(&user);
    let shared_users = state.db.list_album_users(&al.id).unwrap_or_default();
    let assets = state
        .db
        .list_assets(&user.id, false, None, None, Some(&id), 5000, 0)
        .unwrap_or_default();
    let mut owner_ids = std::collections::HashSet::new();
    for a in &assets {
        owner_ids.insert(a.user_id.clone());
    }
    let mut dmap = std::collections::HashMap::new();
    for oid in owner_ids {
        if let Ok(m) = state.db.duration_map(&oid) {
            dmap.extend(m);
        }
    }
    let asset_dtos: Vec<Value> = assets
        .iter()
        .map(|a| asset_to_immich_dto(a, dmap.get(&a.id).copied().unwrap_or(0)))
        .collect();
    Ok(private_no_store(album_to_immich_dto_with_users(
        &al,
        owner,
        &shared_users,
        asset_dtos,
    )))
}

#[derive(Deserialize)]
struct ImmichCreateAlbumRequest {
    #[serde(rename = "albumName")]
    album_name: String,
    #[serde(rename = "assetIds", default)]
    asset_ids: Vec<String>,
    #[serde(rename = "albumUsers", default)]
    album_users: Vec<ImmichAlbumUserEntry>,
}

async fn immich_create_album(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
    Json(req): Json<ImmichCreateAlbumRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let name = req.album_name.trim();
    if name.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "albumName required".into()));
    }
    let id = Uuid::new_v4().to_string();
    let al = state
        .db
        .create_album(&id, &user.id, name)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if !req.asset_ids.is_empty() {
        let _ = state.db.add_assets_to_album(&id, &user.id, &req.asset_ids);
    }
    if !req.album_users.is_empty() {
        let pairs: Vec<(String, String)> = req
            .album_users
            .into_iter()
            .map(|u| (u.user_id, u.role))
            .collect();
        let _ = state.db.add_album_users(&id, &user.id, &pairs);
    }
    let fresh = state
        .db
        .list_albums(&user.id)
        .ok()
        .and_then(|v| v.into_iter().find(|a| a.id == id))
        .unwrap_or(al);
    let shared_users = state.db.list_album_users(&fresh.id).unwrap_or_default();
    Ok((
        StatusCode::CREATED,
        Json(album_to_immich_dto_with_users(&fresh, &user, &shared_users, vec![])),
    ))
}

#[derive(Deserialize)]
struct ImmichUpdateAlbumRequest {
    #[serde(rename = "albumName")]
    album_name: Option<String>,
    #[allow(dead_code)]
    description: Option<String>,
    #[allow(dead_code)]
    #[serde(rename = "albumThumbnailAssetId")]
    album_thumbnail_asset_id: Option<String>,
    #[allow(dead_code)]
    #[serde(rename = "isActivityEnabled")]
    is_activity_enabled: Option<bool>,
    #[allow(dead_code)]
    order: Option<String>,
}

async fn immich_update_album(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<ImmichUpdateAlbumRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let al = if let Some(name) = req.album_name.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
        state
            .db
            .rename_album(&id, &user.id, &name)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
            .ok_or((StatusCode::NOT_FOUND, "Album not found".into()))?
    } else {
        state
            .db
            .list_albums(&user.id)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
            .into_iter()
            .find(|a| a.id == id)
            .ok_or((StatusCode::NOT_FOUND, "Album not found".into()))?
    };
    let shared_users = state.db.list_album_users(&al.id).unwrap_or_default();
    Ok(Json(album_to_immich_dto_with_users(&al, &user, &shared_users, vec![])))
}

async fn immich_delete_album(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, (StatusCode, String)> {
    let ok = state
        .db
        .delete_album(&id, &user.id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if ok {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err((StatusCode::NOT_FOUND, "Album not found".into()))
    }
}

#[derive(Deserialize)]
struct ImmichAlbumUserEntry {
    #[serde(rename = "userId")]
    user_id: String,
    #[serde(default = "default_album_role")]
    role: String,
}

fn default_album_role() -> String {
    "editor".to_string()
}

#[derive(Deserialize)]
struct ImmichAddAlbumUsersRequest {
    #[serde(rename = "albumUsers", default)]
    album_users: Vec<ImmichAlbumUserEntry>,
}

async fn immich_add_album_users(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<ImmichAddAlbumUsersRequest>,
) -> Result<Response, (StatusCode, String)> {
    let pairs: Vec<(String, String)> = req
        .album_users
        .into_iter()
        .map(|u| (u.user_id, u.role))
        .collect();
    let ok = state
        .db
        .add_album_users(&id, &user.id, &pairs)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if !ok {
        return Err((StatusCode::FORBIDDEN, "Only album owner can share".into()));
    }
    let al = state
        .db
        .list_albums(&user.id)
        .ok()
        .and_then(|v| v.into_iter().find(|a| a.id == id))
        .ok_or((StatusCode::NOT_FOUND, "Album not found".into()))?;
    let shared_users = state.db.list_album_users(&al.id).unwrap_or_default();
    Ok(private_no_store(album_to_immich_dto_with_users(
        &al,
        &user,
        &shared_users,
        vec![],
    )))
}

async fn immich_remove_album_user(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
    Path((id, target_user_id)): Path<(String, String)>,
) -> Result<StatusCode, (StatusCode, String)> {
    let target = if target_user_id == "me" {
        user.id.clone()
    } else {
        target_user_id
    };
    let ok = state
        .db
        .remove_album_user(&id, &user.id, &target)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if ok {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err((StatusCode::NOT_FOUND, "Album user not found".into()))
    }
}

#[derive(Deserialize)]
struct ImmichAlbumIdsRequest {
    ids: Vec<String>,
}

#[derive(Deserialize)]
struct ImmichAlbumsAddAssetsRequest {
    #[serde(rename = "albumIds", default)]
    album_ids: Vec<String>,
    #[serde(rename = "assetIds", default)]
    asset_ids: Vec<String>,
}

async fn immich_add_assets_to_albums(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
    Json(req): Json<ImmichAlbumsAddAssetsRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let mut total_added = 0usize;
    let mut last_err: Option<&'static str> = None;
    for aid in &req.album_ids {
        let results = state
            .db
            .add_assets_to_album_detailed(aid, &user.id, &req.asset_ids)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        for (_, status) in &results {
            if *status == "ok" {
                total_added += 1;
            } else if last_err.is_none() {
                last_err = Some(*status);
            }
        }
    }
    info!(
        "Immich PUT /api/albums/assets by {}: albums={} assets={} added={}",
        user.username,
        req.album_ids.len(),
        req.asset_ids.len(),
        total_added
    );
    if total_added > 0 || last_err.is_none() || last_err == Some("duplicate") {
        Ok(Json(json!({ "success": true })))
    } else {
        Ok(Json(json!({ "success": false, "error": last_err.unwrap_or("unknown") })))
    }
}

async fn immich_add_album_assets(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<ImmichAlbumIdsRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let results = state
        .db
        .add_assets_to_album_detailed(&id, &user.id, &req.ids)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let added = results.iter().filter(|(_, s)| *s == "ok").count();
    info!(
        "Immich PUT /api/albums/{}/assets by {}: requested={} added={} statuses={:?}",
        id,
        user.username,
        req.ids.len(),
        added,
        results
    );
    let out: Vec<Value> = results
        .into_iter()
        .map(|(aid, status)| {
            if status == "ok" {
                json!({ "id": aid, "success": true })
            } else {
                json!({ "id": aid, "success": false, "error": status })
            }
        })
        .collect();
    Ok(Json(out))
}

async fn immich_remove_album_assets(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<ImmichAlbumIdsRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let _ = state
        .db
        .remove_assets_from_album(&id, &user.id, &req.ids)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let out: Vec<Value> = req
        .ids
        .iter()
        .map(|aid| json!({ "id": aid, "success": true }))
        .collect();
    Ok(Json(out))
}

async fn upload_profile_image(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
    mut multipart: Multipart,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let profiles_dir = state.config.data_dir.join("profiles");
    tokio::fs::create_dir_all(&profiles_dir)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let dest_path = profiles_dir.join(format!("{}.jpg", user.id));
    let mut best_bytes: Vec<u8> = Vec::new();
    while let Some(mut field) = multipart
        .next_field()
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?
    {
        let mut buf = Vec::new();
        while let Ok(Some(chunk)) = field.chunk().await {
            buf.extend_from_slice(&chunk);
        }
        if buf.len() > best_bytes.len() && (field.file_name().is_some() || buf.len() > 64) {
            best_bytes = buf;
        }
    }
    if best_bytes.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "Missing image file".into()));
    }
    tokio::fs::write(&dest_path, &best_bytes)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    info!("Profile image saved for {}: {} bytes", user.username, best_bytes.len());
    let now = chrono::Utc::now().to_rfc3339();
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "userId": user.id,
            "profileImagePath": dest_path.to_string_lossy(),
            "profileChangedAt": now
        })),
    ))
}

async fn delete_profile_image(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
) -> impl IntoResponse {
    let dest_path = state.config.data_dir.join("profiles").join(format!("{}.jpg", user.id));
    let _ = tokio::fs::remove_file(dest_path).await;
    StatusCode::NO_CONTENT
}

async fn serve_profile_image(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Response, StatusCode> {
    let dest_path = state.config.data_dir.join("profiles").join(format!("{}.jpg", id));
    let file = File::open(&dest_path).await.map_err(|_| StatusCode::NOT_FOUND)?;
    let stream = tokio_util::io::ReaderStream::new(file);
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "image/jpeg")
        .header(header::CACHE_CONTROL, "public, max-age=3600")
        .body(Body::from_stream(stream))
        .unwrap())
}

async fn socketio_ws(ws: WebSocketUpgrade) -> impl IntoResponse {
    ws.on_upgrade(handle_socketio)
}

async fn handle_socketio(mut socket: WebSocket) {
    // Engine.IO v4 open handshake
    let open = r#"0{"sid":"immich-rs-ws","upgrades":[],"pingInterval":25000,"pingTimeout":20000,"maxPayload":1000000}"#;
    if socket.send(Message::Text(open.to_string())).await.is_err() {
        return;
    }

    let mut ping_interval = tokio::time::interval(std::time::Duration::from_secs(25));
    ping_interval.tick().await;

    loop {
        tokio::select! {
            _ = ping_interval.tick() => {
                // Engine.IO ping packet ("2")
                if socket.send(Message::Text("2".to_string())).await.is_err() {
                    break;
                }
            }
            msg = socket.recv() => {
                match msg {
                    Some(Ok(Message::Text(txt))) => {
                        if txt == "2" {
                            let _ = socket.send(Message::Text("3".to_string())).await;
                        } else if txt.starts_with("40") {
                            let _ = socket
                                .send(Message::Text(r#"40{"sid":"immich-rs-ns"}"#.to_string()))
                                .await;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    _ => {}
                }
            }
        }
    }
}

async fn empty_array() -> impl IntoResponse {
    Json(json!([]))
}

async fn empty_people() -> impl IntoResponse {
    Json(json!({
        "total": 0,
        "visible": 0,
        "hidden": 0,
        "hasNextPage": false,
        "people": []
    }))
}

// ============================================================================
// Folders View, Real Metadata Search, On-This-Day Memories & Album Activities
// ============================================================================

fn extract_asset_folder(a: &Asset) -> String {
    let p = std::path::Path::new(&a.original_path);
    let parent = p
        .parent()
        .map(|d| d.to_string_lossy().to_string())
        .unwrap_or_else(|| "/".to_string());
    // Strip user-id prefix from /mnt/zilog-fs/immich-rs/uploads/<uid>/...
    let marker = format!("/{}/", a.user_id);
    if let Some(idx) = parent.find(&marker) {
        let rel = &parent[idx + marker.len()..];
        if rel.is_empty() {
            return "/".to_string();
        }
        return format!("/{}", rel.trim_start_matches('/'));
    }
    if parent.is_empty() {
        "/".to_string()
    } else {
        parent
    }
}

async fn view_folder_unique_paths(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
) -> Response {
    let assets = state
        .db
        .list_assets(&user.id, false, None, None, None, 20000, 0)
        .unwrap_or_default();
    let mut paths: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for a in &assets {
        paths.insert(extract_asset_folder(a));
    }
    private_no_store(json!(paths.into_iter().collect::<Vec<_>>()))
}

#[derive(Deserialize)]
struct ViewFolderQuery {
    path: Option<String>,
}

async fn view_folder_assets(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
    Query(q): Query<ViewFolderQuery>,
) -> Response {
    let target = q.path.unwrap_or_else(|| "/".to_string());
    let norm_target = if target.is_empty() {
        "/".to_string()
    } else if target.starts_with('/') {
        target
    } else {
        format!("/{}", target)
    };
    let assets = state
        .db
        .list_assets(&user.id, false, None, None, None, 20000, 0)
        .unwrap_or_default();
    let dmap = state.db.duration_map(&user.id).unwrap_or_default();
    let out: Vec<Value> = assets
        .iter()
        .filter(|a| extract_asset_folder(a) == norm_target)
        .map(|a| asset_to_immich_dto(a, dmap.get(&a.id).copied().unwrap_or(0)))
        .collect();
    private_no_store(Value::Array(out))
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct SearchMetadataRequest {
    original_file_name: Option<String>,
    #[serde(rename = "type")]
    media_type: Option<String>,
    is_favorite: Option<bool>,
    make: Option<String>,
    model: Option<String>,
    taken_after: Option<String>,
    taken_before: Option<String>,
    order: Option<String>,
    page: Option<usize>,
    size: Option<usize>,
}

async fn immich_search_metadata(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
    Json(req): Json<SearchMetadataRequest>,
) -> Response {
    let page = req.page.unwrap_or(1).max(1);
    let size = req.size.unwrap_or(250).clamp(1, 1000);
    let mut assets = state
        .db
        .list_assets(&user.id, false, None, None, None, 20000, 0)
        .unwrap_or_default();

    if let Some(ref q) = req.original_file_name {
        let ql = q.trim().to_ascii_lowercase();
        if !ql.is_empty() {
            assets.retain(|a| a.filename.to_ascii_lowercase().contains(&ql));
        }
    }
    if let Some(ref t) = req.media_type {
        let tl = t.to_ascii_uppercase();
        if tl == "IMAGE" {
            assets.retain(|a| a.media_type == "image");
        } else if tl == "VIDEO" {
            assets.retain(|a| a.media_type == "video");
        }
    }
    if let Some(fav) = req.is_favorite {
        assets.retain(|a| a.is_favorite == fav);
    }
    if let Some(ref mk) = req.make {
        let mkl = mk.trim().to_ascii_lowercase();
        if !mkl.is_empty() {
            assets.retain(|a| {
                a.camera_make
                    .as_deref()
                    .map(|v| v.to_ascii_lowercase().contains(&mkl))
                    .unwrap_or(false)
            });
        }
    }
    if let Some(ref md) = req.model {
        let mdl = md.trim().to_ascii_lowercase();
        if !mdl.is_empty() {
            assets.retain(|a| {
                a.camera_model
                    .as_deref()
                    .map(|v| v.to_ascii_lowercase().contains(&mdl))
                    .unwrap_or(false)
            });
        }
    }
    if let Some(ref after) = req.taken_after {
        assets.retain(|a| a.taken_at.as_str() >= after.as_str());
    }
    if let Some(ref before) = req.taken_before {
        assets.retain(|a| a.taken_at.as_str() <= before.as_str());
    }
    if req.order.as_deref() == Some("asc") {
        assets.reverse();
    }

    let total = assets.len();
    let offset = (page - 1) * size;
    let slice = if offset < total {
        &assets[offset..(offset + size).min(total)]
    } else {
        &[]
    };
    let next_page = if offset + slice.len() < total {
        json!((page + 1).to_string())
    } else {
        Value::Null
    };
    let dmap = state.db.duration_map(&user.id).unwrap_or_default();
    let items: Vec<Value> = slice
        .iter()
        .map(|a| asset_to_immich_dto(a, dmap.get(&a.id).copied().unwrap_or(0)))
        .collect();

    private_no_store(json!({
        "albums": { "total": 0, "count": 0, "items": [], "facets": [] },
        "assets": {
            "total": total,
            "count": items.len(),
            "items": items,
            "facets": [],
            "nextPage": next_page
        }
    }))
}

#[derive(Deserialize)]
struct SearchSuggestionQuery {
    #[serde(rename = "type")]
    kind: Option<String>,
}

async fn immich_search_suggestions(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
    Query(q): Query<SearchSuggestionQuery>,
) -> Response {
    let kind = q.kind.unwrap_or_default();
    let assets = state
        .db
        .list_assets(&user.id, false, None, None, None, 20000, 0)
        .unwrap_or_default();
    let mut vals: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    match kind.as_str() {
        "camera-make" => {
            for a in &assets {
                if let Some(ref mk) = a.camera_make {
                    if !mk.trim().is_empty() {
                        vals.insert(mk.clone());
                    }
                }
            }
        }
        "camera-model" => {
            for a in &assets {
                if let Some(ref md) = a.camera_model {
                    if !md.trim().is_empty() {
                        vals.insert(md.clone());
                    }
                }
            }
        }
        _ => {}
    }
    private_no_store(json!(vals.into_iter().collect::<Vec<_>>()))
}

async fn immich_search_random(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
) -> Response {
    let assets = state
        .db
        .list_assets(&user.id, false, None, None, None, 500, 0)
        .unwrap_or_default();
    let dmap = state.db.duration_map(&user.id).unwrap_or_default();
    let step = (assets.len() / 24).max(1);
    let out: Vec<Value> = assets
        .iter()
        .step_by(step)
        .take(24)
        .map(|a| asset_to_immich_dto(a, dmap.get(&a.id).copied().unwrap_or(0)))
        .collect();
    private_no_store(Value::Array(out))
}

async fn immich_memories(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
) -> Response {
    let now = chrono::Utc::now();
    let cur_year: i32 = now.format("%Y").to_string().parse().unwrap_or(2026);
    let today_md = now.format("-%m-%d").to_string();
    let assets = state
        .db
        .list_assets(&user.id, false, None, None, None, 20000, 0)
        .unwrap_or_default();
    let dmap = state.db.duration_map(&user.id).unwrap_or_default();
    let mut by_year: BTreeMap<i32, Vec<Value>> = BTreeMap::new();
    for a in &assets {
        if a.taken_at.len() >= 10 && &a.taken_at[4..10] == today_md {
            if let Ok(yr) = a.taken_at[..4].parse::<i32>() {
                if yr < cur_year {
                    by_year
                        .entry(yr)
                        .or_default()
                        .push(asset_to_immich_dto(a, dmap.get(&a.id).copied().unwrap_or(0)));
                }
            }
        }
    }
    let now_iso = now.to_rfc3339();
    let memories: Vec<Value> = by_year
        .into_iter()
        .rev()
        .map(|(yr, items)| {
            let mut h = Sha256::new();
            h.update(format!("mem-{}-{}-{}", user.id, yr, today_md).as_bytes());
            let d = h.finalize();
            let mem_id = format!(
                "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-4{:01x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
                d[0], d[1], d[2], d[3], d[4], d[5], d[6] & 0x0f, d[7], (d[8] & 0x3f) | 0x80, d[9], d[10], d[11], d[12], d[13], d[14], d[15]
            );
            json!({
                "id": mem_id,
                "createdAt": now_iso,
                "updatedAt": now_iso,
                "ownerId": user.id,
                "type": "on_this_day",
                "data": { "year": yr },
                "isSaved": false,
                "memoryAt": now_iso,
                "seenAt": Value::Null,
                "assets": items
            })
        })
        .collect();
    private_no_store(Value::Array(memories))
}

#[derive(Deserialize)]
struct ActivityQuery {
    #[serde(rename = "albumId")]
    album_id: String,
    #[serde(rename = "assetId")]
    asset_id: Option<String>,
}

#[derive(Deserialize)]
struct CreateActivityRequest {
    #[serde(rename = "albumId")]
    album_id: String,
    #[serde(rename = "assetId")]
    asset_id: Option<String>,
    comment: Option<String>,
    #[serde(rename = "type")]
    kind: String,
}

async fn immich_list_activities(
    AuthUser(_user): AuthUser,
    State(state): State<AppState>,
    Query(q): Query<ActivityQuery>,
) -> Response {
    let key = format!("album_activities:{}", q.album_id);
    let mut list: Vec<Value> = state
        .db
        .get_setting(&key)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    if let Some(ref aid) = q.asset_id {
        list.retain(|v| v.get("assetId").and_then(|x| x.as_str()) == Some(aid.as_str()));
    }
    private_no_store(Value::Array(list))
}

async fn immich_activity_stats(
    AuthUser(_user): AuthUser,
    State(state): State<AppState>,
    Query(q): Query<ActivityQuery>,
) -> Response {
    let key = format!("album_activities:{}", q.album_id);
    let list: Vec<Value> = state
        .db
        .get_setting(&key)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    let comments = list
        .iter()
        .filter(|v| {
            let match_asset = q
                .asset_id
                .as_deref()
                .map(|aid| v.get("assetId").and_then(|x| x.as_str()) == Some(aid))
                .unwrap_or(true);
            match_asset && v.get("type").and_then(|x| x.as_str()) == Some("comment")
        })
        .count();
    let likes = list
        .iter()
        .filter(|v| {
            let match_asset = q
                .asset_id
                .as_deref()
                .map(|aid| v.get("assetId").and_then(|x| x.as_str()) == Some(aid))
                .unwrap_or(true);
            match_asset && v.get("type").and_then(|x| x.as_str()) == Some("like")
        })
        .count();
    private_no_store(json!({ "comments": comments, "likes": likes }))
}

async fn immich_create_activity(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
    Json(req): Json<CreateActivityRequest>,
) -> Result<Response, (StatusCode, String)> {
    let key = format!("album_activities:{}", req.album_id);
    let mut list: Vec<Value> = state
        .db
        .get_setting(&key)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    let item = json!({
        "id": Uuid::new_v4().to_string(),
        "createdAt": chrono::Utc::now().to_rfc3339(),
        "type": req.kind,
        "comment": req.comment,
        "assetId": req.asset_id,
        "user": user_to_immich_dto(&user)
    });
    list.push(item.clone());
    if let Ok(raw) = serde_json::to_string(&list) {
        let _ = state.db.set_setting(&key, &raw);
    }
    Ok(Response::builder()
        .status(StatusCode::CREATED)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(item.to_string()))
        .unwrap())
}

async fn immich_delete_activity(
    AuthUser(_user): AuthUser,
    State(_state): State<AppState>,
    Path(_id): Path<String>,
) -> StatusCode {
    StatusCode::NO_CONTENT
}

async fn no_content() -> StatusCode {
    StatusCode::NO_CONTENT
}

async fn not_found_json() -> impl IntoResponse {
    (StatusCode::NOT_FOUND, Json(json!({ "statusCode": 404 })))
}
