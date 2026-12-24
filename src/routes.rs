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
        .route("/videos", get(serve_index))
        .route("/sync", get(serve_index))
        .route("/favorites", get(serve_index))
        .route("/albums", get(serve_index))
        .route("/library", get(serve_index))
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
        .route("/api/policy/check", get(check_policy_endpoint))
        // iPhone USB Direct Import (copies to ftp/<user>/ -> auto-sorts into Photos/ & Videos/)
        .route("/api/iphone/status", get(crate::iphone::iphone_status))
        .route("/api/iphone/pair", post(crate::iphone::iphone_pair))
        .route("/api/iphone/import", post(crate::iphone::iphone_start_import))
        .route("/api/iphone/remember", post(crate::iphone::iphone_remember))
        .route(
            "/api/iphone/remember/:udid",
            delete(crate::iphone::iphone_forget),
        )
        .route("/api/iphone/jobs/:id", get(crate::iphone::iphone_job_status))
        .route(
            "/api/iphone/jobs/:id/cancel",
            post(crate::iphone::iphone_job_cancel),
        )
        // Albums (Web UI)
        .route("/api/web/albums", get(list_albums).post(create_album))
        .route(
            "/api/web/albums/:id/assets",
            post(add_album_assets).delete(remove_album_assets),
        )
        .route(
            "/api/web/albums/:id",
            axum::routing::patch(rename_album_handler).delete(delete_album),
        )
        // Blog / Shared Notes (public reader + authenticated share API + integrated .zilog-notes)
        .route("/blog", get(serve_blog_index))
        .route("/blog/:id", get(serve_blog_post))
        .route("/api/blog", get(api_list_blog_posts))
        .route("/api/blog/notes", get(api_list_integrated_notes))
        .route("/api/blog/dav-asset/*path", get(api_get_dav_asset))
        .route(
            "/api/blog/share",
            post(api_share_blog_post).layer(DefaultBodyLimit::max(50 * 1024 * 1024)),
        )
        .route("/api/blog/:id", get(api_get_blog_post).delete(api_delete_blog_post))
        .route("/api/blog/:id/assets/:filename", get(api_get_blog_asset))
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
        "storage_mode": state.config.storage_mode.as_str(),
        "tls_enabled": state.config.tls_enabled,
        "enforce_zilog_policies": state.config.enforce_zilog_policies,
        "zilog_policies_path": state.config.zilog_policies_path.to_string_lossy(),
        "library_dir": state.config.library_dir_raw
    }))
}

#[derive(Deserialize)]
struct PolicyCheckQuery {
    path: String,
    perm: Option<String>,
}

