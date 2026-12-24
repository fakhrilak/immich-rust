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
PORT=28087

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
: > "$TMP/policies.toml"

# Simulate an iPhone DCIM folder with a photo
mkdir -p "$TMP/mock_iphone/DCIM/100APPLE"
python3 - <<PYEOF
import zlib, struct
def png_bytes(w, h, r, g, b):
    raw = b''.join(b'\x00' + bytes([r, g, b]) * w for _ in range(h))
    def chunk(t, d):
        return struct.pack('>I', len(d)) + t + d + struct.pack('>I', zlib.crc32(t + d) & 0xffffffff)
    return b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('>IIBBBBB', w, h, 8, 2, 0, 0, 0)) + chunk(b'IDAT', zlib.compress(raw)) + chunk(b'IEND', b'')
open("$TMP/mock_iphone/DCIM/100APPLE/IMG_0001.PNG", "wb").write(png_bytes(32, 32, 20, 180, 90))
open("$TMP/mock_iphone/DCIM/100APPLE/IMG_0002.PNG", "wb").write(png_bytes(32, 32, 180, 60, 40))
PYEOF

IMMICH_RS_CONFIG="$TMP/config.conf" IMMICH_RS_ALLOW_LOCAL_IMPORT=1 "$BIN" >"$TMP/server.log" 2>&1 &
PID=$!
for _ in $(seq 1 30); do
  curl -sf "http://127.0.0.1:$PORT/api/health" >/dev/null 2>&1 && break
  sleep 0.2
done

BASE="http://127.0.0.1:$PORT"
SETUP_JSON="$(curl -sf -X POST "$BASE/api/auth/setup" \
  -H 'Content-Type: application/json' \
  -d '{"username":"fakhril","password":"FakhrilPass123!"}')"
TOKEN="$(echo "$SETUP_JSON" | python3 -c 'import sys,json; print(json.load(sys.stdin)["token"])')"
USER_ID="$(echo "$SETUP_JSON" | python3 -c 'import sys,json; print(json.load(sys.stdin)["user"]["id"])')"

# 1. Check /api/iphone/status reports installed tools
STATUS_JSON="$(curl -sf -H "Authorization: Bearer $TOKEN" "$BASE/api/iphone/status")"
echo "  iPhone tools: $STATUS_JSON"
echo "$STATUS_JSON" | grep -q '"idevice_id":true'
echo "$STATUS_JSON" | grep -q '"ifuse":true'

# 2. Start iPhone import job from simulated DCIM -> ftp/fakhril/ -> auto-sort into Photos/
JOB_JSON="$(curl -sf -X POST "$BASE/api/iphone/import" \
  -H "Authorization: Bearer $TOKEN" \
  -H 'Content-Type: application/json' \
  -d "{\"udid\":\"MOCK-UDID\",\"source_dir\":\"$TMP/mock_iphone/DCIM\"}")"
JOB_ID="$(echo "$JOB_JSON" | python3 -c 'import sys,json; print(json.load(sys.stdin)["job_id"])')"
echo "  Started import job: $JOB_ID"

STATE=""
for _ in $(seq 1 30); do
  JSTATUS="$(curl -sf -H "Authorization: Bearer $TOKEN" "$BASE/api/iphone/jobs/$JOB_ID")"
  STATE="$(echo "$JSTATUS" | python3 -c 'import sys,json; print(json.load(sys.stdin)["state"])')"
  if [[ "$STATE" == "done" || "$STATE" == "failed" ]]; then
    echo "  Job finished: $JSTATUS"
    break
  fi
  sleep 0.2
done
[[ "$STATE" == "done" ]]

# Verify imported into per-user uploads/thumbs & sorted into ftp/fakhril/Photos/
ASSETS_JSON="$(curl -sf -H "Authorization: Bearer $TOKEN" "$BASE/api/web/assets")"
ASSET_COUNT="$(echo "$ASSETS_JSON" | python3 -c 'import sys,json; print(len(json.load(sys.stdin)["assets"]))')"
ASSET_ID_1="$(echo "$ASSETS_JSON" | python3 -c 'import sys,json; print(json.load(sys.stdin)["assets"][0]["id"])')"
ASSET_ID_2="$(echo "$ASSETS_JSON" | python3 -c 'import sys,json; print(json.load(sys.stdin)["assets"][1]["id"])')"
echo "  Imported assets: $ASSET_COUNT (user=$USER_ID)"
[[ "$ASSET_COUNT" == "2" ]]
[[ -d "$TMP/data/ftp/fakhril/Photos" ]]

