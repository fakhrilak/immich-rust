use chrono::{DateTime, Utc};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use std::net::IpAddr;
use std::path::{Component, Path, PathBuf};
use tokio::fs::{self, File, OpenOptions};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufReader, BufWriter};
use tokio::net::{TcpListener, TcpStream};
use tracing::{info, warn};

use crate::auth::verify_password;
use crate::db::{FolderEntry, User};
use crate::drive;
use crate::media::{
    bytes_to_base64, classify_media, ensure_asset_thumbnail, ingest_and_organize_dated,
    PrehashedIngest,
};
use crate::AppState;

/// Format one directory entry for LIST / NLST / MLSD.
fn listing_line(cmd: &str, name: &str, size: u64, is_dir: bool, mtime: DateTime<Utc>) -> String {
    match cmd {
        "NLST" => format!("{}\r\n", name),
        "MLSD" => format!(
            "type={};size={};modify={}; {}\r\n",
            if is_dir { "dir" } else { "file" },
            size,
            mtime.format("%Y%m%d%H%M%S"),
            name
        ),
        _ => {
            let perms = if is_dir { "drwxr-xr-x" } else { "-rw-r--r--" };
            format!(
                "{} 1 root root {:>12} {} {}\r\n",
                perms,
                size,
                mtime.format("%b %e %H:%M"),
                name
            )
        }
    }
}

pub async fn run_ftp_server(state: AppState) {
    let port = state.config.ftp_port;
    if port == 0 {
        return;
    }
    let bind_addr = format!("{}:{}", state.config.host, port);
    let listener = match TcpListener::bind(&bind_addr).await {
        Ok(l) => l,
        Err(e) => {
            warn!("Failed to bind built-in FTP server on {}: {}", bind_addr, e);
            return;
        }
    };
    info!("Built-in FTP server listening on ftp://{}", bind_addr);

    loop {
        match listener.accept().await {
            Ok((stream, peer)) => {
                let st = state.clone();
                tokio::spawn(async move {
                    if let Err(e) = handle_client(st, stream).await {
                        warn!("FTP session {} ended: {}", peer, e);
                    }
                });
            }
            Err(e) => warn!("FTP accept error: {}", e),
        }
    }
}

struct Session {
    state: AppState,
    user: Option<User>,
    pending_user: Option<String>,
    root_dir: PathBuf,
    cwd: PathBuf, // relative path inside root_dir (e.g. "" or "Videos")
    pasv_listener: Option<TcpListener>,
    rest_offset: u64,
    rename_from: Option<PathBuf>,
    local_ip: IpAddr,
}

impl Session {
    fn resolve_path(&self, arg: &str) -> Option<(PathBuf, PathBuf)> {
        let mut rel = if arg.starts_with('/') {
            PathBuf::new()
        } else {
            self.cwd.clone()
        };
        for comp in Path::new(arg).components() {
            match comp {
                Component::Normal(seg) => rel.push(seg),
                Component::ParentDir => {
                    rel.pop();
                }
                Component::CurDir | Component::RootDir | Component::Prefix(_) => {}
            }
        }
        let abs = self.root_dir.join(&rel);
        Some((rel, abs))
    }

    fn pwd_string(&self) -> String {
        let s = self.cwd.to_string_lossy().replace('\\', "/");
        if s.is_empty() {
            "/".to_string()
        } else {
            format!("/{}", s.trim_matches('/'))
        }
    }

    /// If `abs` is exactly ftp/<user>/Photos or ftp/<user>/Videos, return the DB media type.
    fn db_folder_media_type(&self, abs: &Path) -> Option<&'static str> {
        let rel = abs.strip_prefix(&self.root_dir).ok()?;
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

    /// Resolve a file under Photos/Videos through SQLite instead of stat()-ing the SD card.
    fn db_file_entry(&self, abs: &Path) -> Option<FolderEntry> {
        let user = self.user.as_ref()?;
        let rel = abs.strip_prefix(&self.root_dir).ok()?;
        let mut comps = rel.components();
        let folder = comps.next()?.as_os_str().to_str()?;
        // folder/<filename> only: anything deeper is not a DB-indexed entry.
        comps.next()?;
        if comps.next().is_some() || !matches!(folder, "Photos" | "Videos") {
            return None;
        }
        let path = abs.to_string_lossy();
        self.state.db.find_folder_entry(&user.id, &path).ok().flatten()
    }

