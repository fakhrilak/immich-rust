use axum::{
    body::Body,
    extract::State,
    http::{header, HeaderMap, Request, StatusCode},
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Utc};
use futures_util::StreamExt;
use sha1::Sha1;
use sha2::{Digest, Sha256};
use std::path::{Component, Path, PathBuf};
use tokio::fs::{self, File};
use tokio::io::{AsyncWriteExt, BufWriter};
use tokio_util::io::ReaderStream;
use tracing::{info, warn};
use uuid::Uuid;

use crate::auth::verify_password;
use crate::db::{DriveEntry, FolderEntry, User};
use crate::drive;
use crate::media::{
    bytes_to_base64, classify_media, ensure_asset_thumbnail, ingest_and_organize_dated,
    PrehashedIngest,
};
use crate::AppState;

pub async fn handle_webdav(State(state): State<AppState>, req: Request<Body>) -> Response {
    let method = req.method().clone();
    let uri = req.uri().clone();
    let headers = req.headers().clone();

    // OPTIONS can be answered without auth or with auth; Finder expects DAV headers even pre-auth
    let user = match authenticate_cached(&state, &headers).await {
        Some(u) => u,
        None => {
            return Response::builder()
                .status(StatusCode::UNAUTHORIZED)
                .header(header::WWW_AUTHENTICATE, "Basic realm=\"immich-rs WebDAV\"")
                .header("DAV", "1, 2")
                .body(Body::from("Unauthorized"))
                .unwrap();
        }
    };

    let rel_path = extract_dav_rel_path(uri.path());
    let root_dir = user_dav_root(&state, &user);
    let docs = root_dir.join("Documents");
    if let Err(e) = ensure_docs_dir_cached(&docs).await {
        return (StatusCode::INTERNAL_SERVER_ERROR, e).into_response();
    }

    let target = match resolve_target(&root_dir, &docs, &rel_path) {
        Some(p) => p,
        None => return (StatusCode::FORBIDDEN, "Invalid path").into_response(),
    };

    let resp = match method.as_str() {
        "OPTIONS" => handle_options(),
        "PROPFIND" => {
            handle_propfind(&state, &user, &root_dir, &docs, &target, &rel_path, &headers).await
        }
        "GET" => handle_get(&state, &user, &root_dir, &target, false).await,
        "HEAD" => handle_get(&state, &user, &root_dir, &target, true).await,
        "PUT" => handle_put(&state, &user, &docs, &target, req.into_body()).await,
        "MKCOL" => handle_mkcol(&state, &user, &docs, &target).await,
        "DELETE" => handle_delete(&state, &user, &root_dir, &docs, &target).await,
        "MOVE" => handle_move_copy(&state, &user, &root_dir, &docs, &target, &headers, true).await,
        "COPY" => handle_move_copy(&state, &user, &root_dir, &docs, &target, &headers, false).await,
        "LOCK" => handle_lock(&rel_path),
        "UNLOCK" => StatusCode::NO_CONTENT.into_response(),
        "PROPPATCH" => handle_proppatch(&rel_path),
        _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
    };
    info!("WebDAV {} {} -> {}", method, uri.path(), resp.status().as_u16());
    resp
}

pub fn user_dav_root(state: &AppState, user: &User) -> PathBuf {
    state.config.ftp_user_dir(&user.username, &user.id)
}

/// Ensures the user's `Documents` directory exists without blocking Tokio worker threads
/// on an NFS `stat()` for every single WebDAV request.
async fn ensure_docs_dir_cached(docs: &Path) -> Result<(), String> {
    use std::collections::HashSet;
    use std::sync::{Mutex, OnceLock};
    static KNOWN: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    let known = KNOWN.get_or_init(|| Mutex::new(HashSet::new()));
    if known.lock().map(|g| g.contains(docs)).unwrap_or(false) {
        return Ok(());
    }
    if !fs::try_exists(docs).await.unwrap_or(false) {
        fs::create_dir_all(docs)
            .await
            .map_err(|e| e.to_string())?;
    }
    if let Ok(mut g) = known.lock() {
        g.insert(docs.to_path_buf());
    }
    Ok(())
}

