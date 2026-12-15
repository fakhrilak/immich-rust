#!/usr/bin/env bash
set -euo pipefail

# === KONFIGURASI ===
RASPI_HOST="root@192.168.100.179"   # Bisa di-override via argumen: ./deploy.sh root@192.168.1.50
REMOTE_BIN="/usr/local/bin/immich-rs"
SERVICE_NAME="immich-rs"
PLATFORM="linux/arm64"
IMAGE_NAME="immich-rs-build"
OUT_DIR="./dist"
OUT_BIN="${OUT_DIR}/immich-rs"

mkdir -p "$OUT_DIR"

echo "==> [1/4] Building binary for ${PLATFORM}..."
# Coba export langsung via buildx (jika Dockerfile.build pakai FROM scratch di stage akhir)
if docker buildx build --platform "$PLATFORM" -f Dockerfile.build --output "type=local,dest=${OUT_DIR}" . && [ -f "$OUT_BIN" ]; then
    echo "    Exported via buildx: ${OUT_BIN}"
else
    echo "    Fallback: building image & extracting binary via docker cp..."
    docker build --platform "$PLATFORM" -f Dockerfile.build -t "$IMAGE_NAME" .
    CID=$(docker create --platform "$PLATFORM" "$IMAGE_NAME")
    trap 'docker rm -f "$CID" >/dev/null 2>&1 || true' EXIT

    # Cari lokasi binary di dalam container (umumnya /app/target/release/immich-rs atau /immich-rs)
    if ! docker cp "${CID}:/app/target/release/immich-rs" "$OUT_BIN" 2>/dev/null; then
        docker cp "${CID}:/immich-rs" "$OUT_BIN"
    fi
    docker rm -f "$CID" >/dev/null 2>&1 || true
    trap - EXIT
fi

echo "==> [2/4] Verifying binary architecture..."
file "$OUT_BIN"
if ! file "$OUT_BIN" | grep -q "aarch64"; then
    echo "ERROR: Binary bukan aarch64!" >&2
    exit 1
fi

echo "==> [3/4] Uploading to ${RASPI_HOST}..."
ssh "$RASPI_HOST" "cat > /tmp/immich-rs" < "$OUT_BIN"

echo "==> [4/4] Replacing binary & restarting ${SERVICE_NAME}..."
ssh "$RASPI_HOST" "
    set -e
    systemctl stop ${SERVICE_NAME}
    mv /tmp/immich-rs ${REMOTE_BIN}
    chmod +x ${REMOTE_BIN}
    systemctl start ${SERVICE_NAME}
    systemctl is-active --quiet ${SERVICE_NAME}
    echo 'Service ${SERVICE_NAME} is active!'
    journalctl -u ${SERVICE_NAME} -n 15 --no-pager
"

echo "==> Deploy selesai!"