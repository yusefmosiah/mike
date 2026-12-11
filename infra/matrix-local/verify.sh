#!/usr/bin/env bash
# Bring the harness up from nothing, wait for both homes to be healthy, run
# the federation proof, and always tear everything down again (containers,
# networks, volumes and the generated keys), printing the homes' recent logs
# if anything failed. MATRIX_LOCAL_HOME_B=tuwunel runs home B on Tuwunel.
# Used by `npm run verify -- matrix-local` and .github/workflows/matrix-local.yml.
set -euo pipefail
source "$(dirname "$0")/lib.sh"

command -v docker >/dev/null || { echo "matrix-local: docker is required" >&2; exit 1; }
docker info >/dev/null 2>&1 || { echo "matrix-local: the Docker daemon is not running" >&2; exit 1; }
command -v node >/dev/null || { echo "matrix-local: Node.js 22 or newer is required" >&2; exit 1; }
command -v openssl >/dev/null || { echo "matrix-local: openssl is required" >&2; exit 1; }

started=$(date +%s)
cleanup() {
  status=$?
  trap - EXIT
  if [ "$status" -ne 0 ]; then
    echo "matrix-local: failed (exit $status); last homeserver log lines:" >&2
    mlc logs --no-color --tail 60 2>&1 | sed 's/^/  /' >&2 || true
  fi
  "$HARNESS_DIR/down.sh" || status=1
  echo "matrix-local: verify finished in $(( $(date +%s) - started ))s with exit $status"
  exit "$status"
}
trap cleanup EXIT

"$HARNESS_DIR/up.sh"
"$HARNESS_DIR/proof.sh"
