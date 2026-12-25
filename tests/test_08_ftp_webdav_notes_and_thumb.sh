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
PORT=28088
FTP_PORT=28021

cat > "$TMP/config.conf" <<EOF
host = 127.0.0.1
port = $PORT
data_dir = $TMP/data
storage_mode = local
tls_enabled = false
ftp_port = $FTP_PORT
ftp_scan_interval_secs = 0
scan_interval_secs = 0
enforce_zilog_policies = false
encoded_video_enabled = false
EOF

IMMICH_RS_CONFIG="$TMP/config.conf" "$BIN" >"$TMP/server.log" 2>&1 &
PID=$!
for _ in $(seq 1 30); do
  curl -sf "http://127.0.0.1:$PORT/api/health" >/dev/null 2>&1 && break
  sleep 0.2
done

BASE="http://127.0.0.1:$PORT"
DB="$TMP/data/immich.db"

echo "  [1] Setup users (admin & fakhril)..."
SETUP_JSON="$(curl -sf -X POST "$BASE/api/auth/setup" \
  -H 'Content-Type: application/json' \
  -d '{"username":"admin","password":"AdminPass123!"}')"
ADMIN_TOKEN="$(echo "$SETUP_JSON" | python3 -c 'import sys,json; d=json.load(sys.stdin); print(d.get("token") or d.get("accessToken",""))')"
[[ -n "$ADMIN_TOKEN" ]]

curl -sf -X POST "$BASE/api/auth/register" \
  -H "Authorization: Bearer $ADMIN_TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"username":"fakhril","password":"UserPass123!"}' >/dev/null

USER_TOKEN="$(curl -sf -X POST "$BASE/api/auth/login" \
  -H 'Content-Type: application/json' \
  -d '{"username":"fakhril","password":"UserPass123!"}' | python3 -c 'import sys,json; d=json.load(sys.stdin); print(d.get("token") or d.get("accessToken",""))')"
[[ -n "$USER_TOKEN" ]]

echo "  [2] Upload valid JPEG & verify thumbnail (200) + stale ID (404)..."
ffmpeg -y -loglevel error -f lavfi -i color=c=blue:s=320x240:d=1 -frames:v 1 "$TMP/sample.jpg"
EXPECTED_SHA="$(sha256sum "$TMP/sample.jpg" | awk '{print $1}')"

UPLOAD_JSON="$(curl -sf -X POST "$BASE/api/assets/upload" \
  -H "Authorization: Bearer $USER_TOKEN" \
  -F "file=@$TMP/sample.jpg")"
ASSET_ID="$(curl -sf -H "Authorization: Bearer $USER_TOKEN" "$BASE/api/web/assets" | python3 -c 'import sys,json; d=json.load(sys.stdin); items=d if isinstance(d,list) else d.get("assets",[]); print(items[0]["id"])')"
[[ -n "$ASSET_ID" ]]

THUMB_CODE="$(curl -s -o "$TMP/thumb.jpg" -w '%{http_code}' -H "Authorization: Bearer $USER_TOKEN" "$BASE/api/assets/$ASSET_ID/thumb")"
[[ "$THUMB_CODE" == "200" ]] || { echo "FAIL: expected 200 for valid thumb, got $THUMB_CODE"; exit 1; }
python3 -c "d=open('$TMP/thumb.jpg','rb').read(2); assert d==b'\xff\xd8', f'invalid jpeg magic: {d}'"

PREVIEW_CT="$(curl -s -D - -o "$TMP/preview.jpg" -H "Authorization: Bearer $USER_TOKEN" "$BASE/api/assets/$ASSET_ID/thumbnail?size=preview&edited=true&c=" | grep -i '^content-type:' | tr -d '\r' | awk '{print $2}')"
[[ "$PREVIEW_CT" == "image/jpeg" ]] || { echo "FAIL: expected image/jpeg for ?size=preview, got $PREVIEW_CT"; exit 1; }
python3 -c "d=open('$TMP/preview.jpg','rb').read(2); assert d==b'\xff\xd8', f'invalid preview jpeg magic: {d}'"

# Also verify PNG upload returns image/jpeg (not raw image/png) on ?size=preview
ffmpeg -y -loglevel error -f lavfi -i color=c=green:s=320x240:d=1 -frames:v 1 "$TMP/sample.png"
curl -sf -X POST "$BASE/api/assets/upload" \
  -H "Authorization: Bearer $USER_TOKEN" \
  -F "file=@$TMP/sample.png" >/dev/null