    /// Keep the Documents index in step with a change made over FTP.
    fn docs_sync(&self, abs: &Path, removed: bool) {
        let Some(u) = &self.user else { return };
        let docs = self.root_dir.join("Documents");
        if abs == docs || !abs.starts_with(&docs) {
            return;
        }
        if removed {
            if let Some(rel) = drive::rel_of(&docs, abs) {
                let _ = self.state.db.drive_remove(&u.id, &rel);
            }
        } else {
            drive::index_subtree(&self.state.db, &u.id, &docs, abs);
        }
    }

    async fn accept_data(&mut self) -> Option<TcpStream> {
        let listener = self.pasv_listener.take()?;
        match tokio::time::timeout(std::time::Duration::from_secs(30), listener.accept()).await {
            Ok(Ok((stream, _))) => Some(stream),
            _ => None,
        }
    }
}

async fn send_reply(writer: &mut tokio::net::tcp::OwnedWriteHalf, line: &str) -> std::io::Result<()> {
    writer.write_all(line.as_bytes()).await?;
    writer.write_all(b"\r\n").await?;
    writer.flush().await
}

async fn handle_client(state: AppState, stream: TcpStream) -> std::io::Result<()> {
    let local_ip = stream
        .local_addr()
        .map(|a| a.ip())
        .unwrap_or(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));

    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);

    let mut sess = Session {
        state,
        user: None,
        pending_user: None,
        root_dir: PathBuf::new(),
        cwd: PathBuf::new(),
        pasv_listener: None,
        rest_offset: 0,
        rename_from: None,
        local_ip,
    };

    send_reply(&mut write_half, "220 immich-rs FTP server ready").await?;

    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line).await?;
        if n == 0 {
            break;
        }
        let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
        if trimmed.is_empty() {
            continue;
        }
        let (cmd_raw, arg) = match trimmed.split_once(' ') {
            Some((c, a)) => (c, a.trim()),
            None => (trimmed, ""),
        };
        let cmd = cmd_raw.to_ascii_uppercase();

        match cmd.as_str() {
            "USER" => {
                sess.pending_user = Some(arg.to_string());
                sess.user = None;
                send_reply(&mut write_half, "331 Password required").await?;
            }
            "PASS" => {
                let uname = sess.pending_user.clone().unwrap_or_default();
                let auth_res = sess
                    .state
                    .db
                    .find_user_for_login(uname.trim())
                    .ok()
                    .flatten()
                    .or_else(|| {
                        uname
                            .trim()
                            .split_once('@')
                            .and_then(|(p, _)| sess.state.db.find_user_for_login(p).ok().flatten())
                    });

                if let Some((user, hash)) = auth_res {
                    if verify_password(arg, &hash) {
                        // Strict per-user private FTP inbox with clean Photos/ and Videos/ folders
                        let root = sess.state.config.ftp_user_dir(&user.username, &user.id);
                        let _ = fs::create_dir_all(root.join("Photos")).await;
                        let _ = fs::create_dir_all(root.join("Videos")).await;
                        info!("FTP login: {} (root={})", user.username, root.display());
                        sess.root_dir = root;
                        sess.cwd = PathBuf::new();
                        sess.user = Some(user);
                        send_reply(&mut write_half, "230 User logged in").await?;
                        continue;
                    }
                }
                send_reply(&mut write_half, "530 Login incorrect").await?;
            }
            "SYST" => {
                send_reply(&mut write_half, "215 UNIX Type: L8").await?;
            }
            "FEAT" => {
                let feat = "211-Features:\r\n UTF8\r\n SIZE\r\n MDTM\r\n REST STREAM\r\n PASV\r\n EPSV\r\n MLST type*;size*;modify*;\r\n211 End";
                send_reply(&mut write_half, feat).await?;
            }
            "OPTS" => {
                send_reply(&mut write_half, "200 OK").await?;
            }
            "TYPE" => {
                send_reply(&mut write_half, "200 Type set to binary").await?;
            }
            "MODE" | "STRU" | "NOOP" | "ALLO" => {
                send_reply(&mut write_half, "200 OK").await?;
            }
            "QUIT" => {
                send_reply(&mut write_half, "221 Goodbye").await?;
                break;
            }
            _ => {
                if sess.user.is_none() {
                    send_reply(&mut write_half, "530 Please login with USER and PASS").await?;
                    continue;
                }
                handle_authed_cmd(&mut sess, &mut write_half, &cmd, arg).await?;
            }
        }
    }
    Ok(())
}

