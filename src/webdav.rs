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
use crate::db::User;
use crate::media::{
    bytes_to_base64, classify_media, ensure_asset_thumbnail, ingest_file_prehashed,
    probe_video_meta, PrehashedIngest,
};
use crate::AppState;

pub async fn handle_webdav(State(state): State<AppState>, req: Request<Body>) -> Response {
    let method = req.method().clone();
    let uri = req.uri().clone();
    let headers = req.headers().clone();

    // OPTIONS can be answered without auth or with auth; Finder expects DAV headers even pre-auth
    let user = match authenticate_basic(&state, &headers) {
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
    if let Err(e) = fs::create_dir_all(&root_dir).await {
        return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response();
    }

    let target = match resolve_safe_path(&root_dir, &rel_path) {
        Some(p) => p,
        None => return (StatusCode::FORBIDDEN, "Invalid path").into_response(),
    };

    let resp = match method.as_str() {
        "OPTIONS" => handle_options(),
        "PROPFIND" => handle_propfind(&root_dir, &target, &rel_path, &headers).await,
        "GET" => handle_get(&target, false).await,
        "HEAD" => handle_get(&target, true).await,
        "PUT" => handle_put(&state, &user, &target, req.into_body()).await,
        "MKCOL" => handle_mkcol(&target).await,
        "DELETE" => handle_delete(&root_dir, &target).await,
        "MOVE" => handle_move_copy(&root_dir, &target, &headers, true).await,
        "COPY" => handle_move_copy(&root_dir, &target, &headers, false).await,
        "LOCK" => handle_lock(&rel_path),
        "UNLOCK" => StatusCode::NO_CONTENT.into_response(),
        "PROPPATCH" => handle_proppatch(&rel_path),
        _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
    };
    info!("WebDAV {} {} -> {}", method, uri.path(), resp.status().as_u16());
    resp
}

fn user_dav_root(state: &AppState, user: &User) -> PathBuf {
    if user.role == "admin" {
        state.config.library_dir.clone()
    } else {
        let safe_name: String = user
            .username
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        let folder = if safe_name.is_empty() {
            user.id.clone()
        } else {
            safe_name
        };
        state.config.library_dir.join(folder)
    }
}

fn authenticate_basic(state: &AppState, headers: &HeaderMap) -> Option<User> {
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
    _root: &Path,
    target: &Path,
    rel_path: &str,
    headers: &HeaderMap,
) -> Response {
    let meta = match fs::metadata(target).await {
        Ok(m) => m,
        Err(_) => return StatusCode::NOT_FOUND.into_response(),
    };

    let depth = headers
        .get("Depth")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("1");

    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<D:multistatus xmlns:D=\"DAV:\">\n");
    let clean_rel = rel_path.trim_matches('/');
    let self_href = if clean_rel.is_empty() {
        "/dav/".to_string()
    } else if meta.is_dir() {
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
    append_prop_response(&mut xml, &self_href, &self_name, &meta);

    if meta.is_dir() && depth != "0" {
        if let Ok(mut entries) = fs::read_dir(target).await {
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

async fn handle_get(target: &Path, head_only: bool) -> Response {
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

async fn handle_put(state: &AppState, user: &User, target: &Path, body: Body) -> Response {
    let started = std::time::Instant::now();
    let existed = target.exists();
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

    // Immediately ingest supported media (skip macOS AppleDouble ._* / hidden files)
    if !filename.starts_with('.') && total > 0 && classify_media(target).is_some() {
        let db = state.db.clone();
        let db2 = state.db.clone();
        let cfg = state.config.clone();
        let sem = state.thumb_sem.clone();
        let uid = user.id.clone();
        let p = target.to_path_buf();
        let fname = filename.clone();
        let elapsed = started.elapsed().as_secs_f64();

        let p_dup = target.to_path_buf();
        let uid_dup = user.id.clone();

        tokio::spawn(async move {
            let res = tokio::task::spawn_blocking(move || {
                ingest_file_prehashed(
                    &db, &uid, &p, &fname, "scan", None, None, None, false, total, sha256_hex,
                    sha1_b64,
                )
            })
            .await;

            match res {
                Ok(Ok(PrehashedIngest::Created(asset))) => {
                    info!(
                        "WebDAV upload indexed: {} ({:.1} MB in {:.1}s, id={})",
                        asset.filename,
                        total as f64 / (1024.0 * 1024.0),
                        elapsed,
                        asset.id
                    );
                    if let Ok(_permit) = sem.acquire().await {
                        let asset2 = asset.clone();
                        let _ = tokio::task::spawn_blocking(move || {
                            if asset2.media_type == "video" {
                                let vm = probe_video_meta(Path::new(&asset2.original_path));
                                let _ = db2.update_asset_dimensions_and_date(
                                    &asset2.id,
                                    vm.width,
                                    vm.height,
                                    vm.taken_at.as_deref(),
                                );
                            }
                            let _ = ensure_asset_thumbnail(&db2, &cfg, &asset2);
                        })
                        .await;
                    }
                }
                Ok(Ok(PrehashedIngest::Duplicate(existing_id))) => {
                    // Replace duplicate file with a hardlink to the existing asset so disk usage is 0 extra bytes!
                    let _ = tokio::task::spawn_blocking(move || {
                        if let Ok(Some(existing)) = db2.get_asset(&existing_id, &uid_dup) {
                            let existing_path = Path::new(&existing.original_path);
                            if existing_path != p_dup && existing_path.exists() {
                                if std::fs::remove_file(&p_dup).is_ok() {
                                    if std::fs::hard_link(existing_path, &p_dup).is_ok() {
                                        info!(
                                            "WebDAV duplicate deduplicated via hardlink (0 extra bytes): {} -> {}",
                                            p_dup.display(),
                                            existing_path.display()
                                        );
                                    }
                                }
                            }
                        }
                    })
                    .await;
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

async fn handle_mkcol(target: &Path) -> Response {
    if target.exists() {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    match fs::create_dir(target).await {
        Ok(_) => StatusCode::CREATED.into_response(),
        Err(_) => StatusCode::CONFLICT.into_response(),
    }
}

async fn handle_delete(root: &Path, target: &Path) -> Response {
    if target == root {
        return StatusCode::FORBIDDEN.into_response();
    }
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
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn handle_move_copy(root: &Path, src: &Path, headers: &HeaderMap, is_move: bool) -> Response {
    if !src.exists() {
        return StatusCode::NOT_FOUND.into_response();
    }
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
    let dest = match resolve_safe_path(root, &dest_rel) {
        Some(p) => p,
        None => return StatusCode::FORBIDDEN.into_response(),
    };
    let existed = dest.exists();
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

fn decode_base64(input: &str) -> Option<Vec<u8>> {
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
