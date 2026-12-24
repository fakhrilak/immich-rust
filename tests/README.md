# Test Suite `immich-rs`

Suite pengujian otomatis untuk memvalidasi konfigurasi, SSL/TLS, mode penyimpanan (`local` / `nfs` / `s3a`), upload & thumbnail per-user, serta integrasi permission Apache Ranger dari Zilog-FS (`/etc/zilog-fs/policies.toml`).

## Aturan untuk Developer / AI Agent
1. **Setiap kali ada perubahan kode & build**, jalankan `./tests/run_all.sh` untuk memastikan semua test `PASS`.
2. **Setiap kali selesai build**, naikkan versi di `Cargo.toml` (mis. `0.2.0` -> `0.2.1`) dan catat perubahan di `CHANGELOG.md`.
3. Semua test berjalan di **port, data_dir, dan config sementara** (tidak mengganggu service live port `443` maupun `/var/lib/immich-rs/immich.db`).
4. Test permission (`test_04_zilog_permissions.sh`) memakai file `policies.toml` sementara agar tidak mengubah `/etc/zilog-fs/policies.toml` live.

## Daftar Test
| Script | Cakupan |
|---|---|
| `test_01_config_and_tls.sh` | Parsing `config.conf`, override env var, listener HTTPS TLS (self-signed), HTTP -> HTTPS 301 redirect |
| `test_02_storage_local_peruser.sh` | Mode `local`, setup user admin + user biasa, upload per-user bertanggal, generate thumbnail per-user, isolasi antar user |
| `test_03_s3a_zilog_integration.sh` | Mode `s3a` ke Zilog-FS live (`127.0.0.1:9000`), upload -> simpan ke `s3a://immich-rs/uploads/...`, serve original + thumb + HTTP `Range`, cleanup otomatis |
| `test_04_zilog_permissions.sh` | Integrasi Ranger policy (`allow`/`deny` override, read-only user tidak boleh upload `403`, denied user tidak boleh read `403`, `/api/policy/check`, per-user S3 creds) |
| `test_05_nfs_mode_check.sh` | Validasi config `storage_mode = nfs` dan deteksi mount point `/mnt/zilog-fs` |
| `test_06_web_login_cookie.sh` | Login web via cookie HTTPS, split multiple `Cookie:` headers (HTTP/2 RFC 9113), `/api/auth/me`, `/api/web/assets`, `/api/stats`, dan logout |
| `test_07_iphone_and_albums.sh` | Deteksi tool iPhone USB, background import `DCIM/` → `ftp/<user>/` (`Photos/`), serta CRUD Album lengkap kompatibel Immich (`POST`/`GET`/`PATCH`/`DELETE /api/albums` & `PUT`/`DELETE /api/albums/:id/assets`) |

## Cara Menjalankan
```bash
cd /root/immich-rust
./tests/run_all.sh
```
Atau jalankan satu test:
```bash
BIN=./target/release/immich-rs bash tests/test_04_zilog_permissions.sh
```
