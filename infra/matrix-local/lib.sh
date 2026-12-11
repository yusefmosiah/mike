# Shared settings for up.sh, down.sh, proof.sh and verify.sh. Source it; do
# not run it. Every value can be overridden from the environment.
HARNESS_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
export HARNESS_DIR
export HARNESS_STATE="${HARNESS_STATE:-$HARNESS_DIR/.state}"
# A project name of its own so nothing here touches other Compose stacks.
export MATRIX_LOCAL_PROJECT="${MATRIX_LOCAL_PROJECT:-matrix-local-fed}"
# Which homeserver runs home B: synapse (default) or tuwunel.
export MATRIX_LOCAL_HOME_B="${MATRIX_LOCAL_HOME_B:-synapse}"
# Loopback-only host ports: the plain client API, and the TLS listener that
# serves federation (published only so the proof can inspect its certificate).
export HOME_A_CLIENT_PORT="${HOME_A_CLIENT_PORT:-38008}"
export HOME_B_CLIENT_PORT="${HOME_B_CLIENT_PORT:-38009}"
export HOME_A_FED_PORT="${HOME_A_FED_PORT:-38448}"
export HOME_B_FED_PORT="${HOME_B_FED_PORT:-38449}"
# The homeservers run as the invoking user so they can read the 0600 keys
# up.sh writes into .state/.
export HARNESS_UID="${HARNESS_UID:-$(id -u)}"
export HARNESS_GID="${HARNESS_GID:-$(id -g)}"

case "$MATRIX_LOCAL_HOME_B" in
  synapse | tuwunel) ;;
  *) echo "MATRIX_LOCAL_HOME_B must be synapse or tuwunel, not '$MATRIX_LOCAL_HOME_B'" >&2; exit 2 ;;
esac
export COMPOSE_PROFILES="home-b-$MATRIX_LOCAL_HOME_B"

mlc() {
  docker compose -p "$MATRIX_LOCAL_PROJECT" -f "$HARNESS_DIR/compose.yml" "$@"
}
