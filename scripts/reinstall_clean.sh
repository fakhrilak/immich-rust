#!/usr/bin/env bash
set -euo pipefail

# Helper script to safely backup, test clean first-start reinstall, or restore immich-rs.
# IMPORTANT: This script NEVER deletes any media/files inside /mnt/zilog-fs.

DATA_DIR="${IMMICH_RS_DATA_DIR:-/var/lib/immich-rs}"
CONFIG_FILE="${IMMICH_RS_CONFIG:-/etc/immich-rs/config.conf}"
SERVICE_NAME="${IMMICH_RS_SERVICE:-immich-rs}"
BACKUP_ROOT="${IMMICH_RS_BACKUP_ROOT:-$DATA_DIR/backups}"

usage() {
  cat <<EOF
Usage: $(basename "$0") <command> [options]

Commands:
  backup                   Create a WAL-safe backup of immich.db & config.conf only.
  reinstall [--with-config | --without-config] [--yes]
                           Backup current DB & config, wipe active DB files (NOT media!),
                           and restart immich-rs to trigger fresh first-start auto-DB setup.
                           Use --without-config to also move config.conf aside (pure UI setup).
  restore <backup_dir> [--yes]
                           Restore immich.db & config.conf from <backup_dir> and restart.

Environment overrides:
  IMMICH_RS_DATA_DIR=$DATA_DIR
  IMMICH_RS_CONFIG=$CONFIG_FILE
  IMMICH_RS_SERVICE=$SERVICE_NAME
  IMMICH_RS_BACKUP_ROOT=$BACKUP_ROOT
EOF
}

do_backup() {
  local ts bak_dir
  ts="$(date +%Y%m%d-%H%M%S)"
  bak_dir="$BACKUP_ROOT/backup-$ts"
  mkdir -p "$bak_dir"

  if [[ -f "$DATA_DIR/immich.db" ]]; then
    python3 - "$DATA_DIR/immich.db" "$bak_dir/immich.db" <<'PY'
import sqlite3, sys
src_path, dst_path = sys.argv[1], sys.argv[2]
src = sqlite3.connect(src_path)
dst = sqlite3.connect(dst_path)
src.backup(dst)
dst.execute("PRAGMA wal_checkpoint(TRUNCATE);")
check = dst.execute("PRAGMA integrity_check;").fetchone()[0]
if check != "ok":
    raise SystemExit(f"ERROR: Backup integrity check failed: {check}")
counts = {}
for tbl in ("users", "assets", "albums", "note_index", "rbac_policies"):
    try:
        counts[tbl] = dst.execute(f"SELECT COUNT(*) FROM {tbl}").fetchone()[0]
    except Exception:
        counts[tbl] = 0
dst.close()
src.close()
print(f"BACKUP_OK db={dst_path} integrity={check} " + " ".join(f"{k}={v}" for k, v in counts.items()))
PY
  else
    echo "WARN: $DATA_DIR/immich.db does not exist; skipping DB backup."
  fi

  if [[ -f "$CONFIG_FILE" ]]; then
    cp -p "$CONFIG_FILE" "$bak_dir/config.conf"
    echo "BACKUP_OK config=$bak_dir/config.conf"
  else
    echo "WARN: $CONFIG_FILE does not exist; skipping config backup."
  fi

  echo "$bak_dir" > "$BACKUP_ROOT/latest.txt"
  LAST_BACKUP_DIR="$bak_dir"
  echo ">>> Backup saved to: $bak_dir"
}

confirm_or_exit() {
  local prompt="$1"
  local auto_yes="$2"
  if [[ "$auto_yes" == "true" ]]; then
    return 0
  fi
  read -r -p "$prompt [y/N]: " ans
  if [[ ! "$ans" =~ ^[Yy]$ ]]; then
    echo "Cancelled."
    exit 0
  fi
}

