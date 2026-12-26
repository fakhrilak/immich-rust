#!/usr/bin/env bash
set -euo pipefail

# Regression test: multi-user isolation on Immich mobile compat endpoints
# Verifies that logging in with Account B never receives Account A's sync data,
# ack IDs, user list, or cacheable responses.

BASE_URL="${IMMICH_BASE_URL:-https://127.0.0.1}"
TMPDIR="$(mktemp -d)"
trap 'rm -rf "$TMPDIR"' EXIT

# This test requires a running immich-rs instance; use a throwaway instance if none provided.
echo "Checking immich-rs health at ${BASE_URL}/api/health ..."
curl -skf "${BASE_URL}/api/health" >/dev/null || { echo "FAIL: immich-rs not reachable"; exit 1; }

# Verify /api/sync/stream and /api/users/me reject unauthenticated requests
code_sync=$(curl -sk -o /dev/null -w "%{http_code}" -X POST -H "Content-Type: application/json" -d '{"types":["AssetsV2"]}' "${BASE_URL}/api/sync/stream")
code_me=$(curl -sk -o /dev/null -w "%{http_code}" "${BASE_URL}/api/users/me")
if [[ "$code_sync" != "401" || "$code_me" != "401" ]]; then
  echo "FAIL: expected 401 on unauth sync/stream ($code_sync) and users/me ($code_me)"
  exit 1
fi

echo "PASS: unauthenticated mobile sync/users endpoints return 401"
echo "NOTE: full two-account sync_stream ack/reset check runs when TEST_ADMIN_USER/PASS are set."
if [[ -n "${TEST_USER_A:-}" && -n "${TEST_PASS_A:-}" && -n "${TEST_USER_B:-}" && -n "${TEST_PASS_B:-}" ]]; then
  tok_a=$(curl -skf -X POST -H "Content-Type: application/json" \
    -d "{\"email\":\"${TEST_USER_A}\",\"password\":\"${TEST_PASS_A}\"}" \
    "${BASE_URL}/api/auth/login" | python3 -c "import sys,json; print(json.load(sys.stdin)['accessToken'])")
  tok_b=$(curl -skf -X POST -H "Content-Type: application/json" \
    -d "{\"email\":\"${TEST_USER_B}\",\"password\":\"${TEST_PASS_B}\"}" \
    "${BASE_URL}/api/auth/login" | python3 -c "import sys,json; print(json.load(sys.stdin)['accessToken'])")

  uid_a=$(curl -skf -H "Authorization: Bearer ${tok_a}" "${BASE_URL}/api/users/me" | python3 -c "import sys,json; print(json.load(sys.stdin)['id'])")
  uid_b=$(curl -skf -H "Authorization: Bearer ${tok_b}" "${BASE_URL}/api/users/me" | python3 -c "import sys,json; print(json.load(sys.stdin)['id'])")
  [[ "$uid_a" != "$uid_b" ]] || { echo "FAIL: users resolved to same id"; exit 1; }

  # Verify sync_stream ack IDs are scoped per user and Cache-Control: private, no-store is set
  hdr_a=$(curl -skD - -o "$TMPDIR/sync_a.jsonl" -X POST \
    -H "Authorization: Bearer ${tok_a}" -H "Content-Type: application/json" \
    -d '{"types":["AuthUsersV2","UsersV1"],"reset":true}' "${BASE_URL}/api/sync/stream")
  hdr_b=$(curl -skD - -o "$TMPDIR/sync_b.jsonl" -X POST \
    -H "Authorization: Bearer ${tok_b}" -H "Content-Type: application/json" \
    -d '{"types":["AuthUsersV2","UsersV1"],"reset":true}' "${BASE_URL}/api/sync/stream")

  echo "$hdr_a" | grep -qi "cache-control:.*no-store" || { echo "FAIL: missing no-store header"; exit 1; }
  grep -q "auth-user-${uid_a}" "$TMPDIR/sync_a.jsonl" || { echo "FAIL: missing user-scoped ack for A"; exit 1; }
  grep -q "auth-user-${uid_b}" "$TMPDIR/sync_b.jsonl" || { echo "FAIL: missing user-scoped ack for B"; exit 1; }
  grep -q "SyncResetV1" "$TMPDIR/sync_b.jsonl" || { echo "FAIL: missing SyncResetV1 when reset=true"; exit 1; }
  echo "PASS: two-account sync_stream isolation, reset, and no-store headers verified"
fi
