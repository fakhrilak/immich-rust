use axum::{
    body::Body,
    extract::{DefaultBodyLimit, Multipart, Path, Query, State},
    http::{header, HeaderMap, HeaderValue, Request, StatusCode},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{delete, get, post},
    Json, Router,
};
use tracing::info;
use chrono::{Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::PathBuf;
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio_util::io::ReaderStream;
use tower_http::cors::CorsLayer;
use uuid::Uuid;

use crate::auth::{
    extract_token_from_parts, generate_session_token, hash_password, verify_password, AuthUser,
    IMMICH_COOKIE_NAME, SESSION_COOKIE_NAME,
};
use crate::immich_compat::{api_fallback, compat_router};
use crate::media::{classify_media, ensure_asset_thumbnail, ingest_file, scan_library_sync};
use crate::AppState;

const INDEX_HTML: &str = include_str!("../web/index.html");
const APP_JS: &str = include_str!("../web/app.js");
const STYLES_CSS: &str = include_str!("../web/styles.css");
const MANIFEST_JSON: &str = include_str!("../web/manifest.json");
const LOGO_192: &[u8] = include_bytes!("../web/logo-192.png");
const LOGO_512: &[u8] = include_bytes!("../web/logo-512.png");
const APPLE_ICON: &[u8] = include_bytes!("../web/apple-touch-icon.png");
const FAVICON: &[u8] = include_bytes!("../web/favicon.png");

fn png_response(bytes: &'static [u8]) -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "image/png")
        .header(header::CACHE_CONTROL, "public, max-age=86400")
        .body(Body::from(bytes))
        .unwrap()
}

async fn serve_logo_192() -> Response { png_response(LOGO_192) }
async fn serve_logo_512() -> Response { png_response(LOGO_512) }
async fn serve_apple_icon() -> Response { png_response(APPLE_ICON) }
async fn serve_favicon() -> Response { png_response(FAVICON) }

pub fn build_router(state: AppState) -> Router {
    let max_bytes = state.config.max_upload_mb * 1024 * 1024;

    Router::new()
        // Static embedded web UI
        .route("/", get(serve_index))
        .route("/app.js", get(serve_js))
        .route("/styles.css", get(serve_css))
        .route("/manifest.json", get(serve_manifest))
        .route("/logo-192.png", get(serve_logo_192))
        .route("/logo-512.png", get(serve_logo_512))
        .route("/apple-touch-icon.png", get(serve_apple_icon))
        .route("/apple-touch-icon-precomposed.png", get(serve_apple_icon))
        .route("/favicon.png", get(serve_favicon))
        .route("/favicon.ico", get(serve_favicon))
        // Public health & auth
        .route("/api/health", get(health))
        .route("/api/auth/setup", post(setup_admin))
        .route("/api/auth/login", post(login))
        .route("/api/auth/logout", post(logout))
        .route("/api/auth/me", get(me))
        .route("/api/auth/register", post(register_user))
        .route("/api/web/users", get(list_users))
        // Assets & Timeline (Web UI)
        .route("/api/web/assets", get(list_assets))
        .route(
            "/api/assets/upload",
            post(upload_assets).layer(DefaultBodyLimit::max(max_bytes)),
        )
        .route("/api/assets/:id/thumb", get(serve_thumb))
        .route("/api/assets/:id/original", get(serve_original))
        .route("/api/assets/:id/favorite", post(toggle_favorite))
        .route("/api/web/assets/:id", delete(delete_asset))
        // Stats & Local Folder Scan
        .route("/api/stats", get(get_stats))
        .route("/api/scan", post(trigger_scan))
        // Albums (Web UI)
        .route("/api/web/albums", get(list_albums).post(create_album))
        .route("/api/web/albums/:id/assets", post(add_album_assets))
        .route("/api/web/albums/:id", delete(delete_album))
        // Official Immich Mobile App API compatibility layer
        .merge(compat_router(&state))
        .fallback(api_fallback)
        .layer(middleware::from_fn(log_requests))
        .layer(CorsLayer::permissive())
        .layer(middleware::from_fn_with_state(state.clone(), webdav_intercept))
        .with_state(state)
}

async fn webdav_intercept(
    State(state): State<AppState>,
    req: Request<Body>,
    next: Next,
) -> Response {
    let path = req.uri().path();
    if path == "/dav" || path.starts_with("/dav/") {
        return crate::webdav::handle_webdav(State(state), req).await;
    }
    next.run(req).await
}

async fn log_requests(req: Request<Body>, next: Next) -> Response {
    let method = req.method().clone();
    let uri = req.uri().clone();
    let resp = next.run(req).await;
    let status = resp.status();
    if uri.path().starts_with("/api/") && !uri.path().ends_with("/thumb") {
        info!("HTTP {} {} -> {}", method, uri, status.as_u16());
    }
    resp
}

async fn serve_index() -> Html<&'static str> {
    Html(INDEX_HTML)
}

