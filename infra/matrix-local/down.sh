#!/usr/bin/env bash
# Stop the harness and delete everything it made: containers, networks, the
# database volumes, and the generated keys and secrets in .state/.
set -euo pipefail
source "$(dirname "$0")/lib.sh"
# Name every profile so a stack brought up with either home B comes down.
COMPOSE_PROFILES="home-b-synapse,home-b-tuwunel" mlc down --volumes --remove-orphans --timeout 5
rm -rf "$HARNESS_STATE"
echo "matrix-local: down; volumes and .state/ removed"
