#!/usr/bin/env bash
set -euo pipefail

# Test 09: First-start auto-DB generation, Apache Ranger-style RBAC, and UI Storage config API.
BIN="${BIN:?BIN env var required}"
TMPDIR="$(mktemp -d /tmp/immich-test09-XXXXXX)"
PORT="$(python3 - <<'PY'
import socket
s = socket.socket()
s.bind(('127.0.0.1', 0))
print(s.getsockname()[1])
s.close()
PY
)"
FTP_PORT=0
BASE="http://127.0.0.1:$PORT"
DATA_DIR="$TMPDIR/data"
LOCAL_UPLOADS="$TMPDIR/local_uploads"
NFS_MOCK="$TMPDIR/nfs_mock"
mkdir -p "$LOCAL_UPLOADS" "$NFS_MOCK/uploads"

# Intentionally point IMMICH_RS_CONFIG at a NON-EXISTENT file to verify first-start bootstrap!
export IMMICH_RS_CONFIG="$TMPDIR/does-not-exist.conf"
export IMMICH_RS_HOST="127.0.0.1"
export IMMICH_RS_PORT="$PORT"
export IMMICH_RS_FTP_PORT="$FTP_PORT"
export IMMICH_RS_DATA_DIR="$DATA_DIR"
export IMMICH_RS_STORAGE_MODE="local"
export IMMICH_RS_TLS_ENABLED="false"
export IMMICH_RS_SCAN_INTERVAL="0"
export IMMICH_RS_FTP_SCAN_INTERVAL="0"

"$BIN" >"$TMPDIR/server.log" 2>&1 &
PID=$!

cleanup() {
  kill "$PID" 2>/dev/null || true
  wait "$PID" 2>/dev/null || true
  rm -rf "$TMPDIR"
}
trap cleanup EXIT

for i in $(seq 1 40); do
  if curl -sf "$BASE/api/health" >/dev/null; then
    break
  fi
  sleep 0.25
done

echo "[1/7] Verify auto-generated SQLite DB & health metadata on first start (no config file)"
test -f "$DATA_DIR/immich.db"
HEALTH="$(curl -sf "$BASE/api/health")"
python3 - <<PY
import json, sys
h = json.loads('''$HEALTH''')
assert h["status"] == "ok", h
assert h["needs_setup"] is True, h
assert h["storage_configured"] is False, h
assert h["rbac_enabled"] is True, h
assert h["storage_mode"] == "local", h
print("  OK health:", h)
PY

echo "[2/7] Setup admin & regular user, verify default Ranger groups & /api/rbac/me"
ADMIN_TOK="$(curl -sf -X POST "$BASE/api/auth/setup" \
  -H 'Content-Type: application/json' \
  -d '{"username":"admin","password":"secretpassword"}' | python3 -c 'import sys,json; print(json.load(sys.stdin)["token"])')"

USER_ID="$(curl -sf -X POST "$BASE/api/auth/register" \
  -H "Authorization: Bearer $ADMIN_TOK" \
  -H 'Content-Type: application/json' \
  -d '{"username":"alice","password":"alicepassword","role":"user"}' | python3 -c 'import sys,json; print(json.load(sys.stdin)["user"]["id"])')"

ALICE_TOK="$(curl -sf -X POST "$BASE/api/auth/login" \
  -H 'Content-Type: application/json' \
  -d '{"username":"alice","password":"alicepassword"}' | python3 -c 'import sys,json; print(json.load(sys.stdin)["accessToken"])')"

python3 - <<PY
import json, urllib.request
def get_json(url, tok):
    req = urllib.request.Request(url, headers={"Authorization": f"Bearer {tok}"})
    with urllib.request.urlopen(req) as r:
        return json.loads(r.read().decode())

