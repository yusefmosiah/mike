#!/usr/bin/env bash
# Bring up the two-home federation harness from nothing: remove any earlier
# stack of this project, generate a fresh CA, keys and secrets, start both
# homes and wait until they are healthy. Set MATRIX_LOCAL_HOME_B=tuwunel to
# run home B on Tuwunel instead of Synapse.
set -euo pipefail
source "$(dirname "$0")/lib.sh"
started=$(date +%s)
"$HARNESS_DIR/down.sh" >/dev/null
"$HARNESS_DIR/gen-secrets.sh"
mlc up --detach --wait --wait-timeout 180 --quiet-pull
echo "matrix-local: up in $(( $(date +%s) - started ))s (home B: $MATRIX_LOCAL_HOME_B)"
echo "  home-a.test client API  http://127.0.0.1:$HOME_A_CLIENT_PORT"
echo "  home-b.test client API  http://127.0.0.1:$HOME_B_CLIENT_PORT"