/// If `target` is exactly <root>/Photos or <root>/Videos, return the DB media type.
fn db_folder_media_type(root: &Path, target: &Path) -> Option<&'static str> {
    let rel = target.strip_prefix(root).ok()?;
    let mut comps = rel.components();
    let folder = comps.next()?.as_os_str().to_str()?;
    if comps.next().is_some() {
        return None;
    }
    match folder {
        "Photos" => Some("image"),
        "Videos" => Some("video"),
        _ => None,
    }
}

/// Resolve a file under Photos/Videos through SQLite (no SD-card stat needed).
fn db_file_entry(
    state: &AppState,
    user: &User,
    root: &Path,
    target: &Path,
) -> Option<FolderEntry> {
    let rel = target.strip_prefix(root).ok()?;
    let mut comps = rel.components();
    let folder = comps.next()?.as_os_str().to_str()?;
    // folder/<filename> only: anything deeper is not a DB-indexed entry.
    comps.next()?;
    if comps.next().is_some() || !matches!(folder, "Photos" | "Videos") {
        return None;
    }
    let path = target.to_string_lossy();
    state
        .db
        .find_folder_entry(&user.id, &path)
        .ok()
        .flatten()
}

fn entry_display_name(entry: &FolderEntry) -> String {
    Path::new(&entry.sorted_path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(&entry.filename)
        .to_string()
}

/// Argon2 verification costs ~100s of ms on a Pi; clients like Finder send dozens of requests
/// per folder. Cache successful logins (keyed by a hash of the header, never the password).
async fn authenticate_cached(state: &AppState, headers: &HeaderMap) -> Option<User> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};
    static CACHE: OnceLock<Mutex<HashMap<String, (User, Instant)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));

    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?.to_string();
    let key = hex::encode(Sha256::digest(raw.as_bytes()));
    {
        let mut c = cache.lock().unwrap();
        if let Some((u, at)) = c.get(&key) {
            if at.elapsed() < Duration::from_secs(600) {
                return Some(u.clone());
            }
        }
        c.remove(&key);
    }
    let (st, h) = (state.clone(), headers.clone());
    let user = tokio::task::spawn_blocking(move || authenticate_basic(&st, &h))
        .await
        .ok()
        .flatten()?;
    let mut c = cache.lock().unwrap();
    if c.len() > 64 {
        c.retain(|_, (_, at)| at.elapsed() < Duration::from_secs(600));
    }
    c.insert(key, (user.clone(), Instant::now()));
    Some(user)
}

pub fn authenticate_basic(state: &AppState, headers: &HeaderMap) -> Option<User> {
    let auth = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let b64 = auth.strip_prefix("Basic ")?.trim();
    let decoded = decode_base64(b64)?;
    let creds = String::from_utf8(decoded).ok()?;
    let (raw_user, password) = creds.split_once(':')?;
    let trimmed = raw_user.trim();

    let (user, password_hash) = state
        .db
        .find_user_for_login(trimmed)
        .ok()
        .flatten()
        .or_else(|| {
            trimmed
                .split_once('@')
                .and_then(|(prefix, _)| state.db.find_user_for_login(prefix).ok().flatten())
        })?;

    if verify_password(password, &password_hash) {
        Some(user)
    } else {
        None
    }
}

fn extract_dav_rel_path(raw_uri_path: &str) -> String {
    let stripped = raw_uri_path
        .strip_prefix("/dav")
        .unwrap_or(raw_uri_path)
        .trim_start_matches('/');
    percent_decode(stripped)
}

/// WebDAV home is `Documents`; Photos/Videos are not exposed over WebDAV.
fn resolve_target(_ftp_root: &Path, docs: &Path, rel: &str) -> Option<PathBuf> {
    resolve_safe_path(docs, rel)
}