PNG_ID="$(curl -sf -H "Authorization: Bearer $USER_TOKEN" "$BASE/api/web/assets" | python3 -c 'import sys,json; d=json.load(sys.stdin); items=d if isinstance(d,list) else d.get("assets",[]); print([x["id"] for x in items if x["mime_type"]=="image/png"][0])')"
PNG_PREVIEW_CT="$(curl -s -D - -o "$TMP/png_preview.jpg" -H "Authorization: Bearer $USER_TOKEN" "$BASE/api/assets/$PNG_ID/thumbnail?size=preview" | grep -i '^content-type:' | tr -d '\r' | awk '{print $2}')"
[[ "$PNG_PREVIEW_CT" == "image/jpeg" ]] || { echo "FAIL: expected image/jpeg for PNG ?size=preview, got $PNG_PREVIEW_CT"; exit 1; }
python3 -c "d=open('$TMP/png_preview.jpg','rb').read(2); assert d==b'\xff\xd8', f'invalid png preview jpeg magic: {d}'"

STALE_CODE="$(curl -s -o /dev/null -w '%{http_code}' -H "Authorization: Bearer $USER_TOKEN" "$BASE/api/assets/nonexistent-stale-id/thumb")"
[[ "$STALE_CODE" == "404" ]] || { echo "FAIL: expected 404 for stale asset id, got $STALE_CODE"; exit 1; }
STALE_IMMICH_CODE="$(curl -s -o /dev/null -w '%{http_code}' -H "Authorization: Bearer $USER_TOKEN" "$BASE/api/assets/nonexistent-stale-id/thumbnail")"
[[ "$STALE_IMMICH_CODE" == "404" ]] || { echo "FAIL: expected 404 for stale immich thumbnail id, got $STALE_IMMICH_CODE"; exit 1; }

echo "  [3] Simulate Zilog-FS NFS (no hardlink -> sorted_path=NULL) & test FTP Photos/ LIST+SIZE+RETR..."
python3 - <<PY
import sqlite3, os
conn = sqlite3.connect("$DB")
row = conn.execute("SELECT sorted_path, original_path FROM assets WHERE id = ?", ("$ASSET_ID",)).fetchone()
if row and row[0] and os.path.exists(row[0]):
    os.remove(row[0])
conn.execute("UPDATE assets SET sorted_path = NULL WHERE id = ?", ("$ASSET_ID",))
conn.commit()
conn.close()
PY

python3 - <<PY
import ftplib, hashlib, io

ftp = ftplib.FTP()
ftp.connect("127.0.0.1", $FTP_PORT, timeout=10)
ftp.login("fakhril", "UserPass123!")
ftp.cwd("Photos")

lines = []
ftp.retrlines("LIST", lines.append)
print("    FTP LIST Photos:", lines)
assert len(lines) >= 1, f"expected >= 1 file in FTP LIST, got: {lines}"
jpg_lines = [l for l in lines if l.endswith(".jpg")]
assert len(jpg_lines) == 1, f"expected 1 jpg in FTP LIST, got: {lines}"
listed_name = jpg_lines[0].split()[-1]

size = ftp.size(listed_name)
assert size == $(stat -c%s "$TMP/sample.jpg"), f"unexpected FTP SIZE: {size}"

buf = io.BytesIO()
ftp.retrbinary(f"RETR {listed_name}", buf.write)
got_sha = hashlib.sha256(buf.getvalue()).hexdigest()
assert got_sha == "$EXPECTED_SHA", f"FTP RETR sha mismatch: {got_sha} != $EXPECTED_SHA"
print(f"    FTP RETR {listed_name}: OK ({size} bytes, SHA-256 match)")
ftp.quit()
PY

echo "  [4] Test WebDAV Documents CRUD (MKCOL, PUT, PROPFIND, GET, DELETE)..."
assert_status() {
  local want="$1" got="$2" label="$3"
  [[ "$got" == "$want" ]] || { echo "FAIL [$label]: expected $want got $got"; exit 1; }
}

C="$(curl -s -o /dev/null -w '%{http_code}' -u "admin:AdminPass123!" -X MKCOL "$BASE/dav/my-docs/")"
assert_status "201" "$C" "MKCOL /dav/my-docs/"

C="$(curl -s -o /dev/null -w '%{http_code}' -u "admin:AdminPass123!" -X PUT --data-binary "hello webdav" "$BASE/dav/my-docs/hello.txt")"
assert_status "201" "$C" "PUT /dav/my-docs/hello.txt"

BODY="$(curl -s -u "admin:AdminPass123!" -X PROPFIND -H "Depth: 1" "$BASE/dav/")"
echo "$BODY" | grep -q "my-docs" || { echo "FAIL: PROPFIND /dav/ missing my-docs: $BODY"; exit 1; }

BODY="$(curl -s -u "admin:AdminPass123!" -X PROPFIND -H "Depth: 1" "$BASE/dav/my-docs/")"
echo "$BODY" | grep -q "hello.txt" || { echo "FAIL: PROPFIND /dav/my-docs/ missing hello.txt: $BODY"; exit 1; }

