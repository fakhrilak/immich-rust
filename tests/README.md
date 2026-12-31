# `immich-rs` Test Suite

Automated test suite to validate configuration, SSL/TLS, storage modes (`local` / `nfs` / `s3a`), per-user uploads & thumbnails, and Apache Ranger permission integration from Zilog-FS (`/etc/zilog-fs/policies.toml`).

## Rules for Developers / AI Agents
1. **After every code change & build**, run `./tests/run_all.sh` to ensure all tests `PASS`.
2. **After every build**, bump the version in `Cargo.toml` (e.g. `0.2.0` -> `0.2.1`) and record changes in `CHANGELOG.md`.
3. All tests run on a **temporary port, data_dir, and config** (without affecting the live service on port `443` or `/var/lib/immich-rs/immich.db`).
4. The permission test (`test_04_zilog_permissions.sh`) uses a temporary `policies.toml` file so it never modifies the live `/etc/zilog-fs/policies.toml`.

## Test List
| Script | Coverage |
|---|---|
| `test_01_config_and_tls.sh` | `config.conf` parsing, env var overrides, HTTPS TLS listener (self-signed), HTTP -> HTTPS 301 redirect |
| `test_02_storage_local_peruser.sh` | `local` mode, admin + regular user setup, dated per-user uploads, per-user thumbnail generation, cross-user isolation |
| `test_03_s3a_zilog_integration.sh` | `s3a` mode against live Zilog-FS (`127.0.0.1:9000`), upload -> store to `s3a://immich-rs/uploads/...`, serve original + thumb + HTTP `Range`, auto-cleanup |
| `test_04_zilog_permissions.sh` | Ranger policy integration (`allow`/`deny` override, read-only user upload denied `403`, denied user read denied `403`, `/api/policy/check`, per-user S3 creds) |
| `test_05_nfs_mode_check.sh` | `storage_mode = nfs` config validation and `/mnt/zilog-fs` mount point detection |
| `test_06_web_login_cookie.sh` | Web login via HTTPS cookie, multiple `Cookie:` header splitting (HTTP/2 RFC 9113), `/api/auth/me`, `/api/web/assets`, `/api/stats`, and logout |
| `test_07_iphone_and_albums.sh` | iPhone USB tool detection, background import `DCIM/` → `ftp/<user>/` (`Photos/`), and full Immich-compatible Album CRUD (`POST`/`GET`/`PATCH`/`DELETE /api/albums` & `PUT`/`DELETE /api/albums/:id/assets`) |

## How to Run
```bash
cd /root/immich-rust
./tests/run_all.sh
```
Or run a single test:
```bash
BIN=./target/release/immich-rs bash tests/test_04_zilog_permissions.sh
```
