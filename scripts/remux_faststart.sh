#!/usr/bin/env bash
set -euo pipefail

# Lossless faststart remuxer for MP4/MOV/M4V videos (NO re-encoding, 100% original quality & color).
# Moves the `moov` atom to the beginning of the file so browsers and mobile apps start playback
# immediately without downloading the end of the file first.
#
# Usage:
#   ./scripts/remux_faststart.sh [--dry-run] [--limit N] [TARGET_DIR]
#
# Examples:
#   ./scripts/remux_faststart.sh --dry-run /mnt/zilog-fs/immich-rs/ftp/fakhril
#   ./scripts/remux_faststart.sh --limit 10 /mnt/zilog-fs/immich-rs/ftp/fakhril

DRY_RUN=0
LIMIT=0
TARGET_DIR="/mnt/zilog-fs/immich-rs/ftp"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --dry-run)
      DRY_RUN=1
      shift
      ;;
    --limit)
      LIMIT="${2:-0}"
      shift 2
      ;;
    -h|--help)
      sed -n '3,12p' "$0" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    *)
      TARGET_DIR="$1"
      shift
      ;;
  esac
done

command -v ffmpeg >/dev/null 2>&1 || { echo "ERROR: ffmpeg tidak ditemukan"; exit 1; }
command -v python3 >/dev/null 2>&1 || { echo "ERROR: python3 tidak ditemukan"; exit 1; }

if [[ ! -e "$TARGET_DIR" ]]; then
  echo "ERROR: path tidak ditemukan: $TARGET_DIR"
  exit 1
fi

is_faststart() {
  python3 - "$1" <<'PY'
import struct, sys

path = sys.argv[1]
try:
    with open(path, "rb") as f:
        pos = 0
        f.seek(0, 2)
        total = f.tell()
        f.seek(0)
        while pos + 8 <= total:
            hdr = f.read(8)
            if len(hdr) < 8:
                break
            size, atom = struct.unpack(">I4s", hdr)
            if size == 1:
                ext = f.read(8)
                if len(ext) < 8:
                    break
                size = struct.unpack(">Q", ext)[0]
                hdr_len = 16
            elif size == 0:
                size = total - pos
                hdr_len = 8
            else:
                hdr_len = 8
            if atom == b"moov":
                sys.exit(0)  # faststart (moov before mdat)
            if atom == b"mdat":
                sys.exit(1)  # moov is after mdat -> needs faststart
            if size < hdr_len:
                break
            pos += size
            f.seek(pos)
except Exception:
    pass
sys.exit(2)
PY
}

checked=0
skipped=0
remuxed=0
failed=0

while IFS= read -r -d '' file; do
  checked=$((checked + 1))
  if is_faststart "$file"; then
    skipped=$((skipped + 1))
    continue
  else
    rc=$?
    if [[ $rc -eq 2 ]]; then
      echo "[SKIP/UNKNOWN] $file"
      skipped=$((skipped + 1))
      continue
    fi
  fi

  if [[ $DRY_RUN -eq 1 ]]; then
    echo "[NEEDS FASTSTART] $file"
    remuxed=$((remuxed + 1))
  else
    ext="${file##*.}"
    tmp="${file}.faststart.tmp.${ext}"
    rm -f "$tmp"
    echo "[REMUX] $file"
    if ffmpeg -nostdin -v error -i "$file" -map 0 -c copy -movflags +faststart "$tmp"; then
      if [[ -s "$tmp" ]] && is_faststart "$tmp"; then
        mv -f "$tmp" "$file"
        remuxed=$((remuxed + 1))
      else
        rm -f "$tmp"
        echo "[FAIL/VERIFY] $file"
        failed=$((failed + 1))
      fi
    else
      rm -f "$tmp"
      echo "[FAIL/FFMPEG] $file"
      failed=$((failed + 1))
    fi
  fi

  if [[ $LIMIT -gt 0 && $remuxed -ge $LIMIT ]]; then
    echo "Batas --limit $LIMIT tercapai."
    break
  fi
done < <(if [[ -f "$TARGET_DIR" ]]; then printf '%s\0' "$TARGET_DIR"; else find "$TARGET_DIR" -type f \( -iname "*.mp4" -o -iname "*.mov" -o -iname "*.m4v" \) -print0; fi)

echo "Selesai: checked=$checked remuxed=$remuxed skipped=$skipped failed=$failed (dry_run=$DRY_RUN)"