# 3. Verify full Immich-compatible Album CRUD: POST, GET, PUT assets, PATCH rename, DELETE assets, DELETE album
ALBUM_JSON="$(curl -sf -X POST "$BASE/api/albums" \
  -H "Authorization: Bearer $TOKEN" \
  -H 'Content-Type: application/json' \
  -d "{\"albumName\":\"Liburan Bali\",\"assetIds\":[\"$ASSET_ID_1\"]}")"
ALBUM_ID="$(echo "$ALBUM_JSON" | python3 -c 'import sys,json; print(json.load(sys.stdin)["id"])')"
echo "  Created album: $ALBUM_ID"

# Add second asset via Immich PUT /api/albums/:id/assets
ADD_RESP="$(curl -sf -X PUT "$BASE/api/albums/$ALBUM_ID/assets" \
  -H "Authorization: Bearer $TOKEN" \
  -H 'Content-Type: application/json' \
  -d "{\"ids\":[\"$ASSET_ID_2\"]}")"
echo "$ADD_RESP" | grep -q '"success":true'

GET_ALBUM="$(curl -sf -H "Authorization: Bearer $TOKEN" "$BASE/api/albums/$ALBUM_ID")"
IN_ALBUM="$(echo "$GET_ALBUM" | python3 -c 'import sys,json; print(len(json.load(sys.stdin)["assets"]))')"
echo "  Album asset count after PUT: $IN_ALBUM"
[[ "$IN_ALBUM" == "2" ]]

# Rename via PATCH /api/albums/:id
REN_RESP="$(curl -sf -X PATCH "$BASE/api/albums/$ALBUM_ID" \
  -H "Authorization: Bearer $TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"albumName":"Liburan Bali 2026"}')"
echo "$REN_RESP" | grep -q 'Liburan Bali 2026'

# Remove one asset via DELETE /api/albums/:id/assets
curl -sf -X DELETE "$BASE/api/albums/$ALBUM_ID/assets" \
  -H "Authorization: Bearer $TOKEN" \
  -H 'Content-Type: application/json' \
  -d "{\"ids\":[\"$ASSET_ID_2\"]}" >/dev/null
IN_ALBUM2="$(curl -sf -H "Authorization: Bearer $TOKEN" "$BASE/api/albums/$ALBUM_ID" | python3 -c 'import sys,json; print(len(json.load(sys.stdin)["assets"]))')"
echo "  Album asset count after DELETE asset: $IN_ALBUM2"
[[ "$IN_ALBUM2" == "1" ]]

# Delete album via DELETE /api/albums/:id (204)
DEL_CODE="$(curl -s -o /dev/null -w '%{http_code}' -X DELETE -H "Authorization: Bearer $TOKEN" "$BASE/api/albums/$ALBUM_ID")"
echo "  Delete album HTTP: $DEL_CODE"
[[ "$DEL_CODE" == "204" ]]

# 4. Verify re-uploading a MISSING file repairs the EXISTING row & preserves favorite + album metadata!
ALBUM2_JSON="$(curl -sf -X POST "$BASE/api/albums" \
  -H "Authorization: Bearer $TOKEN" \
  -H 'Content-Type: application/json' \
  -d "{\"albumName\":\"Fav Keep\",\"assetIds\":[\"$ASSET_ID_1\"]}")"
ALBUM2_ID="$(echo "$ALBUM2_JSON" | python3 -c 'import sys,json; print(json.load(sys.stdin)["id"])')"
curl -sf -X POST -H "Authorization: Bearer $TOKEN" "$BASE/api/assets/$ASSET_ID_1/favorite" >/dev/null

# Delete physical file from uploads dir to simulate storage reset
find "$TMP/data/uploads/$USER_ID" -type f -delete
BEFORE_CODE="$(curl -s -o /dev/null -w '%{http_code}' -H "Authorization: Bearer $TOKEN" "$BASE/api/assets/$ASSET_ID_1/original")"
echo "  Before repair GET original: HTTP $BEFORE_CODE"
[[ "$BEFORE_CODE" == "404" ]]

