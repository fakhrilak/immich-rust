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
HTTPS_PORT=28443
HTTP_PORT=28080

# Generate self-signed cert for TLS test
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
http_redirect_port = $HTTP_PORT
ftp_port = 0
ftp_scan_interval_secs = 0
scan_interval_secs = 0
enforce_zilog_policies = true
zilog_policies_path = $TMP/policies.toml
EOF

IMMICH_RS_CONFIG="$TMP/config.conf" "$BIN" >"$TMP/server.log" 2>&1 &
PID=$!

for _ in $(seq 1 30); do
  if curl -skf "https://127.0.0.1:$HTTPS_PORT/api/health" >/dev/null 2>&1; then
    break
  fi
  sleep 0.2
done

HEALTH="$(curl -skf "https://127.0.0.1:$HTTPS_PORT/api/health")"
echo "  HTTPS health: $HEALTH"
echo "$HEALTH" | grep -q '"tls_enabled":true'
echo "$HEALTH" | grep -q '"storage_mode":"local"'
echo "$HEALTH" | grep -q '"enforce_zilog_policies":true'

# Verify HTTP -> HTTPS 301 redirect
REDIR_CODE="$(curl -s -o /dev/null -w '%{http_code}' "http://127.0.0.1:$HTTP_PORT/api/health")"
REDIR_LOC="$(curl -sI "http://127.0.0.1:$HTTP_PORT/api/health" | tr -d '\r' | awk 'tolower($1)=="location:"{print $2}')"
echo "  HTTP redirect: $REDIR_CODE -> $REDIR_LOC"
[[ "$REDIR_CODE" == "301" ]]
echo "$REDIR_LOC" | grep -q "https://127.0.0.1:$HTTPS_PORT/api/health"

# Verify env var override (port override via IMMICH_RS_PORT)
kill "$PID"; wait "$PID" 2>/dev/null || true; PID=""
IMMICH_RS_CONFIG="$TMP/config.conf" IMMICH_RS_TLS_ENABLED=false IMMICH_RS_PORT=28081 "$BIN" >"$TMP/server2.log" 2>&1 &
PID=$!
for _ in $(seq 1 30); do
  if curl -sf "http://127.0.0.1:28081/api/health" >/dev/null 2>&1; then
    break
  fi
  sleep 0.2
done
HEALTH2="$(curl -sf "http://127.0.0.1:28081/api/health")"
echo "$HEALTH2" | grep -q '"tls_enabled":false'
echo "  Env override OK"
