#!/usr/bin/env bash
# Run the federation proof against a stack that up.sh brought up. Re-runnable.
set -euo pipefail
source "$(dirname "$0")/lib.sh"
exec node "$HARNESS_DIR/proof.mjs" "$@"