admin_me = get_json("$BASE/api/rbac/me", "$ADMIN_TOK")
alice_me = get_json("$BASE/api/rbac/me", "$ALICE_TOK")
assert "admins" in admin_me["groups"], admin_me
assert "write" in admin_me["permissions"]["system:storage"], admin_me
assert "users" in alice_me["groups"], alice_me
assert alice_me["permissions"]["system:storage"] == [], alice_me
assert "read" in alice_me["permissions"]["media:assets"], alice_me
print("  OK default Ranger groups & effective permissions")
PY

echo "[3/7] Verify default-deny blocks regular user from storage & RBAC APIs (403) and writes audit log"
CODE1="$(curl -s -o /dev/null -w '%{http_code}' "$BASE/api/system/storage" -H "Authorization: Bearer $ALICE_TOK")"
CODE2="$(curl -s -o /dev/null -w '%{http_code}' "$BASE/api/rbac/policies" -H "Authorization: Bearer $ALICE_TOK")"
test "$CODE1" -eq 403
test "$CODE2" -eq 403

AUDIT_DENIES="$(curl -sf "$BASE/api/rbac/audit?limit=20" -H "Authorization: Bearer $ADMIN_TOK")"
python3 - <<PY
import json
logs = json.loads('''$AUDIT_DENIES''')["logs"]
denies = [l for l in logs if l["username"] == "alice" and l["decision"] == "deny"]
assert len(denies) >= 2, logs
print(f"  OK audit recorded {len(denies)} deny event(s)")
PY

echo "[4/7] Verify Ranger explicit DENY overrides ALLOW via simulator & custom group/policy"
# Create group 'storage-ops' and grant read on system:storage
GRP_ID="$(curl -sf -X POST "$BASE/api/rbac/groups" \
  -H "Authorization: Bearer $ADMIN_TOK" -H 'Content-Type: application/json' \
  -d '{"name":"storage-ops","description":"Can inspect storage"}' | python3 -c 'import sys,json; print(json.load(sys.stdin)["group"]["id"])')"

curl -sf -X PUT "$BASE/api/rbac/users/$USER_ID/groups" \
  -H "Authorization: Bearer $ADMIN_TOK" -H 'Content-Type: application/json' \
  -d '{"groups":["users","storage-ops"]}' >/dev/null

ALLOW_POL_ID="$(curl -sf -X POST "$BASE/api/rbac/policies" \
  -H "Authorization: Bearer $ADMIN_TOK" -H 'Content-Type: application/json' \
  -d '{"name":"ops-storage-read","service":"system","resource":"system:storage","effect":"allow","groups":["storage-ops"],"perms":["read"]}' \
  | python3 -c 'import sys,json; print(json.load(sys.stdin)["policy"]["id"])')"

# Now alice CAN read /api/system/storage (200)
CODE_READ="$(curl -s -o /dev/null -w '%{http_code}' "$BASE/api/system/storage" -H "Authorization: Bearer $ALICE_TOK")"
test "$CODE_READ" -eq 200

# Now add explicit DENY on alice for system:storage read -> DENY must override ALLOW!
DENY_POL_ID="$(curl -sf -X POST "$BASE/api/rbac/policies" \
  -H "Authorization: Bearer $ADMIN_TOK" -H 'Content-Type: application/json' \
  -d '{"name":"deny-alice-storage","service":"system","resource":"system:storage","effect":"deny","users":["alice"],"perms":["read"]}' \
  | python3 -c 'import sys,json; print(json.load(sys.stdin)["policy"]["id"])')"

CODE_DENY="$(curl -s -o /dev/null -w '%{http_code}' "$BASE/api/system/storage" -H "Authorization: Bearer $ALICE_TOK")"
test "$CODE_DENY" -eq 403

SIM_RES="$(curl -sf -X POST "$BASE/api/rbac/evaluate" \
  -H "Authorization: Bearer $ADMIN_TOK" -H 'Content-Type: application/json' \
  -d '{"username":"alice","resource":"system:storage","perm":"read"}')"
python3 - <<PY
import json
r = json.loads('''$SIM_RES''')["result"]
assert r["allowed"] is False and r["matched_policy"] == "deny-alice-storage", r
print("  OK explicit DENY overrides ALLOW:", r["reason"])
PY