async fn check_policy_endpoint(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
    Query(q): Query<PolicyCheckQuery>,
) -> impl IntoResponse {
    let perm = match q.perm.as_deref().unwrap_or("read").to_ascii_lowercase().as_str() {
        "write" | "w" => crate::policy::Perm::Write,
        "execute" | "exec" | "x" => crate::policy::Perm::Execute,
        _ => crate::policy::Perm::Read,
    };
    let decision = crate::policy::evaluate_cached(
        &state.config.zilog_policies_path,
        &user.username,
        &q.path,
        perm,
    );
    let allowed = crate::policy::check_user_vpath(&state.config, &user, &q.path, perm);
    Json(json!({
        "user": user.username,
        "path": q.path,
        "perm": q.perm.unwrap_or_else(|| "read".to_string()),
        "decision": match decision {
            crate::policy::PolicyDecision::Allow => "allow",
            crate::policy::PolicyDecision::Deny => "deny",
            crate::policy::PolicyDecision::NoPolicy => "no_policy",
        },
        "allowed": allowed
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

    // Enforce Zilog-FS Ranger write policy on this user's uploads path.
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

    let now = chrono::Utc::now();
    let user_upload_dir = state
        .config
        .uploads_dir()
        .join(&user.id)
        .join(now.format("%Y").to_string())
        .join(now.format("%Y-%m-%d").to_string());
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
        let uname = user.username.clone();
        let p = dest_path.clone();
        let fname = clean_name.clone();

        let ingested: anyhow::Result<
            std::result::Result<Option<crate::db::Asset>, crate::storage::StorageError>,
        > = tokio::task::spawn_blocking(move || {
            let res = ingest_file(&db, &cfg, &uid, &p, &fname, "upload")?;
            if let Some(asset) = res {
                match crate::media::sync_asset_to_s3a(&db, &cfg, &uname, &asset) {
                    Ok(synced) => Ok(Ok(Some(synced))),
                    Err(e) => Ok(Err(e)),
                }
            } else {
                Ok(Ok(None))
            }
        })
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

        match ingested {
            Ok(Ok(Some(_))) => result.uploaded += 1,
            Ok(Ok(None)) => {
                // Duplicate photo: remove redundant uploaded file
                let _ = tokio::fs::remove_file(&dest_path).await;
                result.duplicates += 1;
            }
            Ok(Err(crate::storage::StorageError::AccessDenied(msg))) => {
                let _ = tokio::fs::remove_file(&dest_path).await;
                return Err((StatusCode::FORBIDDEN, msg));
            }
            Ok(Err(e)) => {
                let _ = tokio::fs::remove_file(&dest_path).await;
                result.errors.push(format!("{}: {}", clean_name, e));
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

    if !crate::policy::check_user_raw_path(
        &state.config,
        &user,
        &asset.original_path,
        crate::policy::Perm::Read,
    ) {
        return Err((StatusCode::FORBIDDEN, "Policy denied"));
    }

    if let Some(ref tp) = asset.thumb_path {
        if !crate::policy::check_user_raw_path(
            &state.config,
            &user,
            tp,
            crate::policy::Perm::Read,
        ) {
            return Err((StatusCode::FORBIDDEN, "Policy denied"));
        }
        let is_legacy_nfs_in_s3a = state.config.is_s3a()
            && state
                .config
                .s3_legacy_mount_prefix
                .as_deref()
                .filter(|p| !p.is_empty())
                .map(|p| tp.starts_with(p))
                .unwrap_or(false);
        if tp.starts_with("s3a://")
            || tp.starts_with("s3://")
            || is_legacy_nfs_in_s3a
            || !std::path::Path::new(tp).exists()
        {
            let cfg = state.config.clone();
            let u = user.clone();
            let raw = tp.clone();
            let fetched = tokio::task::spawn_blocking(move || {
                crate::storage::fetch_file_bytes_for_user(&cfg, &u, &raw, None)
            })
            .await
            .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "Thumb task failed"))?;
            match fetched {
                Ok((bytes, _)) => {
                    return Ok(Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "image/jpeg")
                        .header(header::CACHE_CONTROL, "public, max-age=3600")
                        .body(Body::from(bytes))
                        .unwrap());
                }
                Err(crate::storage::StorageError::AccessDenied(_)) => {
                    return Err((StatusCode::FORBIDDEN, "Policy denied"));
                }
                Err(_) => {}
            }
        }
    }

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
        .header(header::CACHE_CONTROL, "public, max-age=3600")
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

    if !crate::policy::check_user_raw_path(
        &state.config,
        &user,
        &asset.original_path,
        crate::policy::Perm::Read,
    ) {
        return Err((StatusCode::FORBIDDEN, "Policy denied"));
    }

    // Serve .mov as video/mp4 so Chrome/Edge/Firefox can play H.264/HEVC QuickTime inline
    let content_type = if asset.mime_type == "video/quicktime" {
        "video/mp4".to_string()
    } else {
        asset.mime_type.clone()
    };

    let range_spec: Option<(u64, Option<u64>)> = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|h| h.strip_prefix("bytes="))
        .map(|spec| {
            let mut parts = spec.split('-');
            let start = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
            let end = parts
                .next()
                .and_then(|s| if s.is_empty() { None } else { s.parse().ok() });
            (start, end)
        });

    let is_legacy_nfs_in_s3a = state.config.is_s3a()
        && state
            .config
            .s3_legacy_mount_prefix
            .as_deref()
            .filter(|p| !p.is_empty())
            .map(|p| asset.original_path.starts_with(p))
            .unwrap_or(false);
    let is_remote = asset.original_path.starts_with("s3a://")
        || asset.original_path.starts_with("s3://")
        || is_legacy_nfs_in_s3a
        || !std::path::Path::new(&asset.original_path).exists();

    if is_remote {
        let cfg = state.config.clone();
        let u = user.clone();
        let raw = asset.original_path.clone();
        let fetched = tokio::task::spawn_blocking(move || {
            crate::storage::fetch_file_bytes_for_user(&cfg, &u, &raw, range_spec)
        })
        .await
        .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "Read task failed"))?;
        match fetched {
            Ok((bytes, Some(content_range))) => {
                let len = bytes.len();
                return Ok(Response::builder()
                    .status(StatusCode::PARTIAL_CONTENT)
                    .header(header::CONTENT_TYPE, content_type)
                    .header(header::ACCEPT_RANGES, "bytes")
                    .header(header::CONTENT_LENGTH, len.to_string())
                    .header(header::CONTENT_RANGE, content_range)
                    .body(Body::from(bytes))
                    .unwrap());
            }
            Ok((bytes, None)) => {
                let len = bytes.len();
                return Ok(Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, content_type)
                    .header(header::ACCEPT_RANGES, "bytes")
                    .header(header::CONTENT_LENGTH, len.to_string())
                    .header(header::CACHE_CONTROL, "private, max-age=86400")
                    .body(Body::from(bytes))
                    .unwrap());
            }
            Err(crate::storage::StorageError::AccessDenied(_)) => {
                return Err((StatusCode::FORBIDDEN, "Policy denied"));
            }
            Err(_) => {
                return Err((StatusCode::NOT_FOUND, "File missing"));
            }
        }
    }

    let mut file = File::open(&asset.original_path)
        .await
        .map_err(|_| (StatusCode::NOT_FOUND, "File missing on disk"))?;
    let meta = file
        .metadata()
        .await
        .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "Metadata error"))?;
    let total_size = meta.len();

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