GET_BODY="$(curl -sf -u "admin:AdminPass123!" "$BASE/dav/my-docs/hello.txt")"
[[ "$GET_BODY" == "hello webdav" ]] || { echo "FAIL: GET content mismatch: $GET_BODY"; exit 1; }

C="$(curl -s -o /dev/null -w '%{http_code}' -u "admin:AdminPass123!" -X DELETE "$BASE/dav/my-docs/hello.txt")"
assert_status "204" "$C" "DELETE /dav/my-docs/hello.txt"

echo "  [5] Test .zilog-notes WebDAV sync + /api/blog/notes + per-user isolation..."
C="$(curl -s -o /dev/null -w '%{http_code}' -u "admin:AdminPass123!" -X MKCOL "$BASE/dav/.zilog-notes/")"
assert_status "201" "$C" "MKCOL .zilog-notes"
C="$(curl -s -o /dev/null -w '%{http_code}' -u "admin:AdminPass123!" -X MKCOL "$BASE/dav/.zilog-notes/On-My-Mac/")"
assert_status "201" "$C" "MKCOL .zilog-notes/On-My-Mac"

cat > "$TMP/note.md" <<'MD'
---
id: tc-note-001
title: Test Zilog Note
updatedAt: 2026-12-25T03:00:00Z
---
Isi catatan pengujian sync ulang.
MD

C="$(curl -s -o /dev/null -w '%{http_code}' -u "admin:AdminPass123!" -X PUT --data-binary @"$TMP/note.md" "$BASE/dav/.zilog-notes/On-My-Mac/test-note.md")"
assert_status "201" "$C" "PUT .zilog-notes note"

BODY="$(curl -s -u "admin:AdminPass123!" -X PROPFIND -H "Depth: 1" "$BASE/dav/.zilog-notes/On-My-Mac/")"
echo "$BODY" | grep -q "test-note.md" || { echo "FAIL: PROPFIND .zilog-notes missing test-note.md: $BODY"; exit 1; }

NOTES_JSON="$(curl -sf -H "Authorization: Bearer $ADMIN_TOKEN" "$BASE/api/blog/notes")"
echo "$NOTES_JSON" | grep -q "tc-note-001" || { echo "FAIL: /api/blog/notes missing tc-note-001: $NOTES_JSON"; exit 1; }
python3 - <<PY
import json
d = json.loads('''$NOTES_JSON''')
note = [n for n in d["notes"] if n["id"] == "tc-note-001"][0]
assert note["content_html"] == "", f"expected empty content_html in list endpoint, got {len(note['content_html'])} chars"
PY
NOTE_DETAIL="$(curl -sf -H "Authorization: Bearer $ADMIN_TOKEN" "$BASE/api/blog/note?path=.zilog-notes/On-My-Mac/test-note.md")"
echo "$NOTE_DETAIL" | grep -q "Isi catatan pengujian sync ulang" || { echo "FAIL: /api/blog/note missing body: $NOTE_DETAIL"; exit 1; }

# Update the note via WebDAV PUT and verify note_index detects & maps the updated metadata immediately
cat > "$TMP/note_v2.md" <<'MD'
---
id: tc-note-001
title: Test Zilog Note Updated
updated_at: 2026-12-25T06:20:00Z
---
Isi catatan versi 2 setelah diupdate.
MD
C="$(curl -s -o /dev/null -w '%{http_code}' -u "admin:AdminPass123!" -X PUT --data-binary @"$TMP/note_v2.md" "$BASE/dav/.zilog-notes/On-My-Mac/test-note.md")"
[[ "$C" == "201" || "$C" == "204" ]] || { echo "FAIL: expected 201/204 updating note via WebDAV PUT, got $C"; exit 1; }
NOTES_V2="$(curl -sf -H "Authorization: Bearer $ADMIN_TOKEN" "$BASE/api/blog/notes")"
echo "$NOTES_V2" | grep -q "Test Zilog Note Updated" || { echo "FAIL: note_index did not update title after PUT: $NOTES_V2"; exit 1; }
echo "$NOTES_V2" | grep -q "2026-12-25T06:20:00Z" || { echo "FAIL: note_index did not update updated_at after PUT: $NOTES_V2"; exit 1; }

# Isolation: fakhril must NOT see admin's .zilog-notes
ISO_CODE="$(curl -s -o /dev/null -w '%{http_code}' -u "fakhril:UserPass123!" -X PROPFIND -H "Depth: 1" "$BASE/dav/.zilog-notes/On-My-Mac/")"
[[ "$ISO_CODE" == "404" ]] || { echo "FAIL: expected 404 for fakhril accessing admin .zilog-notes, got $ISO_CODE"; exit 1; }

echo "PASS: test_08_ftp_webdav_notes_and_thumb.sh"