async fn serve_js() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "application/javascript; charset=utf-8")],
        APP_JS,
    )
}

async fn serve_css() -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "text/css; charset=utf-8")], STYLES_CSS)
}

async fn serve_manifest() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "application/manifest+json")],
        MANIFEST_JSON,
    )
}

async fn health(State(state): State<AppState>) -> impl IntoResponse {
    let count = state.db.user_count().unwrap_or(0);
    Json(json!({
        "status": "ok",
        "version": env!("CARGO_PKG_VERSION"),
        "needs_setup": count == 0,
        "library_dir": state.config.library_dir.to_string_lossy()
    }))
}

#[derive(Deserialize)]
struct AuthRequest {
    username: Option<String>,
    email: Option<String>,
    password: String,
}

impl AuthRequest {
    fn identifier(&self) -> &str {
        self.username
            .as_deref()
            .or(self.email.as_deref())
            .unwrap_or("")
            .trim()
    }
}

#[derive(Deserialize)]
struct RegisterRequest {
    username: String,
    password: String,
    role: Option<String>,
}

fn build_session_cookie(token: &str, max_age_secs: i64) -> HeaderValue {
    HeaderValue::from_str(&format!(
        "{}={}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}",
        SESSION_COOKIE_NAME, token, max_age_secs
    ))
    .unwrap()
}

async fn setup_admin(
    State(state): State<AppState>,
    Json(req): Json<AuthRequest>,
) -> Result<Response, (StatusCode, String)> {
    let count = state
        .db
        .user_count()
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if count > 0 {
        return Err((StatusCode::BAD_REQUEST, "Setup already completed".into()));
    }

    let username = req.identifier();
    if username.len() < 2 || req.password.len() < 4 {
        return Err((
            StatusCode::BAD_REQUEST,
            "Username min 2 chars, password min 4 chars".into(),
        ));
    }

    let pw = req.password.clone();
    let hash = tokio::task::spawn_blocking(move || hash_password(&pw))
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let uid = Uuid::new_v4().to_string();
    let user = state
        .db
        .create_user(&uid, username, &hash, "admin")
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;

    let token = generate_session_token();
    let expires = (Utc::now() + Duration::days(30)).to_rfc3339();
    state
        .db
        .create_session(&token, &user.id, &expires)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let mut resp = Json(json!({ "user": user, "token": token })).into_response();
    resp.headers_mut()
        .insert(header::SET_COOKIE, build_session_cookie(&token, 30 * 86400));
    Ok(resp)
}

