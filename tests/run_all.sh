#!/usr/bin/env bash
set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"

if [[ -z "${BIN:-}" ]]; then
  if [[ -x "$REPO_DIR/target/release/immich-rs" ]]; then
    BIN="$REPO_DIR/target/release/immich-rs"
  elif [[ -x "$REPO_DIR/target/debug/immich-rs" ]]; then
    BIN="$REPO_DIR/target/debug/immich-rs"
  else
    echo "ERROR: immich-rs binary not found. Run 'cargo build --release -j 2' first."
    exit 1
  fi
fi
export BIN

TESTS=(
  "test_01_config_and_tls.sh"
  "test_02_storage_local_peruser.sh"
  "test_03_s3a_zilog_integration.sh"
  "test_04_zilog_permissions.sh"
  "test_05_nfs_mode_check.sh"
  "test_06_web_login_cookie.sh"
  "test_07_iphone_and_albums.sh"
  "test_08_ftp_webdav_notes_and_thumb.sh"
  "test_09_rbac_and_storage_ui.sh"
)

PASS=0
FAIL=0
SKIP=0
declare -a RESULTS=()

for t in "${TESTS[@]}"; do
  path="$SCRIPT_DIR/$t"
  if [[ ! -f "$path" ]]; then
    RESULTS+=("$(printf '  %-36s %-6s %6s' "$t" "SKIP" "-")")
    SKIP=$((SKIP+1))
    continue
  fi
  echo ">>> Running $t ..."
  t0=$(date +%s)
  if bash "$path"; then
    dt=$(( $(date +%s) - t0 ))
    RESULTS+=("$(printf '  %-36s %-6s %5ss' "$t" "PASS" "$dt")")
    PASS=$((PASS+1))
  else
    rc=$?
    dt=$(( $(date +%s) - t0 ))
    if [[ $rc -eq 77 ]]; then
      RESULTS+=("$(printf '  %-36s %-6s %5ss' "$t" "SKIP" "$dt")")
      SKIP=$((SKIP+1))
    else
      RESULTS+=("$(printf '  %-36s %-6s %5ss' "$t" "FAIL" "$dt")")
      FAIL=$((FAIL+1))
    fi
  fi
done

echo ""
echo "=========================== SUMMARY ============================="
for line in "${RESULTS[@]}"; do
  echo "$line"
done
echo "================================================================="
echo "RESULT: $PASS passed, $FAIL failed, $SKIP skipped (BIN=$BIN)"
[[ $FAIL -eq 0 ]]
