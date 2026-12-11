#!/usr/bin/env bash
# Opt-in: run the chat identity bridge against the local two-home Matrix
# harness (infra/matrix-local). Brings the harness up with its own scripts
# (fresh CA, keys and secrets in its .state/), runs
# src/__tests__/integration/matrixIdentity.harness.test.ts, and always takes
# the harness down again, volumes and .state/ included. Not part of
# `npm run verify` or CI; see docs/ci.md.
#
# Usage:  npm run test:matrix        (from backend/; needs Docker, Node and openssl)
set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
BACKEND_DIR="$(cd -- "$SCRIPT_DIR/.." && pwd)"
HARNESS_DIR="$(cd -- "$BACKEND_DIR/../infra/matrix-local" && pwd)"

if ! docker info >/dev/null 2>&1; then
    echo "Docker is not running: the harness starts two homeservers in containers." >&2
    exit 1
fi

# Both homes on Synapse: the bridge signs people in only to Synapse homes.
export MATRIX_LOCAL_HOME_B=synapse
# shellcheck source=../../infra/matrix-local/lib.sh
source "$HARNESS_DIR/lib.sh"

cleanup() { "$HARNESS_DIR/down.sh" || true; }
trap cleanup EXIT

"$HARNESS_DIR/up.sh"

export MATRIX_HARNESS_STATE="$HARNESS_STATE"
export MATRIX_HARNESS_HOME_A_URL="http://127.0.0.1:$HOME_A_CLIENT_PORT"
export MATRIX_HARNESS_HOME_B_URL="http://127.0.0.1:$HOME_B_CLIENT_PORT"

cd "$BACKEND_DIR"
npx vitest run src/__tests__/integration/matrixIdentity.harness.test.ts "$@"
