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
HTTPS_PORT=28446

openssl req -x509 -newkey rsa:2048 -nodes \
  -keyout "$TMP/key.pem" -out "$TMP/cert.pem" \
  -days 1 -subj "/CN=127.0.0.1" >/dev/null 2>&1

cat > "$TMP/config.conf" <<EOF
host = 127.0.0.1
port = $HTTPS_PORT
data_dir = $TMP/data
storage_mode = local
tls_enabled = true
tls_cert = $TMP/cert.pem
tls_key = $TMP/key.pem
ftp_port = 0
ftp_scan_interval_secs = 0
scan_interval_secs = 0
enforce_zilog_policies = true
zilog_policies_path = $TMP/policies.toml
EOF

IMMICH_RS_CONFIG="$TMP/config.conf" "$BIN" >"$TMP/server.log" 2>&1 &
PID=$!
for _ in $(seq 1 30); do
  curl -skf "https://127.0.0.1:$HTTPS_PORT/api/health" >/dev/null 2>&1 && break
  sleep 0.2
done

BASE="https://127.0.0.1:$HTTPS_PORT"

# Setup admin and log in using ONLY cookies (same flow as web/app.js)
curl -skf -X POST "$BASE/api/auth/setup" \
  -H 'Content-Type: application/json' \
  -d '{"username":"admin","password":"AdminPass123!"}' >/dev/null

rm -f "$TMP/cookies.txt"
LOGIN_RESP="$(curl -skf -c "$TMP/cookies.txt" -X POST "$BASE/api/auth/login" \
  -H 'Content-Type: application/json' \
  -d '{"username":"admin","password":"AdminPass123!"}')"
TOKEN="$(echo "$LOGIN_RESP" | python3 -c 'import sys,json; print(json.load(sys.stdin)["token"])')"
[[ -n "$TOKEN" ]]

# 1. Cookie jar auth (no Authorization header)
ME_CODE="$(curl -sk -o /dev/null -w '%{http_code}' -b "$TMP/cookies.txt" "$BASE/api/auth/me")"
ASSETS_CODE="$(curl -sk -o /dev/null -w '%{http_code}' -b "$TMP/cookies.txt" "$BASE/api/web/assets")"
STATS_CODE="$(curl -sk -o /dev/null -w '%{http_code}' -b "$TMP/cookies.txt" "$BASE/api/stats")"
echo "  Cookie-jar auth: me=$ME_CODE assets=$ASSETS_CODE stats=$STATS_CODE"
[[ "$ME_CODE" == "200" ]]
[[ "$ASSETS_CODE" == "200" ]]
[[ "$STATS_CODE" == "200" ]]

# 2. Split Cookie headers (HTTP/2 RFC 9113 §8.2.3: unrelated cookie sent FIRST, session cookie SECOND)
SPLIT_CODE="$(curl -sk -o /dev/null -w '%{http_code}' \
  -H 'Cookie: unrelated_pref=dark' \
  -H "Cookie: immich_rs_session=$TOKEN" \
  "$BASE/api/web/assets")"
echo "  Split Cookie headers (HTTP/2): assets=$SPLIT_CODE"
[[ "$SPLIT_CODE" == "200" ]]

# 3. Also test HTTP/2 explicitly if curl supports it
if curl --help all 2>/dev/null | grep -q -- '--http2'; then
  H2_CODE="$(curl -sk --http2 -o /dev/null -w '%{http_code}' \
    -H 'Cookie: unrelated_pref=dark' \
    -H "Cookie: immich_rs_session=$TOKEN" \
    "$BASE/api/web/assets")"
  echo "  Explicit HTTP/2 split cookies: assets=$H2_CODE"
  [[ "$H2_CODE" == "200" ]]
fi

# 4. Logout invalidates session cookie
curl -skf -b "$TMP/cookies.txt" -X POST "$BASE/api/auth/logout" >/dev/null
AFTER_LOGOUT="$(curl -sk -o /dev/null -w '%{http_code}' -b "$TMP/cookies.txt" "$BASE/api/web/assets")"
echo "  After logout: assets=$AFTER_LOGOUT"
[[ "$AFTER_LOGOUT" == "401" ]]