/// Streams a video for playback:
/// - If `video_transcode_enabled = true` (and no `?original=1`), transcodes on-the-fly via `ffmpeg`
///   to lightweight fragmented H.264 MP4 piped directly to the client (**0 bytes on OS disk**).
/// - Otherwise serves the original untouched file (`serve_original`).
pub async fn serve_video_playback(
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

    if !crate::policy::check_user_raw_path(
        &state.config,
        &user,
        &asset.original_path,
        crate::policy::Perm::Read,
    ) {
        return Err((StatusCode::FORBIDDEN, "Policy denied"));
    }

    // 1. Prefer pre-encoded per-user lightweight proxy (faststart 720p H.264, full Range 206 support)
    let proxy_path = crate::media::per_user_encoded_video_dest(
        &state.config,
        &asset.user_id,
        &asset.taken_at,
        &asset.id,
    );
    if proxy_path.exists() {
        return serve_local_file_with_range(&proxy_path, "video/mp4", &headers).await;
    }

    if !state.config.video_transcode_enabled {
        return serve_original(AuthUser(user), State(state), Path(id), headers).await;
    }

    let src_path = asset.original_path.clone();
    if src_path.starts_with("s3a://")
        || src_path.starts_with("s3://")
        || !std::path::Path::new(&src_path).exists()
    {
        return serve_original(AuthUser(user), State(state), Path(id), headers).await;
    }

    let max_h = state.config.video_transcode_height.max(360);
    let crf = state.config.video_transcode_crf.to_string();
    let preset = state.config.video_transcode_preset.clone();
    let scale_filter = format!("scale=-2:'min({},ih)'", max_h);

    let mut child = tokio::process::Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-i",
            &src_path,
            "-vf",
            &scale_filter,
            "-c:v",
            "libx264",
            "-preset",
            &preset,
            "-crf",
            &crf,
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-b:a",
            "128k",
            "-ac",
            "2",
            "-f",
            "mp4",
            "-movflags",
            "frag_keyframe+empty_moov+default_base_moof",
            "pipe:1",
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "ffmpeg spawn failed"))?;

    let stdout = child
        .stdout
        .take()
        .ok_or((StatusCode::INTERNAL_SERVER_ERROR, "ffmpeg stdout missing"))?;
    let stream = ReaderStream::with_capacity(stdout, 128 * 1024);

    // Keep `child` alive for the lifetime of the stream (dropped & killed on disconnect).
    let body = Body::from_stream(futures_util::stream::unfold(
        (stream, child),
        |(mut s, c)| async move {
            use futures_util::StreamExt;
            s.next().await.map(|item| (item, (s, c)))
        },
    ));

    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "video/mp4")
        .header(header::CACHE_CONTROL, "no-store")
        .body(body)
        .unwrap())
}

async fn serve_local_file_with_range(
    path: &std::path::Path,
    content_type: &str,
    headers: &HeaderMap,
) -> Result<Response, (StatusCode, &'static str)> {
    let mut file = File::open(path)
        .await
        .map_err(|_| (StatusCode::NOT_FOUND, "File missing on disk"))?;
    let total_size = file
        .metadata()
        .await
        .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "Metadata error"))?
        .len();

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
                let stream = ReaderStream::with_capacity(file.take(len), 256 * 1024);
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

    let stream = ReaderStream::with_capacity(file, 256 * 1024);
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
    let asset = state
        .db
        .get_asset(&id, &user.id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or((StatusCode::NOT_FOUND, "Asset not found".into()))?;

    if !crate::policy::check_user_raw_path(
        &state.config,
        &user,
        &asset.original_path,
        crate::policy::Perm::Write,
    ) {
        return Err((
            StatusCode::FORBIDDEN,
            "Policy denied write/delete access".into(),
        ));
    }

    let deleted = state
        .db
        .delete_asset(&id, &user.id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or((StatusCode::NOT_FOUND, "Asset not found".into()))?;

    if state.config.is_s3a() {
        let cfg = state.config.clone();
        let uname = user.username.clone();
        let orig = deleted.original_path.clone();
        let tp = deleted.thumb_path.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let creds = crate::policy::resolve_s3_creds(&cfg, Some(&uname));
            if let Some((b, k)) = cfg.resolve_s3_key(&orig) {
                let _ = crate::storage::s3_delete(&cfg, &creds, &b, &k);
            }
            if let Some(t) = tp {
                if let Some((b, k)) = cfg.resolve_s3_key(&t) {
                    let _ = crate::storage::s3_delete(&cfg, &creds, &b, &k);
                }
            }
        })
        .await;
    } else if deleted.media_type == "video" {
        let proxy = crate::media::per_user_encoded_video_dest(
            &state.config,
            &deleted.user_id,
            &deleted.taken_at,
            &deleted.id,
        );
        let _ = tokio::fs::remove_file(&proxy).await;
    }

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

async fn rename_album_handler(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
    Path(album_id): Path<String>,
    Json(req): Json<CreateAlbumRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let name = req.name.trim();
    if name.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "Album name required".into()));
    }
    let album = state
        .db
        .rename_album(&album_id, &user.id, name)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or((StatusCode::NOT_FOUND, "Album not found".into()))?;
    Ok(Json(json!({ "album": album })))
}

async fn remove_album_assets(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
    Path(album_id): Path<String>,
    Json(req): Json<AddAlbumAssetsRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let removed = state
        .db
        .remove_assets_from_album(&album_id, &user.id, &req.asset_ids)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({ "removed": removed })))
}

// ============================================================================
// Blog / Shared Notes (Public URL Reader + Expiration)
// ============================================================================