async fn login(
    State(state): State<AppState>,
    Json(req): Json<AuthRequest>,
) -> Result<Response, (StatusCode, String)> {
    let ident = req.identifier();
    let mut found = state
        .db
        .find_user_for_login(ident)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    // Allow Immich mobile app email format (e.g. "admin@local.lan") to match username "admin"
    if found.is_none() {
        if let Some((prefix, _)) = ident.split_once('@') {
            found = state
                .db
                .find_user_for_login(prefix)
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        }
    }

    let (user, hash) = match found {
        Some(v) => v,
        None => return Err((StatusCode::UNAUTHORIZED, "Invalid username or password".into())),
    };

    let pw = req.password.clone();
    let valid = tokio::task::spawn_blocking(move || verify_password(&pw, &hash))
        .await
        .unwrap_or(false);

    if !valid {
        return Err((StatusCode::UNAUTHORIZED, "Invalid username or password".into()));
    }

    let token = generate_session_token();
    let expires = (Utc::now() + Duration::days(30)).to_rfc3339();
    state
        .db
        .create_session(&token, &user.id, &expires)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let email_str = if user.username.contains('@') {
        user.username.clone()
    } else {
        format!("{}@immich.local", user.username)
    };

    let mut resp = Json(json!({
        "accessToken": token,
        "userId": user.id,
        "userEmail": email_str,
        "name": user.username,
        "isAdmin": user.role == "admin",
        "profileImagePath": "",
        "shouldChangePassword": false,
        "isOnboarded": true,
        "profileChangedAt": user.created_at,
        "user": user,
        "token": token
    }))
    .into_response();
    resp.headers_mut()
        .append(header::SET_COOKIE, build_session_cookie(&token, 30 * 86400));
    resp.headers_mut().append(
        header::SET_COOKIE,
        HeaderValue::from_str(&format!(
            "{}={}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}",
            IMMICH_COOKIE_NAME,
            token,
            30 * 86400
        ))
        .unwrap(),
    );
    Ok(resp)
}

async fn logout(State(state): State<AppState>, req: axum::http::Request<Body>) -> impl IntoResponse {
    let (parts, _) = req.into_parts();
    if let Some(tok) = extract_token_from_parts(&parts) {
        let _ = state.db.delete_session(&tok);
    }
    let mut resp = Json(json!({ "successful": true, "redirectUri": "/auth/login", "ok": true })).into_response();
    resp.headers_mut()
        .append(header::SET_COOKIE, build_session_cookie("", 0));
    resp.headers_mut().append(
        header::SET_COOKIE,
        HeaderValue::from_str(&format!(
            "{}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0",
            IMMICH_COOKIE_NAME
        ))
        .unwrap(),
    );
    resp
}

async fn me(AuthUser(user): AuthUser) -> impl IntoResponse {
    Json(json!({ "user": user }))
}

async fn register_user(
    AuthUser(admin): AuthUser,
    State(state): State<AppState>,
    Json(req): Json<RegisterRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    if admin.role != "admin" {
        return Err((StatusCode::FORBIDDEN, "Admin access required".into()));
    }
    let username = req.username.trim();
    if username.len() < 2 || req.password.len() < 4 {
        return Err((
            StatusCode::BAD_REQUEST,
            "Username min 2 chars, password min 4 chars".into(),
        ));
    }
    let role = match req.role.as_deref() {
        Some("admin") => "admin",
        _ => "user",
    };

    let pw = req.password.clone();
    let hash = tokio::task::spawn_blocking(move || hash_password(&pw))
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let uid = Uuid::new_v4().to_string();
    let user = state
        .db
        .create_user(&uid, username, &hash, role)
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("User exists or invalid: {}", e)))?;

    Ok(Json(json!({ "user": user })))
}

async fn list_users(
    AuthUser(admin): AuthUser,
    State(state): State<AppState>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    if admin.role != "admin" {
        return Err((StatusCode::FORBIDDEN, "Admin access required".into()));
    }
    let users = state
        .db
        .list_users()
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({ "users": users })))
}

#[derive(Deserialize)]
struct AssetQuery {
    favorite: Option<bool>,
    media_type: Option<String>,
    search: Option<String>,
    album_id: Option<String>,
    limit: Option<i64>,
    offset: Option<i64>,
}

