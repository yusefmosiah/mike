#!/usr/bin/env bash
# Create an account on a running harness home through the shared-secret
# admin API (open registration is off), and print the login as JSON:
#   ./add-user.sh home-a alice      -> {"user_id":"@alice:home-a.test","access_token":...,"device_id":...}
# The password can only re-authenticate (it cannot sign in); sign in again
# with ./login-token.sh. Works with either home B implementation. For later
# packages' tests.
set -euo pipefail
source "$(dirname "$0")/lib.sh"
home="${1:-}"; localpart="${2:-}"
case "$home" in
  home-a) port="$HOME_A_CLIENT_PORT" ;;
  home-b) port="$HOME_B_CLIENT_PORT" ;;
  *) echo "usage: $0 home-a|home-b <localpart> [password]" >&2; exit 2 ;;
esac
[[ "$localpart" =~ ^[a-z0-9._=/-]+$ ]] || { echo "localpart must match [a-z0-9._=/-]+" >&2; exit 2; }
password="${3:-$(openssl rand -hex 16)}"
HARNESS_PORT="$port" HARNESS_SECRET_FILE="$HARNESS_STATE/$home/registration_shared_secret" \
  HARNESS_LOCALPART="$localpart" HARNESS_PASSWORD="$password" node --input-type=module -e '
import crypto from "node:crypto";
import fs from "node:fs";
const { HARNESS_PORT: port, HARNESS_SECRET_FILE: file, HARNESS_LOCALPART: user, HARNESS_PASSWORD: password } = process.env;
const base = `http://127.0.0.1:${port}/_synapse/admin/v1/register`;
const secret = fs.readFileSync(file, "utf8").trim();
const { nonce } = await (await fetch(base)).json();
const mac = crypto.createHmac("sha1", secret).update(`${nonce}\0${user}\0${password}\0notadmin`).digest("hex");
const response = await fetch(base, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ nonce, username: user, password, admin: false, mac }) });
const body = await response.json();
if (!response.ok) { console.error(`${response.status} ${JSON.stringify(body)}`); process.exit(1); }
console.log(JSON.stringify({ user_id: body.user_id, access_token: body.access_token, device_id: body.device_id, password }));
'