fn resolve_safe_path(root: &Path, rel: &str) -> Option<PathBuf> {
    let mut out = root.to_path_buf();
    for comp in Path::new(rel).components() {
        match comp {
            Component::Normal(seg) => out.push(seg),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(out)
}

fn handle_options() -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header("DAV", "1, 2")
        .header("MS-Author-Via", "DAV")
        .header(
            header::ALLOW,
            "OPTIONS, GET, HEAD, PUT, DELETE, MKCOL, PROPFIND, PROPPATCH, MOVE, COPY, LOCK, UNLOCK",
        )
        .body(Body::empty())
        .unwrap()
}

async fn handle_propfind(
    state: &AppState,
    user: &User,
    root: &Path,
    docs: &Path,
    target: &Path,
    rel_path: &str,
    headers: &HeaderMap,
) -> Response {
    if rel_path.trim_matches('/').is_empty() || target.starts_with(docs) {
        return propfind_docs(state, user, docs, target, rel_path, headers).await;
    }
    let folder_media = db_folder_media_type(root, target);
    let db_file = if folder_media.is_none() {
        db_file_entry(state, user, root, target)
    } else {
        None
    };
    let meta = fs::metadata(target).await.ok();
    if folder_media.is_none() && db_file.is_none() && meta.is_none() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let is_dir = folder_media.is_some() || meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);

    let depth = headers
        .get("Depth")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("1");

    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<D:multistatus xmlns:D=\"DAV:\">\n");
    let clean_rel = rel_path.trim_matches('/');
    let self_href = if clean_rel.is_empty() {
        "/dav/".to_string()
    } else if is_dir {
        format!("/dav/{}/", encode_href_path(clean_rel))
    } else {
        format!("/dav/{}", encode_href_path(clean_rel))
    };

    let self_name = if clean_rel.is_empty() {
        "library".to_string()
    } else {
        target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string()
    };

    if let Some(e) = db_file.as_ref() {
        append_prop_response_entry(&mut xml, &self_href, &self_name, e);
    } else if let Some(m) = meta.as_ref() {
        append_prop_response(&mut xml, &self_href, &self_name, m);
    }

    if is_dir && depth != "0" {
        let mut listed_from_db = false;
        let mut indexed: std::collections::HashSet<String> = std::collections::HashSet::new();
        if let Some(media_type) = folder_media {
            if let Ok(entries) = state.db.list_folder_entries(&user.id, media_type) {
                if !entries.is_empty() {
                    listed_from_db = true;
                    for e in &entries {
                        let name = entry_display_name(e);
                        let child_rel = if clean_rel.is_empty() {
                            name.clone()
                        } else {
                            format!("{}/{}", clean_rel, name)
                        };
                        let child_href = format!("/dav/{}", encode_href_path(&child_rel));
                        append_prop_response_entry(&mut xml, &child_href, &name, e);
                        indexed.insert(name);
                    }
                }
            }
        }

        // When the DB list is used, still include files that exist on disk but are not
        // indexed yet (old copies, Samba drops) so nothing disappears from the client view.
        if listed_from_db {
            if let Ok(mut entries) = fs::read_dir(target).await {
                while let Ok(Some(entry)) = entries.next_entry().await {
                    let name = entry.file_name().to_string_lossy().to_string();
                    if indexed.contains(&name) {
                        continue;
                    }
                    if let Ok(emeta) = entry.metadata().await {
                        let child_rel = if clean_rel.is_empty() {
                            name.clone()
                        } else {
                            format!("{}/{}", clean_rel, name)
                        };
                        let child_href = if emeta.is_dir() {
                            format!("/dav/{}/", encode_href_path(&child_rel))
                        } else {
                            format!("/dav/{}", encode_href_path(&child_rel))
                        };
                        append_prop_response(&mut xml, &child_href, &name, &emeta);
                    }
                }
            }
        } else if let Ok(mut entries) = fs::read_dir(target).await {
            while let Ok(Some(entry)) = entries.next_entry().await {
                let name = entry.file_name().to_string_lossy().to_string();
                if let Ok(emeta) = entry.metadata().await {
                    let child_rel = if clean_rel.is_empty() {
                        name.clone()
                    } else {
                        format!("{}/{}", clean_rel, name)
                    };
                    let child_href = if emeta.is_dir() {
                        format!("/dav/{}/", encode_href_path(&child_rel))
                    } else {
                        format!("/dav/{}", encode_href_path(&child_rel))
                    };
                    append_prop_response(&mut xml, &child_href, &name, &emeta);
                }
            }
        }
    }

    xml.push_str("</D:multistatus>\n");
    Response::builder()
        .status(StatusCode::MULTI_STATUS)
        .header(header::CONTENT_TYPE, "application/xml; charset=utf-8")
        .body(Body::from(xml))
        .unwrap()
}

