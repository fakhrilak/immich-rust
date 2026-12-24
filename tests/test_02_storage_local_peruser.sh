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
PORT=28082

cat > "$TMP/config.conf" <<EOF
host = 127.0.0.1
port = $PORT
data_dir = $TMP/data
storage_mode = local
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

# Setup admin user
SETUP_JSON="$(curl -sf -X POST "$BASE/api/auth/setup" \
  -H 'Content-Type: application/json' \
  -d '{"username":"admin","password":"AdminPass123!"}')"
ADMIN_TOKEN="$(echo "$SETUP_JSON" | python3 -c 'import sys,json; d=json.load(sys.stdin); print(d.get("token") or d.get("accessToken",""))')"
ADMIN_ID="$(echo "$SETUP_JSON" | python3 -c 'import sys,json; d=json.load(sys.stdin); print(d["user"]["id"])')"
[[ -n "$ADMIN_TOKEN" ]]

# Register second user (alice)
REG_JSON="$(curl -sf -X POST "$BASE/api/auth/register" \
  -H "Authorization: Bearer $ADMIN_TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"username":"alice","password":"AlicePass123!"}')"
ALICE_LOGIN="$(curl -sf -X POST "$BASE/api/auth/login" \
  -H 'Content-Type: application/json' \
  -d '{"username":"alice","password":"AlicePass123!"}')"
ALICE_TOKEN="$(echo "$ALICE_LOGIN" | python3 -c 'import sys,json; d=json.load(sys.stdin); print(d.get("token") or d.get("accessToken",""))')"
[[ -n "$ALICE_TOKEN" ]]

# Create a valid small PNG using python (stdlib only)
python3 - <<PYEOF
import zlib, struct
def png_bytes(w, h, r, g, b):
    raw = b''.join(b'\x00' + bytes([r, g, b]) * w for _ in range(h))
    def chunk(t, d):
        return struct.pack('>I', len(d)) + t + d + struct.pack('>I', zlib.crc32(t + d) & 0xffffffff)
    return b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('>IIBBBBB', w, h, 8, 2, 0, 0, 0)) + chunk(b'IDAT', zlib.compress(raw)) + chunk(b'IEND', b'')
open("$TMP/admin.png", "wb").write(png_bytes(32, 32, 220, 40, 40))
PYEOF

# Upload as admin
UP_RESP="$(curl -sf -X POST "$BASE/api/assets/upload" \
  -H "Authorization: Bearer $ADMIN_TOKEN" \
  -F "file=@$TMP/admin.png")"
echo "  Admin upload: $UP_RESP"
echo "$UP_RESP" | grep -q '"uploaded":1'

# Verify per-user dated upload & thumb directories exist
FOUND_UP="$(find "$TMP/data/uploads/$ADMIN_ID" -name '*.png' | wc -l)"
FOUND_TH="$(find "$TMP/data/thumbs/$ADMIN_ID" -name '*.jpg' | wc -l)"
echo "  Per-user dated files: uploads=$FOUND_UP thumbs=$FOUND_TH"
[[ "$FOUND_UP" -ge 1 ]]
[[ "$FOUND_TH" -ge 1 ]]

# Fetch admin asset ID
ASSET_ID="$(curl -sf -H "Authorization: Bearer $ADMIN_TOKEN" "$BASE/api/web/assets" | python3 -c 'import sys,json; d=json.load(sys.stdin); print((d.get("assets") or d)[0]["id"])')"
[[ -n "$ASSET_ID" ]]

# Admin can read original & thumb (200)
[[ "$(curl -s -o /dev/null -w '%{http_code}' -H "Authorization: Bearer $ADMIN_TOKEN" "$BASE/api/assets/$ASSET_ID/thumb")" == "200" ]]
[[ "$(curl -s -o /dev/null -w '%{http_code}' -H "Authorization: Bearer $ADMIN_TOKEN" "$BASE/api/assets/$ASSET_ID/original")" == "200" ]]

# Alice CANNOT read or delete admin's asset (404 isolated per user)
ALICE_ORIG_CODE="$(curl -s -o /dev/null -w '%{http_code}' -H "Authorization: Bearer $ALICE_TOKEN" "$BASE/api/assets/$ASSET_ID/original")"
ALICE_DEL_CODE="$(curl -s -o /dev/null -w '%{http_code}' -X DELETE -H "Authorization: Bearer $ALICE_TOKEN" "$BASE/api/web/assets/$ASSET_ID")"
echo "  User isolation: alice GET=$ALICE_ORIG_CODE DELETE=$ALICE_DEL_CODE"
[[ "$ALICE_ORIG_CODE" == "404" || "$ALICE_ORIG_CODE" == "403" ]]
[[ "$ALICE_DEL_CODE" == "404" || "$ALICE_DEL_CODE" == "403" ]]