async fn list_assets(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
    Query(q): Query<AssetQuery>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let limit = q.limit.unwrap_or(200).clamp(1, 1000);
    let offset = q.offset.unwrap_or(0).max(0);
    let assets = state
        .db
        .list_assets(
            &user.id,
            q.favorite.unwrap_or(false),
            q.media_type.as_deref(),
            q.search.as_deref(),
            q.album_id.as_deref(),
            limit,
            offset,
        )
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let dmap = state.db.duration_map(&user.id).unwrap_or_default();
    let mut arr = serde_json::to_value(&assets).unwrap_or_else(|_| json!([]));
    if let Some(items) = arr.as_array_mut() {
        for it in items.iter_mut() {
            let ms = it
                .get("id")
                .and_then(|v| v.as_str())
                .and_then(|id| dmap.get(id).copied());
            if let Some(ms) = ms {
                it["duration_ms"] = json!(ms);
            }
        }
    }

    Ok(Json(json!({ "assets": arr })))
}

#[derive(Serialize)]
struct UploadResult {
    uploaded: usize,
    duplicates: usize,
    errors: Vec<String>,
}

async fn upload_assets(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
    mut multipart: Multipart,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let mut result = UploadResult {
        uploaded: 0,
        duplicates: 0,
        errors: Vec::new(),
    };

    let user_upload_dir = state.config.uploads_dir().join(&user.id);
    tokio::fs::create_dir_all(&user_upload_dir)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    while let Some(mut field) = multipart
        .next_field()
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?
    {
        let raw_name = field
            .file_name()
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("upload-{}.bin", Uuid::new_v4()));

        let clean_name = PathBuf::from(&raw_name)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file.bin")
            .to_string();

        let ext = PathBuf::from(&clean_name)
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();

        let dest_name = if ext.is_empty() {
            Uuid::new_v4().to_string()
        } else {
            format!("{}.{}", Uuid::new_v4(), ext)
        };
        let dest_path = user_upload_dir.join(&dest_name);

        if classify_media(&dest_path).is_none() {
            result
                .errors
                .push(format!("{}: unsupported file type", clean_name));
            continue;
        }

        // Stream directly to disk to keep RAM minimal on RPi 3B
        let mut out_file = File::create(&dest_path)
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

        let mut write_err = None;
        while let Ok(Some(chunk)) = field.chunk().await {
            if let Err(e) = out_file.write_all(&chunk).await {
                write_err = Some(e);
                break;
            }
        }
        let _ = out_file.flush().await;
        drop(out_file);

        if let Some(e) = write_err {
            let _ = tokio::fs::remove_file(&dest_path).await;
            result.errors.push(format!("{}: {}", clean_name, e));
            continue;
        }

        let db = state.db.clone();
        let cfg = state.config.clone();
        let uid = user.id.clone();
        let p = dest_path.clone();
        let fname = clean_name.clone();

        let ingested = tokio::task::spawn_blocking(move || {
            ingest_file(&db, &cfg, &uid, &p, &fname, "upload")
        })
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

        match ingested {
            Ok(Some(_)) => result.uploaded += 1,
            Ok(None) => {
                // Duplicate photo: remove redundant uploaded file
                let _ = tokio::fs::remove_file(&dest_path).await;
                result.duplicates += 1;
            }
            Err(e) => {
                let _ = tokio::fs::remove_file(&dest_path).await;
                result.errors.push(format!("{}: {}", clean_name, e));
            }
        }
    }

    Ok(Json(result))
}

