# immich-rs

Lightweight, self-hosted photo & video server written in **Rust**, specifically optimized for low-RAM devices like **Raspberry Pi 3 Model B (1 GB RAM, aarch64)** — using only **~30–45 MB RAM** with zero Docker, PostgreSQL, or Redis overhead on the Pi.

## Features
- **Official Immich Mobile App Compatibility (`v3.4.2`):**
  - Server handshake (`/api/server/ping`, `/api/server/version`, `/api/server/features`, `/api/server/config`, `/api/server/storage`, `/.well-known/immich`)
  - Sync Stream v3 (`AuthUserV2`, `UserV1`, `AssetV2`, `AssetExifV1`, `AlbumV2`, `AlbumToAssetV1`)
  - Real `base64(SHA-1)` checksums for seamless local + remote photo merging and duplicate detection (`POST /api/assets/bulk-upload-check`, `POST /api/assets/exist`)
  - Instant async mobile uploads (`POST /api/assets`) with background thumbnail & `ffprobe` metadata processing
  - Lightweight Engine.IO v4 / Socket.IO WebSocket (`/api/socket.io/`) for live online status
  - Profile image upload & serving (`POST /api/users/profile-image`, `GET /api/users/:id/profile-image`)
- **Immich-Style Pitch-Black Web UI:**
  - Justified aspect-ratio masonry timeline grouped by date
  - Full-screen lightbox with HTTP `Range` video streaming (`.mp4` / `.mov`)
  - Multi-file & drag-and-drop web upload with SHA-256 + SHA-1 deduplication
  - Albums, Favorites, Search, and Multi-User management
- **Local Folder Auto-Scan:**
  - Periodically scans a local folder on the Pi without duplicating originals (automatically skips Immich internal folders like `thumbs/`, `encoded-video/`, `profile/`, `backups/`).
- **FTP / WebDAV / Samba Inbox Watcher:**
  - Files dropped anywhere in `ftp/<username>/` (except the organized `Photos/` and `Videos/` folders) are picked up automatically and processed exactly like a mobile backup: SHA-256 + SHA-1 dedup, EXIF/ffprobe capture date, dated storage, hardlink into `Photos/` or `Videos/`, SQLite index, and thumbnail generation.
  - Partial/temporary uploads (`.part`, `.tmp`, `.filepart`, etc.) are ignored until they settle, so a locked-phone FTP sync is safe.
- **Database-Backed FTP / WebDAV Listings:**
  - `Photos/` and `Videos/` are listed from SQLite metadata instead of `read_dir()` + `stat()` per file, keeping refreshes fast on microSD and low-RAM devices.
  - Samba is served by `smbd` directly from the filesystem; it cannot query this SQLite index. Keeping the inbox small and using `Photos/`/`Videos/` with organized hardlinks keeps Samba listings predictable.
- **Single Static Binary + SQLite (WAL):**
  - Embedded Web UI, bundled SQLite, Argon2id (Pi-tuned 16 MiB) authentication, `ffmpeg`/`ffprobe` video thumbnails & metadata.

## Environment Variables
| Variable | Default | Description |
|---|---|---|
| `IMMICH_RS_HOST` | `0.0.0.0` | Listen address |
| `IMMICH_RS_PORT` | `2283` | HTTP port |
| `IMMICH_RS_DATA_DIR` | `/var/lib/immich-rs` | SQLite DB, uploads, profiles, and thumbnails |
| `IMMICH_RS_LIBRARY_DIR` | `/var/lib/immich-rs/library` | Local folder auto-scanned for media |
| `IMMICH_RS_SCAN_INTERVAL` | `300` | Auto-scan interval in seconds (`0` to disable) |
| `IMMICH_RS_FTP_SCAN_INTERVAL` | `30` | How often `ftp/<user>/` is checked for new files (`0` to disable) |
| `IMMICH_RS_MAX_UPLOAD_MB` | `512` | Max upload size per request in MB |
| `IMMICH_RS_COMPAT_VERSION` | `3.4.2` | Reported Immich API compatibility version |

## Build for Raspberry Pi (`aarch64`)
```bash
docker build --platform linux/arm64 -f Dockerfile.build -t immich-rs-builder .
docker create --name immich-rs-extract immich-rs-builder
docker cp immich-rs-extract:/app/target/release/immich-rs ./dist/immich-rs
docker rm immich-rs-extract
```

## Deploy on Raspberry Pi (DietPi / Debian aarch64)
```bash
# Optional: install ffmpeg for video thumbnails & metadata
sudo apt-get update && sudo apt-get install -y --no-install-recommends ffmpeg

# Install binary & systemd service
sudo cp dist/immich-rs /usr/local/bin/immich-rs
sudo chmod +x /usr/local/bin/immich-rs
sudo cp immich-rs.service /etc/systemd/system/immich-rs.service
sudo systemctl daemon-reload
sudo systemctl enable --now immich-rs
```

## First-Start Auto-DB, UI Storage Config & Apache Ranger RBAC
- On first start (even without `/etc/immich-rs/config.conf`), `immich-rs` automatically creates `IMMICH_RS_DATA_DIR` and `immich.db`, seeds the default Apache Ranger RBAC groups (`admins`, `users`) and policies (`default-admins-all`, `default-users-media`, `default-users-notes`, `default-users-storage`), and exposes setup at `http://<host>:2283` (`needs_setup: true`, `storage_configured: false`).
- After creating the admin account (or signing in while `storage_configured == false`), the UI automatically opens **System** (`/library`) with:
  - **Storage & Connection** (`local`, `nfs`, `s3a`) — includes **Test Connection** (`POST /api/system/storage/test`) and **Save & Apply** (`PUT /api/system/storage`) persisted in SQLite `app_settings` (`s3_secret_key` is masked on `GET`).
  - **Apache Ranger RBAC** (*Policies*, *Groups & Users*, *Simulator*, *Audit Log*) — explicit `DENY` always overrides `ALLOW` (even for `admins`), and default-deny applies when no `ALLOW` rule matches.
- Integration test: `tests/test_09_rbac_and_storage_ui.sh` (registered in `tests/run_all.sh`).

## Backup, Clean Reinstall & Restore Script (`scripts/reinstall_clean.sh`)
Script ini membuat backup SQLite yang WAL-safe (`sqlite3.backup()` + `PRAGMA integrity_check`) dan **tidak pernah menghapus media di `/mnt/zilog-fs`**.

```bash
# 1. Backup DB & config saja
/root/immich-rust/scripts/reinstall_clean.sh backup

# 2. Reinstall bersih (auto-backup dulu, lalu generate DB kosong baru + seed RBAC)
#    a) Tetap pakai config.conf (TLS & port 443 tetap aktif)
/root/immich-rust/scripts/reinstall_clean.sh reinstall --with-config

#    b) Tanpa config.conf (tes murni first-start di port 2283 & config lewat UI)
/root/immich-rust/scripts/reinstall_clean.sh reinstall --without-config

# 3. Restore data sebelumnya (otomatis membaca backup terakhir di /var/lib/immich-rs/backups/latest.txt)
/root/immich-rust/scripts/reinstall_clean.sh restore

#    Atau tentukan folder backup spesifik:
/root/immich-rust/scripts/reinstall_clean.sh restore /var/lib/immich-rs/backups/backup-YYYYMMDD-HHMMSS
```