async fn propfind_docs(
    state: &AppState,
    user: &User,
    docs: &Path,
    target: &Path,
    rel_path: &str,
    headers: &HeaderMap,
) -> Response {
    let clean = rel_path.trim_matches('/').to_string();
    let is_root = clean.is_empty();
    let depth0 = headers
        .get("Depth")
        .and_then(|v| v.to_str().ok())
        .map(|d| d == "0")
        .unwrap_or(false);

    let mut self_entry: Option<DriveEntry> = None;
    let mut disk_meta: Option<std::fs::Metadata> = None;
    let mut is_dir = true;
    if !is_root {
        self_entry = state.db.drive_get(&user.id, &clean).ok().flatten();
        if self_entry.is_none() {
            let meta = match fs::metadata(target).await {
                Ok(m) => m,
                Err(_) => return StatusCode::NOT_FOUND.into_response(),
            };
            let (db, uid, d, t) = (
                state.db.clone(),
                user.id.clone(),
                docs.to_path_buf(),
                target.to_path_buf(),
            );
            let _ = tokio::task::spawn_blocking(move || drive::index_path(&db, &uid, &d, &t)).await;
            self_entry = state.db.drive_get(&user.id, &clean).ok().flatten();
            if self_entry.is_none() {
                // Fallback ke metadata filesystem untuk dotfile macOS (._*, .DS_Store)
                is_dir = meta.is_dir();
                disk_meta = Some(meta);
            }
        }
        if let Some(e) = &self_entry {
            is_dir = e.is_dir;
        }
    }

    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<D:multistatus xmlns:D=\"DAV:\">\n");
    let now = Utc::now().to_rfc3339();
    if is_root {
        append_collection(&mut xml, "/dav/", "Documents", &now);
    } else if let Some(e) = &self_entry {
        append_drive_entry(&mut xml, e);
    } else if let Some(m) = &disk_meta {
        let href = if is_dir {
            format!("/dav/{}/", encode_href_path(&clean))
        } else {
            format!("/dav/{}", encode_href_path(&clean))
        };
        let name = target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        append_prop_response(&mut xml, &href, &name, m);
    }

    if is_dir && !depth0 {
        let mut children = state.db.drive_list(&user.id, &clean).unwrap_or_default();
        if children.is_empty() {
            let (db, uid, d, t) = (
                state.db.clone(),
                user.id.clone(),
                docs.to_path_buf(),
                target.to_path_buf(),
            );
            let _ = tokio::task::spawn_blocking(move || drive::index_dir(&db, &uid, &d, &t)).await;
            children = state.db.drive_list(&user.id, &clean).unwrap_or_default();
        }
        for c in &children {
            append_drive_entry(&mut xml, c);
        }
    }
    xml.push_str("</D:multistatus>\n");
    Response::builder()
        .status(StatusCode::MULTI_STATUS)
        .header(header::CONTENT_TYPE, "application/xml; charset=utf-8")
        .body(Body::from(xml))
        .unwrap()
}

fn http_date(rfc3339: &str) -> String {
    DateTime::parse_from_rfc3339(rfc3339)
        .map(|d| d.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now())
        .format("%a, %d %b %Y %H:%M:%S GMT")
        .to_string()
}

fn append_collection(xml: &mut String, href: &str, name: &str, modified: &str) {
    xml.push_str(&format!(
        "  <D:response>\n    <D:href>{}</D:href>\n    <D:propstat>\n      <D:prop>\n        <D:displayname>{}</D:displayname>\n        <D:getlastmodified>{}</D:getlastmodified>\n        <D:resourcetype><D:collection/></D:resourcetype>\n      </D:prop>\n      <D:status>HTTP/1.1 200 OK</D:status>\n    </D:propstat>\n  </D:response>\n",
        xml_escape(href),
        xml_escape(name),
        http_date(modified)
    ));
}

fn append_drive_entry(xml: &mut String, e: &DriveEntry) {
    let enc = encode_href_path(&e.rel_path);
    if e.is_dir {
        append_collection(xml, &format!("/dav/{}/", enc), &e.name, &e.modified_at);
        return;
    }
    let ts = DateTime::parse_from_rfc3339(&e.modified_at).map(|d| d.timestamp()).unwrap_or(0);
    xml.push_str(&format!(
        "  <D:response>\n    <D:href>{}</D:href>\n    <D:propstat>\n      <D:prop>\n        <D:displayname>{}</D:displayname>\n        <D:getlastmodified>{}</D:getlastmodified>\n        <D:getetag>\"{}-{}\"</D:getetag>\n        <D:resourcetype/>\n        <D:getcontentlength>{}</D:getcontentlength>\n        <D:getcontenttype>{}</D:getcontenttype>\n      </D:prop>\n      <D:status>HTTP/1.1 200 OK</D:status>\n    </D:propstat>\n  </D:response>\n",
        xml_escape(&format!("/dav/{}", enc)),
        xml_escape(&e.name),
        http_date(&e.modified_at),
        e.file_size,
        ts,
        e.file_size,
        xml_escape(&e.mime_type)
    ));
}