# Cleanup test policy/group
curl -sf -X DELETE "$BASE/api/rbac/policies/$DENY_POL_ID" -H "Authorization: Bearer $ADMIN_TOK" >/dev/null
curl -sf -X DELETE "$BASE/api/rbac/policies/$ALLOW_POL_ID" -H "Authorization: Bearer $ADMIN_TOK" >/dev/null
curl -sf -X DELETE "$BASE/api/rbac/groups/$GRP_ID" -H "Authorization: Bearer $ADMIN_TOK" >/dev/null

echo "[5/7] Test storage connection API (Local & mock NFS path)"
LOCAL_TEST="$(curl -sf -X POST "$BASE/api/system/storage/test" \
  -H "Authorization: Bearer $ADMIN_TOK" -H 'Content-Type: application/json' \
  -d "{\"storage_mode\":\"local\",\"uploads_dir\":\"$LOCAL_UPLOADS\"}")"
NFS_TEST="$(curl -sf -X POST "$BASE/api/system/storage/test" \
  -H "Authorization: Bearer $ADMIN_TOK" -H 'Content-Type: application/json' \
  -d "{\"storage_mode\":\"nfs\",\"nfs_server\":\"127.0.0.1:/\",\"nfs_mount_point\":\"$NFS_MOCK\",\"uploads_dir\":\"$NFS_MOCK/uploads\"}")"
python3 - <<PY
import json
lt = json.loads('''$LOCAL_TEST''')
nt = json.loads('''$NFS_TEST''')
assert lt["ok"] is True, lt
assert nt["ok"] is True, nt
print("  OK local test:", lt["message"])
print("  OK nfs test:", nt["message"])
PY

echo "[6/7] Save storage config (S3A) via UI API, verify secret masking & health storage_configured=true"
SAVE_RES="$(curl -sf -X PUT "$BASE/api/system/storage" \
  -H "Authorization: Bearer $ADMIN_TOK" -H 'Content-Type: application/json' \
  -d '{"storage_mode":"s3a","s3_endpoint":"http://127.0.0.1:9000","s3_region":"us-east-1","s3_bucket":"test-bucket","s3_access_key":"AK_TEST","s3_secret_key":"SK_SUPER_SECRET","s3_force_path_style":true}')"
GET_RES="$(curl -sf "$BASE/api/system/storage" -H "Authorization: Bearer $ADMIN_TOK")"
HEALTH2="$(curl -sf "$BASE/api/health")"
python3 - <<PY
import json
sr = json.loads('''$SAVE_RES''')
gr = json.loads('''$GET_RES''')
h2 = json.loads('''$HEALTH2''')
assert sr["ok"] is True and sr["restart_required"] is True, sr
assert gr["config_source"] == "database", gr
assert gr["storage_mode"] == "s3a", gr
assert gr["s3_bucket"] == "test-bucket", gr
assert gr["s3_secret_key"] == "" and gr["s3_secret_key_set"] is True, gr
assert h2["storage_configured"] is True and h2["storage_mode"] == "s3a", h2
print("  OK saved to DB, secret masked, health updated")
PY

echo "[7/7] Verify persistence across server restart"
kill "$PID" 2>/dev/null || true
wait "$PID" 2>/dev/null || true
"$BIN" >"$TMPDIR/server2.log" 2>&1 &
PID=$!
for i in $(seq 1 40); do
  if curl -sf "$BASE/api/health" >/dev/null; then
    break
  fi
  sleep 0.25
done
HEALTH3="$(curl -sf "$BASE/api/health")"
python3 - <<PY
import json
h3 = json.loads('''$HEALTH3''')
assert h3["storage_configured"] is True and h3["storage_mode"] == "s3a", h3
print("  OK persisted across restart:", h3["storage_mode"])
PY

echo "PASS: test_09_rbac_and_storage_ui.sh"