pub async fn serve_thumb(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Response, (StatusCode, &'static str)> {
    let asset = state
        .db
        .get_asset(&id, &user.id)
        .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "DB error"))?
        .ok_or((StatusCode::NOT_FOUND, "Asset not found"))?;

    let path = match asset.thumb_path.as_ref().filter(|p| std::path::Path::new(p).exists()) {
        Some(p) => p.clone(),
        None => {
            let _permit = state
                .thumb_sem
                .acquire()
                .await
                .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "Semaphore error"))?;
            let db = state.db.clone();
            let cfg = state.config.clone();
            let a = asset.clone();
            tokio::task::spawn_blocking(move || ensure_asset_thumbnail(&db, &cfg, &a))
                .await
                .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "Thumb task failed"))?
                .ok_or((StatusCode::NOT_FOUND, "No thumbnail"))?
        }
    };

    let file = File::open(&path)
        .await
        .map_err(|_| (StatusCode::NOT_FOUND, "Thumbnail missing"))?;
    let stream = ReaderStream::new(file);
    let body = Body::from_stream(stream);

    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "image/jpeg")
        .header(header::CACHE_CONTROL, "public, max-age=31536000, immutable")
        .body(body)
        .unwrap())
}

pub async fn serve_original(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, (StatusCode, &'static str)> {
    let asset = state
        .db
        .get_asset(&id, &user.id)
        .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "DB error"))?
        .ok_or((StatusCode::NOT_FOUND, "Asset not found"))?;

    let mut file = File::open(&asset.original_path)
        .await
        .map_err(|_| (StatusCode::NOT_FOUND, "File missing on disk"))?;
    let meta = file
        .metadata()
        .await
        .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "Metadata error"))?;
    let total_size = meta.len();

    // Serve .mov as video/mp4 so Chrome/Edge/Firefox can play H.264/HEVC QuickTime inline
    let content_type = if asset.mime_type == "video/quicktime" {
        "video/mp4".to_string()
    } else {
        asset.mime_type.clone()
    };

    if let Some(range_header) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
        if let Some(spec) = range_header.strip_prefix("bytes=") {
            let mut parts = spec.split('-');
            let start: u64 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
            let end: u64 = parts
                .next()
                .and_then(|s| if s.is_empty() { None } else { s.parse().ok() })
                .unwrap_or_else(|| total_size.saturating_sub(1))
                .min(total_size.saturating_sub(1));

            if start <= end && start < total_size {
                let len = end - start + 1;
                file.seek(std::io::SeekFrom::Start(start))
                    .await
                    .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "Seek error"))?;
                let limited = file.take(len);
                let stream = ReaderStream::new(limited);
                return Ok(Response::builder()
                    .status(StatusCode::PARTIAL_CONTENT)
                    .header(header::CONTENT_TYPE, content_type)
                    .header(header::ACCEPT_RANGES, "bytes")
                    .header(header::CONTENT_LENGTH, len.to_string())
                    .header(
                        header::CONTENT_RANGE,
                        format!("bytes {}-{}/{}", start, end, total_size),
                    )
                    .body(Body::from_stream(stream))
                    .unwrap());
            }
        }
    }

    let stream = ReaderStream::new(file);
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, total_size.to_string())
        .header(header::CACHE_CONTROL, "private, max-age=86400")
        .body(Body::from_stream(stream))
        .unwrap())
}