fn append_prop_response_entry(
    xml: &mut String,
    href: &str,
    name: &str,
    entry: &FolderEntry,
) {
    let mtime = DateTime::parse_from_rfc3339(&entry.taken_at)
        .map(|d| d.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now());
    let last_mod = mtime.format("%a, %d %b %Y %H:%M:%S GMT").to_string();
    let etag = format!("\"{}-{}\"", entry.file_size, mtime.timestamp());

    xml.push_str("  <D:response>\n");
    xml.push_str(&format!("    <D:href>{}</D:href>\n", xml_escape(href)));
    xml.push_str("    <D:propstat>\n      <D:prop>\n");
    xml.push_str(&format!(
        "        <D:displayname>{}</D:displayname>\n",
        xml_escape(name)
    ));
    xml.push_str(&format!(
        "        <D:getlastmodified>{}</D:getlastmodified>\n",
        last_mod
    ));
    xml.push_str(&format!("        <D:getetag>{}</D:getetag>\n", etag));
    let mime = if entry.mime_type.is_empty() {
        mime_guess::from_path(name)
            .first_or_octet_stream()
            .to_string()
    } else {
        entry.mime_type.clone()
    };
    xml.push_str("        <D:resourcetype/>\n");
    xml.push_str(&format!(
        "        <D:getcontentlength>{}</D:getcontentlength>\n",
        entry.file_size
    ));
    xml.push_str(&format!(
        "        <D:getcontenttype>{}</D:getcontenttype>\n",
        xml_escape(&mime)
    ));
    xml.push_str("      </D:prop>\n      <D:status>HTTP/1.1 200 OK</D:status>\n    </D:propstat>\n  </D:response>\n");
}

fn append_prop_response(xml: &mut String, href: &str, name: &str, meta: &std::fs::Metadata) {
    let mtime = meta
        .modified()
        .ok()
        .map(DateTime::<Utc>::from)
        .unwrap_or_else(Utc::now);
    let last_mod = mtime.format("%a, %d %b %Y %H:%M:%S GMT").to_string();
    let etag = format!("\"{}-{}\"", meta.len(), mtime.timestamp());

    xml.push_str("  <D:response>\n");
    xml.push_str(&format!("    <D:href>{}</D:href>\n", xml_escape(href)));
    xml.push_str("    <D:propstat>\n      <D:prop>\n");
    xml.push_str(&format!(
        "        <D:displayname>{}</D:displayname>\n",
        xml_escape(name)
    ));
    xml.push_str(&format!(
        "        <D:getlastmodified>{}</D:getlastmodified>\n",
        last_mod
    ));
    xml.push_str(&format!("        <D:getetag>{}</D:getetag>\n", etag));
    if meta.is_dir() {
        xml.push_str("        <D:resourcetype><D:collection/></D:resourcetype>\n");
    } else {
        let mime = mime_guess::from_path(name)
            .first_or_octet_stream()
            .to_string();
        xml.push_str("        <D:resourcetype/>\n");
        xml.push_str(&format!(
            "        <D:getcontentlength>{}</D:getcontentlength>\n",
            meta.len()
        ));
        xml.push_str(&format!(
            "        <D:getcontenttype>{}</D:getcontenttype>\n",
            xml_escape(&mime)
        ));
    }
    xml.push_str("      </D:prop>\n      <D:status>HTTP/1.1 200 OK</D:status>\n    </D:propstat>\n  </D:response>\n");
}