#[derive(Deserialize)]
struct ShareBlogAsset {
    name: String,
    mime_type: String,
    data_base64: String,
}

#[derive(Deserialize)]
struct ShareBlogRequest {
    #[serde(default)]
    note_path: Option<String>,
    #[serde(default)]
    title: String,
    #[serde(default)]
    folder: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    content_html: String,
    expires_in_seconds: Option<i64>,
    #[serde(default)]
    assets: Vec<ShareBlogAsset>,
}

#[derive(Serialize)]
struct IntegratedNoteItem {
    path: String,
    id: String,
    title: String,
    folder: String,
    tags: Vec<String>,
    updated_at: String,
    thumbnail: Option<String>,
    content_html: String,
}

fn extract_first_img_src(html: &str) -> Option<String> {
    let lower = html.to_lowercase();
    let img_pos = lower.find("<img")?;
    let after_img = &html[img_pos..];
    let tag_end = after_img.find('>')?;
    let tag = &after_img[..tag_end];
    let tag_lower = tag.to_lowercase();
    let src_pos = tag_lower.find("src=")?;
    let rest = &tag[src_pos + 4..];
    let quote = rest.chars().next()?;
    if quote == '"' || quote == '\'' {
        let inner = &rest[1..];
        let end = inner.find(quote)?;
        let val = inner[..end].trim();
        if !val.is_empty() && !val.starts_with("zilog-media://localhost/apple/") {
            return Some(val.to_string());
        }
    }
    None
}

