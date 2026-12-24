#!/usr/bin/env bash
set -euo pipefail

if ! mountpoint -q /mnt/zilog-fs 2>/dev/null; then
  echo "  SKIP: /mnt/zilog-fs is not mounted"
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
PORT=28085

cat > "$TMP/config.conf" <<EOF
host = 127.0.0.1
port = $PORT
data_dir = $TMP/data
storage_mode = nfs
nfs_server = 127.0.0.1:/
nfs_mount_point = /mnt/zilog-fs
uploads_dir = $TMP/data/uploads
thumbs_dir = $TMP/data/thumbs
library_dir = $TMP/data/library
ftp_dir = $TMP/data/ftp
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

HEALTH="$(curl -sf "http://127.0.0.1:$PORT/api/health")"
echo "  NFS mode health: $HEALTH"
echo "$HEALTH" | grep -q '"storage_mode":"nfs"'
grep -q "NFS already mounted at /mnt/zilog-fs" "$TMP/server.log"
echo "  NFS mount detection OK"
