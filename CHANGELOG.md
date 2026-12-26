# Changelog

Semua perubahan penting pada `immich-rs` dicatat di file ini.
Format mengacu pada [Semantic Versioning](https://semver.org/): setiap kali selesai build/perubahan fitur, naikkan versi minor/patch di `Cargo.toml` dan catat ringkasannya di sini.

## [0.3.30] - 2026-12-26
### Fixed
- **Skip repeated proxy encoding on corrupt videos** (`src/media.rs`):
  - Recorded failed video proxy encodes (`<asset_id>:<file_size>`) in `<data_dir>/proxy_failed.txt` so `encode_next_video_proxy()` no longer retries broken files (e.g. `moov atom not found`) on every background pass. Automatically retries if a file's size changes.

## [0.3.29] - 2026-12-26
### Fixed / Features
- **Immich mobile Albums & Shared Albums** (`src/db.rs`, `src/immich_compat.rs`):
  - Fixed `sync_stream()` so `AlbumToAssetV1` links are emitted even when requested separately from `AlbumsV1`/`AlbumsV2` (previously nested, causing albums to appear missing/empty in the Immich mobile app).
  - Added `album_users` table + `PUT /api/albums/:id/users` & `DELETE /api/albums/:id/user/:user_id` endpoints, `AlbumUserV1` sync events, and real `shared`/`sharedUsers`/`albumUsers` fields in album DTOs so album sharing works in Immich mobile.
  - Updated `list_albums()` and `list_assets(..., Some(album_id))` to include shared albums and their assets.
- **Sync defaults & English cleanup** ([index.html](file:///root/immich-rust/web/index.html), [app.js](file:///root/immich-rust/web/app.js)):
  - Made **USB (iPhone)** the default active tab on the Sync page.
  - Translated remaining Indonesian strings in saved iPhones / cancel / error messages to English.
- **Albums UI redesign + Delete confirmation modal** ([index.html](file:///root/immich-rust/web/index.html), [app.js](file:///root/immich-rust/web/app.js), [styles.css](file:///root/immich-rust/web/styles.css)):
  - Redesigned album cards with rounded square covers, gradient title/count overlay, and floating trash icon button.
  - Replaced native `confirm()` with a glassmorphic modal requiring the user to type the album name to delete.
- **Clean mobile video player** ([app.js](file:///root/immich-rust/web/app.js), [styles.css](file:///root/immich-rust/web/styles.css)):
  - Disabled native mobile browser `controls` overlay on videos (removes play/pause/rotate clutter); single-tap now toggles play/pause with a momentary flash indicator, double-tap toggles Favorite with heart burst.

## [0.3.28] - 2026-12-26
### UI Polish
- **Minimal Sync UI split into 2 tabs** ([index.html](file:///root/immich-rust/web/index.html), [app.js](file:///root/immich-rust/web/app.js), [styles.css](file:///root/immich-rust/web/styles.css)):
  - Separated **Manual** (compact 3-stat strip + clean `Select Media` card) and **USB (iPhone)** (minimal glass card with clean device rows, status dot, and action pills) using segmented tabs.
  - Translated all remaining Indonesian strings in `iPhone USB` UI/toasts to English.
- **Buttery Instagram-style mobile lightbox** ([app.js](file:///root/immich-rust/web/app.js), [styles.css](file:///root/immich-rust/web/styles.css)):
  - Added GPU-accelerated continuous finger-drag tracking (`touchmove` `translate3d` + opacity fade) with snappy vertical next/prev transitions and horizontal swipe-to-close.
  - Added Instagram-style **double-tap to Favorite** with animated heart burst overlay.

## [0.3.27] - 2026-12-26
### UI Redesign & Account Settings
- **Redesigned Sidebar & Account Dropdown** ([index.html](file:///root/immich-rust/web/index.html), [styles.css](file:///root/immich-rust/web/styles.css), [app.js](file:///root/immich-rust/web/app.js)):
  - Modernized desktop sidebar (`Explore` / `Library`) with stacked vertical stats (`Photos`, `Videos`, `Storage` on separate rows instead of 1 line).
  - Replaced standalone Logout button with a glassmorphic **Account Pill Dropdown** (desktop sidebar & mobile topbar avatar) containing **Sync & Import**, **System & Library**, **Settings**, and **Sign Out**.
  - Cleaned mobile bottom navigation bar to 5 Instagram-style tabs (`Photos`, `Videos`, `Favorites`, `Albums`, `Blog`).
- **Change Password & Settings View** (`src/db.rs`, `src/routes.rs`, `web/index.html`, `web/app.js`):
  - Added `POST /api/auth/change-password` (Argon2id verification of current password + hash update).
  - Added clean `#view-settings` page (`/settings`) with account summary and Change Password form.
- **Dynamic CPU Model Detection** (`src/routes.rs`, `web/app.js`):
  - `/api/stats` now reads real CPU model from `/proc/cpuinfo` (`cpu_model`); hardcoded `Raspberry Pi 3B` label removed from UI & mobile login message.
- **Mobile Web Lightbox Gestures** (`web/app.js`):
  - Horizontal swipe left/right now **closes** the photo/video viewer; vertical swipe up/down browses next/previous like Instagram Reels.
- **100% English UI**: translated remaining Indonesian labels, placeholders, and toast messages in `web/index.html` and `web/app.js`.

## [0.3.26] - 2026-12-26
### Fixed / Security
- **Isolasi akun saat login ulang di Immich HP (`src/immich_compat.rs`, `src/routes.rs`)**:
  - `sync_stream()` kini meng-scope seluruh `ack` ID dengan `user.id` (`auth-user-<id>`, `user-<id>`, `complete-<id>`), bukan hardcoded `auth-user-1` / `user-1` / `complete`.
  - Mendukung field `reset: true` pada `POST /api/sync/stream` dengan mengirim event `SyncResetV1` agar database lokal di aplikasi Immich HP membersihkan data akun sebelumnya.
  - `immich_list_users()` (`GET /api/users`) kini hanya mengembalikan semua user untuk `admin`; user biasa hanya menerima data dirinya sendiri.
  - Menambahkan `Cache-Control: private, no-store` + `Vary: Authorization, Cookie` pada `/api/sync/stream`, `/api/users/me`, `/api/users`, dan `/api/server/statistics`, serta mengubah `serve_thumb()` dari `public` → `private` + `Vary: Authorization, Cookie`.
- Menambahkan regression test [test_10_mobile_account_isolation.sh](file:///root/immich-rust/tests/test_10_mobile_account_isolation.sh).

### UI Redesign (Mobile Instagram Reels-style)
- **Lightbox / Video viewer mobile** ([app.js](file:///root/immich-rust/web/app.js), [styles.css](file:///root/immich-rust/web/styles.css)):
  - Mendukung **geser vertikal ke atas/bawah** (*swipe up = next*, *swipe down = prev*) seperti Instagram Reels lengkap dengan animasi `reelSlideUp` / `reelSlideDown` (tetap mendukung swipe kiri/kanan).
  - Header & action bar mobile kini **overlay transparan bergradien** full-bleed di atas video/foto (tanpa bar solid yang memotong layar), dan tombol panah samping disembunyikan di mode HP.
  - Sticky frosted `.date-header` dan grid 3 kolom edge-to-edge (`gap: 1.5px`) seperti Instagram.

## [0.3.25] - 2026-12-25
### Performance / UI
- **Prefetch video 1 MiB di Lightbox (`web/app.js`)**: saat membuka item di lightbox, browser otomatis mem-prefetch **1 MiB pertama** (`Range: bytes=0-1048575`, prioritas rendah) dari video **berikutnya & sebelumnya** ke cache browser (tidak menyentuh gambar).
- **Script lossless remux `faststart` (`scripts/remux_faststart.sh`)**: memindahkan `moov` atom ke awal file MP4/MOV/M4V memakai `ffmpeg -c copy -movflags +faststart` tanpa re-encode (kualitas & warna 100% asli, mendukung `--dry-run` dan `--limit`).
- **UI**: mengganti judul panel `Apache Ranger RBAC` menjadi **`RBAC`** di [index.html](file:///root/immich-rust/web/index.html).

## [0.3.24] - 2026-12-25
### Fixed
- **Validasi HTML input `Streaming & Playback Tuning` (`web/index.html`)**: mengubah `step="64"` / `step="16"` / `step="60"` menjadi `step="1"` agar browser menerima angka seperti `512`, `1024`, `2048`, `64`, dan `86400` (sebelumnya `min="4" step="64"` hanya menerima `4, 68, ..., 1028`).

## [0.3.23] - 2026-12-25
### Performance / Configurability
- **Buffer streaming & cache kini bisa diatur lewat config & UI tanpa rebuild/restart (`src/config.rs`, `src/routes.rs`, `web/index.html`, `web/app.js`)**:
  - Menambahkan parameter `video_stream_buffer_kb` (default **`512`** KiB, rentang `4..=4096`), `thumb_stream_buffer_kb` (default **`64`** KiB, rentang `4..=1024`), dan `stream_cache_max_age_secs` (default **`86400`** detik, `0` = `no-store`) di `config.conf`, env, SQLite `app_settings`, dan API `/api/system/storage`.
  - `serve_original()`, `serve_local_file_with_range()`, dan `serve_thumbnail()` membaca langsung dari `state.runtime_config`, jadi perubahan dari UI **System → Storage & Connection → Streaming & Playback Tuning** langsung aktif seketika tanpa restart.
  - Menambahkan `Cache-Control` pada seluruh respons `206 Partial Content` (lokal/NFS, proxy video, dan S3A).

## [0.3.22] - 2026-12-25
### Changed (UI/UX)
- **Redesign panel Storage & Connection dan Apache Ranger RBAC (`web/styles.css`, `web/index.html`, `web/app.js`)**:
  - Kartu console glassmorphic gelap dengan garis aksen gradasi atas, ikon badge, dan pill indikator `source`.
  - Pemilih mode storage interaktif berbasis kartu visual (**Local Disk**, **Zilog-FS NFS**, **S3 / S3A Object**) lengkap dengan highlight glow aktif.
  - Segmented tabs modern untuk **Policies**, **Groups & Users**, **Simulator**, dan **Audit Log**.
  - Policy card dengan garis status kiri (`ALLOW` hijau / `DENY` merah), chip subjek (`group:*`, `user:*`), chip permission monospace, dan kartu hasil simulator yang jelas.

## [0.3.21] - 2026-12-25
### Fixed
- **First-start setup auth & auto-redirect ke panel Storage/RBAC (`web/app.js`, `src/routes.rs`)**:
  - `POST /api/auth/setup` kini mengembalikan `accessToken` dan memasang cookie `immich_access_token` (selaras dengan `/api/auth/login`).
  - Frontend (`web/app.js`) kini menyimpan session token ke `localStorage` dan mengirim header `Authorization: Bearer <token>` di samping cookie, sehingga setelah **Create Admin Account** request `/api/rbac/me`, `/api/system/storage`, `/api/stats`, dll. tidak lagi `401 Unauthorized`.
  - Ketika `storage_configured == false`, setelah setup/login UI otomatis membuka tab **System** (`/library`) agar form **Storage & Connection** dan **Apache Ranger RBAC** langsung terlihat.
### Added
- **Script backup / clean reinstall / restore (`scripts/reinstall_clean.sh`)** dan dokumentasi penggunaan di `README.md`:
  - `backup`: membuat backup WAL-safe `immich.db` (`PRAGMA integrity_check`) + `config.conf` ke `/var/lib/immich-rs/backups/`.
  - `reinstall [--with-config | --without-config]`: auto-backup lalu reset DB aktif (tanpa menyentuh media `/mnt/zilog-fs`) untuk uji first-start.
  - `restore [backup_dir]`: mengembalikan `immich.db` & `config.conf` dari backup terakhir atau folder spesifik.

## [0.3.20] - 2026-12-25
### Added
- **Apache Ranger-style RBAC engine (`src/rbac.rs`, `src/db.rs`, `src/routes.rs`)**:
  - Tabel SQLite baru: `rbac_groups`, `rbac_user_groups`, `rbac_policies`, dan `rbac_audit_logs` (bounded 1.000 baris terakhir).
  - Auto-seed idempotent saat DB dibuat: grup `admins` & `users`, serta default policy (`default-admins-all`, `default-users-media`, `default-users-notes`, `default-users-storage`).
  - Semantik Apache Ranger penuh: **explicit `deny` selalu mengalahkan `allow`** (bahkan untuk member grup `admins`), wildcard/hierarki resource (`*`, `system:*`, `storage/ftp/*`), dan **default-deny** bila tidak ada policy `allow`.
  - API lengkap: `/api/rbac/me`, `/api/rbac/catalog`, `/api/rbac/groups`, `/api/rbac/users`, `/api/rbac/users/:id/groups`, `/api/rbac/policies`, `/api/rbac/evaluate` (simulator), dan `/api/rbac/audit`.
- **First-start auto-DB & UI Storage/Connection Config (`src/config.rs`, `src/storage.rs`, `src/main.rs`, `src/routes.rs`, `web/index.html`, `web/app.js`)**:
  - Saat start pertama tanpa `/etc/immich-rs/config.conf`, `immich-rs` otomatis membuat `data_dir` dan `immich.db` lengkap dengan skema & seed RBAC.
  - Tabel SQLite `app_settings` menyimpan konfigurasi storage (`local`, `nfs`, `s3a`) yang bisa diubah langsung dari UI (**System → Storage & Connection**) dengan tombol **Test Connection** (`POST /api/system/storage/test`) dan **Save & Apply** (`PUT /api/system/storage`).
  - `s3_secret_key` dimasking pada `GET /api/system/storage` (`s3_secret_key_set`).
  - `/api/health` kini menyertakan `storage_configured` dan `rbac_enabled`.
- **UI Management di halaman System (`web/index.html`, `web/app.js`)**: panel **Storage & Connection** dan **Apache Ranger RBAC** (Policies, Groups & Users, Simulator, Audit Log) otomatis muncul sesuai izin `/api/rbac/me`.
- **Test case baru**: `tests/test_09_rbac_and_storage_ui.sh` (terdaftar di `tests/run_all.sh`) + unit test di `src/rbac.rs`.

## [0.3.19] - 2026-12-25
### Added
- **Smart SQLite `note_index` & background incremental indexer (`src/db.rs`, `src/routes.rs`, `src/webdav.rs`, `src/main.rs`)**:
  - Memisahkan metadata note (`title`, `folder`, `tags`, `updated_at`, `thumbnail`, `file_size`, `mtime_ms`) ke tabel SQLite `note_index` tanpa menyimpan `content_html`.
  - Sinkronisasi WebDAV (`PUT`, `DELETE`, `MOVE`, `COPY`) langsung memperbarui/menghapus baris `.md` terkait di `note_index`.
  - `reconcile_notes_index()` di background membandingkan `(file_size, mtime_ms)` sehingga file yang tidak berubah tidak dibaca ulang dari NFS, sementara note yang baru/berubah/terhapus terpetakan jelas di log (`added / updated / removed / unchanged`).
  - `GET /api/blog/notes` kini membaca langsung dari SQLite (`< 10 ms`, `0` pembacaan NFS).
- **Parallel fetch di frontend Blog (`web/app.js`)**: `/api/blog` dan `/api/blog/notes` dipanggil paralel dengan `Promise.all`.

## [0.3.18] - 2026-12-25
### Changed / Optimized
- **Optimisasi memori & kecepatan load Blog (`src/routes.rs`, `web/app.js`)**:
  - `GET /api/blog/notes` kini berjalan di `spawn_blocking`, melewati folder `_assets/` lewat `filter_entry` (tanpa stat 600+ gambar via NFS), dan **mengembalikan metadata + `thumbnail` saja** (tanpa `content_html` penuh).
  - `GET /api/blog` juga mengembalikan ringkasan ringan (`thumbnail` saja tanpa `content_html`).
  - Ditambahkan endpoint lazy-load `GET /api/blog/note?path=<rel_path>` agar isi note hanya dibaca saat tombol **Read Note** diklik.
  - Frontend menambahkan paginasi **24 note/halaman** (`Load More Notes`), `decoding="async"`, `loading="lazy"`, dan `content-visibility: auto`.
### Fixed
- **Klik album tidak lagi lompat ke menu Photos (`web/app.js`)**:
  - Saat membuka album dari halaman Albums, sidebar tetap menyorot **Albums** dan URL tetap di `/albums` (dengan banner **← Back to Albums**), tidak lagi berubah ke `/` ("Photos").

## [0.3.17] - 2026-12-25
### Fixed
- **Immich mobile thumbnail `size=preview` (`src/immich_compat.rs`)**:
  - Sebelumnya `immich_serve_thumbnail()` mengembalikan file asli (`serve_original()`) ketika mobile meminta `?size=preview`. Hal ini menyebabkan `RemoteImageApi.requestImage` di Immich HP gagal mendekode format asli (mis. `.HEIC` / file besar) meskipun di browser tampil normal (browser memakai `/api/assets/:id/thumb`).
  - Kini hanya `?size=fullsize` yang mengembalikan file asli; `?size=preview` dan `?size=thumbnail` menyajikan JPEG preview (`image/jpeg`) melalui `serve_thumb()`.
### Tests
- Diperluas `tests/test_08_ftp_webdav_notes_and_thumb.sh` untuk memverifikasi `GET /api/assets/:id/thumbnail?size=preview` mengembalikan `image/jpeg` (bukan file asli PNG/HEIC).

## [0.3.16] - 2026-12-25
### Fixed
- **FTP `Photos/` & `Videos/` virtual listing tanpa hardlink (`src/db.rs`)**:
  - Zilog-FS NFSv3 tidak mendukung hardlink (`ln` mengembalikan `EOPNOTSUPP`), sehingga seluruh `sorted_path` bernilai `NULL` dan folder FTP `Photos/` serta `Videos/` tampil kosong / foto tidak bisa dibuka.
  - Kini `list_folder_entries()` menggunakan `COALESCE(sorted_path, original_path)` untuk menampilkan semua foto & video user, dan `find_folder_entry()` menambahkan fallback langsung ke `original_path` / `filename` agar `LIST`, `MLSD`, `SIZE`, `MDTM`, dan `RETR` bekerja penuh di NFS tanpa extra disk space.
### Tests
- Ditambahkan `tests/test_08_ftp_webdav_notes_and_thumb.sh` (thumbnail valid & stale 404, FTP tanpa hardlink, WebDAV Documents CRUD, `.zilog-notes` sync & `/api/blog/notes`, serta isolasi per-user WebDAV).

## [0.3.15] - 2026-12-24
### Added
- **Deteksi USB disconnect & alarm putus 30 detik (`src/iphone.rs`)**:
  - Jika iPhone terputus di tengah proses sync (`Input/output error (os error 5)` atau `udid` hilang dari `idevice_id -l`), job langsung dihentikan (`state = "failed"`) tanpa spam retry file tersisa.
  - Memutar alarm putus bernada berbeda (`C5 → G4` double-beep) di speaker server dengan **timeout 30 detik** (berhenti lebih cepat jika iPhone dicolok kembali).
### Fixed
- **Cache-Control thumbnail (`src/routes.rs`)**: diubah dari `public, max-age=31536000, immutable` menjadi `public, max-age=3600` agar thumbnail hasil regenerate tidak tersangkut 1 tahun di cache browser.

## [0.3.14] - 2026-12-24
### Fixed
- **Decode penuh `.HEIC`/`.HEIF` dengan `heif-dec` (`libheif-plugin-libde265`) di `src/media.rs`**:
  - Sebelumnya `ffmpeg` hanya mendekode 1 tile pertama (`512×512`) dari grid `6×8` Apple HEIC sehingga thumbnail dan preview lightbox terlihat seperti ke-crop di pojok kiri atas (`420×420`).
  - Kini `generate_image_thumbnail()` memakai `heif-dec` untuk `.heic`/`.heif`, menghasilkan gambar penuh tanpa crop, orientasi benar, dimensi `width`/`height` asli di DB, serta resolusi preview `1024px` agar tajam di browser yang tidak mendukung HEIC native (Chrome/Firefox/Edge).

## [0.3.13] - 2026-12-24
### Fixed
- **Perbaikan korupsi byte saat copy dari iPhone (`src/iphone.rs`)**:
  - Akar masalah: `ifuse` tanpa `-s` (multi-threaded) mengalami race condition buffer FUSE mulai offset `262144` (`256 KiB`), membuat SHA-256 setiap pembacaan berbeda-beda dan menyebabkan error `Invalid NAL unit size` / `AAC` / gambar rusak.
  - Kini `ifuse` dijalankan dalam mode single-threaded (`-s`).
  - Transfer USB utama menggunakan `afcclient get` (`~18 MB/s`, SHA-256 deterministik 100%) dengan fallback `ifuse -s`.
  - Ditambahkan `copy_iphone_file_with_retry()` (maks 3 percobaan, jeda 500ms) yang memverifikasi ukuran file, `media_looks_complete()`, dan sanity decode video (`ffmpeg -t 2 -v error`) sebelum file disimpan/di-ingest.

## [0.3.12] - 2026-12-24
### Fixed
- **Fallback preview JPEG untuk foto `.HEIC` di Web UI (`web/app.js`)**: jika browser (Chrome/Firefox/Edge) gagal merender `image/heic` asli di lightbox, otomatis menampilkan versi JPEG (`/api/assets/:id/thumb`), sementara tombol Download tetap mengunduh file `.HEIC` asli.

## [0.3.11] - 2026-12-24
### Added
- **Pilihan download Ori / Proxy di Web UI** (`web/index.html`, `web/app.js`): saat membuka video, tombol **Ori** mengunduh file asli utuh (`/api/assets/:id/original`) dan tombol **Proxy** mengunduh versi `1080p H.264` (`/api/assets/:id/video/playback`).
### Fixed
- **Tone-mapping HDR→SDR & kualitas tinggi pada video proxy (`src/media.rs`)**: mendeteksi video HDR/HLG/BT.2020/10-bit iPhone via `ffprobe`, lalu menerapkan filter `zscale` + `tonemap=hable:desat=0` + tag color-space `bt709` (`1080p`, `crf=22`, `preset=fast`) agar warna putih/highlight proxy akurat seperti aslinya.

## [0.3.10] - 2026-12-24
### Added
- **Per-user background video proxy generator (`720p H.264 +faststart`)** di `/mnt/zilog-fs/immich-rs/encoded-video/<user_id>/<YYYY>/<YYYY-MM-DD>/<asset_id>.mp4` (0 byte di disk OS!):
  - Hanya memproses video `>= encoded_video_min_mb` (default `20 MiB`), 1 video per siklus dengan `nice -n 10`.
  - Dikontrol lewat `/etc/immich-rs/config.conf`: `encoded_video_enabled`, `encoded_video_dir`, `encoded_video_min_mb`, `encoded_video_height`, `encoded_video_crf`, `encoded_video_preset`.
  - `serve_video_playback()` otomatis menyajikan proxy ringan dengan full HTTP `206` Range (`~4 Mbps`, instan di HP/Wi-Fi & kompatibel semua browser); file asli 4K tetap utuh untuk download di `/api/assets/:id/original`.
  - Proxy ikut terhapus otomatis saat asset video dihapus.

## [0.3.9] - 2026-12-24
### Fixed
- **Perbaikan playback video S3A di web & Immich mobile** (`src/storage.rs`, `src/routes.rs`):
  - Sebelumnya setiap request `Range` (`0-1`, `0-`, seek) pada video EC di Zilog-FS memicu decode ulang seluruh objek (`4,7 detik` untuk 2-byte probe pada 55 MB!) dan buffering penuh ke RAM.
  - Kini video S3A di-stream sekali ke `/var/lib/immich-rs/s3-cache/` (per-key mutex + auto-eviction LRU maks `512 MiB`, nol beban RAM), sehingga semua probe `Range` & seek berikutnya dilayani `< 1 ms` secara zero-copy.

## [0.3.12] - 2026-12-24
### Fixed
- **Fallback preview JPEG untuk foto `.HEIC` di Web UI (`web/app.js`)**: jika browser (Chrome/Firefox/Edge) gagal merender `image/heic` asli di lightbox, otomatis menampilkan versi JPEG (`/api/assets/:id/thumb`), sementara tombol Download tetap mengunduh file `.HEIC` asli.

## [0.3.11] - 2026-12-24
### Added
- **Pilihan download Ori / Proxy di Web UI** (`web/index.html`, `web/app.js`): saat membuka video, tombol **Ori** mengunduh file asli utuh (`/api/assets/:id/original`) dan tombol **Proxy** mengunduh versi `1080p H.264` (`/api/assets/:id/video/playback`).
### Fixed
- **Tone-mapping HDR→SDR & kualitas tinggi pada video proxy (`src/media.rs`)**: mendeteksi video HDR/HLG/BT.2020/10-bit iPhone via `ffprobe`, lalu menerapkan filter `zscale` + `tonemap=hable:desat=0` + tag color-space `bt709` (`1080p`, `crf=22`, `preset=fast`) agar warna putih/highlight proxy akurat seperti aslinya.

## [0.3.10] - 2026-12-24
### Added
- **Per-user background video proxy generator (`720p H.264 +faststart`)** di `/mnt/zilog-fs/immich-rs/encoded-video/<user_id>/<YYYY>/<YYYY-MM-DD>/<asset_id>.mp4` (0 byte di disk OS!):
  - Hanya memproses video `>= encoded_video_min_mb` (default `20 MiB`), 1 video per siklus dengan `nice -n 10`.
  - Dikontrol lewat `/etc/immich-rs/config.conf`: `encoded_video_enabled`, `encoded_video_dir`, `encoded_video_min_mb`, `encoded_video_height`, `encoded_video_crf`, `encoded_video_preset`.
  - `serve_video_playback()` otomatis menyajikan proxy ringan dengan full HTTP `206` Range (`~4 Mbps`, instan di HP/Wi-Fi & kompatibel semua browser); file asli 4K tetap utuh untuk download di `/api/assets/:id/original`.
  - Proxy ikut terhapus otomatis saat asset video dihapus.

## [0.3.9] - 2026-12-24
### Added
- **On-the-fly H.264 video streaming transcode** (`serve_video_playback()` di `src/routes.rs`, **0 byte di disk OS**):
  - Dikontrol lewat `/etc/immich-rs/config.conf` tanpa rebuild: `video_transcode_enabled`, `video_transcode_height` (default `720`), `video_transcode_crf` (default `28`), `video_transcode_preset` (default `ultrafast`).
  - Memutar video 4K HEVC (`IMG_1721.MOV` `55 Mbps`) sebagai stream H.264 fragmented MP4 ringan (`~4–6 Mbps`) yang kompatibel di semua browser & Wi-Fi HP; file asli tetap utuh untuk download di `/api/assets/:id/original`.

## [0.3.8] - 2026-12-24
### Fixed
- **Cegah disk OS penuh di mode `s3a`**: `sync_asset_to_s3a()` (`src/media.rs`) kini ikut menghapus hardlink `sorted_path` di dalam `s3-staging/ftp/` setelah file sukses ter-upload ke Zilog-FS S3A.

## [0.3.7] - 2026-12-24
### Added
- **Notifikasi bunyi chime berulang (`A5 -> D6 -> G6`) sampai iPhone dicabut** saat sync selesai (`done`):
  - Speaker server via `aplay -q -D plughw:1,0` (`play_chime_until_unplugged()` di `src/iphone.rs`, berhenti otomatis begitu kabel iPhone dicabut).
  - Browser/HP via Web Audio API (`playBrowserSyncChime()` di `web/app.js`).
### Fixed
- **Guard integritas `ifuse` (`src/iphone.rs`)**: verifikasi `copied_len == src_len` & `media::media_looks_complete()` sebelum ingest untuk mencegah file terpotong kelipatan `128 KiB` masuk ke database/S3A.
- **UI Create Album (`web/app.js`)**: menambahkan `try/catch` + toast sukses/error serta dukungan tombol `Enter` pada input nama album.

## [0.3.6] - 2026-12-24
### Fixed
- **Pertahankan tanggal asli file iPhone tanpa EXIF**: `import_from_dir()` (`src/iphone.rs`) kini meneruskan `mtime` asli dari file `DCIM/` iPhone sebagai `taken_at_override` ke `ingest_and_organize_dated_opts()`, sehingga screenshot `.PNG`, `.JPG`, dan `.MOV` tanpa metadata EXIF tidak lagi jatuh ke tanggal **Today**.

## [0.3.5] - 2026-12-24
### Added
- **Remember this iPhone & Auto-Sync saat dicolok USB**:
  - Tabel SQLite `iphone_trusted_devices` & `iphone_imported_files` (`src/db.rs`).
  - Endpoint `POST /api/iphone/remember` & `DELETE /api/iphone/remember/:udid` (`src/iphone.rs`).
  - Background USB watcher (`run_usb_auto_sync_watcher`) yang otomatis menjalankan sync begitu iPhone tersimpan dicolok ke server.
  - **Fast-skip tanpa copy USB** untuk file `(udid, rel_path, file_size)` yang sudah pernah di-import.
  - Tombol **Remember iPhone** / **Auto-Sync ✓ (Lupakan)** serta daftar **iPhone Tersimpan** di panel `/sync` (`web/index.html`, `web/app.js`).

## [0.3.4] - 2026-12-24
### Added
- **Panel UI iPhone USB Direct Import di halaman `/sync`** (`web/index.html`, `web/app.js`):
  - Akun tujuan selalu mengikuti **user yang sedang login** (`ftp/<username>/`), dipertegas dengan **modal konfirmasi** sebelum klik **Ya, Sync ke `<username>`** (menampilkan nama device, UDID, dan folder tujuan).
  - Menampilkan status koneksi & paired iPhone, tombol **Refresh**, **Trust / Pair**, **Sync Semua**, progress bar live (`copied`/`processed`/`skipped`/`errors`), dan tombol **Cancel Import**.

## [0.3.3] - 2026-12-24
### Performance
- **HTTP keep-alive pooling pada S3A client** (`src/storage.rs`): `s3_agent()` kini memakai `OnceLock<ureq::Agent>` singleton (`max_idle_connections(32)`, `max_idle_connections_per_host(16)`) sehingga tidak membuat koneksi TCP baru di setiap request thumbnail/video.
- **Local thumbnail cache di mode `s3a`**: mengaktifkan `s3_cache_path()` (`/var/lib/immich-rs/s3-cache/<bucket>/<key>`) agar thumbnail S3A yang sudah pernah dibuka langsung dilayani dari disk lokal tanpa fetch HTTP ulang.
- **Negative cache 404 (TTL 30s)** untuk objek S3A yang hilang agar scroll galeri dengan row legacy mati tidak membanjiri HTTP S3.
- **Skip `Path::exists()` pada path legacy NFS saat `storage_mode = s3a`** di `serve_thumb` / `serve_original` / `fetch_file_bytes_for_user` agar tidak memicu RPC NFS yang lambat.
- Menaikkan `max_blocking_threads` dari `4` menjadi `16` di `src/main.rs` agar pemuatan grid Photos/Videos tidak antre.

## [0.3.2] - 2026-12-24
### Fixed
- **Re-upload memperbaiki file yang hilang tanpa menghilangkan metadata**: di `ingest_and_organize_dated_opts()` (`src/media.rs`), ketika SHA-256/SHA-1 cocok dengan row lama di `immich.db` **tetapi file fisik/S3A lamanya sudah hilang**, file upload baru kini disimpan dan `original_path`/`thumb_path` diperbarui pada **row lama** (`id` tetap sama), sehingga seluruh metadata (`is_favorite`, `taken_at`, EXIF/GPS, dan keanggotaan album di `album_assets`) tetap utuh 100%.

## [0.3.1] - 2026-12-24
### Fixed
- `process_ftp_inbox()` kini memanggil `sync_asset_to_s3a()` saat `storage_mode = s3a`: file & thumbnail dari FTP diproses di staging lokal sementara lalu otomatis dikirim ke Zilog-FS S3A dan salinan staging lokal dihapus.
- Pada `storage_mode = nfs`, semua file (`ftp`, `uploads`, `thumbs`, `library`) tetap langsung ditulis ke path NFS Zilog-FS tanpa staging lokal.

## [0.3.0] - 2026-12-24
### Added
- **Import langsung dari iPhone via USB** (`src/iphone.rs`):
  - `GET /api/iphone/status` (deteksi tool `usbmuxd`/`idevice_id`/`idevicepair`/`ideviceinfo`/`ifuse`, daftar device & job)
  - `POST /api/iphone/pair` (trigger prompt **Trust This Computer** di iPhone)
  - `POST /api/iphone/import` (background job copy `DCIM/` -> `ftp/<user>/`, lalu auto-sort ke `Photos/` & `Videos/`, dedup, thumbnail per-user bertanggal, dan sync S3A)
  - `GET /api/iphone/jobs/:id` & `POST /api/iphone/jobs/:id/cancel`
- **CRUD Album lengkap kompatibel Immich Mobile API**:
  - `POST /api/albums`, `PATCH /api/albums/:id`, `DELETE /api/albums/:id`
  - `PUT /api/albums/:id/assets` (add to album), `DELETE /api/albums/:id/assets` (remove from album)
  - Web API: `PATCH /api/web/albums/:id`, `DELETE /api/web/albums/:id/assets`
- Test suite baru `tests/test_07_iphone_and_albums.sh`.

## [0.2.2] - 2026-12-24
### Fixed
- **Fix `Failed to load media: Authentication required` saat login di HTTPS/HTTP/2**: `extract_token_from_parts()` di `src/auth.rs` kini memakai `parts.headers.get_all(header::COOKIE)` agar tetap membaca `immich_rs_session` / `immich_access_token` ketika browser memecah cookie menjadi beberapa header `cookie:` terpisah (RFC 9113 §8.2.3).
### Added
- Test case `tests/test_06_web_login_cookie.sh` untuk memverifikasi login cookie web, multiple split `Cookie:` headers (HTTP/2), `/api/auth/me`, `/api/web/assets`, `/api/stats`, dan logout.

## [0.2.1] - 2026-12-24
### Fixed
- `scan_library_sync()` pada mode `s3a` kini memakai kredensial S3 per-user milik `owner_user_id` (mis. `admin`) dari `/etc/zilog-fs/policies.toml`, bukan kredensial global fallback.

## [0.2.0] - 2026-12-24
### Added
- **Pembacaan konfigurasi `/etc/immich-rs/config.conf`** (bisa di-override dengan `IMMICH_RS_CONFIG` dan env `IMMICH_RS_*`).
- **SSL/TLS bawaan** (`tls_enabled`, `tls_cert`, `tls_key`, `port = 443`) menggunakan `axum-server` (`tls-rustls`), lengkap dengan listener **HTTP -> HTTPS redirect** (`http_redirect_port = 80`).
- **Pemilihan mode penyimpanan (`storage_mode = local | nfs | s3a`)**:
  - `local`: baca/tulis langsung dari path lokal.
  - `nfs`: auto-mount `nfs_server` ke `nfs_mount_point` dengan `nfs_options` saat startup.
  - `s3a`: client S3/S3A native berbasis AWS SigV4 (`AWS4-HMAC-SHA256`) langsung ke Zilog-FS (`s3_endpoint`, `s3_region`, `s3_bucket`, `s3_access_key`, `s3_secret_key`, `s3_force_path_style`, `s3_legacy_mount_prefix`).
- **Integrasi permission Apache Ranger Zilog-FS (`/etc/zilog-fs/policies.toml`)**:
  - Modul `src/policy.rs` membaca `[[users]]` dan `[[policies]]` dengan cache `(mtime, len)`.
  - Mendukung kredensial S3 per-user (`s3_access_key` / `s3_secret_key`) dari `policies.toml` saat akses S3A.
  - `deny` selalu mengalahkan `allow`, default-deny ketika ada rule yang mencakup path, dan `no_policy` fallback allow.
  - Penegakan permission pada endpoint upload (`Write`), serve original/thumb (`Read`), delete (`Write`), dan Immich mobile upload (`Write`).
  - Endpoint `GET /api/policy/check?path=<vpath>&perm=<read|write|execute>`.
- **Upload & thumbnail per-user bertanggal**:
  - `uploads/<user_id>/<YYYY>/<YYYY-MM-DD>/<uuid>.<ext>`
  - `thumbs/<user_id>/<YYYY>/<YYYY-MM-DD>/<asset_id>.jpg`
  - Sinkronisasi otomatis ke `s3a://<bucket>/...` pada mode `s3a`.
- **Metadata tambahan di `GET /api/health`**: `storage_mode`, `tls_enabled`, `enforce_zilog_policies`, `zilog_policies_path`.
- **Suite test produksi di `tests/`**: `run_all.sh`, `README.md`, dan `test_01` sampai `test_05`.

## [0.1.0] - Initial
- Server foto/video ringan berbasis Axum, SQLite, Web UI, FTP, WebDAV, dan kompatibilitas API Immich mobile.