fn parse_frontmatter_md(raw: &str, rel_path: &str) -> IntegratedNoteItem {
    let mut id = rel_path.to_string();
    let mut title = std::path::Path::new(rel_path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Untitled")
        .to_string();
    let mut folder = std::path::Path::new(rel_path)
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str())
        .unwrap_or("Notes")
        .to_string();
    let mut tags: Vec<String> = Vec::new();
    let mut updated_at = String::new();
    let mut body = raw;

    if let Some(rest) = raw.strip_prefix("---\n") {
        if let Some(end_idx) = rest.find("\n---") {
            let fm = &rest[..end_idx];
            body = rest[end_idx + 4..].trim_start_matches(['\r', '\n']);
            for line in fm.lines() {
                if let Some((k, v)) = line.split_once(':') {
                    let key = k.trim();
                    let val = v.trim().trim_matches('"');
                    match key {
                        "id" if !val.is_empty() => id = val.to_string(),
                        "title" if !val.is_empty() => title = val.replace("\\\"", "\""),
                        "folder" if !val.is_empty() => folder = val.to_string(),
                        "updated_at" => updated_at = val.to_string(),
                        "tags" => {
                            if let Ok(parsed) = serde_json::from_str::<Vec<String>>(v.trim()) {
                                tags = parsed;
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    // Rewrite zilog-media://localhost/webdav/<encoded> to /api/blog/dav-asset/<path>
    let mut html = body.to_string();
    while let Some(pos) = html.find("zilog-media://localhost/webdav/") {
        let after = &html[pos + "zilog-media://localhost/webdav/".len()..];
        let end = after
            .find(|c: char| c == '"' || c == '\'' || c.is_whitespace() || c == '>')
            .unwrap_or(after.len());
        let encoded = &after[..end];
        let decoded = urlencoding_decode_lossy(encoded);
        let replacement = format!("/api/blog/dav-asset/{}", decoded.trim_start_matches('/'));
        html = format!(
            "{}{}{}",
            &html[..pos],
            replacement,
            &after[end..]
        );
    }

    let thumbnail = extract_first_img_src(&html);

    // Aliasing rule: corp.bankmandiri.co.id -> zilog.zil
    let title = title.replace("corp.bankmandiri.co.id", "zilog.zil");
    let html = html.replace("corp.bankmandiri.co.id", "zilog.zil");

    IntegratedNoteItem {
        path: rel_path.to_string(),
        id,
        title,
        folder,
        tags,
        updated_at,
        thumbnail,
        content_html: html,
    }
}

fn urlencoding_decode_lossy(s: &str) -> String {
    let mut out = Vec::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            ) {
                out.push(((h << 4) | l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

async fn api_list_integrated_notes(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
) -> impl IntoResponse {
    let docs_dir = crate::webdav::user_dav_root(&state, &user).join("Documents");
    let notes_root = if docs_dir.join(".zilog-notes").exists() {
        docs_dir.join(".zilog-notes")
    } else {
        docs_dir.join("zilog-notes")
    };

    let mut notes = Vec::new();
    let mut seen_ids = std::collections::HashSet::new();
    if notes_root.exists() {
        let mut entries: Vec<_> = walkdir::WalkDir::new(&notes_root)
            .into_iter()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().is_file() && !e.path().components().any(|c| c.as_os_str() == "_assets") && e.path().extension().and_then(|s| s.to_str()) == Some("md"))
            .collect();

        // Sort by modification time descending so the latest file for an ID wins
        entries.sort_by(|a, b| {
            let meta_a = std::fs::metadata(a.path()).and_then(|m| m.modified()).unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            let meta_b = std::fs::metadata(b.path()).and_then(|m| m.modified()).unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            meta_b.cmp(&meta_a)
        });

        for entry in entries {
            let path = entry.path();
            if let Ok(raw) = std::fs::read_to_string(path) {
                let rel = path
                    .strip_prefix(&docs_dir)
                    .unwrap_or(path)
                    .to_string_lossy()
                    .replace('\\', "/");
                let note = parse_frontmatter_md(&raw, &rel);
                if seen_ids.insert(note.id.clone()) {
                    notes.push(note);
                }
            }
        }
    }
    notes.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    Json(json!({ "notes": notes }))
}

async fn api_get_dav_asset(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
    Path(raw_path): Path<String>,
) -> Response {
    let decoded = urlencoding_decode_lossy(&raw_path);
    let clean = decoded.trim_start_matches('/');
    let rel = std::path::Path::new(clean);
    if clean.is_empty()
        || rel
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir | std::path::Component::RootDir))
    {
        return (StatusCode::BAD_REQUEST, "Invalid path").into_response();
    }
    let full = crate::webdav::user_dav_root(&state, &user)
        .join("Documents")
        .join(rel);
    match tokio::fs::read(&full).await {
        Ok(bytes) => {
            let mime = mime_guess::from_path(&full)
                .first_or_octet_stream()
                .to_string();
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, mime)
                .header(header::CACHE_CONTROL, "public, max-age=3600")
                .body(Body::from(bytes))
                .unwrap()
        }
        Err(_) => (StatusCode::NOT_FOUND, "Asset not found").into_response(),
    }
}

fn resolve_blog_user(state: &AppState, headers: &axum::http::HeaderMap) -> Option<crate::db::User> {
    if let Some(u) = crate::webdav::authenticate_basic(state, headers) {
        return Some(u);
    }
    // Fallback to session cookie or Bearer token
    if let Some(auth_val) = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()) {
        if let Some(tok) = auth_val.strip_prefix("Bearer ").map(str::trim) {
            if let Ok(Some(u)) = state.db.get_user_by_session(tok) {
                return Some(u);
            }
        }
    }
    if let Some(cookie_str) = headers.get(header::COOKIE).and_then(|v| v.to_str().ok()) {
        for part in cookie_str.split(';') {
            let trimmed = part.trim();
            if let Some((k, v)) = trimmed.split_once('=') {
                if k == SESSION_COOKIE_NAME || k == IMMICH_COOKIE_NAME {
                    if let Ok(Some(u)) = state.db.get_user_by_session(v.trim()) {
                        return Some(u);
                    }
                }
            }
        }
    }
    None
}

async fn api_share_blog_post(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Json(req): Json<ShareBlogRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let user = resolve_blog_user(&state, &headers)
        .ok_or((StatusCode::UNAUTHORIZED, "Unauthorized".to_string()))?;

    let id = Uuid::new_v4().simple().to_string()[..12].to_string();
    let docs_dir = crate::webdav::user_dav_root(&state, &user).join("Documents");

    let (mut title, mut folder, mut tags, mut rewritten_html) =
        (req.title.trim().to_string(), req.folder.trim().to_string(), req.tags.clone(), req.content_html.clone());

    if let Some(ref np) = req.note_path {
        let clean_np = np.trim_start_matches('/');
        let rel_np = std::path::Path::new(clean_np);
        let safe_np = !clean_np.is_empty()
            && !rel_np
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir | std::path::Component::RootDir));
        if safe_np {
            if let Ok(raw_md) = std::fs::read_to_string(docs_dir.join(rel_np)) {
                let parsed = parse_frontmatter_md(&raw_md, clean_np);
                if title.is_empty() {
                    title = parsed.title;
                }
                if folder.is_empty() {
                    folder = parsed.folder;
                }
                if tags.is_empty() {
                    tags = parsed.tags;
                }
                if rewritten_html.trim().is_empty() {
                    rewritten_html = parsed.content_html;
                }
            }
        }
    }

    if title.is_empty() {
        title = "Untitled Note".to_string();
    }
    if folder.is_empty() {
        folder = "Notes".to_string();
    }

    let expires_at = req.expires_in_seconds.and_then(|secs| {
        if secs <= 0 {
            None
        } else {
            Some((chrono::Utc::now() + chrono::Duration::seconds(secs)).to_rfc3339())
        }
    });

    let mut decoded_assets = Vec::new();
    for asset in req.assets {
        if let Some(bytes) = crate::webdav::decode_base64(&asset.data_base64) {
            let safe_name: String = asset
                .name
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' { c } else { '_' })
                .collect();
            let placeholder = format!("__BLOG_ASSET__/{}", asset.name);
            let public_url = format!("/api/blog/{id}/assets/{safe_name}");
            rewritten_html = rewritten_html.replace(&placeholder, &public_url);
            decoded_assets.push((safe_name, asset.mime_type, bytes));
        }
    }

    // Also resolve any /api/blog/dav-asset/<rel> or __DAV_ASSET__/<rel> directly from disk on the server!
    for prefix in ["/api/blog/dav-asset/", "__DAV_ASSET__/"] {
        while let Some(pos) = rewritten_html.find(prefix) {
            let after = &rewritten_html[pos + prefix.len()..];
            let end = after
                .find(|c: char| c == '"' || c == '\'' || c.is_whitespace() || c == '>')
                .unwrap_or(after.len());
            let rel_str = urlencoding_decode_lossy(&after[..end]);
            let clean_rel = rel_str.trim_start_matches('/');
            let rel_path = std::path::Path::new(clean_rel);
            let mut replaced = String::new();
            if !clean_rel.is_empty()
                && !rel_path
                    .components()
                    .any(|c| matches!(c, std::path::Component::ParentDir | std::path::Component::RootDir))
            {
                let full_disk = docs_dir.join(rel_path);
                if let Ok(bytes) = std::fs::read(&full_disk) {
                    let fname = full_disk
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("asset.png");
                    let safe_name = format!("{}_{}", decoded_assets.len(), fname);
                    let mime = mime_guess::from_path(&full_disk)
                        .first_or_octet_stream()
                        .to_string();
                    replaced = format!("/api/blog/{id}/assets/{safe_name}");
                    decoded_assets.push((safe_name, mime, bytes));
                }
            }
            if replaced.is_empty() {
                // Avoid infinite loop if file missing
                replaced = format!("/missing-asset/{}", clean_rel);
            }
            rewritten_html = format!("{}{}{}", &rewritten_html[..pos], replaced, &after[end..]);
        }
    }

    let post = state
        .db
        .create_blog_post(
            &id,
            &user.id,
            &title,
            &folder,
            &tags,
            &rewritten_html,
            expires_at.as_deref(),
            &decoded_assets,
        )
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(json!({
        "id": post.id,
        "path": format!("/blog/{}", post.id),
        "expires_at": post.expires_at,
        "created_at": post.created_at,
    })))
}

async fn api_list_blog_posts(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let posts = state
        .db
        .list_blog_posts(&user.id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({ "posts": posts })))
}

async fn api_get_blog_post(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let post = state
        .db
        .get_blog_post(&id, true)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or((StatusCode::NOT_FOUND, "Shared note not found".to_string()))?;

    if post.expired {
        return Err((StatusCode::GONE, "This shared link has expired".to_string()));
    }
    Ok(Json(json!({ "post": post })))
}

async fn api_delete_blog_post(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let deleted = state
        .db
        .delete_blog_post(&id, &user.id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({ "deleted": deleted })))
}

