//! SQLite index of each user's WebDAV home (`ftp/<user>/Documents`).
//! Listings/PROPFIND are answered from the DB; the disk is only touched for file bytes.

use chrono::{DateTime, Utc};
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

use crate::config::Config;
use crate::db::{Database, User};

type Row = (String, String, String, bool, i64, String, String);

pub fn docs_root(cfg: &Config, user: &User) -> PathBuf {
    cfg.ftp_user_dir(&user.username, &user.id).join("Documents")
}

pub fn is_temp(name: &str) -> bool {
    name.contains(".davtmp-") || name.ends_with(".ftppart")
}

/// Path relative to `root`, joined with `/` ("" for root itself).
pub fn rel_of(root: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(root).ok()?;
    let parts: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_string())
        .collect();
    Some(parts.join("/"))
}

fn row_for(root: &Path, path: &Path, meta: &std::fs::Metadata) -> Option<Row> {
    let rel = rel_of(root, path)?;
    if rel.is_empty() {
        return None;
    }
    let name = path.file_name()?.to_string_lossy().to_string();
    if is_temp(&name) {
        return None;
    }
    let parent = rel.rsplit_once('/').map(|(p, _)| p.to_string()).unwrap_or_default();
    let modified = meta
        .modified()
        .ok()
        .map(DateTime::<Utc>::from)
        .unwrap_or_else(Utc::now)
        .to_rfc3339();
    let mime = if meta.is_dir() {
        String::new()
    } else {
        mime_guess::from_path(&name).first_or_octet_stream().to_string()
    };
    Some((rel, parent, name, meta.is_dir(), if meta.is_dir() { 0 } else { meta.len() as i64 }, modified, mime))
}

/// Index one path plus any missing ancestor folders.
pub fn index_path(db: &Database, user_id: &str, root: &Path, path: &Path) {
    let mut rows = Vec::new();
    let mut cur = Some(path);
    while let Some(p) = cur {
        if p == root || !p.starts_with(root) {
            break;
        }
        if let Ok(m) = std::fs::metadata(p) {
            if let Some(r) = row_for(root, p, &m) {
                rows.push(r);
            }
        }
        cur = p.parent();
    }
    let _ = db.drive_put_many(user_id, &rows);
}

/// Index a path and everything below it (after MKCOL / COPY / MOVE of a folder).
pub fn index_subtree(db: &Database, user_id: &str, root: &Path, path: &Path) {
    index_path(db, user_id, root, path);
    let mut rows = Vec::new();
    for e in WalkDir::new(path).min_depth(1).follow_links(false).into_iter().filter_map(|e| e.ok()) {
        if let Ok(m) = e.metadata() {
            if let Some(r) = row_for(root, e.path(), &m) {
                rows.push(r);
            }
        }
    }
    let _ = db.drive_put_many(user_id, &rows);
}

/// Index the direct children of one folder (lazy fill of an unindexed folder).
pub fn index_dir(db: &Database, user_id: &str, root: &Path, dir: &Path) {
    let mut rows = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            if let Ok(m) = e.metadata() {
                if let Some(r) = row_for(root, &e.path(), &m) {
                    rows.push(r);
                }
            }
        }
    }
    let _ = db.drive_put_many(user_id, &rows);
}

/// Full walk: upsert changed entries and prune rows whose file vanished.
/// Returns (updated, removed).
pub fn reconcile(db: &Database, cfg: &Config, user: &User) -> (usize, usize) {
    let root = docs_root(cfg, user);
    if std::fs::create_dir_all(&root).is_err() {
        return (0, 0);
    }
    let snapshot = db.drive_snapshot(&user.id).unwrap_or_default();
    let mut seen = std::collections::HashSet::new();
    let mut changed = Vec::new();
    for e in WalkDir::new(&root).min_depth(1).follow_links(false).into_iter().filter_map(|e| e.ok()) {
        let Ok(m) = e.metadata() else { continue };
        let Some(row) = row_for(&root, e.path(), &m) else { continue };
        seen.insert(row.0.clone());
        let same = snapshot
            .get(&row.0)
            .map(|(sz, md)| *sz == row.4 && *md == row.5)
            .unwrap_or(false);
        if !same {
            changed.push(row);
        }
    }
    let stale: Vec<String> = snapshot.keys().filter(|k| !seen.contains(*k)).cloned().collect();
    let _ = db.drive_put_many(&user.id, &changed);
    let _ = db.drive_remove_many(&user.id, &stale);
    (changed.len(), stale.len())
}