async fn toggle_favorite(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let next = state
        .db
        .toggle_favorite(&id, &user.id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or((StatusCode::NOT_FOUND, "Asset not found".into()))?;
    Ok(Json(json!({ "is_favorite": next })))
}

async fn delete_asset(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let deleted = state
        .db
        .delete_asset(&id, &user.id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or((StatusCode::NOT_FOUND, "Asset not found".into()))?;

    if let Some(tp) = deleted.thumb_path {
        let _ = tokio::fs::remove_file(tp).await;
    }
    // Only delete original file from disk if it was uploaded via web (never delete user's scanned local folder files)
    if deleted.source == "upload" {
        let _ = tokio::fs::remove_file(deleted.original_path).await;
    }
    Ok(Json(json!({ "deleted": true })))
}

pub fn read_linux_system_stats() -> (u64, u64, u64, Option<f32>, Option<f32>) {
    let mut app_rss_bytes = 0u64;
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("VmRSS:") {
                if let Some(kb_str) = rest.split_whitespace().next() {
                    if let Ok(kb) = kb_str.parse::<u64>() {
                        app_rss_bytes = kb * 1024;
                    }
                }
                break;
            }
        }
    }

    let mut mem_total = 0u64;
    let mut mem_avail = 0u64;
    if let Ok(meminfo) = std::fs::read_to_string("/proc/meminfo") {
        for line in meminfo.lines() {
            if let Some(rest) = line.strip_prefix("MemTotal:") {
                if let Some(kb_str) = rest.split_whitespace().next() {
                    mem_total = kb_str.parse::<u64>().unwrap_or(0) * 1024;
                }
            } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
                if let Some(kb_str) = rest.split_whitespace().next() {
                    mem_avail = kb_str.parse::<u64>().unwrap_or(0) * 1024;
                }
            }
        }
    }

    let cpu_temp_c = std::fs::read_to_string("/sys/class/thermal/thermal_zone0/temp")
        .ok()
        .and_then(|s| s.trim().parse::<f32>().ok())
        .map(|mc| (mc / 100.0).round() / 10.0);

    let cores = std::thread::available_parallelism()
        .map(|n| n.get() as f32)
        .unwrap_or(4.0);
    let cpu_usage_pct = std::fs::read_to_string("/proc/loadavg")
        .ok()
        .and_then(|s| s.split_whitespace().next()?.parse::<f32>().ok())
        .map(|load1| ((load1 / cores) * 100.0).clamp(0.0, 100.0).round());

    (app_rss_bytes, mem_total, mem_avail, cpu_temp_c, cpu_usage_pct)
}

async fn get_stats(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let stats = state
        .db
        .get_stats(&user.id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let (app_rss_bytes, sys_mem_total_bytes, sys_mem_available_bytes, cpu_temp_c, cpu_usage_pct) =
        read_linux_system_stats();
    let sys_mem_used_bytes = sys_mem_total_bytes.saturating_sub(sys_mem_available_bytes);
    Ok(Json(json!({
        "total_assets": stats.total_assets,
        "total_images": stats.total_images,
        "total_videos": stats.total_videos,
        "total_bytes": stats.total_bytes,
        "app_rss_bytes": app_rss_bytes,
        "sys_mem_total_bytes": sys_mem_total_bytes,
        "sys_mem_used_bytes": sys_mem_used_bytes,
        "sys_mem_available_bytes": sys_mem_available_bytes,
        "cpu_temp_c": cpu_temp_c,
        "cpu_usage_pct": cpu_usage_pct
    })))
}

async fn trigger_scan(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let _guard = state
        .scan_lock
        .try_lock()
        .map_err(|_| (StatusCode::CONFLICT, "Scan already in progress".into()))?;

    let db = state.db.clone();
    let cfg = state.config.clone();
    let uid = user.id.clone();

    let report = tokio::task::spawn_blocking(move || scan_library_sync(&db, &cfg, &uid))
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(report))
}

#[derive(Deserialize)]
struct CreateAlbumRequest {
    name: String,
}

#[derive(Deserialize)]
struct AddAlbumAssetsRequest {
    asset_ids: Vec<String>,
}

async fn list_albums(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let albums = state
        .db
        .list_albums(&user.id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({ "albums": albums })))
}

async fn create_album(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
    Json(req): Json<CreateAlbumRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let name = req.name.trim();
    if name.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "Album name required".into()));
    }
    let id = Uuid::new_v4().to_string();
    let album = state
        .db
        .create_album(&id, &user.id, name)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({ "album": album })))
}

async fn add_album_assets(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
    Path(album_id): Path<String>,
    Json(req): Json<AddAlbumAssetsRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let added = state
        .db
        .add_assets_to_album(&album_id, &user.id, &req.asset_ids)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({ "added": added })))
}

async fn delete_album(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
    Path(album_id): Path<String>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let deleted = state
        .db
        .delete_album(&album_id, &user.id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({ "deleted": deleted })))
}
