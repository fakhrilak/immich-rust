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