do_reinstall() {
  local without_config="false"
  local auto_yes="false"
  for arg in "$@"; do
    case "$arg" in
      --without-config) without_config="true" ;;
      --with-config) without_config="false" ;;
      --yes|-y) auto_yes="true" ;;
      *) echo "Unknown option: $arg"; usage; exit 1 ;;
    esac
  done

  echo "This will:"
  echo "  1. Backup $DATA_DIR/immich.db & $CONFIG_FILE"
  echo "  2. Stop $SERVICE_NAME"
  echo "  3. Move active DB ($DATA_DIR/immich.db{,-wal,-shm}) to the backup folder"
  if [[ "$without_config" == "true" ]]; then
    echo "  4. Move $CONFIG_FILE aside to test pure zero-config first start"
  else
    echo "  4. Keep $CONFIG_FILE (TLS/ports stay active)"
  fi
  echo "  5. Start $SERVICE_NAME so it auto-generates a fresh empty DB + Ranger RBAC seed"
  echo "  * Media on /mnt/zilog-fs will NOT be touched."
  confirm_or_exit "Proceed with clean reinstall?" "$auto_yes"

  do_backup

  echo ">>> Stopping $SERVICE_NAME ..."
  systemctl stop "$SERVICE_NAME"

  for f in immich.db immich.db-wal immich.db-shm; do
    if [[ -f "$DATA_DIR/$f" ]]; then
      mv "$DATA_DIR/$f" "$LAST_BACKUP_DIR/orig-$f"
    fi
  done

  if [[ "$without_config" == "true" && -f "$CONFIG_FILE" ]]; then
    mv "$CONFIG_FILE" "$LAST_BACKUP_DIR/orig-config.conf"
  fi

  echo ">>> Starting $SERVICE_NAME (fresh first-start) ..."
  systemctl start "$SERVICE_NAME"
  sleep 2
  systemctl is-active "$SERVICE_NAME"

  echo ">>> Health check:"
  if [[ "$without_config" == "true" ]]; then
    curl -s http://127.0.0.1:2283/api/health || curl -sk https://127.0.0.1/api/health || true
  else
    curl -sk https://127.0.0.1/api/health || curl -s http://127.0.0.1:2283/api/health || true
  fi
  echo ""
  echo ">>> Done! To restore previous data anytime run:"
  echo "    $0 restore $LAST_BACKUP_DIR"
}

do_restore() {
  local bak_dir="${1:-}"
  local auto_yes="false"
  shift || true
  for arg in "$@"; do
    case "$arg" in
      --yes|-y) auto_yes="true" ;;
      *) echo "Unknown option: $arg"; usage; exit 1 ;;
    esac
  done

  if [[ -z "$bak_dir" ]]; then
    if [[ -f "$BACKUP_ROOT/latest.txt" ]]; then
      bak_dir="$(cat "$BACKUP_ROOT/latest.txt")"
      echo ">>> Using latest backup: $bak_dir"
    else
      echo "ERROR: Please specify <backup_dir>."
      usage
      exit 1
    fi
  fi

  if [[ ! -f "$bak_dir/immich.db" ]]; then
    echo "ERROR: $bak_dir/immich.db not found."
    exit 1
  fi

  confirm_or_exit "Restore immich.db & config.conf from $bak_dir and restart $SERVICE_NAME?" "$auto_yes"

  echo ">>> Stopping $SERVICE_NAME ..."
  systemctl stop "$SERVICE_NAME"

  rm -f "$DATA_DIR/immich.db-wal" "$DATA_DIR/immich.db-shm"
  cp -p "$bak_dir/immich.db" "$DATA_DIR/immich.db"
  if [[ -f "$bak_dir/config.conf" ]]; then
    cp -p "$bak_dir/config.conf" "$CONFIG_FILE"
  fi

  echo ">>> Starting $SERVICE_NAME ..."
  systemctl start "$SERVICE_NAME"
  sleep 2
  systemctl is-active "$SERVICE_NAME"
  echo ">>> Health check:"
  curl -sk https://127.0.0.1/api/health || curl -s http://127.0.0.1:2283/api/health || true
  echo ""
  echo ">>> Restore complete from $bak_dir"
}

CMD="${1:-}"
shift || true
case "$CMD" in
  backup) do_backup ;;
  reinstall) do_reinstall "$@" ;;
  restore) do_restore "$@" ;;
  -h|--help|"") usage ;;
  *) echo "Unknown command: $CMD"; usage; exit 1 ;;
esac