async fn api_get_blog_asset(
    State(state): State<AppState>,
    Path((post_id, filename)): Path<(String, String)>,
) -> Response {
    match state.db.get_blog_asset(&post_id, &filename) {
        Ok(Some((_, _, true))) => (StatusCode::GONE, "Link expired").into_response(),
        Ok(Some((mime, bytes, false))) => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, mime)
            .header(header::CACHE_CONTROL, "public, max-age=3600")
            .body(Body::from(bytes))
            .unwrap(),
        _ => (StatusCode::NOT_FOUND, "Asset not found").into_response(),
    }
}

fn escape_html_str(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn blog_shell_html(title: &str, body_html: &str) -> String {
    let safe_title = escape_html_str(title);
    format!(
        r##"<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <title>{safe_title} — Zilog Blog</title>
  <link rel="icon" type="image/png" href="/favicon.png" />
  <style>
    :root {{ color-scheme: dark; }}
    * {{ box-sizing: border-box; }}
    body {{
      margin: 0;
      background: radial-gradient(1200px 600px at 15% -10%, rgba(255,79,94,0.08), transparent 60%), #09090b;
      color: #e4e4e7;
      font-family: -apple-system, BlinkMacSystemFont, "Inter", "SF Pro Text", "Segoe UI", Roboto, sans-serif;
      line-height: 1.6;
      -webkit-font-smoothing: antialiased;
    }}
    .topbar {{
      position: sticky; top: 0; z-index: 20;
      background: rgba(9,9,11,0.82); backdrop-filter: blur(16px);
      border-bottom: 1px solid rgba(255,255,255,0.08);
      padding: 12px 24px;
    }}
    .topbar-inner {{
      max-width: 980px; margin: 0 auto;
      display: flex; align-items: center; justify-content: space-between; gap: 16px;
    }}
    .brand {{ display: flex; align-items: center; gap: 10px; font-weight: 700; color: #fff; text-decoration: none; font-size: 15px; letter-spacing: -0.01em; }}
    .brand-badge {{
      width: 28px; height: 28px; border-radius: 8px; background: linear-gradient(135deg, #ff4f5e, #e11d48);
      display: grid; place-items: center; color: #fff; font-weight: 800; font-size: 14px;
      box-shadow: 0 4px 14px rgba(255,79,94,0.35);
    }}
    .nav-actions {{ display: flex; align-items: center; gap: 10px; }}
    .nav-link {{
      color: #a1a1aa; text-decoration: none; font-size: 12.5px; font-weight: 500;
      padding: 6px 12px; border-radius: 8px; border: 1px solid rgba(255,255,255,0.1);
      background: rgba(255,255,255,0.02); transition: all .15s;
    }}
    .nav-link:hover {{ color: #fff; border-color: rgba(255,255,255,0.25); background: rgba(255,255,255,0.06); }}
    .container {{ max-width: 900px; margin: 36px auto; padding: 0 20px 80px; }}
    .card {{
      background: #111114; border: 1px solid rgba(255,255,255,0.08);
      border-radius: 16px; padding: 32px 36px; box-shadow: 0 24px 60px rgba(0,0,0,0.45);
    }}
    .meta {{ display: flex; flex-wrap: wrap; gap: 8px; align-items: center; font-size: 12px; color: #a1a1aa; margin-bottom: 24px; padding-bottom: 18px; border-bottom: 1px solid rgba(255,255,255,0.07); }}
    .badge {{ background: rgba(255,79,94,0.14); color: #ff6b78; border: 1px solid rgba(255,79,94,0.3); padding: 3px 10px; border-radius: 999px; font-size: 11.5px; font-weight: 600; }}
    .badge-ok {{ background: rgba(16,185,129,0.12); color: #34d399; border: 1px solid rgba(16,185,129,0.28); padding: 3px 10px; border-radius: 999px; font-size: 11.5px; font-weight: 600; }}
    .tag {{ background: rgba(255,255,255,0.06); color: #d4d4d8; padding: 2px 9px; border-radius: 6px; font-size: 11.5px; border: 1px solid rgba(255,255,255,0.06); }}
    h1.post-title {{ margin: 0 0 12px; font-size: 28px; color: #fff; line-height: 1.25; letter-spacing: -0.02em; }}
    .prose {{ font-size: 15px; color: #e4e4e7; line-height: 1.65; }}
    .prose p {{ margin: 6px 0; }}
    .prose h1, .prose h2, .prose h3 {{ color: #fff; margin-top: 22px; margin-bottom: 8px; letter-spacing: -0.01em; }}
    .prose pre {{
      position: relative; background: #18181b; border: 1px solid rgba(255,255,255,0.1);
      border-radius: 10px; padding: 14px 16px; overflow-x: auto; margin: 12px 0;
    }}
    .prose pre code {{ font-family: "SF Mono", Menlo, Monaco, Consolas, monospace; font-size: 13px; color: #34d399; line-height: 1.5; }}
    .prose :not(pre) > code {{ font-family: "SF Mono", Menlo, monospace; background: #27272a; color: #f4f4f5; padding: 2px 6px; border-radius: 5px; font-size: 0.88em; }}
    .prose img {{ max-width: 100%; height: auto; border-radius: 10px; margin: 12px 0; display: block; border: 1px solid rgba(255,255,255,0.08); }}
    .prose a {{ color: #ff5c6a; text-decoration: underline; text-underline-offset: 2px; }}
    .prose blockquote {{ border-left: 3px solid #ff4f5e; margin: 12px 0; padding: 8px 16px; background: rgba(255,255,255,0.03); border-radius: 0 8px 8px 0; color: #d4d4d8; }}
    .prose table {{ border-collapse: collapse; width: 100%; margin: 14px 0; font-size: 13.5px; }}
    .prose th, .prose td {{ border: 1px solid rgba(255,255,255,0.1); padding: 8px 12px; text-align: left; }}
    .prose th {{ background: rgba(255,255,255,0.04); color: #fff; }}
    .url-box {{ display: flex; gap: 10px; margin-top: 16px; flex-wrap: wrap; }}
    .url-input {{
      flex: 1; min-width: 220px; background: #09090b; border: 1px solid rgba(255,255,255,0.14);
      border-radius: 10px; padding: 11px 14px; color: #fff; font-size: 13.5px; outline: none;
    }}
    .url-input:focus {{ border-color: #ff4f5e; box-shadow: 0 0 0 3px rgba(255,79,94,0.15); }}
    .btn {{
      background: #ff4f5e; color: #fff; border: none; border-radius: 10px;
      padding: 11px 20px; font-weight: 600; cursor: pointer; font-size: 13.5px; transition: background .15s;
    }}
    .btn:hover {{ background: #e11d48; }}
    .post-grid {{ display: grid; grid-template-columns: repeat(auto-fill, minmax(280px, 1fr)); gap: 14px; margin-top: 14px; }}
    .post-card {{
      display: flex; flex-direction: column; justify-content: space-between; gap: 12px;
      background: #111114; border: 1px solid rgba(255,255,255,0.08); border-radius: 14px;
      padding: 18px 20px; text-decoration: none; color: inherit; transition: all .15s;
    }}
    .post-card:hover {{ border-color: rgba(255,79,94,0.55); transform: translateY(-1px); background: #151519; }}
    @media (max-width: 640px) {{
      .card {{ padding: 20px 18px; }}
      h1.post-title {{ font-size: 22px; }}
    }}
  </style>
</head>
<body>
  <header class="topbar">
    <div class="topbar-inner">
      <a class="brand" href="/blog"><span class="brand-badge">Z</span><span>Zilog Blog</span></a>
      <div class="nav-actions">
        <a class="nav-link" href="/blog">All Notes</a>
        <a class="nav-link" href="/">Zilog Cloud</a>
      </div>
    </div>
  </header>
  <main class="container">{body_html}</main>
</body>
</html>"##
    )
}

async fn serve_blog_index(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
) -> Html<String> {
    if resolve_blog_user(&state, &headers).is_some() {
        return Html(INDEX_HTML.to_string());
    }

    let posts = state.db.list_active_blog_posts().unwrap_or_default();
    let list_html = if posts.is_empty() {
        r#"<div class="card" style="margin-top:20px;text-align:center;color:#8e8e93;">No active shared notes published yet.</div>"#.to_string()
    } else {
        let cards: String = posts
            .iter()
            .map(|p| {
                let safe_title = escape_html_str(&p.title);
                let safe_folder = escape_html_str(&p.folder);
                let safe_id = escape_html_str(&p.id);
                let exp_label = match p.expires_at.as_deref() {
                    Some(ts) => format!("Expires {}", escape_html_str(&ts[..ts.len().min(10)])),
                    None => "Permanent".to_string(),
                };
                let thumb_html = match extract_first_img_src(&p.content_html) {
                    Some(src) => format!(
                        r##"<div style="height:152px;overflow:hidden;border-bottom:1px solid rgba(255,255,255,0.06);background:#09090b;"><img src="{}" alt="" loading="lazy" style="width:100%;height:100%;object-fit:cover;display:block;" /></div>"##,
                        escape_html_str(&src)
                    ),
                    None => r##"<div style="height:152px;border-bottom:1px solid rgba(255,255,255,0.05);background:linear-gradient(135deg,#16161a,#0e0e11);"></div>"##.to_string(),
                };
                format!(
                    r##"<a class="post-card" style="padding:0;overflow:hidden;" href="/blog/{safe_id}">
                      {thumb_html}
                      <div style="padding:16px 18px;display:flex;flex-direction:column;justify-content:space-between;flex:1;gap:12px;">
                        <div>
                          <div style="display:flex;justify-content:space-between;align-items:center;gap:8px;margin-bottom:8px;">
                            <span class="badge">{safe_folder}</span>
                            <span style="font-size:11.5px;color:#71717a;">{views} views</span>
                          </div>
                          <div style="font-size:16px;font-weight:700;color:#fff;line-height:1.35;">{safe_title}</div>
                        </div>
                        <div style="display:flex;justify-content:space-between;align-items:center;font-size:11.5px;color:#a1a1aa;padding-top:10px;border-top:1px solid rgba(255,255,255,0.06);">
                          <span>{exp_label}</span>
                          <span style="color:#ff5c6a;font-weight:600;">Read →</span>
                        </div>
                      </div>
                    </a>"##,
                    views = p.views
                )
            })
            .collect();
        format!(r#"<div style="margin-top:28px;"><div style="font-size:13px;font-weight:600;color:#a1a1aa;text-transform:uppercase;letter-spacing:0.06em;">Published Notes ({})</div><div class="post-grid">{}</div></div>"#, posts.len(), cards)
    };

    let body = format!(
        r##"
    <div class="card">
      <h1 class="post-title">Zilog Knowledge &amp; Blog</h1>
      <p style="color:#a1a1aa;margin-top:4px;font-size:14px;">Shared technical notes &amp; documentation. Paste a share URL or select any published note below.</p>
      <form class="url-box" onsubmit="event.preventDefault(); const v = document.getElementById('blog-url-in').value.trim(); if(!v) return; const m = v.match(/\/blog\/([^/?#]+)/); const id = m ? m[1] : v; window.location.href = '/blog/' + encodeURIComponent(id);">
        <input id="blog-url-in" class="url-input" type="text" placeholder="https://.../blog/abc123def456 or post ID" />
        <button class="btn" type="submit">Open URL</button>
      </form>
    </div>
    {list_html}
    "##
    );
    Html(blog_shell_html("Zilog Blog", &body))
}

async fn serve_blog_post(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    match state.db.get_blog_post(&id, true) {
        Ok(Some(post)) if post.expired => {
            let body = r##"<div class="card"><h1 class="post-title">Link Expired</h1><p style="color:#a1a1aa;">This shared note URL has expired and is no longer available.</p><a class="nav-link" style="display:inline-block;margin-top:12px;" href="/blog">Open another URL</a></div>"##;
            (StatusCode::GONE, Html(blog_shell_html("Link Expired", body))).into_response()
        }
        Ok(Some(post)) => {
            let safe_title = escape_html_str(&post.title);
            let safe_folder = escape_html_str(&post.folder);
            let exp_label = match post.expires_at.as_deref() {
                Some(ts) => format!("Expires: {}", escape_html_str(&ts[..ts.len().min(19)].replace('T', " "))),
                None => "Permanent".to_string(),
            };
            let tags_html: String = post
                .tags
                .iter()
                .map(|t| format!(r#"<span class="tag">#{}</span>"#, escape_html_str(t)))
                .collect::<Vec<_>>()
                .join(" ");
            let body = format!(
                r##"<article class="card">
                  <h1 class="post-title">{safe_title}</h1>
                  <div class="meta">
                    <span class="badge">{safe_folder}</span>
                    <span>{exp_label}</span>
                    <span>• {views} views</span>
                    {tags_html}
                  </div>
                  <div class="prose">{content}</div>
                </article>"##,
                views = post.views,
                content = post.content_html
            );
            (StatusCode::OK, Html(blog_shell_html(&post.title, &body))).into_response()
        }
        _ => {
            let body = r##"<div class="card"><h1 class="post-title">Note Not Found</h1><p style="color:#a1a1aa;">The requested shared note does not exist or has been revoked.</p><a class="nav-link" style="display:inline-block;margin-top:12px;" href="/blog">Back to Blog</a></div>"##;
            (StatusCode::NOT_FOUND, Html(blog_shell_html("Not Found", body))).into_response()
        }
    }
}