# Re-import same DCIM folder under a fresh UDID -> must repair existing rows in place
JOB2_JSON="$(curl -sf -X POST "$BASE/api/iphone/import" \
  -H "Authorization: Bearer $TOKEN" \
  -H 'Content-Type: application/json' \
  -d "{\"udid\":\"MOCK-REPAIR\",\"source_dir\":\"$TMP/mock_iphone/DCIM\"}")"
JOB2_ID="$(echo "$JOB2_JSON" | python3 -c 'import sys,json; print(json.load(sys.stdin)["job_id"])')"
for _ in $(seq 1 30); do
  ST2="$(curl -sf -H "Authorization: Bearer $TOKEN" "$BASE/api/iphone/jobs/$JOB2_ID" | python3 -c 'import sys,json; print(json.load(sys.stdin)["state"])')"
  [[ "$ST2" == "done" || "$ST2" == "failed" ]] && break
  sleep 0.2
done
[[ "$ST2" == "done" ]]

AFTER_CODE="$(curl -s -o /dev/null -w '%{http_code}' -H "Authorization: Bearer $TOKEN" "$BASE/api/assets/$ASSET_ID_1/original")"
TOTAL_AFTER="$(curl -sf -H "Authorization: Bearer $TOKEN" "$BASE/api/web/assets" | python3 -c 'import sys,json; print(len(json.load(sys.stdin)["assets"]))')"
FAV_AFTER="$(curl -sf -H "Authorization: Bearer $TOKEN" "$BASE/api/web/assets?favorite=true" | python3 -c 'import sys,json; print(len(json.load(sys.stdin)["assets"]))')"
IN_ALBUM_AFTER="$(curl -sf -H "Authorization: Bearer $TOKEN" "$BASE/api/albums/$ALBUM2_ID" | python3 -c 'import sys,json; print(len(json.load(sys.stdin)["assets"]))')"
echo "  After repair: orig=HTTP $AFTER_CODE total=$TOTAL_AFTER fav=$FAV_AFTER in_album=$IN_ALBUM_AFTER"
[[ "$AFTER_CODE" == "200" ]]
[[ "$TOTAL_AFTER" == "2" ]]
[[ "$FAV_AFTER" == "1" ]]
[[ "$IN_ALBUM_AFTER" == "1" ]]

# 5. Verify Remember iPhone API (POST/GET/DELETE /api/iphone/remember) & fast skip cache
REM_RESP="$(curl -sf -X POST "$BASE/api/iphone/remember" \
  -H "Authorization: Bearer $TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"udid":"MOCK-UDID","device_name":"iPhone Test","auto_sync":true}')"
echo "  Remembered: $REM_RESP"
echo "$REM_RESP" | grep -q '"auto_sync":true'
STATUS2="$(curl -sf -H "Authorization: Bearer $TOKEN" "$BASE/api/iphone/status")"
echo "$STATUS2" | grep -q '"MOCK-UDID"'

# Re-import MOCK-UDID -> must fast-skip both already-imported files via iphone_imported_files cache!
JOB3_JSON="$(curl -sf -X POST "$BASE/api/iphone/import" \
  -H "Authorization: Bearer $TOKEN" \
  -H 'Content-Type: application/json' \
  -d "{\"udid\":\"MOCK-UDID\",\"source_dir\":\"$TMP/mock_iphone/DCIM\"}")"
JOB3_ID="$(echo "$JOB3_JSON" | python3 -c 'import sys,json; print(json.load(sys.stdin)["job_id"])')"
for _ in $(seq 1 30); do
  J3="$(curl -sf -H "Authorization: Bearer $TOKEN" "$BASE/api/iphone/jobs/$JOB3_ID")"
  ST3="$(echo "$J3" | python3 -c 'import sys,json; print(json.load(sys.stdin)["state"])')"
  [[ "$ST3" == "done" || "$ST3" == "failed" ]] && break
  sleep 0.2
done
echo "  Fast-skip re-import: $J3"
echo "$J3" | grep -q '"copied":0'
echo "$J3" | grep -q '"skipped":2'

# Forget device
curl -sf -X DELETE -H "Authorization: Bearer $TOKEN" "$BASE/api/iphone/remember/MOCK-UDID" | grep -q '"deleted":true'