async fn handle_authed_cmd(
    sess: &mut Session,
    out: &mut tokio::net::tcp::OwnedWriteHalf,
    cmd: &str,
    arg: &str,
) -> std::io::Result<()> {
    match cmd {
        "PWD" | "XPWD" => {
            let p = sess.pwd_string();
            send_reply(out, &format!("257 \"{}\" is current directory", p)).await?;
        }
        "CWD" => {
            if let Some((rel, abs)) = sess.resolve_path(arg) {
                if fs::metadata(&abs).await.map(|m| m.is_dir()).unwrap_or(false) {
                    sess.cwd = rel;
                    send_reply(out, "250 Directory changed").await?;
                    return Ok(());
                }
            }
            send_reply(out, "550 Directory not found").await?;
        }
        "CDUP" => {
            sess.cwd.pop();
            send_reply(out, "250 Directory changed").await?;
        }
        "MKD" | "XMKD" => {
            if let Some((_, abs)) = sess.resolve_path(arg) {
                match fs::create_dir_all(&abs).await {
                    Ok(_) => {
                        sess.docs_sync(&abs, false);
                        send_reply(out, &format!("257 \"{}\" created", arg)).await?;
                        return Ok(());
                    }
                    Err(e) => {
                        send_reply(out, &format!("550 Failed to create dir: {}", e)).await?;
                        return Ok(());
                    }
                }
            }
            send_reply(out, "550 Invalid path").await?;
        }
        "RMD" | "XRMD" => {
            if let Some((rel, abs)) = sess.resolve_path(arg) {
                if !rel.as_os_str().is_empty() && fs::remove_dir_all(&abs).await.is_ok() {
                    sess.docs_sync(&abs, true);
                    send_reply(out, "250 Directory removed").await?;
                    return Ok(());
                }
            }
            send_reply(out, "550 Failed to remove directory").await?;
        }
        "DELE" => {
            if let Some((_, abs)) = sess.resolve_path(arg) {
                if let Some(e) = sess.db_file_entry(&abs) {
                    // Stop showing the entry in DB-backed listings once its hardlink is gone.
                    let _ = sess.state.db.update_asset_sorted_path(&e.id, None);
                }
                if fs::remove_file(&abs).await.is_ok() {
                    sess.docs_sync(&abs, true);
                    send_reply(out, "250 File deleted").await?;
                    return Ok(());
                }
            }
            send_reply(out, "550 File not found").await?;
        }
        "RNFR" => {
            if let Some((_, abs)) = sess.resolve_path(arg) {
                if abs.exists() {
                    sess.rename_from = Some(abs);
                    send_reply(out, "350 Ready for RNTO").await?;
                    return Ok(());
                }
            }
            send_reply(out, "550 Source not found").await?;
        }
        "RNTO" => {
            let src_opt = sess.rename_from.take();
            let dst_opt = sess.resolve_path(arg);
            if let (Some(src), Some((_, dst))) = (src_opt, dst_opt) {
                let src_entry = sess.db_file_entry(&src);
                if fs::rename(&src, &dst).await.is_ok() {
                    sess.docs_sync(&src, true);
                    sess.docs_sync(&dst, false);
                    if let Some(e) = src_entry {
                        // Keep DB-backed listings in sync when a file is renamed inside Photos/Videos.
                        let new_path = dst
                            .parent()
                            .and_then(|p| sess.db_folder_media_type(p).map(|_| p))
                            .map(|_| dst.to_string_lossy().to_string());
                        let _ = sess
                            .state
                            .db
                            .update_asset_sorted_path(&e.id, new_path.as_deref());
                    }
                    send_reply(out, "250 Renamed").await?;
                    return Ok(());
                }
            }
            send_reply(out, "550 Rename failed").await?;
        }
        "SIZE" => {
            if let Some((_, abs)) = sess.resolve_path(arg) {
                if let Some(e) = sess.db_file_entry(&abs) {
                    send_reply(out, &format!("213 {}", e.file_size)).await?;
                    return Ok(());
                }
                let candidate = if fs::metadata(&abs).await.map(|m| m.is_file()).unwrap_or(false) {
                    Some(abs)
                } else if let Some(fname) = abs.file_name() {
                    let p1 = sess.root_dir.join("Photos").join(fname);
                    let p2 = sess.root_dir.join("Videos").join(fname);
                    if p1.is_file() { Some(p1) } else if p2.is_file() { Some(p2) } else { None }
                } else {
                    None
                };
                if let Some(p) = candidate {
                    if let Ok(m) = fs::metadata(&p).await {
                        send_reply(out, &format!("213 {}", m.len())).await?;
                        return Ok(());
                    }
                }
            }
            send_reply(out, "550 File not found").await?;
        }
        "MDTM" => {
            if let Some((_, abs)) = sess.resolve_path(arg) {
                if let Some(e) = sess.db_file_entry(&abs) {
                    let dt = DateTime::parse_from_rfc3339(&e.taken_at)
                        .map(|d| d.with_timezone(&Utc))
                        .unwrap_or_else(|_| Utc::now());
                    send_reply(out, &format!("213 {}", dt.format("%Y%m%d%H%M%S"))).await?;
                    return Ok(());
                }
                let candidate = if fs::metadata(&abs).await.map(|m| m.is_file()).unwrap_or(false) {
                    Some(abs)
                } else if let Some(fname) = abs.file_name() {
                    let p1 = sess.root_dir.join("Photos").join(fname);
                    let p2 = sess.root_dir.join("Videos").join(fname);
                    if p1.is_file() { Some(p1) } else if p2.is_file() { Some(p2) } else { None }
                } else {
                    None
                };
                if let Some(p) = candidate {
                    if let Ok(m) = fs::metadata(&p).await {
                        let dt = m
                            .modified()
                            .ok()
                            .map(DateTime::<Utc>::from)
                            .unwrap_or_else(Utc::now);
                        send_reply(out, &format!("213 {}", dt.format("%Y%m%d%H%M%S"))).await?;
                        return Ok(());
                    }
                }
            }
            send_reply(out, "550 File not found").await?;
        }
        "REST" => {
            sess.rest_offset = arg.parse::<u64>().unwrap_or(0);
            send_reply(out, &format!("350 Restarting at {}", sess.rest_offset)).await?;
        }
        "PASV" => {
            let bind_ip = match sess.local_ip {
                IpAddr::V4(v4) => v4,
                IpAddr::V6(_) => std::net::Ipv4Addr::UNSPECIFIED,
            };
            match TcpListener::bind((bind_ip, 0)).await {
                Ok(listener) => {
                    let port = listener.local_addr()?.port();
                    let oct = bind_ip.octets();
                    let p1 = port / 256;
                    let p2 = port % 256;
                    sess.pasv_listener = Some(listener);
                    send_reply(
                        out,
                        &format!(
                            "227 Entering Passive Mode ({},{},{},{},{},{})",
                            oct[0], oct[1], oct[2], oct[3], p1, p2
                        ),
                    )
                    .await?;
                }
                Err(e) => send_reply(out, &format!("425 PASV failed: {}", e)).await?,
            }
        }
        "EPSV" => {
            match TcpListener::bind((sess.local_ip, 0)).await {
                Ok(listener) => {
                    let port = listener.local_addr()?.port();
                    sess.pasv_listener = Some(listener);
                    send_reply(out, &format!("229 Entering Extended Passive Mode (|||{}|)", port))
                        .await?;
                }
                Err(e) => send_reply(out, &format!("425 EPSV failed: {}", e)).await?,
            }
        }
        "LIST" | "NLST" | "MLSD" => {
            // Strip optional flags like "-la" from LIST
            let clean_arg = arg
                .split_whitespace()
                .filter(|t| !t.starts_with('-'))
                .collect::<Vec<_>>()
                .join(" ");
            let target = match sess.resolve_path(&clean_arg) {
                Some((_, abs)) => abs,
                None => sess.root_dir.join(&sess.cwd),
            };
            send_reply(out, "150 Opening data connection for directory list").await?;
            let Some(mut data) = sess.accept_data().await else {
                send_reply(out, "425 Failed to open data connection").await?;
                return Ok(());
            };

            let mut listing = String::new();
            // Photos/Videos are indexed in SQLite: answer the listing from the DB so a
            // Raspberry Pi microSD is not stat()-ed for every file on every refresh.
            let db_entries = sess
                .db_folder_media_type(&target)
                .and_then(|media_type| {
                    sess.user.as_ref().and_then(|u| {
                        sess.state
                            .db
                            .list_folder_entries(&u.id, media_type)
                            .ok()
                    })
                })
                .filter(|entries| !entries.is_empty());

            if let Some(entries) = db_entries {
                let mut indexed: std::collections::HashSet<String> = std::collections::HashSet::new();
                for e in entries {
                    let name = Path::new(&e.sorted_path)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(&e.filename)
                        .to_string();
                    let mtime = DateTime::parse_from_rfc3339(&e.taken_at)
                        .map(|d| d.with_timezone(&Utc))
                        .unwrap_or_else(|_| Utc::now());
                    listing.push_str(&listing_line(
                        cmd,
                        &name,
                        e.file_size as u64,
                        false,
                        mtime,
                    ));
                    indexed.insert(name);
                }

                let _ = indexed;
            } else if let Some((uid, rel)) = sess.user.as_ref().and_then(|u| {
                let docs = sess.root_dir.join("Documents");
                if target.starts_with(&docs) {
                    drive::rel_of(&docs, &target).map(|r| (u.id.clone(), r))
                } else {
                    None
                }
            }) {
                // Documents: served from the SQLite index, no readdir/stat on the SD card.
                let docs = sess.root_dir.join("Documents");
                let db = sess.state.db.clone();
                let mut kids = db.drive_list(&uid, &rel).unwrap_or_default();
                if kids.is_empty() {
                    let (db2, uid2, d2, t2) = (db.clone(), uid.clone(), docs.clone(), target.clone());
                    let _ = tokio::task::spawn_blocking(move || drive::index_dir(&db2, &uid2, &d2, &t2)).await;
                    kids = db.drive_list(&uid, &rel).unwrap_or_default();
                }
                for k in kids {
                    if k.name.starts_with('.') {
                        continue;
                    }
                    let mtime = DateTime::parse_from_rfc3339(&k.modified_at)
                        .map(|d| d.with_timezone(&Utc))
                        .unwrap_or_else(|_| Utc::now());
                    listing.push_str(&listing_line(cmd, &k.name, k.file_size as u64, k.is_dir, mtime));
                }
            } else if let Ok(mut rd) = fs::read_dir(&target).await {
                while let Ok(Some(entry)) = rd.next_entry().await {
                    let name = entry.file_name().to_string_lossy().to_string();
                    if name.starts_with('.') {
                        continue;
                    }
                    if let Ok(meta) = entry.metadata().await {
                        let mtime = meta
                            .modified()
                            .ok()
                            .map(DateTime::<Utc>::from)
                            .unwrap_or_else(Utc::now);
                        listing.push_str(&listing_line(
                            cmd,
                            &name,
                            meta.len(),
                            meta.is_dir(),
                            mtime,
                        ));
                    }
                }
            }
            let _ = data.write_all(listing.as_bytes()).await;
            let _ = data.shutdown().await;
            send_reply(out, "226 Transfer complete").await?;
        }
        "RETR" => {
            let offset = std::mem::take(&mut sess.rest_offset);
            let Some((_, abs)) = sess.resolve_path(arg) else {
                send_reply(out, "550 Invalid path").await?;
                return Ok(());
            };
            // Resolve mapped Photos/Videos entries through SQLite (fast) before touching disk.
            let mut file_res = None;
            if let Some(e) = sess.db_file_entry(&abs) {
                file_res = File::open(&e.original_path).await.ok();
            }
            if file_res.is_none() {
                file_res = File::open(&abs).await.ok();
            }
            let Some(mut file) = file_res else {
                send_reply(out, "550 File not found").await?;
                return Ok(());
            };
            if offset > 0 {
                let _ = file.seek(std::io::SeekFrom::Start(offset)).await;
            }
            send_reply(out, "150 Opening data connection for download").await?;
            let Some(mut data) = sess.accept_data().await else {
                send_reply(out, "425 Failed to open data connection").await?;
                return Ok(());
            };
            let mut buf = vec![0u8; 256 * 1024];
            loop {
                match file.read(&mut buf).await {
                    Ok(0) => break,
                    Ok(n) => {
                        if data.write_all(&buf[..n]).await.is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            let _ = data.shutdown().await;
            send_reply(out, "226 Transfer complete").await?;
        }
        "STOR" | "APPE" => {
            let started = std::time::Instant::now();
            let offset = std::mem::take(&mut sess.rest_offset);
            let is_append = cmd == "APPE" || offset > 0;
            let Some((_, abs)) = sess.resolve_path(arg) else {
                send_reply(out, "550 Invalid path").await?;
                return Ok(());
            };
            if let Some(parent) = abs.parent() {
                let _ = fs::create_dir_all(parent).await;
            }

            // Upload into a hidden "<name>.ftppart" file and only rename it to the real name
            // after a clean finish. Interrupted transfers therefore never look like finished
            // files to the inbox watcher or to directory listings; REST/APPE resume the part.
            let part = abs.with_file_name(format!(
                ".{}.ftppart",
                abs.file_name().and_then(|n| n.to_str()).unwrap_or("upload")
            ));
            if is_append && !part.exists() && abs.exists() {
                let _ = fs::rename(&abs, &part).await;
            }
            let file_res = if is_append {
                let mut f = OpenOptions::new().create(true).write(true).open(&part).await;
                if let Ok(ref mut file) = f {
                    if cmd == "APPE" {
                        let _ = file.seek(std::io::SeekFrom::End(0)).await;
                    } else {
                        let _ = file.seek(std::io::SeekFrom::Start(offset)).await;
                    }
                }
                f
            } else {
                File::create(&part).await
            };
            let Ok(file) = file_res else {
                send_reply(out, "550 Cannot open file for writing").await?;
                return Ok(());
            };

            send_reply(out, "150 Opening data connection for upload").await?;
            let Some(mut data) = sess.accept_data().await else {
                send_reply(out, "425 Failed to open data connection").await?;
                return Ok(());
            };

            let mut writer = BufWriter::with_capacity(256 * 1024, file);
            let mut h256 = Sha256::new();
            let mut h1 = Sha1::new();
            let mut buf = vec![0u8; 256 * 1024];
            let mut transferred: u64 = 0;

            loop {
                match data.read(&mut buf).await {
                    Ok(0) => break,
                    Ok(n) => {
                        if !is_append {
                            h256.update(&buf[..n]);
                            h1.update(&buf[..n]);
                        }
                        transferred += n as u64;
                        if writer.write_all(&buf[..n]).await.is_err() {
                            drop(writer);
                            send_reply(out, "451 Write error").await?;
                            return Ok(());
                        }
                    }
                    Err(_) => {
                        let _ = writer.flush().await;
                        drop(writer);
                        warn!(
                            "FTP {} interrupted for {} after {:.1} MB",
                            cmd,
                            abs.display(),
                            transferred as f64 / (1024.0 * 1024.0)
                        );
                        send_reply(out, "426 Connection closed; transfer aborted").await?;
                        return Ok(());
                    }
                }
            }
            let _ = writer.flush().await;
            drop(writer);

            if let Err(e) = fs::rename(&part, &abs).await {
                warn!("FTP could not finalize {}: {}", abs.display(), e);
                send_reply(out, "451 Could not finalize file").await?;
                return Ok(());
            }
            sess.docs_sync(&abs, false);
            send_reply(out, "226 Transfer complete").await?;

            // Background Immich-style processing: organize by date (uploads/<user_id>/YYYY/YYYY-MM-DD/),
            // leave 0-byte hardlink in user's private FTP folder, index in SQLite, generate thumbnail!
            let filename = abs
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("upload")
                .to_string();
            if !filename.starts_with('.') && classify_media(&abs).is_some() {
                if let Some(ref user) = sess.user {
                    let db = sess.state.db.clone();
                    let db2 = sess.state.db.clone();
                    let cfg = sess.state.config.clone();
                    let cfg2 = sess.state.config.clone();
                    let sem = sess.state.thumb_sem.clone();
                    let uid = user.id.clone();
                    let ftp_root = sess.root_dir.clone();
                    let p = abs.clone();
                    let fname = filename.clone();
                    let elapsed = started.elapsed().as_secs_f64();
                    let prehashed = if !is_append {
                        Some((hex::encode(h256.finalize()), bytes_to_base64(&h1.finalize())))
                    } else {
                        None
                    };

                    tokio::spawn(async move {
                        let res = tokio::task::spawn_blocking(move || {
                            ingest_and_organize_dated(&db, &cfg, &uid, &ftp_root, &p, &fname, prehashed)
                        })
                        .await;

                        match res {
                            Ok(Ok(PrehashedIngest::Created(asset))) => {
                                info!(
                                    "FTP organized & indexed: {} ({:.1} MB in {:.1}s) -> {}",
                                    asset.filename,
                                    asset.file_size as f64 / (1024.0 * 1024.0),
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
                                    "FTP duplicate deduplicated via hardlink (0 extra bytes): {} (existing={})",
                                    filename, existing_id
                                );
                            }
                            Err(e) => warn!("FTP background task failed: {}", e),
                            Ok(Err(e)) => warn!("FTP ingest failed for {}: {}", filename, e),
                        }
                    });
                }
            }
        }
        _ => {
            send_reply(out, &format!("502 Command {} not implemented", cmd)).await?;
        }
    }
    Ok(())
}
