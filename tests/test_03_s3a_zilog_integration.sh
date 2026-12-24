#!/usr/bin/env bash
set -euo pipefail

# Skip gracefully if Zilog-FS S3 endpoint is not running
if ! curl -s -o /dev/null --max-time 2 http://127.0.0.1:9000/; then
  echo "  SKIP: Zilog-FS S3 endpoint not reachable on 127.0.0.1:9000"
  exit 77
fi

TMP="$(mktemp -d)"
PID=""
cleanup() {
  [[ -n "$PID" ]] && kill "$PID" 2>/dev/null || true
  [[ -n "$PID" ]] && wait "$PID" 2>/dev/null || true
  rm -rf "$TMP"
}
trap cleanup EXIT

BIN="${BIN:-/root/immich-rust/target/release/immich-rs}"
PORT=28083
BUCKET="immich-rs"

# Read S3 credentials: prefer explicit env, then valid user key from policies.toml
# if zilog-fs.toml has no global s3_access_key, else live /etc/immich-rs/config.conf.
S3_AK="${S3_ACCESS_KEY:-}"
S3_SK="${S3_SECRET_KEY:-}"
if [[ -z "$S3_AK" && -f /etc/zilog-fs/policies.toml && ! $(grep -q '^[[:space:]]*s3_access_key' /etc/zilog-fs/zilog-fs.toml 2>/dev/null; echo $?) -eq 0 ]]; then
  read -r S3_AK S3_SK < <(python3 -c '
import tomllib
try:
    d = tomllib.load(open("/etc/zilog-fs/policies.toml", "rb"))
    for u in d.get("users", []):
        if u.get("s3_access_key") and u.get("s3_secret_key"):
            print(u["s3_access_key"], u["s3_secret_key"])
            break
except Exception:
    pass
')
fi
if [[ -z "$S3_AK" && -f /etc/immich-rs/config.conf ]]; then
  S3_AK="$(awk -F= '/^[[:space:]]*s3_access_key[[:space:]]*=/{gsub(/[[:space:]"]+/,"",$2); print $2}' /etc/immich-rs/config.conf | tail -n1)"
  S3_SK="$(awk -F= '/^[[:space:]]*s3_secret_key[[:space:]]*=/{gsub(/[[:space:]"]+/,"",$2); print $2}' /etc/immich-rs/config.conf | tail -n1)"
fi
S3_AK="${S3_AK:-zilog}"
S3_SK="${S3_SK:-zilog}"

cat > "$TMP/config.conf" <<EOF
host = 127.0.0.1
port = $PORT
data_dir = $TMP/data
storage_mode = s3a
uploads_dir = s3a://$BUCKET/uploads
thumbs_dir = s3a://$BUCKET/thumbs
library_dir = s3a://$BUCKET/library
ftp_dir = s3a://$BUCKET/ftp
s3_endpoint = http://127.0.0.1:9000
s3_region = us-east-1
s3_bucket = $BUCKET
s3_access_key = $S3_AK
s3_secret_key = $S3_SK
s3_force_path_style = true
s3_legacy_mount_prefix = /mnt/zilog-fs/immich-rs
tls_enabled = false
ftp_port = 0
ftp_scan_interval_secs = 0
scan_interval_secs = 0
enforce_zilog_policies = true
zilog_policies_path = $TMP/policies.toml
EOF

IMMICH_RS_CONFIG="$TMP/config.conf" "$BIN" >"$TMP/server.log" 2>&1 &
PID=$!
for _ in $(seq 1 30); do
  curl -sf "http://127.0.0.1:$PORT/api/health" >/dev/null 2>&1 && break
  sleep 0.2
done

BASE="http://127.0.0.1:$PORT"
HEALTH="$(curl -sf "$BASE/api/health")"
echo "  S3A health: $HEALTH"
echo "$HEALTH" | grep -q '"storage_mode":"s3a"'

SETUP_JSON="$(curl -sf -X POST "$BASE/api/auth/setup" \
  -H 'Content-Type: application/json' \
  -d '{"username":"s3admin","password":"S3AdminPass123!"}')"
TOKEN="$(echo "$SETUP_JSON" | python3 -c 'import sys,json; d=json.load(sys.stdin); print(d.get("token") or d.get("accessToken",""))')"

python3 - <<PYEOF
import zlib, struct
def png_bytes(w, h, r, g, b):
    raw = b''.join(b'\x00' + bytes([r, g, b]) * w for _ in range(h))
    def chunk(t, d):
        return struct.pack('>I', len(d)) + t + d + struct.pack('>I', zlib.crc32(t + d) & 0xffffffff)
    return b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('>IIBBBBB', w, h, 8, 2, 0, 0, 0)) + chunk(b'IDAT', zlib.compress(raw)) + chunk(b'IEND', b'')
open("$TMP/s3test.png", "wb").write(png_bytes(48, 48, 40, 140, 220))
PYEOF

UP_RESP="$(curl -sf -X POST "$BASE/api/assets/upload" \
  -H "Authorization: Bearer $TOKEN" \
  -F "file=@$TMP/s3test.png")"
echo "  S3A upload: $UP_RESP"
echo "$UP_RESP" | grep -q '"uploaded":1'

ASSET_JSON="$(curl -sf -H "Authorization: Bearer $TOKEN" "$BASE/api/web/assets")"
ASSET_ID="$(echo "$ASSET_JSON" | python3 -c 'import sys,json; d=json.load(sys.stdin); print((d.get("assets") or d)[0]["id"])')"
echo "  Asset ID: $ASSET_ID"

# Verify original & thumbnail are served from S3A
ORIG_CODE="$(curl -s -o /dev/null -w '%{http_code}' -H "Authorization: Bearer $TOKEN" "$BASE/api/assets/$ASSET_ID/original")"
THUMB_CODE="$(curl -s -o /dev/null -w '%{http_code}' -H "Authorization: Bearer $TOKEN" "$BASE/api/assets/$ASSET_ID/thumb")"
RANGE_CODE="$(curl -s -o /dev/null -w '%{http_code}' -H "Authorization: Bearer $TOKEN" -H "Range: bytes=0-31" "$BASE/api/assets/$ASSET_ID/original")"
echo "  S3A read: original=$ORIG_CODE thumb=$THUMB_CODE range=$RANGE_CODE"
[[ "$ORIG_CODE" == "200" ]]
[[ "$THUMB_CODE" == "200" ]]
[[ "$RANGE_CODE" == "206" ]]

# Clean up test asset from SQLite and Zilog-FS S3A
DEL_CODE="$(curl -s -o /dev/null -w '%{http_code}' -X DELETE -H "Authorization: Bearer $TOKEN" "$BASE/api/web/assets/$ASSET_ID")"
echo "  S3A delete cleanup: $DEL_CODE"
[[ "$DEL_CODE" == "200" ]]
