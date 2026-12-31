use anyhow::Result;
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub struct Database {
    conn: Arc<Mutex<Connection>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct User {
    pub id: String,
    pub username: String,
    pub role: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Asset {
    pub id: String,
    pub user_id: String,
    pub original_path: String,
    pub thumb_path: Option<String>,
    pub filename: String,
    pub mime_type: String,
    pub media_type: String,
    pub file_size: i64,
    pub sha256: String,
    pub sha1_b64: Option<String>,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub taken_at: String,
    pub camera_make: Option<String>,
    pub camera_model: Option<String>,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    pub is_favorite: bool,
    pub source: String,
    pub device_asset_id: Option<String>,
    pub device_id: Option<String>,
    pub created_at: String,
    /// Hardlink path inside the user's clean ftp/<user>/Photos or ftp/<user>/Videos folder.
    /// `None` means the asset is not exposed through FTP/WebDAV/Samba yet.
    pub sorted_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Album {
    pub id: String,
    pub user_id: String,
    pub name: String,
    pub asset_count: i64,
    pub cover_asset_id: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct LibraryStats {
    pub total_assets: i64,
    pub total_images: i64,
    pub total_videos: i64,
    pub total_bytes: i64,
}

/// Lightweight row used to answer FTP/WebDAV directory listings straight from SQLite
/// instead of stat()-ing every file on the microSD card.
#[derive(Debug, Clone, Serialize)]
pub struct FolderEntry {
    pub id: String,
    pub filename: String,
    pub file_size: i64,
    pub taken_at: String,
    pub original_path: String,
    pub mime_type: String,
    pub sorted_path: String,
}

/// One file or folder inside the user's WebDAV home (`ftp/<user>/Documents`), indexed so
/// WebDAV listings/PROPFIND can be answered from SQLite instead of scanning the disk.
#[derive(Debug, Clone, Serialize)]
pub struct DriveEntry {
    pub id: String,
    pub rel_path: String,
    pub parent: String,
    pub name: String,
    pub is_dir: bool,
    pub file_size: i64,
    pub modified_at: String,
    pub mime_type: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlogPost {
    pub id: String,
    pub user_id: String,
    pub title: String,
    pub folder: String,
    pub tags: Vec<String>,
    pub content_html: String,
    pub created_at: String,
    pub expires_at: Option<String>,
    pub views: i64,
    pub expired: bool,
}

impl Database {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path)?;
        conn.execute_batch(
            "
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA foreign_keys = ON;
            PRAGMA busy_timeout = 5000;
            PRAGMA cache_size = -8000;
            PRAGMA temp_store = FILE;
            PRAGMA mmap_size = 0;

            CREATE TABLE IF NOT EXISTS users (
                id TEXT PRIMARY KEY,
                username TEXT UNIQUE NOT NULL,
                password_hash TEXT NOT NULL,
                role TEXT NOT NULL DEFAULT 'user',
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS sessions (
                token TEXT PRIMARY KEY,
                user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                created_at TEXT NOT NULL,
                expires_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS assets (
                id TEXT PRIMARY KEY,
                user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                original_path TEXT NOT NULL,
                thumb_path TEXT,
                filename TEXT NOT NULL,
                mime_type TEXT NOT NULL,
                media_type TEXT NOT NULL,
                file_size INTEGER NOT NULL,
                sha256 TEXT NOT NULL,
                width INTEGER,
                height INTEGER,
                taken_at TEXT NOT NULL,
                camera_make TEXT,
                camera_model TEXT,
                latitude REAL,
                longitude REAL,
                is_favorite INTEGER NOT NULL DEFAULT 0,
                source TEXT NOT NULL DEFAULT 'upload',
                device_asset_id TEXT,
                device_id TEXT,
                created_at TEXT NOT NULL,
                sorted_path TEXT
            );

            CREATE INDEX IF NOT EXISTS idx_assets_user_taken ON assets(user_id, taken_at DESC);
            CREATE INDEX IF NOT EXISTS idx_assets_sha256 ON assets(user_id, sha256);
            CREATE INDEX IF NOT EXISTS idx_assets_path ON assets(original_path);

            CREATE TABLE IF NOT EXISTS albums (
                id TEXT PRIMARY KEY,
                user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                name TEXT NOT NULL,
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS album_assets (
                album_id TEXT NOT NULL REFERENCES albums(id) ON DELETE CASCADE,
                asset_id TEXT NOT NULL REFERENCES assets(id) ON DELETE CASCADE,
                added_at TEXT NOT NULL,
                PRIMARY KEY (album_id, asset_id)
            );

            CREATE TABLE IF NOT EXISTS album_users (
                album_id TEXT NOT NULL REFERENCES albums(id) ON DELETE CASCADE,
                user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                role TEXT NOT NULL DEFAULT 'editor',
                created_at TEXT NOT NULL,
                PRIMARY KEY (album_id, user_id)
            );

            CREATE TABLE IF NOT EXISTS iphone_trusted_devices (
                udid TEXT PRIMARY KEY,
                user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                username TEXT NOT NULL,
                device_name TEXT,
                auto_sync INTEGER NOT NULL DEFAULT 1,
                last_sync_at TEXT,
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS iphone_imported_files (
                udid TEXT NOT NULL,
                rel_path TEXT NOT NULL,
                file_size INTEGER NOT NULL,
                user_id TEXT NOT NULL,
                imported_at TEXT NOT NULL,
                PRIMARY KEY (udid, rel_path, file_size)
            );

            CREATE TABLE IF NOT EXISTS drive_entries (
                id TEXT PRIMARY KEY,
                user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                rel_path TEXT NOT NULL,
                parent TEXT NOT NULL,
                name TEXT NOT NULL,
                is_dir INTEGER NOT NULL,
                file_size INTEGER NOT NULL,
                modified_at TEXT NOT NULL,
                mime_type TEXT NOT NULL,
                UNIQUE(user_id, rel_path)
            );

            CREATE INDEX IF NOT EXISTS idx_drive_parent ON drive_entries(user_id, parent);

            CREATE TABLE IF NOT EXISTS blog_posts (
                id TEXT PRIMARY KEY,
                user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                title TEXT NOT NULL,
                folder TEXT NOT NULL,
                tags_json TEXT NOT NULL,
                content_html TEXT NOT NULL,
                created_at TEXT NOT NULL,
                expires_at TEXT,
                views INTEGER NOT NULL DEFAULT 0
            );

            CREATE TABLE IF NOT EXISTS blog_assets (
                post_id TEXT NOT NULL REFERENCES blog_posts(id) ON DELETE CASCADE,
                filename TEXT NOT NULL,
                mime_type TEXT NOT NULL,
                data BLOB NOT NULL,
                PRIMARY KEY (post_id, filename)
            );

            CREATE TABLE IF NOT EXISTS note_index (
                user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                rel_path TEXT NOT NULL,
                note_id TEXT NOT NULL,
                title TEXT NOT NULL,
                folder TEXT NOT NULL,
                tags_json TEXT NOT NULL DEFAULT '[]',
                updated_at TEXT NOT NULL,
                thumbnail TEXT,
                file_size INTEGER NOT NULL DEFAULT 0,
                mtime_ms INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (user_id, rel_path)
            );

            CREATE INDEX IF NOT EXISTS idx_note_index_user_updated
                ON note_index(user_id, updated_at DESC);
            ",
        )?;

        // Safe migrations for existing databases
        let _ = conn.execute("ALTER TABLE assets ADD COLUMN device_asset_id TEXT", []);
        let _ = conn.execute("ALTER TABLE assets ADD COLUMN device_id TEXT", []);
        let _ = conn.execute("ALTER TABLE assets ADD COLUMN sha1_b64 TEXT", []);
        let _ = conn.execute("ALTER TABLE assets ADD COLUMN duration_ms INTEGER", []);
        let _ = conn.execute("ALTER TABLE assets ADD COLUMN sorted_path TEXT", []);
        let _ = conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_assets_device ON assets(user_id, device_id, device_asset_id)",
            [],
        );
        let _ = conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_assets_sha1 ON assets(user_id, sha1_b64)",
            [],
        );
        let _ = conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_assets_sorted ON assets(user_id, sorted_path)",
            [],
        );

        // Runtime settings & Apache Ranger-style RBAC tables
        conn.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS app_settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS rbac_groups (
                id TEXT PRIMARY KEY,
                name TEXT UNIQUE NOT NULL,
                description TEXT NOT NULL DEFAULT '',
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS rbac_user_groups (
                user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                group_id TEXT NOT NULL REFERENCES rbac_groups(id) ON DELETE CASCADE,
                PRIMARY KEY (user_id, group_id)
            );

            CREATE TABLE IF NOT EXISTS rbac_policies (
                id TEXT PRIMARY KEY,
                name TEXT UNIQUE NOT NULL,
                description TEXT NOT NULL DEFAULT '',
                service TEXT NOT NULL,
                resource TEXT NOT NULL,
                effect TEXT NOT NULL,
                users_json TEXT NOT NULL DEFAULT '[]',
                groups_json TEXT NOT NULL DEFAULT '[]',
                perms_json TEXT NOT NULL DEFAULT '[]',
                is_enabled INTEGER NOT NULL DEFAULT 1,
                priority INTEGER NOT NULL DEFAULT 100,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS rbac_audit_logs (
                id TEXT PRIMARY KEY,
                user_id TEXT,
                username TEXT NOT NULL,
                service TEXT NOT NULL,
                resource TEXT NOT NULL,
                perm TEXT NOT NULL,
                decision TEXT NOT NULL,
                policy_name TEXT,
                detail TEXT NOT NULL DEFAULT '',
                created_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_rbac_audit_created
                ON rbac_audit_logs(created_at DESC);
            ",
        )?;

        // Seed default Ranger RBAC groups & policies (idempotent)
        let now = Utc::now().to_rfc3339();
        conn.execute(
            "INSERT OR IGNORE INTO rbac_groups (id, name, description, created_at)
             VALUES ('grp-admins', 'admins', 'Full system & storage administrators', ?1)",
            params![now],
        )?;
        conn.execute(
            "INSERT OR IGNORE INTO rbac_groups (id, name, description, created_at)
             VALUES ('grp-users', 'users', 'Standard photo, video, notes & WebDAV users', ?1)",
            params![now],
        )?;

        // Ensure existing users belong to their matching default group
        conn.execute(
            "INSERT OR IGNORE INTO rbac_user_groups (user_id, group_id)
             SELECT id, CASE WHEN role = 'admin' THEN 'grp-admins' ELSE 'grp-users' END
             FROM users",
            [],
        )?;

        let default_policies: &[(&str, &str, &str, &str, &str, &str, &str, &str, &str, i32)] = &[
            (
                "pol-default-admins-all",
                "default-admins-all",
                "Allow admins full access to all services & resources",
                "*",
                "*",
                "allow",
                "[]",
                r#"["admins"]"#,
                r#"["read","write","delete","execute","admin"]"#,
                100,
            ),
            (
                "pol-default-users-media",
                "default-users-media",
                "Allow standard users to manage their own photos, videos, albums & iPhone sync",
                "media",
                "media:*",
                "allow",
                "[]",
                r#"["users"]"#,
                r#"["read","write","delete","execute"]"#,
                50,
            ),
            (
                "pol-default-users-notes",
                "default-users-notes",
                "Allow standard users to view & manage blog and shared notes",
                "notes",
                "notes:*",
                "allow",
                "[]",
                r#"["users"]"#,
                r#"["read","write","delete"]"#,
                50,
            ),
            (
                "pol-default-users-storage",
                "default-users-storage",
                "Allow standard users to access their own WebDAV & FTP space",
                "storage",
                "storage:*",
                "allow",
                "[]",
                r#"["users"]"#,
                r#"["read","write","delete","execute"]"#,
                50,
            ),
        ];
        for (id, name, desc, svc, res, eff, users_j, groups_j, perms_j, prio) in default_policies {
            conn.execute(
                "INSERT OR IGNORE INTO rbac_policies
                 (id, name, description, service, resource, effect, users_json, groups_json, perms_json, is_enabled, priority, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 1, ?10, ?11, ?11)",
                params![id, name, desc, svc, res, eff, users_j, groups_j, perms_j, prio, now],
            )?;
        }

        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    pub fn user_count(&self) -> Result<i64> {
        let conn = self.conn.lock().unwrap();
        let count: i64 = conn.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))?;
        Ok(count)
    }

    pub fn get_first_admin_id(&self) -> Result<Option<String>> {
        let conn = self.conn.lock().unwrap();
        let id = conn
            .query_row(
                "SELECT id FROM users WHERE role = 'admin' ORDER BY created_at ASC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?;
        Ok(id)
    }

    pub fn create_user(&self, id: &str, username: &str, password_hash: &str, role: &str) -> Result<User> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO users (id, username, password_hash, role, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![id, username, password_hash, role, now],
        )?;
        let grp_id = if role == "admin" { "grp-admins" } else { "grp-users" };
        let _ = conn.execute(
            "INSERT OR IGNORE INTO rbac_user_groups (user_id, group_id) VALUES (?1, ?2)",
            params![id, grp_id],
        );
        Ok(User {
            id: id.to_string(),
            username: username.to_string(),
            role: role.to_string(),
            created_at: now,
        })
    }

    pub fn find_user_for_login(&self, username: &str) -> Result<Option<(User, String)>> {
        let conn = self.conn.lock().unwrap();
        let row = conn
            .query_row(
                "SELECT id, username, role, created_at, password_hash FROM users WHERE username = ?1",
                params![username],
                |r| {
                    Ok((
                        User {
                            id: r.get(0)?,
                            username: r.get(1)?,
                            role: r.get(2)?,
                            created_at: r.get(3)?,
                        },
                        r.get::<_, String>(4)?,
                    ))
                },
            )
            .optional()?;
        Ok(row)
    }

    pub fn list_users(&self) -> Result<Vec<User>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT id, username, role, created_at FROM users ORDER BY created_at ASC")?;
        let rows = stmt.query_map([], |r| {
            Ok(User {
                id: r.get(0)?,
                username: r.get(1)?,
                role: r.get(2)?,
                created_at: r.get(3)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn create_session(&self, token: &str, user_id: &str, expires_at: &str) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO sessions (token, user_id, created_at, expires_at) VALUES (?1, ?2, ?3, ?4)",
            params![token, user_id, now, expires_at],
        )?;
        Ok(())
    }

    pub fn get_user_by_session(&self, token: &str) -> Result<Option<User>> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        let user = conn
            .query_row(
                "SELECT u.id, u.username, u.role, u.created_at
                 FROM sessions s
                 JOIN users u ON u.id = s.user_id
                 WHERE s.token = ?1 AND s.expires_at > ?2",
                params![token, now],
                |r| {
                    Ok(User {
                        id: r.get(0)?,
                        username: r.get(1)?,
                        role: r.get(2)?,
                        created_at: r.get(3)?,
                    })
                },
            )
            .optional()?;
        Ok(user)
    }

    pub fn delete_session(&self, token: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM sessions WHERE token = ?1", params![token])?;
        Ok(())
    }

    pub fn update_user_password(&self, user_id: &str, new_password_hash: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE users SET password_hash = ?1 WHERE id = ?2",
            params![new_password_hash, user_id],
        )?;
        Ok(())
    }

    pub fn asset_exists_by_sha256(&self, user_id: &str, sha256: &str) -> Result<Option<String>> {
        let conn = self.conn.lock().unwrap();
        let id = conn
            .query_row(
                "SELECT id FROM assets WHERE user_id = ?1 AND sha256 = ?2 LIMIT 1",
                params![user_id, sha256],
                |r| r.get(0),
            )
            .optional()?;
        Ok(id)
    }

    pub fn asset_exists_by_path(&self, original_path: &str) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM assets WHERE original_path = ?1",
            params![original_path],
            |r| r.get(0),
        )?;
        Ok(count > 0)
    }

    pub fn insert_asset(&self, asset: &Asset) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO assets (
                id, user_id, original_path, thumb_path, filename, mime_type, media_type,
                file_size, sha256, sha1_b64, width, height, taken_at, camera_make, camera_model,
                latitude, longitude, is_favorite, source, device_asset_id, device_id, created_at,
                sorted_path
            ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23)",
            params![
                asset.id,
                asset.user_id,
                asset.original_path,
                asset.thumb_path,
                asset.filename,
                asset.mime_type,
                asset.media_type,
                asset.file_size,
                asset.sha256,
                asset.sha1_b64,
                asset.width,
                asset.height,
                asset.taken_at,
                asset.camera_make,
                asset.camera_model,
                asset.latitude,
                asset.longitude,
                if asset.is_favorite { 1 } else { 0 },
                asset.source,
                asset.device_asset_id,
                asset.device_id,
                asset.created_at,
                asset.sorted_path,
            ],
        )?;
        Ok(())
    }

    pub fn list_assets(
        &self,
        user_id: &str,
        favorite_only: bool,
        media_type: Option<&str>,
        search: Option<&str>,
        album_id: Option<&str>,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<Asset>> {
        let conn = self.conn.lock().unwrap();
        let mut sql = String::from(
            "SELECT a.id, a.user_id, a.original_path, a.thumb_path, a.filename, a.mime_type,
                    a.media_type, a.file_size, a.sha256, a.sha1_b64, a.width, a.height, a.taken_at,
                    a.camera_make, a.camera_model, a.latitude, a.longitude, a.is_favorite,
                    a.source, a.device_asset_id, a.device_id, a.created_at, a.sorted_path
             FROM assets a ",
        );

        let mut conditions = Vec::new();
        let mut param_values: Vec<rusqlite::types::Value> = Vec::new();

        if let Some(aid) = album_id {
            sql.push_str("JOIN album_assets aa ON aa.asset_id = a.id ");
            conditions.push("aa.album_id = ?".to_string());
            param_values.push(aid.to_string().into());
            // Allow reading any asset in an album owned by OR shared with this user.
            conditions.push(
                "(a.user_id = ? OR EXISTS (SELECT 1 FROM albums al WHERE al.id = aa.album_id AND al.user_id = ?) OR EXISTS (SELECT 1 FROM album_users au WHERE au.album_id = aa.album_id AND au.user_id = ?))"
                    .to_string(),
            );
            param_values.push(user_id.to_string().into());
            param_values.push(user_id.to_string().into());
            param_values.push(user_id.to_string().into());
        } else {
            conditions.push("a.user_id = ?".to_string());
            param_values.push(user_id.to_string().into());
        }

        if favorite_only {
            conditions.push("a.is_favorite = 1".to_string());
        }

        if let Some(mt) = media_type {
            if !mt.is_empty() && mt != "all" {
                conditions.push("a.media_type = ?".to_string());
                param_values.push(mt.to_string().into());
            }
        }

        if let Some(q) = search {
            let trimmed = q.trim();
            if !trimmed.is_empty() {
                conditions.push(
                    "(a.filename LIKE ? OR a.camera_make LIKE ? OR a.camera_model LIKE ? OR a.taken_at LIKE ?)"
                        .to_string(),
                );
                let pattern = format!("%{}%", trimmed);
                for _ in 0..4 {
                    param_values.push(pattern.clone().into());
                }
            }
        }

        sql.push_str("WHERE ");
        sql.push_str(&conditions.join(" AND "));
        sql.push_str(" ORDER BY a.taken_at DESC, a.created_at DESC LIMIT ? OFFSET ?");
        param_values.push(limit.into());
        param_values.push(offset.into());

        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(param_values), Self::row_to_asset)?;
        let mut assets = Vec::new();
        for r in rows {
            assets.push(r?);
        }
        Ok(assets)
    }

    pub fn get_asset(&self, id: &str, user_id: &str) -> Result<Option<Asset>> {
        let conn = self.conn.lock().unwrap();
        let asset = conn
            .query_row(
                "SELECT id, user_id, original_path, thumb_path, filename, mime_type,
                        media_type, file_size, sha256, sha1_b64, width, height, taken_at,
                        camera_make, camera_model, latitude, longitude, is_favorite,
                        source, device_asset_id, device_id, created_at, sorted_path
                 FROM assets WHERE id = ?1 AND user_id = ?2",
                params![id, user_id],
                Self::row_to_asset,
            )
            .optional()?;
        Ok(asset)
    }

    /// Returns an asset if it belongs to `user_id` OR is part of an album owned by
    /// or shared with `user_id` (via `album_users`).
    pub fn get_asset_accessible(&self, id: &str, user_id: &str) -> Result<Option<Asset>> {
        let conn = self.conn.lock().unwrap();
        let asset = conn
            .query_row(
                "SELECT a.id, a.user_id, a.original_path, a.thumb_path, a.filename, a.mime_type,
                        a.media_type, a.file_size, a.sha256, a.sha1_b64, a.width, a.height, a.taken_at,
                        a.camera_make, a.camera_model, a.latitude, a.longitude, a.is_favorite,
                        a.source, a.device_asset_id, a.device_id, a.created_at, a.sorted_path
                 FROM assets a
                 WHERE a.id = ?1
                   AND (
                     a.user_id = ?2
                     OR EXISTS (
                       SELECT 1 FROM album_assets aa
                       JOIN albums al ON al.id = aa.album_id
                       WHERE aa.asset_id = a.id
                         AND (
                           al.user_id = ?2
                           OR EXISTS (SELECT 1 FROM album_users au WHERE au.album_id = al.id AND au.user_id = ?2)
                         )
                     )
                   )",
                params![id, user_id],
                Self::row_to_asset,
            )
            .optional()?;
        Ok(asset)
    }

    pub fn update_asset_sha1(&self, id: &str, sha1_b64: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE assets SET sha1_b64 = ?1 WHERE id = ?2",
            params![sha1_b64, id],
        )?;
        Ok(())
    }

    pub fn find_asset_id_by_sha1(&self, user_id: &str, sha1_b64: &str) -> Result<Option<String>> {
        let conn = self.conn.lock().unwrap();
        let id = conn
            .query_row(
                "SELECT id FROM assets WHERE user_id = ?1 AND sha1_b64 = ?2 LIMIT 1",
                params![user_id, sha1_b64],
                |r| r.get(0),
            )
            .optional()?;
        Ok(id)
    }

    pub fn list_assets_missing_sha1(&self, limit: i64) -> Result<Vec<(String, String)>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, original_path FROM assets WHERE sha1_b64 IS NULL LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit], |r| Ok((r.get(0)?, r.get(1)?)))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn set_favorite(&self, id: &str, user_id: &str, fav: bool) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let n = conn.execute(
            "UPDATE assets SET is_favorite = ?1 WHERE id = ?2 AND user_id = ?3",
            params![if fav { 1 } else { 0 }, id, user_id],
        )?;
        Ok(n > 0)
    }

    pub fn update_asset_thumb(&self, id: &str, thumb_path: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE assets SET thumb_path = ?1 WHERE id = ?2",
            params![thumb_path, id],
        )?;
        Ok(())
    }

    pub fn update_asset_original_path(&self, id: &str, original_path: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE assets SET original_path = ?1 WHERE id = ?2",
            params![original_path, id],
        )?;
        Ok(())
    }

    pub fn update_asset_sorted_path(&self, id: &str, sorted_path: Option<&str>) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE assets SET sorted_path = ?1 WHERE id = ?2",
            params![sorted_path, id],
        )?;
        Ok(())
    }

    /// Directory listing for ftp/<user>/Photos or ftp/<user>/Videos answered from SQLite.
    /// Falls back to `original_path` when `sorted_path` is NULL (e.g. on filesystems like
    /// Zilog-FS NFSv3 that do not support hardlinks).
    pub fn list_folder_entries(&self, user_id: &str, media_type: &str) -> Result<Vec<FolderEntry>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, filename, file_size, taken_at, original_path, mime_type,
                    COALESCE(sorted_path, original_path)
             FROM assets
             WHERE user_id = ?1 AND media_type = ?2
             ORDER BY filename COLLATE NOCASE",
        )?;
        let rows = stmt.query_map(params![user_id, media_type], |r| {
            Ok(FolderEntry {
                id: r.get(0)?,
                filename: r.get(1)?,
                file_size: r.get(2)?,
                taken_at: r.get(3)?,
                original_path: r.get(4)?,
                mime_type: r.get(5)?,
                sorted_path: r.get(6)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn find_folder_entry(&self, user_id: &str, sorted_path: &str) -> Result<Option<FolderEntry>> {
        let conn = self.conn.lock().unwrap();
        let exact = conn
            .query_row(
                "SELECT id, filename, file_size, taken_at, original_path, mime_type, sorted_path
                 FROM assets WHERE user_id = ?1 AND sorted_path = ?2 LIMIT 1",
                params![user_id, sorted_path],
                |r| {
                    Ok(FolderEntry {
                        id: r.get(0)?,
                        filename: r.get(1)?,
                        file_size: r.get(2)?,
                        taken_at: r.get(3)?,
                        original_path: r.get(4)?,
                        mime_type: r.get(5)?,
                        sorted_path: r.get(6)?,
                    })
                },
            )
            .optional()?;
        if exact.is_some() {
            return Ok(exact);
        }

        // Virtual fallback for filesystems without hardlinks (e.g. Zilog-FS NFSv3) where
        // `sorted_path` is NULL: resolve `.../Photos/<name>` or `.../Videos/<name>` directly
        // against `original_path` suffix or `filename`.
        let p = std::path::Path::new(sorted_path);
        let Some(fname) = p.file_name().and_then(|n| n.to_str()) else {
            return Ok(None);
        };
        let folder = p
            .parent()
            .and_then(|par| par.file_name())
            .and_then(|n| n.to_str());
        let media_type = match folder {
            Some("Photos") => "image",
            Some("Videos") => "video",
            _ => return Ok(None),
        };
        let suffix = format!("%/{}", fname);
        let fallback = conn
            .query_row(
                "SELECT id, filename, file_size, taken_at, original_path, mime_type,
                        COALESCE(sorted_path, original_path)
                 FROM assets
                 WHERE user_id = ?1 AND media_type = ?2
                   AND (original_path LIKE ?3 OR filename = ?4)
                 ORDER BY CASE WHEN original_path LIKE ?3 THEN 0 ELSE 1 END
                 LIMIT 1",
                params![user_id, media_type, suffix, fname],
                |r| {
                    Ok(FolderEntry {
                        id: r.get(0)?,
                        filename: r.get(1)?,
                        file_size: r.get(2)?,
                        taken_at: r.get(3)?,
                        original_path: r.get(4)?,
                        mime_type: r.get(5)?,
                        sorted_path: r.get(6)?,
                    })
                },
            )
            .optional()?;
        Ok(fallback)
    }

    /// Rows whose hardlink is registered in ftp/<user>/Photos or Videos, for startup validation.
    pub fn list_linked_paths(&self, user_id: &str) -> Result<Vec<(String, String)>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, sorted_path FROM assets
             WHERE user_id = ?1 AND sorted_path IS NOT NULL",
        )?;
        let rows = stmt.query_map(params![user_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Insert or refresh one file/folder in the WebDAV home index.
    #[allow(clippy::too_many_arguments)]
    pub fn drive_put(
        &self,
        user_id: &str,
        rel_path: &str,
        parent: &str,
        name: &str,
        is_dir: bool,
        file_size: i64,
        modified_at: &str,
        mime_type: &str,
    ) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO drive_entries
                (id, user_id, rel_path, parent, name, is_dir, file_size, modified_at, mime_type)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(user_id, rel_path) DO UPDATE SET
                parent = excluded.parent,
                name = excluded.name,
                is_dir = excluded.is_dir,
                file_size = excluded.file_size,
                modified_at = excluded.modified_at,
                mime_type = excluded.mime_type",
            params![
                uuid::Uuid::new_v4().to_string(),
                user_id,
                rel_path,
                parent,
                name,
                is_dir as i32,
                file_size,
                modified_at,
                mime_type
            ],
        )?;
        Ok(())
    }

    /// Children of one WebDAV home folder (parent = "" for the root).
    pub fn drive_list(&self, user_id: &str, parent: &str) -> Result<Vec<DriveEntry>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, rel_path, parent, name, is_dir, file_size, modified_at, mime_type
             FROM drive_entries WHERE user_id = ?1 AND parent = ?2",
        )?;
        let rows = stmt.query_map(params![user_id, parent], drive_row)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn drive_get(&self, user_id: &str, rel_path: &str) -> Result<Option<DriveEntry>> {
        let conn = self.conn.lock().unwrap();
        let entry = conn
            .query_row(
                "SELECT id, rel_path, parent, name, is_dir, file_size, modified_at, mime_type
                 FROM drive_entries WHERE user_id = ?1 AND rel_path = ?2 LIMIT 1",
                params![user_id, rel_path],
                drive_row,
            )
            .optional()?;
        Ok(entry)
    }

    /// Remove one entry, or a whole subtree when `prefix` is a folder.
    pub fn drive_remove(&self, user_id: &str, rel_path: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "DELETE FROM drive_entries WHERE user_id = ?1 AND rel_path = ?2",
            params![user_id, rel_path],
        )?;
        conn.execute(
            "DELETE FROM drive_entries WHERE user_id = ?1 AND rel_path LIKE ?2 || '/%'",
            params![user_id, rel_path],
        )?;
        Ok(())
    }

    /// All indexed paths for one user, used to prune entries whose file disappeared.
    pub fn drive_paths(&self, user_id: &str) -> Result<Vec<String>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt =
            conn.prepare("SELECT rel_path FROM drive_entries WHERE user_id = ?1")?;
        let rows = stmt.query_map(params![user_id], |r| r.get(0))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// All assets of one media type, used once at startup to attach existing hardlinks
    /// in Photos/Videos to their DB rows (so listings can be served from SQLite).
    pub fn list_assets_for_linking(
        &self,
        user_id: &str,
        media_type: &str,
    ) -> Result<Vec<(String, String, String, Option<String>)>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, filename, original_path, sorted_path
             FROM assets WHERE user_id = ?1 AND media_type = ?2",
        )?;
        let rows = stmt.query_map(params![user_id, media_type], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn update_asset_dimensions_and_date(
        &self,
        id: &str,
        width: Option<i32>,
        height: Option<i32>,
        taken_at: Option<&str>,
    ) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        if let (Some(w), Some(h)) = (width, height) {
            conn.execute(
                "UPDATE assets SET width = ?1, height = ?2 WHERE id = ?3",
                params![w, h, id],
            )?;
        }
        if let Some(dt) = taken_at {
            conn.execute(
                "UPDATE assets SET taken_at = ?1 WHERE id = ?2",
                params![dt, id],
            )?;
        }
        Ok(())
    }

    pub fn purge_immich_internal_duplicates(&self) -> Result<usize> {
        let conn = self.conn.lock().unwrap();
        let n1 = conn.execute(
            "DELETE FROM assets WHERE source = 'scan' AND (
                original_path LIKE '%/thumbs/%' OR
                original_path LIKE '%/encoded-video/%' OR
                original_path LIKE '%/profile/%' OR
                original_path LIKE '%/backups/%'
            )",
            [],
        )?;
        // Also remove any duplicate rows sharing the same (user_id, sha1_b64) so Immich mobile SQLite never hits UNIQUE/FK conflicts
        let n2 = conn.execute(
            "DELETE FROM assets WHERE sha1_b64 IS NOT NULL AND rowid NOT IN (
                SELECT MIN(rowid) FROM assets WHERE sha1_b64 IS NOT NULL GROUP BY user_id, sha1_b64
            )",
            [],
        )?;
        Ok(n1 + n2)
    }

    pub fn list_videos_missing_meta(&self, limit: i64) -> Result<Vec<Asset>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, user_id, original_path, thumb_path, filename, mime_type,
                    media_type, file_size, sha256, sha1_b64, width, height, taken_at,
                    camera_make, camera_model, latitude, longitude, is_favorite,
                    source, device_asset_id, device_id, created_at, sorted_path
             FROM assets WHERE media_type = 'video' AND width IS NULL LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit], Self::row_to_asset)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn update_asset_duration(&self, id: &str, duration_ms: i64) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE assets SET duration_ms = ?1 WHERE id = ?2",
            params![duration_ms, id],
        )?;
        Ok(())
    }

    pub fn asset_has_duration(&self, id: &str) -> bool {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT duration_ms FROM assets WHERE id = ?1",
            params![id],
            |r| r.get::<_, Option<i64>>(0),
        )
        .ok()
        .flatten()
        .is_some()
    }

    pub fn duration_map(&self, user_id: &str) -> Result<std::collections::HashMap<String, i64>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, duration_ms FROM assets WHERE user_id = ?1 AND duration_ms IS NOT NULL AND duration_ms > 0",
        )?;
        let rows = stmt.query_map(params![user_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        let mut out = std::collections::HashMap::new();
        for r in rows {
            let (k, v) = r?;
            out.insert(k, v);
        }
        Ok(out)
    }

    pub fn list_videos_missing_duration(&self, limit: i64) -> Result<Vec<(String, String)>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, original_path FROM assets WHERE media_type = 'video' AND duration_ms IS NULL LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit], |r| Ok((r.get(0)?, r.get(1)?)))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn list_all_original_paths(&self) -> Result<std::collections::HashSet<String>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT original_path FROM assets")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = std::collections::HashSet::new();
        for r in rows {
            out.insert(r?);
        }
        Ok(out)
    }

    pub fn list_assets_missing_thumbs(&self, limit: i64) -> Result<Vec<Asset>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, user_id, original_path, thumb_path, filename, mime_type,
                    media_type, file_size, sha256, sha1_b64, width, height, taken_at,
                    camera_make, camera_model, latitude, longitude, is_favorite,
                    source, device_asset_id, device_id, created_at, sorted_path
             FROM assets WHERE thumb_path IS NULL ORDER BY taken_at DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit], Self::row_to_asset)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn get_existing_device_asset_ids(
        &self,
        user_id: &str,
        device_id: &str,
        candidate_ids: &[String],
    ) -> Result<Vec<String>> {
        let conn = self.conn.lock().unwrap();
        let mut found = Vec::new();
        let mut stmt = conn.prepare(
            "SELECT 1 FROM assets WHERE user_id = ?1 AND device_id = ?2 AND device_asset_id = ?3 LIMIT 1",
        )?;
        for cid in candidate_ids {
            let exists: Option<i64> = stmt
                .query_row(params![user_id, device_id, cid], |r| r.get(0))
                .optional()?;
            if exists.is_some() {
                found.push(cid.clone());
            }
        }
        Ok(found)
    }

    pub fn list_device_asset_ids(&self, user_id: &str, device_id: &str) -> Result<Vec<String>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT device_asset_id FROM assets WHERE user_id = ?1 AND device_id = ?2 AND device_asset_id IS NOT NULL",
        )?;
        let rows = stmt.query_map(params![user_id, device_id], |r| r.get(0))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn list_album_asset_ids(&self, album_id: &str) -> Result<Vec<String>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT asset_id FROM album_assets WHERE album_id = ?1")?;
        let rows = stmt.query_map(params![album_id], |r| r.get(0))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Lists assets owned by other users that appear in albums owned by or shared with `user_id`.
    pub fn list_shared_album_assets(&self, user_id: &str) -> Result<Vec<Asset>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT DISTINCT a.id, a.user_id, a.original_path, a.thumb_path, a.filename, a.mime_type,
                    a.media_type, a.file_size, a.sha256, a.sha1_b64, a.width, a.height, a.taken_at,
                    a.camera_make, a.camera_model, a.latitude, a.longitude, a.is_favorite,
                    a.source, a.device_asset_id, a.device_id, a.created_at, a.sorted_path
             FROM assets a
             JOIN album_assets aa ON aa.asset_id = a.id
             JOIN albums al ON al.id = aa.album_id
             WHERE a.user_id != ?1
               AND (
                 al.user_id = ?1
                 OR EXISTS (SELECT 1 FROM album_users au WHERE au.album_id = al.id AND au.user_id = ?1)
               )
             ORDER BY a.taken_at DESC",
        )?;
        let rows = stmt.query_map(params![user_id], Self::row_to_asset)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn list_album_users(&self, album_id: &str) -> Result<Vec<(User, String)>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT u.id, u.username, u.role, u.created_at, au.role
             FROM album_users au
             JOIN users u ON u.id = au.user_id
             WHERE au.album_id = ?1
             ORDER BY u.username ASC",
        )?;
        let rows = stmt.query_map(params![album_id], |r| {
            Ok((
                User {
                    id: r.get(0)?,
                    username: r.get(1)?,
                    role: r.get(2)?,
                    created_at: r.get(3)?,
                },
                r.get::<_, String>(4)?,
            ))
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn add_album_users(
        &self,
        album_id: &str,
        owner_id: &str,
        entries: &[(String, String)],
    ) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let is_owner: i64 = conn.query_row(
            "SELECT COUNT(*) FROM albums WHERE id = ?1 AND user_id = ?2",
            params![album_id, owner_id],
            |r| r.get(0),
        )?;
        if is_owner == 0 {
            return Ok(false);
        }
        let now = Utc::now().to_rfc3339();
        for (uid, role) in entries {
            if uid == owner_id {
                continue;
            }
            let r = if role == "viewer" { "viewer" } else { "editor" };
            conn.execute(
                "INSERT INTO album_users (album_id, user_id, role, created_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(album_id, user_id) DO UPDATE SET role = excluded.role",
                params![album_id, uid, r, now],
            )?;
        }
        Ok(true)
    }

    pub fn remove_album_user(
        &self,
        album_id: &str,
        requester_id: &str,
        target_user_id: &str,
    ) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let is_owner: i64 = conn.query_row(
            "SELECT COUNT(*) FROM albums WHERE id = ?1 AND user_id = ?2",
            params![album_id, requester_id],
            |r| r.get(0),
        )?;
        if is_owner == 0 && requester_id != target_user_id {
            return Ok(false);
        }
        let affected = conn.execute(
            "DELETE FROM album_users WHERE album_id = ?1 AND user_id = ?2",
            params![album_id, target_user_id],
        )?;
        Ok(affected > 0)
    }

    pub fn toggle_favorite(&self, id: &str, user_id: &str) -> Result<Option<bool>> {
        let conn = self.conn.lock().unwrap();
        let current: Option<i64> = conn
            .query_row(
                "SELECT is_favorite FROM assets WHERE id = ?1 AND user_id = ?2",
                params![id, user_id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(cur) = current {
            let next = if cur == 0 { 1 } else { 0 };
            conn.execute(
                "UPDATE assets SET is_favorite = ?1 WHERE id = ?2 AND user_id = ?3",
                params![next, id, user_id],
            )?;
            Ok(Some(next == 1))
        } else {
            Ok(None)
        }
    }

    pub fn delete_asset(&self, id: &str, user_id: &str) -> Result<Option<Asset>> {
        let asset = self.get_asset(id, user_id)?;
        if asset.is_some() {
            let conn = self.conn.lock().unwrap();
            conn.execute(
                "DELETE FROM assets WHERE id = ?1 AND user_id = ?2",
                params![id, user_id],
            )?;
        }
        Ok(asset)
    }

    pub fn get_stats(&self, user_id: &str) -> Result<LibraryStats> {
        let conn = self.conn.lock().unwrap();
        let stats = conn.query_row(
            "SELECT
                COUNT(*),
                COALESCE(SUM(CASE WHEN media_type = 'image' THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN media_type = 'video' THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(file_size), 0)
             FROM assets WHERE user_id = ?1",
            params![user_id],
            |r| {
                Ok(LibraryStats {
                    total_assets: r.get(0)?,
                    total_images: r.get(1)?,
                    total_videos: r.get(2)?,
                    total_bytes: r.get(3)?,
                })
            },
        )?;
        Ok(stats)
    }

    /// Per-user breakdown: (user_id, username, photos, videos, photo_bytes, video_bytes, total_bytes).
    pub fn list_user_usage_stats(&self) -> Result<Vec<(String, String, i64, i64, i64, i64, i64)>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT u.id, u.username,
                    COALESCE(SUM(CASE WHEN a.media_type = 'image' THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN a.media_type = 'video' THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN a.media_type = 'image' THEN a.file_size ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN a.media_type = 'video' THEN a.file_size ELSE 0 END), 0),
                    COALESCE(SUM(a.file_size), 0)
             FROM users u
             LEFT JOIN assets a ON a.user_id = u.id
             GROUP BY u.id, u.username
             ORDER BY COALESCE(SUM(a.file_size), 0) DESC, u.username ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
            ))
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn create_album(&self, id: &str, user_id: &str, name: &str) -> Result<Album> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO albums (id, user_id, name, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![id, user_id, name, now],
        )?;
        Ok(Album {
            id: id.to_string(),
            user_id: user_id.to_string(),
            name: name.to_string(),
            asset_count: 0,
            cover_asset_id: None,
            created_at: now,
        })
    }

    pub fn list_albums(&self, user_id: &str) -> Result<Vec<Album>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT al.id, al.user_id, al.name, al.created_at,
                    (SELECT COUNT(*) FROM album_assets aa WHERE aa.album_id = al.id) as cnt,
                    (SELECT aa.asset_id FROM album_assets aa
                     JOIN assets a ON a.id = aa.asset_id
                     WHERE aa.album_id = al.id
                     ORDER BY a.taken_at DESC LIMIT 1) as cover_id
             FROM albums al
             WHERE al.user_id = ?1
                OR EXISTS (SELECT 1 FROM album_users au WHERE au.album_id = al.id AND au.user_id = ?1)
             ORDER BY al.created_at DESC",
        )?;
        let rows = stmt.query_map(params![user_id], |r| {
            Ok(Album {
                id: r.get(0)?,
                user_id: r.get(1)?,
                name: r.get(2)?,
                created_at: r.get(3)?,
                asset_count: r.get(4)?,
                cover_asset_id: r.get(5)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn add_assets_to_album(&self, album_id: &str, user_id: &str, asset_ids: &[String]) -> Result<usize> {
        let res = self.add_assets_to_album_detailed(album_id, user_id, asset_ids)?;
        Ok(res.iter().filter(|(_, s)| *s == "ok").count())
    }

    /// Official Immich-compatible bulk add: returns per-asset status
    /// ("ok" | "duplicate" | "not_found" | "no_permission").
    pub fn add_assets_to_album_detailed(
        &self,
        album_id: &str,
        user_id: &str,
        asset_ids: &[String],
    ) -> Result<Vec<(String, &'static str)>> {
        let conn = self.conn.lock().unwrap();
        let can_edit: i64 = conn.query_row(
            "SELECT COUNT(*) FROM albums WHERE id = ?1 AND (
                user_id = ?2
                OR EXISTS (SELECT 1 FROM album_users au WHERE au.album_id = albums.id AND au.user_id = ?2 AND au.role = 'editor')
             )",
            params![album_id, user_id],
            |r| r.get(0),
        )?;
        if can_edit == 0 {
            return Ok(asset_ids
                .iter()
                .map(|aid| (aid.clone(), "no_permission"))
                .collect());
        }
        let now = Utc::now().to_rfc3339();
        let mut results = Vec::with_capacity(asset_ids.len());
        for aid in asset_ids {
            let accessible: i64 = conn.query_row(
                "SELECT COUNT(*) FROM assets a WHERE a.id = ?1 AND (
                    a.user_id = ?2
                    OR EXISTS (
                        SELECT 1 FROM album_assets aa
                        JOIN albums al ON al.id = aa.album_id
                        WHERE aa.asset_id = a.id
                          AND (al.user_id = ?2 OR EXISTS (SELECT 1 FROM album_users au WHERE au.album_id = al.id AND au.user_id = ?2))
                    )
                )",
                params![aid, user_id],
                |r| r.get(0),
            )?;
            if accessible == 0 {
                results.push((aid.clone(), "not_found"));
                continue;
            }
            let already: i64 = conn.query_row(
                "SELECT COUNT(*) FROM album_assets WHERE album_id = ?1 AND asset_id = ?2",
                params![album_id, aid],
                |r| r.get(0),
            )?;
            if already > 0 {
                results.push((aid.clone(), "duplicate"));
                continue;
            }
            conn.execute(
                "INSERT OR IGNORE INTO album_assets (album_id, asset_id, added_at) VALUES (?1, ?2, ?3)",
                params![album_id, aid, now],
            )?;
            results.push((aid.clone(), "ok"));
        }
        Ok(results)
    }

    pub fn album_updated_at(&self, album_id: &str, fallback: &str) -> String {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT MAX(added_at) FROM album_assets WHERE album_id = ?1",
            params![album_id],
            |r| r.get::<_, Option<String>>(0),
        )
        .ok()
        .flatten()
        .unwrap_or_else(|| fallback.to_string())
    }

    pub fn delete_album(&self, album_id: &str, user_id: &str) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let n = conn.execute(
            "DELETE FROM albums WHERE id = ?1 AND user_id = ?2",
            params![album_id, user_id],
        )?;
        Ok(n > 0)
    }

    pub fn rename_album(&self, album_id: &str, user_id: &str, name: &str) -> Result<Option<Album>> {
        let conn = self.conn.lock().unwrap();
        let n = conn.execute(
            "UPDATE albums SET name = ?1 WHERE id = ?2 AND user_id = ?3",
            params![name, album_id, user_id],
        )?;
        if n == 0 {
            return Ok(None);
        }
        drop(conn);
        let albums = self.list_albums(user_id)?;
        Ok(albums.into_iter().find(|a| a.id == album_id))
    }

    pub fn remove_assets_from_album(&self, album_id: &str, user_id: &str, asset_ids: &[String]) -> Result<usize> {
        let conn = self.conn.lock().unwrap();
        let is_owner: i64 = conn.query_row(
            "SELECT COUNT(*) FROM albums WHERE id = ?1 AND user_id = ?2",
            params![album_id, user_id],
            |r| r.get(0),
        )?;
        let is_editor: i64 = if is_owner == 0 {
            conn.query_row(
                "SELECT COUNT(*) FROM album_users WHERE album_id = ?1 AND user_id = ?2 AND role = 'editor'",
                params![album_id, user_id],
                |r| r.get(0),
            )?
        } else {
            0
        };
        if is_owner == 0 && is_editor == 0 {
            return Ok(0);
        }
        let mut removed = 0;
        for aid in asset_ids {
            if is_owner > 0 {
                removed += conn.execute(
                    "DELETE FROM album_assets WHERE album_id = ?1 AND asset_id = ?2",
                    params![album_id, aid],
                )?;
            } else {
                // Shared editors can remove their own assets from the shared album.
                removed += conn.execute(
                    "DELETE FROM album_assets
                     WHERE album_id = ?1 AND asset_id = ?2
                       AND EXISTS (SELECT 1 FROM assets a WHERE a.id = ?2 AND a.user_id = ?3)",
                    params![album_id, aid, user_id],
                )?;
            }
        }
        Ok(removed)
    }

    pub fn upsert_iphone_trusted(
        &self,
        udid: &str,
        user_id: &str,
        username: &str,
        device_name: Option<&str>,
        auto_sync: bool,
    ) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let now = Utc::now().to_rfc3339();
        conn.execute(
            "INSERT INTO iphone_trusted_devices (udid, user_id, username, device_name, auto_sync, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(udid) DO UPDATE SET
               user_id = excluded.user_id,
               username = excluded.username,
               device_name = COALESCE(excluded.device_name, iphone_trusted_devices.device_name),
               auto_sync = excluded.auto_sync",
            params![udid, user_id, username, device_name, if auto_sync { 1 } else { 0 }, now],
        )?;
        Ok(())
    }

    pub fn get_iphone_trusted(
        &self,
        udid: &str,
    ) -> Result<Option<(String, String, String, Option<String>, bool, Option<String>)>> {
        let conn = self.conn.lock().unwrap();
        let res = conn.query_row(
            "SELECT udid, user_id, username, device_name, auto_sync, last_sync_at
             FROM iphone_trusted_devices WHERE udid = ?1",
            params![udid],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get::<_, i64>(4)? != 0,
                    r.get(5)?,
                ))
            },
        );
        match res {
            Ok(v) => Ok(Some(v)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn list_iphone_trusted(
        &self,
        user_id: Option<&str>,
    ) -> Result<Vec<(String, String, String, Option<String>, bool, Option<String>)>> {
        let conn = self.conn.lock().unwrap();
        let sql = if user_id.is_some() {
            "SELECT udid, user_id, username, device_name, auto_sync, last_sync_at
             FROM iphone_trusted_devices WHERE user_id = ?1 ORDER BY created_at DESC"
        } else {
            "SELECT udid, user_id, username, device_name, auto_sync, last_sync_at
             FROM iphone_trusted_devices ORDER BY created_at DESC"
        };
        let mut stmt = conn.prepare(sql)?;
        let mapper = |r: &rusqlite::Row<'_>| -> rusqlite::Result<(String, String, String, Option<String>, bool, Option<String>)> {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get::<_, i64>(4)? != 0,
                r.get(5)?,
            ))
        };
        let mut out = Vec::new();
        if let Some(uid) = user_id {
            for r in stmt.query_map(params![uid], mapper)? {
                out.push(r?);
            }
        } else {
            for r in stmt.query_map([], mapper)? {
                out.push(r?);
            }
        }
        Ok(out)
    }

    pub fn delete_iphone_trusted(&self, udid: &str) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let n = conn.execute("DELETE FROM iphone_trusted_devices WHERE udid = ?1", params![udid])?;
        Ok(n > 0)
    }

    pub fn touch_iphone_last_sync(&self, udid: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let now = Utc::now().to_rfc3339();
        conn.execute(
            "UPDATE iphone_trusted_devices SET last_sync_at = ?1 WHERE udid = ?2",
            params![now, udid],
        )?;
        Ok(())
    }

    pub fn is_iphone_file_imported(&self, udid: &str, rel_path: &str, file_size: i64) -> bool {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT 1 FROM iphone_imported_files WHERE udid = ?1 AND rel_path = ?2 AND file_size = ?3",
            params![udid, rel_path, file_size],
            |_| Ok(()),
        )
        .is_ok()
    }

    pub fn mark_iphone_file_imported(
        &self,
        udid: &str,
        rel_path: &str,
        file_size: i64,
        user_id: &str,
    ) {
        let conn = self.conn.lock().unwrap();
        let now = Utc::now().to_rfc3339();
        let _ = conn.execute(
            "INSERT OR IGNORE INTO iphone_imported_files (udid, rel_path, file_size, user_id, imported_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![udid, rel_path, file_size, user_id, now],
        );
    }

    /// rel_path -> (file_size, modified_at) for every indexed entry of one user.
    pub fn drive_snapshot(
        &self,
        user_id: &str,
    ) -> Result<std::collections::HashMap<String, (i64, String)>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT rel_path, file_size, modified_at FROM drive_entries WHERE user_id = ?1",
        )?;
        let rows = stmt.query_map(params![user_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        let mut out = std::collections::HashMap::new();
        for r in rows {
            let (p, sz, m): (String, i64, String) = r?;
            out.insert(p, (sz, m));
        }
        Ok(out)
    }

    /// Delete many entries in one transaction.
    pub fn drive_remove_many(&self, user_id: &str, rel_paths: &[String]) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        for p in rel_paths {
            tx.execute(
                "DELETE FROM drive_entries WHERE user_id = ?1 AND rel_path = ?2",
                params![user_id, p],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Upsert many entries in one transaction: (rel_path, parent, name, is_dir, size, modified, mime).
    pub fn drive_put_many(
        &self,
        user_id: &str,
        items: &[(String, String, String, bool, i64, String, String)],
    ) -> Result<()> {
        // Small transactions so request handlers sharing this connection are never blocked
        // for long by a big background reconcile.
        for chunk in items.chunks(200) {
            self.drive_put_chunk(user_id, chunk)?;
        }
        Ok(())
    }

    fn drive_put_chunk(
        &self,
        user_id: &str,
        items: &[(String, String, String, bool, i64, String, String)],
    ) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        for (rel, parent, name, is_dir, size, modified, mime) in items {
            tx.execute(
                "INSERT INTO drive_entries
                    (id, user_id, rel_path, parent, name, is_dir, file_size, modified_at, mime_type)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(user_id, rel_path) DO UPDATE SET
                    parent = excluded.parent, name = excluded.name, is_dir = excluded.is_dir,
                    file_size = excluded.file_size, modified_at = excluded.modified_at,
                    mime_type = excluded.mime_type",
                params![
                    uuid::Uuid::new_v4().to_string(),
                    user_id,
                    rel,
                    parent,
                    name,
                    *is_dir as i32,
                    size,
                    modified,
                    mime
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    fn row_to_asset(r: &rusqlite::Row<'_>) -> rusqlite::Result<Asset> {
        Ok(Asset {
            id: r.get(0)?,
            user_id: r.get(1)?,
            original_path: r.get(2)?,
            thumb_path: r.get(3)?,
            filename: r.get(4)?,
            mime_type: r.get(5)?,
            media_type: r.get(6)?,
            file_size: r.get(7)?,
            sha256: r.get(8)?,
            sha1_b64: r.get(9)?,
            width: r.get(10)?,
            height: r.get(11)?,
            taken_at: r.get(12)?,
            camera_make: r.get(13)?,
            camera_model: r.get(14)?,
            latitude: r.get(15)?,
            longitude: r.get(16)?,
            is_favorite: r.get::<_, i64>(17)? != 0,
            source: r.get(18)?,
            device_asset_id: r.get(19)?,
            device_id: r.get(20)?,
            created_at: r.get(21)?,
            sorted_path: r.get(22)?,
        })
    }
}

fn drive_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<DriveEntry> {
    Ok(DriveEntry {
        id: r.get(0)?,
        rel_path: r.get(1)?,
        parent: r.get(2)?,
        name: r.get(3)?,
        is_dir: r.get::<_, i64>(4)? != 0,
        file_size: r.get(5)?,
        modified_at: r.get(6)?,
        mime_type: r.get(7)?,
    })
}

fn is_post_expired(expires_at: &Option<String>) -> bool {
    let Some(exp_str) = expires_at.as_deref() else {
        return false;
    };
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(exp_str) {
        return Utc::now() > dt.with_timezone(&Utc);
    }
    false
}

impl Database {
    pub fn create_blog_post(
        &self,
        id: &str,
        user_id: &str,
        title: &str,
        folder: &str,
        tags: &[String],
        content_html: &str,
        expires_at: Option<&str>,
        assets: &[(String, String, Vec<u8>)],
    ) -> Result<BlogPost> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let now = Utc::now().to_rfc3339();
        let tags_json = serde_json::to_string(tags)?;

        tx.execute(
            "INSERT INTO blog_posts (id, user_id, title, folder, tags_json, content_html, created_at, expires_at, views)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0)",
            params![id, user_id, title, folder, tags_json, content_html, now, expires_at],
        )?;

        for (filename, mime_type, data) in assets {
            tx.execute(
                "INSERT OR REPLACE INTO blog_assets (post_id, filename, mime_type, data)
                 VALUES (?1, ?2, ?3, ?4)",
                params![id, filename, mime_type, data],
            )?;
        }

        tx.commit()?;

        let exp_opt = expires_at.map(|s| s.to_string());
        let expired = is_post_expired(&exp_opt);
        Ok(BlogPost {
            id: id.to_string(),
            user_id: user_id.to_string(),
            title: title.to_string(),
            folder: folder.to_string(),
            tags: tags.to_vec(),
            content_html: content_html.to_string(),
            created_at: now,
            expires_at: exp_opt,
            views: 0,
            expired,
        })
    }

    pub fn get_blog_post(&self, id: &str, increment_views: bool) -> Result<Option<BlogPost>> {
        let conn = self.conn.lock().unwrap();
        let row = conn
            .query_row(
                "SELECT id, user_id, title, folder, tags_json, content_html, created_at, expires_at, views
                 FROM blog_posts WHERE id = ?1",
                params![id],
                |r| {
                    let tags_json: String = r.get(4)?;
                    let tags: Vec<String> = serde_json::from_str(&tags_json).unwrap_or_default();
                    let expires_at: Option<String> = r.get(7)?;
                    let expired = is_post_expired(&expires_at);
                    Ok(BlogPost {
                        id: r.get(0)?,
                        user_id: r.get(1)?,
                        title: r.get(2)?,
                        folder: r.get(3)?,
                        tags,
                        content_html: r.get(5)?,
                        created_at: r.get(6)?,
                        expires_at,
                        views: r.get(8)?,
                        expired,
                    })
                },
            )
            .optional()?;

        if let Some(mut post) = row {
            if increment_views && !post.expired {
                let _ = conn.execute(
                    "UPDATE blog_posts SET views = views + 1 WHERE id = ?1",
                    params![id],
                );
                post.views += 1;
            }
            return Ok(Some(post));
        }
        Ok(None)
    }

    pub fn list_blog_posts(&self, user_id: &str) -> Result<Vec<BlogPost>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, user_id, title, folder, tags_json, content_html, created_at, expires_at, views
             FROM blog_posts WHERE user_id = ?1 ORDER BY created_at DESC",
        )?;
        let rows = stmt.query_map(params![user_id], |r| {
            let tags_json: String = r.get(4)?;
            let tags: Vec<String> = serde_json::from_str(&tags_json).unwrap_or_default();
            let expires_at: Option<String> = r.get(7)?;
            let expired = is_post_expired(&expires_at);
            Ok(BlogPost {
                id: r.get(0)?,
                user_id: r.get(1)?,
                title: r.get(2)?,
                folder: r.get(3)?,
                tags,
                content_html: r.get(5)?,
                created_at: r.get(6)?,
                expires_at,
                views: r.get(8)?,
                expired,
            })
        })?;
        Ok(rows.filter_map(|r| r.ok()).collect())
    }

    pub fn list_active_blog_posts(&self) -> Result<Vec<BlogPost>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, user_id, title, folder, tags_json, content_html, created_at, expires_at, views
             FROM blog_posts ORDER BY created_at DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            let tags_json: String = r.get(4)?;
            let tags: Vec<String> = serde_json::from_str(&tags_json).unwrap_or_default();
            let expires_at: Option<String> = r.get(7)?;
            let expired = is_post_expired(&expires_at);
            Ok(BlogPost {
                id: r.get(0)?,
                user_id: r.get(1)?,
                title: r.get(2)?,
                folder: r.get(3)?,
                tags,
                content_html: r.get(5)?,
                created_at: r.get(6)?,
                expires_at,
                views: r.get(8)?,
                expired,
            })
        })?;
        Ok(rows.filter_map(|r| r.ok()).filter(|p| !p.expired).collect())
    }

    pub fn delete_blog_post(&self, id: &str, user_id: &str) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let affected = conn.execute(
            "DELETE FROM blog_posts WHERE id = ?1 AND user_id = ?2",
            params![id, user_id],
        )?;
        Ok(affected > 0)
    }

    pub fn get_blog_asset(&self, post_id: &str, filename: &str) -> Result<Option<(String, Vec<u8>, bool)>> {
        let conn = self.conn.lock().unwrap();
        let exp: Option<Option<String>> = conn
            .query_row(
                "SELECT expires_at FROM blog_posts WHERE id = ?1",
                params![post_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(expires_at) = exp else {
            return Ok(None);
        };
        if is_post_expired(&expires_at) {
            return Ok(Some((String::new(), Vec::new(), true)));
        }
        let asset = conn
            .query_row(
                "SELECT mime_type, data FROM blog_assets WHERE post_id = ?1 AND filename = ?2",
                params![post_id, filename],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?)),
            )
            .optional()?;
        Ok(asset.map(|(m, d)| (m, d, false)))
    }

    pub fn note_index_snapshot(
        &self,
        user_id: &str,
    ) -> Result<std::collections::HashMap<String, (i64, i64)>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT rel_path, file_size, mtime_ms FROM note_index WHERE user_id = ?1",
        )?;
        let rows = stmt.query_map(params![user_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                (r.get::<_, i64>(1)?, r.get::<_, i64>(2)?),
            ))
        })?;
        let mut map = std::collections::HashMap::new();
        for r in rows {
            if let Ok((k, v)) = r {
                map.insert(k, v);
            }
        }
        Ok(map)
    }

    pub fn note_index_upsert(&self, user_id: &str, row: &NoteIndexRow) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let tags_json = serde_json::to_string(&row.tags).unwrap_or_else(|_| "[]".to_string());
        conn.execute(
            "INSERT INTO note_index (user_id, rel_path, note_id, title, folder, tags_json, updated_at, thumbnail, file_size, mtime_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(user_id, rel_path) DO UPDATE SET
                 note_id = excluded.note_id,
                 title = excluded.title,
                 folder = excluded.folder,
                 tags_json = excluded.tags_json,
                 updated_at = excluded.updated_at,
                 thumbnail = excluded.thumbnail,
                 file_size = excluded.file_size,
                 mtime_ms = excluded.mtime_ms",
            params![
                user_id,
                row.rel_path,
                row.note_id,
                row.title,
                row.folder,
                tags_json,
                row.updated_at,
                row.thumbnail,
                row.file_size,
                row.mtime_ms
            ],
        )?;
        Ok(())
    }

    pub fn note_index_upsert_many(&self, user_id: &str, rows: &[NoteIndexRow]) -> Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO note_index (user_id, rel_path, note_id, title, folder, tags_json, updated_at, thumbnail, file_size, mtime_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT(user_id, rel_path) DO UPDATE SET
                     note_id = excluded.note_id,
                     title = excluded.title,
                     folder = excluded.folder,
                     tags_json = excluded.tags_json,
                     updated_at = excluded.updated_at,
                     thumbnail = excluded.thumbnail,
                     file_size = excluded.file_size,
                     mtime_ms = excluded.mtime_ms",
            )?;
            for row in rows {
                let tags_json =
                    serde_json::to_string(&row.tags).unwrap_or_else(|_| "[]".to_string());
                stmt.execute(params![
                    user_id,
                    row.rel_path,
                    row.note_id,
                    row.title,
                    row.folder,
                    tags_json,
                    row.updated_at,
                    row.thumbnail,
                    row.file_size,
                    row.mtime_ms
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn note_index_remove(&self, user_id: &str, rel_path: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "DELETE FROM note_index WHERE user_id = ?1 AND (rel_path = ?2 OR rel_path LIKE ?3)",
            params![user_id, rel_path, format!("{}/%", rel_path.trim_end_matches('/'))],
        )?;
        Ok(())
    }

    pub fn note_index_remove_many(&self, user_id: &str, rel_paths: &[String]) -> Result<()> {
        if rel_paths.is_empty() {
            return Ok(());
        }
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare(
                "DELETE FROM note_index WHERE user_id = ?1 AND rel_path = ?2",
            )?;
            for p in rel_paths {
                stmt.execute(params![user_id, p])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn note_index_list(&self, user_id: &str) -> Result<Vec<NoteIndexRow>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT rel_path, note_id, title, folder, tags_json, updated_at, thumbnail, file_size, mtime_ms
             FROM note_index
             WHERE user_id = ?1
             ORDER BY mtime_ms DESC, updated_at DESC",
        )?;
        let rows = stmt.query_map(params![user_id], |r| {
            let tags_json: String = r.get(4)?;
            let tags: Vec<String> = serde_json::from_str(&tags_json).unwrap_or_default();
            Ok(NoteIndexRow {
                rel_path: r.get(0)?,
                note_id: r.get(1)?,
                title: r.get(2)?,
                folder: r.get(3)?,
                tags,
                updated_at: r.get(5)?,
                thumbnail: r.get(6)?,
                file_size: r.get(7)?,
                mtime_ms: r.get(8)?,
            })
        })?;
        // Deduplicate by note_id (latest mtime_ms wins), then sort by updated_at DESC
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for r in rows.filter_map(|r| r.ok()) {
            if seen.insert(r.note_id.clone()) {
                out.push(r);
            }
        }
        out.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        Ok(out)
    }

    // --- Runtime App Settings (stored in SQLite for UI-driven config) ---

    pub fn get_setting(&self, key: &str) -> Result<Option<String>> {
        let conn = self.conn.lock().unwrap();
        let val = conn
            .query_row(
                "SELECT value FROM app_settings WHERE key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()?;
        Ok(val)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO app_settings (key, value, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            params![key, value, now],
        )?;
        Ok(())
    }

    pub fn get_all_settings(&self) -> Result<std::collections::HashMap<String, String>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT key, value FROM app_settings")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut map = std::collections::HashMap::new();
        for r in rows {
            let (k, v) = r?;
            map.insert(k, v);
        }
        Ok(map)
    }

    // --- Apache Ranger-style RBAC ---

    pub fn list_rbac_groups(&self) -> Result<Vec<crate::rbac::RbacGroup>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT g.id, g.name, g.description, g.created_at, COUNT(ug.user_id)
             FROM rbac_groups g
             LEFT JOIN rbac_user_groups ug ON ug.group_id = g.id
             GROUP BY g.id
             ORDER BY g.name ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(crate::rbac::RbacGroup {
                id: r.get(0)?,
                name: r.get(1)?,
                description: r.get(2)?,
                created_at: r.get(3)?,
                member_count: r.get(4)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn create_rbac_group(
        &self,
        id: &str,
        name: &str,
        description: &str,
    ) -> Result<crate::rbac::RbacGroup> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO rbac_groups (id, name, description, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![id, name, description, now],
        )?;
        Ok(crate::rbac::RbacGroup {
            id: id.to_string(),
            name: name.to_string(),
            description: description.to_string(),
            member_count: 0,
            created_at: now,
        })
    }

    pub fn delete_rbac_group(&self, id: &str) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let changed = conn.execute(
            "DELETE FROM rbac_groups WHERE id = ?1 AND name NOT IN ('admins', 'users')",
            params![id],
        )?;
        Ok(changed > 0)
    }

    pub fn get_user_groups(&self, user_id: &str) -> Result<Vec<String>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT g.name FROM rbac_groups g
             JOIN rbac_user_groups ug ON ug.group_id = g.id
             WHERE ug.user_id = ?1
             ORDER BY g.name ASC",
        )?;
        let rows = stmt.query_map(params![user_id], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn set_user_groups(&self, user_id: &str, group_names: &[String]) -> Result<Vec<String>> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM rbac_user_groups WHERE user_id = ?1", params![user_id])?;
        let mut assigned = Vec::new();
        for gname in group_names {
            let trimmed = gname.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(gid) = conn
                .query_row(
                    "SELECT id FROM rbac_groups WHERE name = ?1",
                    params![trimmed],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
            {
                conn.execute(
                    "INSERT OR IGNORE INTO rbac_user_groups (user_id, group_id) VALUES (?1, ?2)",
                    params![user_id, gid],
                )?;
                assigned.push(trimmed.to_string());
            }
        }
        Ok(assigned)
    }

    pub fn list_users_with_groups(&self) -> Result<Vec<(User, Vec<String>)>> {
        let users = self.list_users()?;
        let mut out = Vec::with_capacity(users.len());
        for u in users {
            let groups = self.get_user_groups(&u.id).unwrap_or_default();
            out.push((u, groups));
        }
        Ok(out)
    }

    pub fn list_rbac_policies(&self) -> Result<Vec<crate::rbac::RbacPolicy>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, name, description, service, resource, effect, users_json, groups_json, perms_json, is_enabled, priority, created_at, updated_at
             FROM rbac_policies
             ORDER BY priority DESC, name ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            let users_j: String = r.get(6)?;
            let groups_j: String = r.get(7)?;
            let perms_j: String = r.get(8)?;
            let enabled: i64 = r.get(9)?;
            Ok(crate::rbac::RbacPolicy {
                id: r.get(0)?,
                name: r.get(1)?,
                description: r.get(2)?,
                service: r.get(3)?,
                resource: r.get(4)?,
                effect: r.get(5)?,
                users: serde_json::from_str(&users_j).unwrap_or_default(),
                groups: serde_json::from_str(&groups_j).unwrap_or_default(),
                perms: serde_json::from_str(&perms_j).unwrap_or_default(),
                is_enabled: enabled != 0,
                priority: r.get(10)?,
                created_at: r.get(11)?,
                updated_at: r.get(12)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn upsert_rbac_policy(&self, policy: &crate::rbac::RbacPolicy) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let users_j = serde_json::to_string(&policy.users)?;
        let groups_j = serde_json::to_string(&policy.groups)?;
        let perms_j = serde_json::to_string(&policy.perms)?;
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO rbac_policies
             (id, name, description, service, resource, effect, users_json, groups_json, perms_json, is_enabled, priority, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?12)
             ON CONFLICT(id) DO UPDATE SET
                name = excluded.name,
                description = excluded.description,
                service = excluded.service,
                resource = excluded.resource,
                effect = excluded.effect,
                users_json = excluded.users_json,
                groups_json = excluded.groups_json,
                perms_json = excluded.perms_json,
                is_enabled = excluded.is_enabled,
                priority = excluded.priority,
                updated_at = excluded.updated_at",
            params![
                policy.id,
                policy.name,
                policy.description,
                policy.service,
                policy.resource,
                policy.effect,
                users_j,
                groups_j,
                perms_j,
                if policy.is_enabled { 1 } else { 0 },
                policy.priority,
                now
            ],
        )?;
        Ok(())
    }

    pub fn delete_rbac_policy(&self, id: &str) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let changed = conn.execute("DELETE FROM rbac_policies WHERE id = ?1", params![id])?;
        Ok(changed > 0)
    }

    pub fn set_rbac_policy_enabled(&self, id: &str, enabled: bool) -> Result<bool> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        let changed = conn.execute(
            "UPDATE rbac_policies SET is_enabled = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, if enabled { 1 } else { 0 }, now],
        )?;
        Ok(changed > 0)
    }

    pub fn evaluate_rbac(
        &self,
        user: &User,
        service: &str,
        resource: &str,
        perm: crate::rbac::RbacPerm,
    ) -> crate::rbac::RbacEvalResult {
        let mut groups = self.get_user_groups(&user.id).unwrap_or_default();
        if groups.is_empty() {
            if user.role == "admin" {
                groups.push("admins".to_string());
            } else {
                groups.push("users".to_string());
            }
        }
        let policies = self.list_rbac_policies().unwrap_or_default();
        crate::rbac::evaluate_policies(&user.username, &groups, &policies, service, resource, perm)
    }

    pub fn log_rbac_audit(
        &self,
        user_id: Option<&str>,
        username: &str,
        service: &str,
        resource: &str,
        perm: &str,
        decision: &str,
        policy_name: Option<&str>,
        detail: &str,
    ) {
        let now = Utc::now().to_rfc3339();
        let id = uuid::Uuid::new_v4().to_string();
        if let Ok(conn) = self.conn.lock() {
            let _ = conn.execute(
                "INSERT INTO rbac_audit_logs (id, user_id, username, service, resource, perm, decision, policy_name, detail, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![id, user_id, username, service, resource, perm, decision, policy_name, detail, now],
            );
            // Keep audit log bounded (last 1000 rows) for low memory/disk footprint
            let _ = conn.execute(
                "DELETE FROM rbac_audit_logs WHERE id IN (
                    SELECT id FROM rbac_audit_logs ORDER BY created_at DESC LIMIT -1 OFFSET 1000
                )",
                [],
            );
        }
    }

    pub fn list_rbac_audit_logs(&self, limit: i64) -> Result<Vec<crate::rbac::RbacAuditLog>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, user_id, username, service, resource, perm, decision, policy_name, detail, created_at
             FROM rbac_audit_logs
             ORDER BY created_at DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit.clamp(1, 500)], |r| {
            Ok(crate::rbac::RbacAuditLog {
                id: r.get(0)?,
                user_id: r.get(1)?,
                username: r.get(2)?,
                service: r.get(3)?,
                resource: r.get(4)?,
                perm: r.get(5)?,
                decision: r.get(6)?,
                policy_name: r.get(7)?,
                detail: r.get(8)?,
                created_at: r.get(9)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }
}

#[derive(Debug, Clone)]
pub struct NoteIndexRow {
    pub rel_path: String,
    pub note_id: String,
    pub title: String,
    pub folder: String,
    pub tags: Vec<String>,
    pub updated_at: String,
    pub thumbnail: Option<String>,
    pub file_size: i64,
    pub mtime_ms: i64,
}