async fn handle_get(
    state: &AppState,
    user: &User,
    root: &Path,
    target: &Path,
    head_only: bool,
) -> Response {
    // Mapped Photos/Videos file: metadata + original path come from SQLite.
    if let Some(e) = db_file_entry(state, user, root, target) {
        let name = entry_display_name(&e);
        let mime = if e.mime_type.is_empty() {
            mime_guess::from_path(&name)
                .first_or_octet_stream()
                .to_string()
        } else {
            e.mime_type.clone()
        };
        let mtime = DateTime::parse_from_rfc3339(&e.taken_at)
            .map(|d| d.with_timezone(&Utc))
            .unwrap_or_else(|_| Utc::now());
        let last_mod = mtime.format("%a, %d %b %Y %H:%M:%S GMT").to_string();

        let builder = Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, mime)
            .header(header::CONTENT_LENGTH, e.file_size.to_string())
            .header(header::LAST_MODIFIED, last_mod);

        if head_only {
            return builder.body(Body::empty()).unwrap();
        }

        return match File::open(&e.original_path).await {
            Ok(file) => {
                let stream = ReaderStream::with_capacity(file, 256 * 1024);
                builder.body(Body::from_stream(stream)).unwrap()
            }
            Err(_) => match File::open(target).await {
                Ok(file) => {
                    let stream = ReaderStream::with_capacity(file, 256 * 1024);
                    builder.body(Body::from_stream(stream)).unwrap()
                }
                Err(_) => StatusCode::NOT_FOUND.into_response(),
            },
        };
    }

    let meta = match fs::metadata(target).await {
        Ok(m) if m.is_file() => m,
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    let mime = mime_guess::from_path(target)
        .first_or_octet_stream()
        .to_string();
    let mtime = meta
        .modified()
        .ok()
        .map(DateTime::<Utc>::from)
        .unwrap_or_else(Utc::now);
    let last_mod = mtime.format("%a, %d %b %Y %H:%M:%S GMT").to_string();

    let builder = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, mime)
        .header(header::CONTENT_LENGTH, meta.len().to_string())
        .header(header::LAST_MODIFIED, last_mod);

    if head_only {
        return builder.body(Body::empty()).unwrap();
    }

    match File::open(target).await {
        Ok(file) => {
            let stream = ReaderStream::with_capacity(file, 256 * 1024);
            builder.body(Body::from_stream(stream)).unwrap()
        }
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn handle_put(
    state: &AppState,
    user: &User,
    docs: &Path,
    target: &Path,
    body: Body,
) -> Response {
    let in_docs = target.starts_with(docs);
    let started = std::time::Instant::now();
    let existed = fs::try_exists(target).await.unwrap_or(false);
    if let Some(parent) = target.parent() {
        if let Err(e) = fs::create_dir_all(parent).await {
            return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response();
        }
    }

    // Write to temp file first so interrupted uploads never corrupt final file
    let tmp_path = target.with_extension(format!("davtmp-{}", Uuid::new_v4()));
    let file = match File::create(&tmp_path).await {
        Ok(f) => f,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    let mut writer = BufWriter::with_capacity(256 * 1024, file);
    let mut h256 = Sha256::new();
    let mut h1 = Sha1::new();
    let mut total: i64 = 0;

    let mut stream = body.into_data_stream();
    while let Some(chunk_res) = stream.next().await {
        match chunk_res {
            Ok(chunk) => {
                h256.update(&chunk);
                h1.update(&chunk);
                total += chunk.len() as i64;
                if let Err(e) = writer.write_all(&chunk).await {
                    drop(writer);
                    let _ = fs::remove_file(&tmp_path).await;
                    return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response();
                }
            }
            Err(e) => {
                drop(writer);
                let _ = fs::remove_file(&tmp_path).await;
                warn!(
                    "WebDAV PUT aborted for {} after {:.1} MB: {}",
                    target.display(),
                    total as f64 / (1024.0 * 1024.0),
                    e
                );
                return (StatusCode::BAD_REQUEST, e.to_string()).into_response();
            }
        }
    }

    if let Err(e) = writer.flush().await {
        drop(writer);
        let _ = fs::remove_file(&tmp_path).await;
        return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response();
    }
    drop(writer);

    if let Err(e) = fs::rename(&tmp_path, target).await {
        let _ = fs::remove_file(&tmp_path).await;
        return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response();
    }

    let filename = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("upload")
        .to_string();
    let sha256_hex = hex::encode(h256.finalize());
    let sha1_b64 = bytes_to_base64(&h1.finalize());

    // Immediately organize into private per-user dated Immich storage & index
    if in_docs {
        let (db, uid, d, t) = (state.db.clone(), user.id.clone(), docs.to_path_buf(), target.to_path_buf());
        let _ = tokio::task::spawn_blocking(move || {
            drive::index_path(&db, &uid, &d, &t);
            crate::routes::index_note_file(&db, &uid, &d, &t);
        })
        .await;
    } else if !filename.starts_with('.') && total > 0 && classify_media(target).is_some() {
        let db = state.db.clone();
        let db2 = state.db.clone();
        let cfg = state.config.clone();
        let cfg2 = state.config.clone();
        let sem = state.thumb_sem.clone();
        let uid = user.id.clone();
        let ftp_root = user_dav_root(state, user);
        let p = target.to_path_buf();
        let fname = filename.clone();
        let elapsed = started.elapsed().as_secs_f64();

        tokio::spawn(async move {
            let res = tokio::task::spawn_blocking(move || {
                ingest_and_organize_dated(
                    &db,
                    &cfg,
                    &uid,
                    &ftp_root,
                    &p,
                    &fname,
                    Some((sha256_hex, sha1_b64)),
                )
            })
            .await;

            match res {
                Ok(Ok(PrehashedIngest::Created(asset))) => {
                    info!(
                        "WebDAV organized & indexed: {} ({:.1} MB in {:.1}s) -> {}",
                        asset.filename,
                        total as f64 / (1024.0 * 1024.0),
                        elapsed,
                        asset.original_path
                    );
                    if let Ok(_permit) = sem.acquire().await {
                        let _ = tokio::task::spawn_blocking(move || {
                            let _ = ensure_asset_thumbnail(&db2, &cfg2, &asset);
                        })
                        .await;
                    }
                }
                Ok(Ok(PrehashedIngest::Duplicate(existing_id))) => {
                    info!(
                        "WebDAV duplicate deduplicated via hardlink (0 extra bytes): {} (existing={})",
                        filename, existing_id
                    );
                }
                _ => {}
            }
        });
    }

    if existed {
        StatusCode::NO_CONTENT.into_response()
    } else {
        StatusCode::CREATED.into_response()
    }
}

async fn handle_mkcol(state: &AppState, user: &User, docs: &Path, target: &Path) -> Response {
    if fs::try_exists(target).await.unwrap_or(false) {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    match fs::create_dir(target).await {
        Ok(_) => {
            if target.starts_with(docs) {
                let (db, uid, d, t) = (
                    state.db.clone(),
                    user.id.clone(),
                    docs.to_path_buf(),
                    target.to_path_buf(),
                );
                let _ = tokio::task::spawn_blocking(move || drive::index_path(&db, &uid, &d, &t))
                    .await;
            }
            StatusCode::CREATED.into_response()
        }
        Err(_) => StatusCode::CONFLICT.into_response(),
    }
}

async fn handle_delete(
    state: &AppState,
    user: &User,
    root: &Path,
    docs: &Path,
    target: &Path,
) -> Response {
    if target == root || target == docs {
        return StatusCode::FORBIDDEN.into_response();
    }
    let entry = db_file_entry(state, user, root, target);
    let meta = match fs::metadata(target).await {
        Ok(m) => m,
        Err(_) => return StatusCode::NOT_FOUND.into_response(),
    };
    let res = if meta.is_dir() {
        fs::remove_dir_all(target).await
    } else {
        fs::remove_file(target).await
    };
    match res {
        Ok(_) => {
            if let Some(rel) = target.starts_with(docs).then(|| drive::rel_of(docs, target)).flatten() {
                let _ = state.db.drive_remove(&user.id, &rel);
                let _ = state.db.note_index_remove(&user.id, &rel);
            }
            if let Some(e) = entry {
                // Remove from DB-backed listings once the hardlink inside Photos/Videos is gone.
                let _ = state.db.update_asset_sorted_path(&e.id, None);
            }
            StatusCode::NO_CONTENT.into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn handle_move_copy(
    state: &AppState,
    user: &User,
    root: &Path,
    docs: &Path,
    src: &Path,
    headers: &HeaderMap,
    is_move: bool,
) -> Response {
    if !fs::try_exists(src).await.unwrap_or(false) {
        return StatusCode::NOT_FOUND.into_response();
    }
    // Only a MOVE can invalidate the DB row's sorted_path (a COPY leaves the original intact).
    let src_entry = if is_move {
        db_file_entry(state, user, root, src)
    } else {
        None
    };
    let dest_hdr = match headers.get("Destination").and_then(|v| v.to_str().ok()) {
        Some(v) => v,
        None => return StatusCode::BAD_REQUEST.into_response(),
    };
    let dest_uri_path = if let Some(idx) = dest_hdr.find("/dav") {
        &dest_hdr[idx..]
    } else {
        dest_hdr
    };
    let dest_rel = extract_dav_rel_path(dest_uri_path);
    let dest = match resolve_target(root, docs, &dest_rel) {
        Some(p) => p,
        None => return StatusCode::FORBIDDEN.into_response(),
    };
    let existed = fs::try_exists(&dest).await.unwrap_or(false);
    if let Some(parent) = dest.parent() {
        let _ = fs::create_dir_all(parent).await;
    }

    let res = if is_move {
        fs::rename(src, &dest).await
    } else {
        fs::copy(src, &dest).await.map(|_| ())
    };
    match res {
        Ok(_) => {
            if is_move && src.starts_with(docs) {
                if let Some(rel) = drive::rel_of(docs, src) {
                    let _ = state.db.drive_remove(&user.id, &rel);
                    let _ = state.db.note_index_remove(&user.id, &rel);
                }
            }
            if dest.starts_with(docs) {
                let (db, uid, d, t) = (state.db.clone(), user.id.clone(), docs.to_path_buf(), dest.clone());
                let _ = tokio::task::spawn_blocking(move || {
                    drive::index_subtree(&db, &uid, &d, &t);
                    crate::routes::index_note_file(&db, &uid, &d, &t);
                })
                .await;
            }
            if let Some(e) = src_entry {
                // Keep DB-backed listings in sync when a file is renamed/moved inside Photos/Videos.
                let new_path = dest
                    .parent()
                    .and_then(|p| db_folder_media_type(root, p).map(|_| p))
                    .map(|_| dest.to_string_lossy().to_string());
                let _ = state
                    .db
                    .update_asset_sorted_path(&e.id, new_path.as_deref());
            }
            if existed {
                StatusCode::NO_CONTENT.into_response()
            } else {
                StatusCode::CREATED.into_response()
            }
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

fn handle_lock(rel_path: &str) -> Response {
    let token = format!("opaquelocktoken:{}", Uuid::new_v4());
    let href = format!("/dav/{}", encode_href_path(rel_path.trim_matches('/')));
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
         <D:prop xmlns:D=\"DAV:\">\n\
           <D:lockdiscovery>\n\
             <D:activelock>\n\
               <D:locktype><D:write/></D:locktype>\n\
               <D:lockscope><D:exclusive/></D:lockscope>\n\
               <D:depth>0</D:depth>\n\
               <D:timeout>Second-3600</D:timeout>\n\
               <D:locktoken><D:href>{}</D:href></D:locktoken>\n\
               <D:lockroot><D:href>{}</D:href></D:lockroot>\n\
             </D:activelock>\n\
           </D:lockdiscovery>\n\
         </D:prop>\n",
        token,
        xml_escape(&href)
    );
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/xml; charset=utf-8")
        .header("Lock-Token", format!("<{}>", token))
        .body(Body::from(xml))
        .unwrap()
}

fn handle_proppatch(rel_path: &str) -> Response {
    let href = format!("/dav/{}", encode_href_path(rel_path.trim_matches('/')));
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
         <D:multistatus xmlns:D=\"DAV:\">\n\
           <D:response>\n\
             <D:href>{}</D:href>\n\
             <D:propstat>\n\
               <D:prop/>\n\
               <D:status>HTTP/1.1 200 OK</D:status>\n\
             </D:propstat>\n\
           </D:response>\n\
         </D:multistatus>\n",
        xml_escape(&href)
    );
    Response::builder()
        .status(StatusCode::MULTI_STATUS)
        .header(header::CONTENT_TYPE, "application/xml; charset=utf-8")
        .body(Body::from(xml))
        .unwrap()
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn encode_href_path(rel: &str) -> String {
    rel.split('/')
        .map(|seg| {
            let mut out = String::with_capacity(seg.len());
            for b in seg.as_bytes() {
                let c = *b as char;
                if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~') {
                    out.push(c);
                } else {
                    out.push_str(&format!("%{:02X}", b));
                }
            }
            out
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity((input.len() * 3) / 4);
    let mut buf: u32 = 0;
    let mut bits: u8 = 0;
    for b in input.bytes() {
        if b == b'=' || b.is_ascii_whitespace() {
            continue;
        }
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        buf = (buf << 6) | (val as u32);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    Some(out)
}
