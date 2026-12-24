#!/usr/bin/env bash
set -euo pipefail

TMP="$(mktemp -d)"
PID=""
cleanup() {
  [[ -n "$PID" ]] && kill "$PID" 2>/dev/null || true
  [[ -n "$PID" ]] && wait "$PID" 2>/dev/null || true
  rm -rf "$TMP"
}
trap cleanup EXIT

BIN="${BIN:-/root/immich-rust/target/release/immich-rs}"
PORT=28084

cat > "$TMP/config.conf" <<EOF
host = 127.0.0.1
port = $PORT
data_dir = $TMP/data
storage_mode = local
tls_enabled = false
s3_bucket = immich-rs
ftp_port = 0
ftp_scan_interval_secs = 0
scan_interval_secs = 0
enforce_zilog_policies = true
zilog_policies_path = $TMP/policies.toml
EOF

# Initially no policies so we can register users
: > "$TMP/policies.toml"

IMMICH_RS_CONFIG="$TMP/config.conf" "$BIN" >"$TMP/server.log" 2>&1 &
PID=$!
for _ in $(seq 1 30); do
  curl -sf "http://127.0.0.1:$PORT/api/health" >/dev/null 2>&1 && break
  sleep 0.2
done

BASE="http://127.0.0.1:$PORT"

SETUP_JSON="$(curl -sf -X POST "$BASE/api/auth/setup" \
  -H 'Content-Type: application/json' \
  -d '{"username":"admin","password":"AdminPass123!"}')"
ADMIN_TOKEN="$(echo "$SETUP_JSON" | python3 -c 'import sys,json; d=json.load(sys.stdin); print(d.get("token") or d.get("accessToken",""))')"

# Create alice (readonly) and bob (blocked)
curl -sf -X POST "$BASE/api/auth/register" \
  -H "Authorization: Bearer $ADMIN_TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"username":"alice","password":"AlicePass123!"}' >/dev/null
ALICE_LOGIN="$(curl -sf -X POST "$BASE/api/auth/login" \
  -H 'Content-Type: application/json' \
  -d '{"username":"alice","password":"AlicePass123!"}')"
ALICE_TOKEN="$(echo "$ALICE_LOGIN" | python3 -c 'import sys,json; d=json.load(sys.stdin); print(d.get("token") or d.get("accessToken",""))')"
ALICE_ID="$(echo "$ALICE_LOGIN" | python3 -c 'import sys,json; d=json.load(sys.stdin); print(d["user"]["id"])')"

# Write Ranger policies:
# 1. group finance gets read+execute on immich-rs/uploads
# 2. alice is explicitly denied read/write/execute on immich-rs/ftp/admin
cat > "$TMP/policies.toml" <<EOF
[[users]]
name = "alice"
uid = 1001
groups = ["finance"]

[[policies]]
id = "p-finance-ro"
name = "finance-readonly"
path = "immich-rs/uploads"
effect = "allow"
groups = ["finance"]
perms = ["read", "execute"]

[[policies]]
id = "p-admin-deny"
name = "admin-deny"
path = "immich-rs/ftp/admin"
effect = "deny"
users = ["alice"]
perms = ["read", "write", "execute"]
EOF

# Policy check endpoint: alice read uploads -> allow, write uploads -> deny, read ftp/admin -> deny
CHK_R="$(curl -sf -H "Authorization: Bearer $ALICE_TOKEN" "$BASE/api/policy/check?path=immich-rs/uploads/$ALICE_ID&perm=read")"
CHK_W="$(curl -sf -H "Authorization: Bearer $ALICE_TOKEN" "$BASE/api/policy/check?path=immich-rs/uploads/$ALICE_ID&perm=write")"
CHK_D="$(curl -sf -H "Authorization: Bearer $ALICE_TOKEN" "$BASE/api/policy/check?path=immich-rs/ftp/admin&perm=read")"
echo "  check read uploads:  $CHK_R"
echo "  check write uploads: $CHK_W"
echo "  check read admin:    $CHK_D"
echo "$CHK_R" | grep -q '"allowed":true'
echo "$CHK_W" | grep -q '"allowed":false'
echo "$CHK_D" | grep -q '"allowed":false'

# Create sample PNG
python3 - <<PYEOF
import zlib, struct
def png_bytes(w, h, r, g, b):
    raw = b''.join(b'\x00' + bytes([r, g, b]) * w for _ in range(h))
    def chunk(t, d):
        return struct.pack('>I', len(d)) + t + d + struct.pack('>I', zlib.crc32(t + d) & 0xffffffff)
    return b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('>IIBBBBB', w, h, 8, 2, 0, 0, 0)) + chunk(b'IDAT', zlib.compress(raw)) + chunk(b'IEND', b'')
open("$TMP/sample.png", "wb").write(png_bytes(16, 16, 50, 200, 100))
PYEOF

# Alice tries to upload while read-only -> MUST return 403 Forbidden
UPLOAD_CODE="$(curl -s -o /dev/null -w '%{http_code}' -X POST "$BASE/api/assets/upload" \
  -H "Authorization: Bearer $ALICE_TOKEN" \
  -F "file=@$TMP/sample.png")"
echo "  alice upload (readonly): HTTP $UPLOAD_CODE"
[[ "$UPLOAD_CODE" == "403" ]]

# Now grant alice write permission dynamically (hot-reload via mtime/len cache)
cat >> "$TMP/policies.toml" <<EOF

[[policies]]
id = "p-alice-rw"
name = "alice-write"
path = "immich-rs/uploads/$ALICE_ID"
effect = "allow"
users = ["alice"]
perms = ["read", "write", "execute"]
EOF
sleep 0.1

UPLOAD_CODE2="$(curl -s -o /dev/null -w '%{http_code}' -X POST "$BASE/api/assets/upload" \
  -H "Authorization: Bearer $ALICE_TOKEN" \
  -F "file=@$TMP/sample.png")"
echo "  alice upload (after allow): HTTP $UPLOAD_CODE2"
[[ "$UPLOAD_CODE2" == "200" ]]

# Now explicitly deny alice READ on her upload path -> serve_original & serve_thumb MUST return 403
ASSET_ID="$(curl -sf -H "Authorization: Bearer $ALICE_TOKEN" "$BASE/api/web/assets" | python3 -c 'import sys,json; d=json.load(sys.stdin); print((d.get("assets") or d)[0]["id"])')"
cat >> "$TMP/policies.toml" <<EOF

[[policies]]
id = "p-alice-deny-read"
name = "alice-deny-read"
path = "immich-rs/uploads/$ALICE_ID"
effect = "deny"
users = ["alice"]
perms = ["read"]
EOF
sleep 0.1

READ_CODE="$(curl -s -o /dev/null -w '%{http_code}' -H "Authorization: Bearer $ALICE_TOKEN" "$BASE/api/assets/$ASSET_ID/original")"
THUMB_CODE="$(curl -s -o /dev/null -w '%{http_code}' -H "Authorization: Bearer $ALICE_TOKEN" "$BASE/api/assets/$ASSET_ID/thumb")"
echo "  alice read (after explicit deny): original=HTTP $READ_CODE thumb=HTTP $THUMB_CODE"
[[ "$READ_CODE" == "403" ]]
[[ "$THUMB_CODE" == "403" ]]
