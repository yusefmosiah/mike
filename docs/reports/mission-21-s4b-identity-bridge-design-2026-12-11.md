# S4b: the identity bridge between an account here and a Matrix account on this install's home

Mission 21, station S4, second half. Design only: nothing in the repository was changed.
Written 2026-12-11 against local `main` at `dab05a0b`, with the S3.6 branch
`feat/matrix-crypto-refusals` (`8eaccae6`) read for the trust rule.

## How to read the evidence marks

- **[probe]**: run against the local harness (`infra/matrix-local`, Synapse 1.167.0 on home A) on
  2026-12-11 with scratch scripts in `/private/tmp/s4b-design/probe/`. The harness was brought up
  with `up.sh` and taken down with `down.sh`. Afterwards no containers were left, `.state/` was
  removed, and the tree was clean.
- **[source]**: read in Synapse 1.167.0's own Python, copied out of the pinned image into
  `/private/tmp/s4b-design/synapse-src/`, or in upstream `matrix-sdk-crypto` at the pinned commit
  `615b381`, or in the S3 patch series.
- **[binary]**: read in the strings of the pinned Tuwunel 2.1.0 binary. This means its embedded
  example configuration and route table. Nothing on Tuwunel was run.
- **[doc]**: read in this repository's documents.
- **[inferred]**: my reasoning. It was not run and not read in code.

---

## 0. What was found, in short

| Question | Finding | Evidence |
|---|---|---|
| Admin "login as user" (`POST /_synapse/admin/v1/users/<id>/login`) | Returns only `access_token`. The token has **no device** (`device_id=None`, `puppets_user_id`). `/keys/upload` with it fails: `400 "To upload keys, you must pass device_id when authenticating"`. It does not appear in the user's `/devices`. It **survives the user's own `/logout/all`**. It can `/sync` and `createRoom` as the user. | [probe] [source] `rest/admin/users.py:1151-1212` |
| `m.login.token` | `/_matrix/client/v1/login/get_token` answers 404 by default (`login_via_existing_session.enabled: false`). It needs an existing session. No admin API mints a login token. | [probe] [source] `config/auth.py:71`, `rest/client/login_token_request.py` |
| JWT login (`org.matrix.login.jwt`) | Built into Synapse: `jwt_config {secret, algorithm, issuer, audiences, subject_claim}`. `authlib` 1.9.1 is in the image. It is an ordinary `/login`, so it gives a real device. `create_non_existent_users=True`. JWT is **not** a user-interactive authentication stage on Synapse. On Tuwunel, JWT login exists and **is** an interactive stage, with HS256 or an ECDSA/EdDSA public key. | [source] `handlers/jwt.py`, `rest/client/login.py:82,551-569`, `handlers/auth.py:398-425`; [binary] |
| First cross-signing upload | Accepted with **no** interactive step (MSC3967): `200 {}`. | [probe] [source] `rest/client/keys.py:538-542` |
| Replacing the master key | `401`, flows `[["m.login.password"]]`. Interactive auth cannot be skipped. | [probe] |
| `_allow_cross_signing_replacement_without_uia` | Returns 200, but **without the authentication service (MAS) it has no effect**: the next replacement still asked for a password. The flag is read only under `mas.enabled`. | [probe] [source] `rest/client/keys.py:545-585` |
| Application services | **Skip interactive auth for cross-signing replacement** (`if is_cross_signing_setup and not requester.app_service_id`). | [source] |
| Admin reset password, then interactive auth | Admin `reset_password` followed by password interactive auth **replaced the user's master key**. The operator can do this unless passwords are reauth-only (next row). | [probe] |
| `password_config.enabled: only_for_reauth` | Password `/login` is disabled. The password still works for interactive auth. Admin `reset_password` and the user's own password change are **both refused**, because `can_change_password()` needs login passwords on. Shared-secret registration still hashes the given password; it does not call `can_change_password`. | [source] `config/auth.py:44-55`, `handlers/auth.py:1096-1107`, `handlers/set_password.py:47`, `rest/admin/users.py:639-654` |
| Password login with an existing `device_id` | Re-used the device id. The device's uploaded keys stay on the server. | [probe] |
| Shared-secret registration | Always returns an `access_token` and `device_id`. There is no `inhibit_login`. | [probe] [source] |
| Admin deactivate with `erase:true` | Deletes all devices and tokens (puppet ones included), clears the password hash, erases the profile, rejects invites, leaves rooms, purges account data and backup keys, and marks the user erased. The localpart can **never be registered again** (`M_USER_IN_USE`). | [probe] [source] `handlers/deactivate_account.py` |
| QR *verification* | Present upstream (`verification/qrcode.rs`, `reciprocate()`). S3 builds with the `qrcode` feature. S3.6 refuses only *secrets bundles*, which is what QR *login* uses. | [source] [doc] crypto README "Product consequences" |
| Verification messages | `m.key.verification.*` are not Olm-encrypted upstream (no `encrypt` in `verification/`). So the trust gate does not block verifying a new device. | [inferred from source grep] |
| Secret gossip | S3.6: secrets go "only to and from our own devices that our verified identity signs, and only over hybrid sessions". The backup key is refused. `export_cross_signing_keys` and `import_cross_signing_keys` are **not** refused. | [doc] S3.6 README; [source] patches `0019`, `0020` |

> **Correction, 2026-12-11.** These corrections come from the harness sign-in
> proof (`infra/matrix-local/signin.mjs`, README "What the holder of the login
> signing key can and cannot do") and from building WP2 and WP3 (branch
> `feat/chat-identity-bridge`). The table above is left as written; read these
> rows with it.
>
> - **Token login always creates an account for an unknown subject.**
>   Synapse 1.167 hard-codes `create_non_existent_users=True` for JWT login.
>   No setting stops it, and `enable_registration: false` does not apply.
>   [probe] [source]
> - **The login signing key signs in as any local account, a server admin
>   included.** It therefore reaches the admin API, unless that API cannot be
>   reached from where the key's tokens are used. It is as sensitive as the
>   admin token. [probe]
> - **Synapse cannot require `exp` and does not track `jti`.** A token with
>   no `exp` never expires. A copied token signs in again, each time as a new
>   unverified device, until `exp` plus 120 s of skew, about three minutes for
>   a 60 s token. [probe]
> - **Deactivation with erase does not end an account against the operator.**
>   An admin can reactivate an erased account, and token login then works
>   again. An admin "login as user" token made before the erase survives it.
>   [probe]
> - **The re-authentication password is the only key to replacing an
>   identity** under `only_for_reauth`. No admin or user route can set or
>   change it. An account that JWT login created has no password, so after
>   its first identity nothing can authorise a replacement. [probe]

---

## 1. Identity mapping

### 1.1 The Matrix user id

- **Home** is the install's own homeserver. Its `server_name` comes from configuration
  (`MATRIX_SERVER_NAME`) and is never written into code. One install has one home. The harness
  uses `home-a.test`.
- **Localpart.** A random 20-character lowercase base32 string with a fixed prefix of `p`, for
  example `@pq3x7m2kd5ngw4b6rta9:home-a.test`. It is generated once, when the account is first
  provisioned, and stored against the immutable account id (`auth.users.id`, a UUID). It is not
  computed from the email, the display name or the product name.
  - **Why not the raw UUID?** The localpart goes into permanent room state on every home that
    federates with us. A raw `auth.users.id` would put an internal database key into other
    operators' databases forever, and would let anyone who sees an id elsewhere in the app (URLs,
    exports) link it to a person. A random localpart is just as immutable, because we store it
    and Synapse never lets a localpart be registered again after deactivation [probe]. It
    reveals nothing.
  - **Format.** It must match `^p[a-z2-7]{20}$`, a subset of Matrix's allowed localpart
    characters. The `p` prefix leaves room for later kinds of principal (`a…` for agent
    principals in S6, see §9) without any chance of collision.
  - **Renames.** Renaming the account or changing its email changes nothing here.
- **One Matrix account per account per install**, enforced by the table (§1.3).

### 1.2 "name@home", as other people see it

- The **display name** is the account's `user_profiles.display_name`. If that is empty, the user
  is asked to choose a name before chat is turned on. The email is never used. The user's own
  client sets the name through the Matrix profile API when chat starts and when the name changes
  here (S5). The backend does not push profile changes with admin powers.
- **Rendering** (S5): `Display Name` with `home-a.test` beneath or after it ("name@home"), and the
  full `@p…:home-a.test` in the person's details. Display names are not unique and can be
  spoofed across homes. The client must:
  - follow Matrix's rule for telling apart two members with the same name in a room;
  - show trust state (verified, unverified, identity changed) as text, never by colour alone;
  - never treat a display name as an identity.
- The **device display name** at `/login` (`initial_device_display_name`) is generic, for example
  "Web browser" or "Firefox on macOS". It never carries the product name, because device names
  are visible to other users over federation [inferred].

### 1.3 Table

Migration `YYYYMMDD_NN_matrix_accounts.sql`. The date is the day it lands. Check
`backend/migrations/` for the next unused `NN`; the newest file today is
`20261028_02_remove_doc_confidential.sql`. Add the filename to the `schema_migrations` list at
the end of `backend/schema.sql`.

```sql
-- Migration date: YYYY-MM-DD
-- One Matrix account on this install's home per principal. Today the only
-- principal is a person (an auth user); S6 adds agent principals owned by
-- a person. The bridge provisions accounts and mints login tokens; it never
-- holds, sees or stores any end-to-end key.
create table if not exists public.matrix_accounts (
  id uuid primary key default gen_random_uuid(),
  kind text not null default 'person' check (kind in ('person')),   -- S6 widens to ('person','agent')
  owner_user_id uuid not null references auth.users(id) on delete cascade,
  server_name text not null,
  localpart text not null,
  state text not null default 'provisioning'
    check (state in ('provisioning', 'active', 'deactivating', 'deactivated')),
  -- Reauth-only password for identity reset (§3.4, decision D-S4-RESET). Encrypted
  -- with MATRIX_REAUTH_ENCRYPTION_KEY (AES-256-GCM, key id prefix); null when the owner
  -- picks "no reset path".
  reauth_secret_ciphertext text,
  created_at timestamptz not null default now(),
  provisioned_at timestamptz,
  deactivated_at timestamptz,
  constraint matrix_accounts_localpart_format check (localpart ~ '^p[a-z2-7]{20}$'),
  constraint matrix_accounts_home_localpart_key unique (server_name, localpart)
);
-- One person account per person per home.
create unique index if not exists matrix_accounts_one_person_per_home
  on public.matrix_accounts(owner_user_id, server_name) where kind = 'person';
create index if not exists matrix_accounts_owner_idx on public.matrix_accounts(owner_user_id);

alter table public.matrix_accounts enable row level security;
revoke all on table public.matrix_accounts from public, anon, authenticated;
grant select, insert, update, delete on public.matrix_accounts to service_role;
```

The grants follow `computer_devices`: only the backend (service role) touches the table.

> **Implementation note, 2026-12-11 (WP2).** The migration that landed is
> `backend/migrations/20261211_01_matrix_accounts.sql`. It differs from the
> sketch above in these ways:
>
> - The encrypted password is stored as `reauth_secret_ciphertext`,
>   `reauth_secret_iv` and `reauth_secret_tag`, the layout `user_api_keys`
>   uses, with a check that all three or none are set. There is no key-id
>   prefix.
> - The state machine has one more state, `conflict` (§2.3 correction).
> - It adds `provisioning_attempts` and `provisioning_lease_until` for the
>   lease, and `updated_at`, `conflict_detected_at` and
>   `deactivation_requested_at`. The deletion columns are state only; nothing
>   writes them yet.
> - A trigger refuses any change to `owner_user_id`, `server_name`,
>   `localpart` or `kind`.
> - The unique index's prefix serves owner lookups, so there is no separate
>   owner index.
Nothing else is stored. There are no devices, keys, rooms or contacts, because the homeserver
and the client hold those. If the server name changes, the old rows stay and the user is
provisioned again on the new home. A server name is permanent in practice, because the
signing key and federation identity depend on it.

### 1.4 Account deletion and organisation offboarding

- **Account deletion** (`user.account.ts` → the `account.delete` job, data first and auth last
  [doc]). A new step runs before `authAdmin().admin.deleteUser`. It calls
  `matrixIdentity.deactivateForUser(db, userId)`, which:
  1. sets the row's state to `deactivating`;
  2. calls Synapse `POST /_synapse/admin/v1/deactivate/<id>` with `{"erase": true}`;
  3. sets the state to `deactivated`.

  Retries come from the job's `maxAttempts: 20`. A homeserver that cannot be reached fails the
  step, so the job retries, and the auth user is not deleted until the Matrix account is
  deactivated. The row then cascades away with the auth user. The localpart cannot be reused in
  any case [probe].
- **What deactivation with erase does** [source]:
  - deletes every device and access token, including puppet tokens;
  - clears the password;
  - erases the display name and avatar;
  - rejects pending invites and leaves every room;
  - purges account data;
  - marks the user erased, so Synapse serves their events redacted to users who were not in the
    room when the events were sent [inferred from Synapse's `erase` semantics; not probed].
- **What it truthfully does not do.** This must line up with `docs/deletion-policy.md`'s
  "truthful wording" rule and S8's deletion truth.
  - Messages already delivered stay readable on the recipients' devices. Those devices hold the
    room keys, and nothing can take them back.
  - Other homes keep their copies of the encrypted events, and their copies of the room state:
    membership, display name in old member events, timestamps.
  - Our own home keeps the encrypted event rows. Only the profile is erased.
  - Synapse's media store keeps uploaded (encrypted) attachments unless the user's media is
    purged too. The deletion step also calls `DELETE /_synapse/admin/v1/users/<id>/media`
    [inferred: route not probed]. On Tuwunel the route appears in the binary's route table
    [binary].

  S8's text, as one plain sentence: "Your chat account is closed and your name is removed.
  Messages you already sent stay with the people who received them, and other servers keep
  their encrypted copies."

> **Correction, 2026-12-11.** Deactivation with erase is **not final against
> the operator**. The harness proof shows that the admin API can reactivate an
> erased account (`PUT /_synapse/admin/v2/users/<id> {deactivated: false}`).
> After that:
>
> - token login works again for it;
> - its old cross-signing identity is still published;
> - with its password cleared, nothing can authorise replacing that identity.
>
> The proof also shows that an admin "login as user" token made before the
> erase survives it and still acts as the erased user. So the deletion step
> (WP4) and S8's text must not claim that the account is gone for good from
> the server's side. They can truthfully say that the person's sessions end
> and that their name is removed. Two rules follow:
>
> - The bridge never creates an admin "login as user" token for a person.
>   WP2's homeserver client has no method for that route.
> - Account deletion does not rely on erase alone to end an account. Whether
>   the localpart's row is kept as a tombstone, to stop a later
>   reactivation-and-mint, is WP4's decision. Today the row cascades with the
>   auth user.
- **Legal hold** (deletion policy, proposed rule 2). The bridge does not deal with holds today.
  A hold that must cover chat cannot be met for content anyway: the homeserver holds only
  ciphertext. Record this as a question for the deletion-policy legal review [inferred].
- **Organisation offboarding** (S9) does **not** deactivate the person's Matrix account. The
  account belongs to the person, and so do their DMs. Offboarding removes them from the
  organisation's rooms. That is a room-power action by the organisation's admins' accounts
  (S9). The bridge holds no room power. Nothing about organisations lives in `matrix_accounts`.

---

## 2. Provisioning and sign-in to the homeserver

### 2.1 The options compared against Synapse 1.167 and Tuwunel 2.1

| | (a) Admin "login as" | (b) `m.login.token` | (c) OIDC / MAS | (d) JWT login | (e) Application service |
|---|---|---|---|---|---|
| Real device that can upload keys and be cross-signed | **No**: no device, `/keys/upload` refused [probe] | Yes, but nothing can mint the token without an existing session [probe] | Yes | Yes (ordinary `/login`) [source] | Only with MSC4190 device management; masquerades with `?user_id=` |
| What the backend holds | Admin access token | Nothing usable | An OIDC provider: GoTrue would have to act as one [not verified for v2.189], or MAS plus its database | A JWT **signing** key. With ES256 or EdDSA the homeserver holds only the public key [source; asymmetric not run] | `as_token`: acts as any user in its namespace |
| If that leaks | Act as any user (metadata, rooms). Can reset identity if login passwords are on [probe] | n/a | The IdP's power: mint logins for anyone | Mint new devices for any user. **Cannot** reset identity on Synapse (JWT is not an interactive-auth stage) [source]. **Can** on Tuwunel (JWT is a stage) [binary] | Act as anyone in the namespace. **Resets cross-signing with no interactive auth** [source] |
| Token lifetime and refresh | Optional `valid_until_ms`. Survives the user's logout-all [probe] | short | MAS: OAuth refresh | Login gives a normal token. Refresh tokens if `refreshable_access_token_lifetime` is set and the client sends `refresh_token: true` [source] | as_token does not expire |
| Logout, and "log out all" | Not covered by the user's own logout-all [probe] | normal | normal | normal. Admin `delete_devices` also works | n/a |
| Tuwunel | Route string present [binary] | yes | Built-in OIDC | yes [binary] | yes |
| Homeserver on another host | yes | – | yes | yes. The client posts the JWT straight to the homeserver | yes |
| Extra moving parts | none | – | MAS (Rust service plus database) or an OIDC provider in this app | none (config only) | registration file |

### 2.2 Recommendation: (d) JWT login, with an asymmetric key and a short life

**Why (d):**

- It gives a real device the user's own browser creates.
- It needs no Matrix password and no browser redirect, and it works the same for the future
  mobile client.
- It needs no new service.
- It works with the homeserver on another host.
- It runs on both Synapse and Tuwunel.
- On Synapse, the minting key **cannot reset identities** (JWT is not an interactive stage
  there). A leak then yields only new, unverified devices. The trust gate shuts those out of
  content (§3).
- (a) cannot carry end-to-end encryption at all. (b) has no minter. (e) is the widest blast
  radius on offer. (c) is the right long-term answer if Matrix's own direction (MAS) becomes
  mandatory, but it brings a service and a database, and GoTrue would need to be an OIDC
  provider.

**Settings:**

- **Homeserver:**
  - `jwt_config: {enabled: true, algorithm: ES256, secret: <PEM public key>, issuer: <install issuer>, audiences: [<server_name>], subject_claim: sub}`;
  - `password_config: {enabled: only_for_reauth}`;
  - `enable_registration: false`;
  - `refreshable_access_token_lifetime: 15m`;
  - `session_lifetime` unset (device refresh tokens live until the device is removed; see §2.4).
  - ES256 is chosen because authlib supports it with certainty. EdDSA is named by Tuwunel's
    example configuration; try it in WP2 and keep whichever both servers accept.
- **The token the backend mints:**
  - claims: `sub = localpart`, `iss`, `aud = server_name`, `iat`, `exp = iat + 60s`, `jti`
    random;
  - Synapse allows 120 s of clock skew and does not check `jti` [source], so a token can be
    replayed for at most about three minutes. Keep `exp` short and send the token only over
    TLS to the user's own browser.
  - The backend never posts it to `/login` itself.

**Fallback.** If a reviewer or the owner rules that the backend must not mint logins, use (c)
with MAS, upstream OIDC from this app. Its device and token handling then belongs to MAS. The
cross-signing reset becomes MAS's "approve reset" page, through `_allow_cross_signing_replacement_without_uia`,
which works only under MAS [probe/source]. The rest of this design is unchanged.

### 2.3 Provisioning (backend, idempotent)

`ensureMatrixAccount(db, hs, userId)`:

1. **Read the row.** If it is `active`, return it.
2. **No row:** insert a `provisioning` row with a new random localpart. If the unique index
   conflicts, re-read the row; a concurrent request won.
3. **Register** with shared-secret registration (`/_synapse/admin/v1/register`, HMAC-SHA1 of
   nonce, user, password and admin flag [source; used by `add-user.sh`]):
   - `admin: false`, the display name set, and a 32-byte random password;
   - the password is **reauth-only** under `only_for_reauth`, so it can never be used to sign in;
   - it is encrypted into `reauth_secret_ciphertext`, or discarded if D-S4-RESET picks "no
     reset";
   - if the response is `M_USER_IN_USE`, the earlier attempt registered the user, so continue.
4. **Log out the registration device** with the token registration returned
   (`POST /_matrix/client/v3/logout`). It has no keys and must not linger [probe: registration
   always creates a device].
5. **Mark the row `active`.**

Tuwunel supports shared-secret registration (the harness uses it) and JWT login. If a Tuwunel
home's JWT settings allow auto-creation, step 3 is still used, so the display name and password
are set explicitly.

> **Correction, 2026-12-11.** The harness proof and the WP3 build change §2.2
> and §2.3 as follows.
>
> - **§2.2 overstated what a leaked key yields.** "A leak then yields only new,
>   unverified devices" is wrong. The key signs in as **any** local account,
>   including a server admin, and creates an account for any free localpart.
>   It cannot replace an identity on its own, because Synapse does not accept a
>   login token as the interactive-auth stage. But it reaches the admin API
>   through an admin account. Consequences:
>   - The signing key gets the same secret handling as the admin token.
>   - **The homeserver's admin API must not be reachable from where clients
>     connect.** It is only on an internal address the backend uses
>     (`MATRIX_HOMESERVER_URL`), never on the public one
>     (`MATRIX_HOMESERVER_PUBLIC_URL`). This is a deployment requirement,
>     written in `docs/matrix-identity.md` and `docs/deployment.md`.
>   - The local harness does *not* separate them. Its plain client listener and
>     its TLS federation listener both serve `/_synapse/admin`. That is
>     acceptable only because every port binds 127.0.0.1 and the stack is
>     thrown away.
> - **Mint only for a recorded localpart.** The bridge mints only for the
>   localpart it has itself recorded as an `active` person row for the
>   signed-in caller. The minter refuses anything that does not match
>   `^p[a-z2-7]{20}$`. No request field is read.
> - **Every token has `exp`.** The bridge always sets `exp = iat + 60`, because
>   Synapse cannot require it. A copy can be replayed for about three minutes,
>   so the token goes only to the authenticated account, in a no-store
>   response, over TLS in production. It is never logged, and minting is
>   rate-limited per account (10 a minute).
> - **Provisioning still goes through shared-secret registration first.** It
>   is no longer a safety boundary, since token login would create the account
>   anyway. Its purpose now is to create the account with the bridge's chosen
>   properties (not an admin, a random re-authentication-only password) before
>   any token is minted.
> - **Step 3's rule "on `M_USER_IN_USE` … continue" is replaced.** Continuing
>   blindly could adopt an account that token login or an admin created. The
>   bridge adopts an account only when all of these hold (the next correction
>   adds to this list, and explains why it is *not* proof that the account is
>   the bridge's own):
>   - not an admin, deactivated, erased, locked, shadow-banned, a guest, an
>     application-service user or a typed user;
>   - created no earlier than the row, allowing 5 s of clock difference
>     (Synapse reports `creation_ts` in seconds);
>   - at most one device, which it deletes.
>
>   Otherwise the row goes to a new state, **`conflict`**: the bridge refuses
>   the account, never adopts it, and never mints for it. It logs an alert with
>   ids only, and an operator resolves it. The password is sealed into the row
>   at insert, so a retry after a crash registers with the same password.
> - **Races.** A unique index on (owner, server name) and compare-and-set
>   writes (state, attempt counter, lease expiry) mean two first calls end
>   with one row and one registration. A request that finds another one
>   provisioning waits up to 5 s, then answers `409 chat_identity_busy`.
>   `docs/matrix-identity.md` has the whole state machine.

> **Correction, 2026-12-11 (WP2/WP3 review).** The previous correction said
> the bridge "adopts only an account that can only be the one its own
> interrupted attempt made". That was false. A token login at a recorded
> localpart, made *after* the row was inserted and before (or between)
> registration attempts, creates an account that passed every listed check:
> new, plain, one device.
>
> - **What is checked now**, in order: the admin user view (not an admin,
>   deactivated, erased, locked, **suspended**, shadow-banned, a guest, an
>   application-service user or a typed user); created no earlier than the
>   row, with 5 s of tolerance; at most one device; `/keys/query` with the
>   admin service account's token shows no device keys and no cross-signing
>   keys; the device is deleted; `/keys/query` again shows none. Keys are read
>   before the deletion because Synapse deletes a device's keys with the
>   device, and after it because until then a live session could still
>   publish some. Any failure is `conflict`.
> - **What cannot be checked: the password.** Synapse has no password check
>   that leaves no device and no session (every user-interactive password
>   stage needs an access token, so a sign-in or the forbidden "log in as
>   user" token), and its admin user view does not say whether a password is
>   set.
> - **So an adopted account never keeps a stored re-authentication
>   password.** The bridge cannot show the stored one is the account's; a
>   reset that is plainly unavailable is better than one that silently fails.
> - **Residual risk.** Someone who can read the database *and* holds the
>   signing key can create a key-less account at a recorded localpart, and the
>   bridge adopts it. Their device and token are deleted first, no identity of
>   theirs survives, and the person has no identity reset from then on. That
>   attacker already holds the signing key, which signs in as any account.
>   The harness shows all three outcomes (keys: refused; cross-signing only:
>   refused; no keys: adopted with the intruder revoked).

### 2.4 Devices, logout and refresh

- **A new browser** calls `POST /matrix/session`, gets a JWT, and does `/login` with no
  `device_id`. Synapse makes a new device. The client keeps the device id, the access token and
  the refresh token in its crypto store's origin. Where they live in IndexedDB is S5's decision.
- **The same browser after a lost refresh token** logs in again with the JWT and **its own
  `device_id`**. Synapse re-uses the device [probe, with password login], so the keys and the
  store still match.
- **Signing out here in a browser** deletes that browser's Matrix device. This is decision
  D-S4-SIGNOUT. The client calls Matrix `/logout`, which deletes the device server-side, then
  clears its crypto store. The sign-out dialog says: "Signing out removes chat from this
  browser. Messages you received here will not come back when you sign in again." Without
  this, a Matrix device and its refresh token would outlive the session here on a shared
  computer [inferred].
- **Removing other devices and "sign out of chat everywhere".** `DELETE /devices/<id>` needs
  interactive auth, and the user has no password they know. So the backend does it with admin
  `DELETE /_synapse/admin/v2/users/<id>/devices/<device>` and `…/delete_devices`, after a fresh
  sign-in here (`requireMfaIfEnrolled`). The client lists devices over Matrix itself; the
  backend only deletes.
- **Revoking sessions here** (password change, "sign out everywhere", an admin action, account
  deletion) also calls `delete_devices` for the user's Matrix account. That is a step in the
  same services, called through the facade.

---

## 3. The trust boundary

### 3.1 What the backend and its operator can do in this design

Whoever runs the backend holds the JWT signing key, the shared secret, the admin token and the
reauth-secret key. Whoever runs the homeserver holds its database. Today they are the same
operator. Between them they can:

> **Correction, 2026-12-11.** Holding the JWT signing key **alone** is enough
> to do all of the following:
>
> - sign in as any local account, server admins included;
> - create an account for any free localpart;
> - sign in again as an account that the admin API reactivated after erasure.
>
> Through an admin account it reaches the admin API, unless that API is
> unreachable from where tokens are used (the §2.3 correction). The key
> **cannot** replace a person's identity on Synapse. That needs the
> re-authentication password, which under `D-IDENTITY-RESET`'s default
> ("allowed") the backend stores encrypted:
>
> - AES-256-GCM under a scrypt-derived key from
>   `MATRIX_REAUTH_ENCRYPTION_SECRET`, the scheme the backend already uses for
>   stored secrets;
> - bound to its row as associated data;
> - released only by the reset flow (WP4).
>
> So a full backend compromise can replace identities, loudly. With
> `MATRIX_IDENTITY_RESET=off` the password is generated, used for registration
> and discarded, and that power is gone.

- **Sign in as the user and create a new device.** The device can upload its own hybrid keys,
  but it is **not signed by the user's self-signing key**, because that key lives only on the
  user's devices.
  - Under S3.6's trust rule, **other users' clients send it nothing, take nothing from it, and
    give it no room keys**. Their sharing is identity-based and forced; an unsigned device gets
    `m.unverified`.
  - **The user's own other devices treat it the same way.** Own devices are trusted only when
    signed by our verified identity, and secrets go only to such devices.
  - Verified against `feat/matrix-crypto-refusals` README: "The trust rule … as implemented",
    the "Room keys" item, the "Secrets" item, and table row 6 "A device with no identity at all
    | Fails the rule".
  - Such a device **is visible** in the user's device list. S5 must show an unverified device
    of one's own as a warning ("A new sign-in to your chat account was not verified by you").
- **Read all metadata the homeserver has:**
  - who is in which room, and when;
  - message sizes and timing;
  - device lists;
  - room names, topics and avatars, which are plaintext state in Matrix [inferred: stock Matrix
    does not encrypt state; S5 should treat room names as visible to servers];
  - display names;
  - invites;
  - IP addresses.
- **Act in rooms as the user:** join, leave, invite, kick if the user has the power, and send
  events. Any event it sends is either unencrypted, which hybrid clients will not show as a
  message in an encrypted room, or encrypted from a device nobody trusts, so it is refused.
- **Replace the user's cross-signing identity.** Synapse needs password interactive auth for
  this [probe]:
  - **with (d) and `only_for_reauth`:** the only HTTP route is the stored reauth secret
    (§3.4). Admin `reset_password` is refused under `only_for_reauth` [source], and puppet
    tokens cannot pass interactive auth [probe];
  - with database access, the operator can also write the keys directly [inferred];
  - with login passwords enabled, the admin token alone was enough [probe]. **This is why
    `only_for_reauth` is required**;
  - on Tuwunel, the JWT key alone is enough [binary], so the JWT key's blast radius there
    includes identity replacement;
  - application services skip interactive auth entirely [source], so **no application-service
    registration may cover the person namespace `@p…`**.
- **What a replacement looks like to contacts.** Every contact who had pinned or verified the
  old identity gets a **pin violation**. Under S3.6's reading of ambiguity 2, "nothing is sent
  to or taken from that user, until it is acknowledged" (`pin_current_master_key`, or
  `withdraw_verification` when the old identity was verified). So a backend-initiated reset is
  **loud by construction**: it stops traffic both ways until each contact acknowledges a
  warning. The user's own remaining devices see their own identity change, and S5 must show
  this as an alarm. A contact who **has never seen** the user before the reset pins the
  replaced identity at first sight. Trust on first use protects nobody who was not already in
  contact.

### 3.2 What the operator cannot do

All of this is conditional on the trust rule holding and on clients being honest code. On the
web, the client code itself is served by the operator, see §3.3.

- They cannot read message content, past or future, through any of the above:
  - room keys go only to devices signed by the user's identity;
  - there is no key backup (S3.6 refuses it, and the harness proves a server cannot switch
    backup off, so the client refuses it [doc]);
  - there is no key forwarding and no secrets bundle.
- They cannot obtain the cross-signing private keys:
  - the keys are generated in the client (§4);
  - they are never sent to the backend;
  - there is no secret storage (§4.3 default);
  - they move only over hybrid Olm sessions between verified own devices.
- They cannot quietly impersonate the user to existing contacts. An identity replacement
  blocks every established contact until that contact acknowledges it.

### 3.3 What trust in the operator remains, stated plainly

- **The web client's code.** The operator serves the JavaScript and WASM that hold the keys. A
  malicious or compromised operator can ship a client that sends keys away. This is the main
  residual. It is the reason the mission bundles the mobile client in a signed app (S7).
- **Metadata.** All of it (§3.1).
- **Availability and membership.** The operator can lock the account, delete devices,
  deactivate the account, or remove the user from rooms.
- **New contacts.** At first contact, trust rests on the homeserver serving the true identity,
  unless the two people compare safety codes or use a contact link that carries a fingerprint
  (§8.2).

S5's text must claim no more than this. Suggested wording for the chat settings page: "Messages
are end-to-end encrypted. The servers that carry them, including this one, cannot read them,
but they can see who you talk to and when. In the browser, this app's code comes from this
server, so you are trusting it to protect your keys." There is no "post-quantum" wording
anywhere (must_preserve); the encryption is described only as end-to-end.

### 3.4 Identity reset (needed when every device is lost)

Decision D-S4-RESET. Default **R1**:

1. The user signs in here again, with MFA if enrolled, and confirms a screen that lists the
   consequences from D-RECOVERY:
   - no history;
   - every contact must accept a warning before anything is exchanged;
   - other devices are signed out.
2. `POST /matrix/identity-reset` checks that the sign-in is recent, is rate limited (3 a day),
   and writes an audit event (`matrix.identity.reset_authorized`, ids only). It returns the
   reauth secret, decrypted. In the same call the backend deletes all of the user's Matrix
   devices except the calling one.
3. The client generates new cross-signing keys and uploads them, with `auth: m.login.password`
   and that secret. It then signs its own device.
4. The backend emails the account's confirmed address: "Your chat identity was reset on
   <date>." This catches a reset the user did not start, unless the attacker is the operator.

**R2, "no reset":** store no secret. Losing every device means the Matrix account is
deactivated and a new localpart is provisioned. Contacts see a new user, and room memberships
are lost.

**R3:** MAS (§2.2 fallback).

R1 is the default because D-RECOVERY's default assumes reset is possible. Every reset is loud
to contacts either way. R2 is the stricter choice.

---

## 4. First login: the automatic cross-signing bootstrap

```
Browser (S5 client, S3 WASM)          Backend (matrix-identity)            Homeserver (Synapse)
 |  POST /api/matrix/session ------------->|                                    |
 |   (signed-in cookie, trusted origin)    | ensureMatrixAccount():             |
 |                                         |  insert row (provisioning) ------->| admin/v1/register (shared secret,
 |                                         |                                    |   reauth-only random pw)
 |                                         |  logout registration device ------>| /logout
 |                                         |  row -> active                     |
 |                                         |  mint ES256 JWT (60 s)             |
 |<-- {homeserver_url, user_id, server_name, login_token, new_account:true}     |
 |  POST /login {type: org.matrix.login.jwt, token, refresh_token: true,        |
 |               initial_device_display_name: "Web browser"} ------------------>| new device D1, tokens
 |  open crypto store (IndexedDB, Web Locks; S3.7)                              |
 |  OlmMachine(user, D1): outgoing requests ---------------------------------->  | /keys/upload: device keys listing only
 |                                                                              |   x.olm-mlkem768.v3 + x.megolm…olm-mlkem768,
 |                                                                              |   Curve25519 OTKs, 50 x.mlkem768 OTKs,
 |                                                                              |   last-resort ML-KEM + Curve25519 fallback
 |  bootstrapCrossSigning(reset=false): MSK/SSK/USK generated in WASM           |
 |  POST /keys/device_signing/upload {master,self_signing,user_signing} ------->| 200 with no auth step (MSC3967:
 |                                                                              |   no identity yet) [probe]
 |  POST /keys/signatures/upload (SSK signs D1) ------------------------------->| 200
 |  own identity is now "verified" locally (we hold its private keys:           |
 |  ambiguity 1); D1 passes the trust rule; chat can send and receive           |
```

### 4.1 Points the implementation must get right

- **Order.** Upload the device keys first, then cross-signing, then the signature. Chat stays
  disabled until all three succeeded. A crash between steps is recovered at the next start:
  - the device has keys but no identity on the server: bootstrap again;
  - an identity exists but this device holds no private keys: this is "another device set it
    up", so go to §5;
  - an identity exists, this device has not yet signed itself, and it holds the keys: sign it.
- **The MSC3967 window.** The first upload needs no interactive auth from *any* token of the
  user. That includes a backend-minted device and, I infer, a puppet token, since the
  cross-signing upload does not check `device_id`. A malicious operator could pre-empt the
  user's first bootstrap. That operator is within §3.3's residual, so it adds nothing new. Keep
  the window short anyway: the backend mints a token only for the browser that asked and
  never bootstraps anything itself.
- **What the backend sees.** It does not see the device id, any key, or whether the bootstrap
  happened. If S5 needs a server-side flag such as "has chat set up", read it from the
  homeserver's `/keys/query`, not from a backend table.

### 4.2 Where the cross-signing private keys live

The keys live **in the device's crypto store only**, encrypted at rest with the store's key.
How the store key is kept in the browser is S5's decision; the backend must never hold it.
They reach another device of the same user only by secret gossip over a hybrid Olm session,
after verification (§5).

### 4.3 Secret storage for cross-signing keys

This is decision D-S4-SSSS. Secret storage, called SSSS or 4S, is Matrix's way to keep secrets
encrypted on the server under a recovery key or passphrase.

- **The cryptography.** It is AES-256-CTR with HMAC-SHA-256 under a key derived from a 256-bit
  recovery key or a PBKDF2 passphrase. It is symmetric, so it is not classical key agreement.
- **What the specification says.** `packages/pqolm/SPEC.md` §12 forbids only key backup
  "protected only by a classical key agreement". But it also says: "Secrets between a person's
  own devices (cross-signing secrets, key requests and forwards) **travel only over sessions of
  this protocol**." A server-stored, secret-storage-encrypted copy that a second device fetches
  is a second route for cross-signing secrets between a person's own devices. Read literally,
  §12 forbids it.
- **What S3.6 enforces.** It leaves `export_cross_signing_keys` and `import_cross_signing_keys`
  open [source], so the crate would not stop an application from doing this.
- **What would make it weaker.** A passphrase-derived key is open to offline guessing by
  whoever holds the server blob, which is the operator again.
- **Options:**
  - (i) no secret storage;
  - (ii) secret storage for the cross-signing secrets only, under a random 256-bit recovery key
    the user writes down, with no passphrase form;
  - (iii) (ii) plus a passphrase.
- **Conservative default: (i).** This needs an owner ruling and a SPEC.md amendment to change.
  (ii) would let a user with no devices left but holding the recovery key restore **their
  identity**, though not their history, with no warning to contacts. That is the one real
  benefit.

---

## 5. A second device or a new browser

There is no backup and there are no forwarded keys. Cleared site data counts as a lost device:
the IndexedDB store is gone with it. The client must say so in its device text.

```
New browser D2                         Existing device D1 (same user)
 |  POST /api/matrix/session -> JWT; /login -> D2; keys upload (as §4)
 |  /keys/query own user: identity exists, D2 holds no private keys
 |  => "Verify this browser from another device of yours" (chat locked:
 |     D2 can neither send nor read: trust rule, own device unsigned)
 |  m.key.verification.request (to-device, unencrypted) ---------->|  prompt: "New sign-in: <device name>, <time>"
 |<---------------------------------------- ready (SAS and QR)    |
 |  SAS: 7 emoji compared by the person   or  QR shown on one,    |
 |       scanned and reciprocated on the other (MSC1543-style)    |
 |  both sides MAC device key + master key                        |
 |                                         D1 signs D2 with SSK -> /keys/signatures/upload
 |  D2 marks own identity verified (master key matched)            |
 |  hybrid Olm session D2<->D1 (both now pass the trust rule)      |
 |  m.secret.request x3 (MSK, SSK, USK) ------------------------->|  served: D2 is ours, signed, verified,
 |<---------------------------- m.secret.send over x.olm-mlkem768.v3   over a hybrid session (S3.6)
 |  chat unlocked; "Messages from before today are not on this browser."
```

- **QR.** QR *verification* (show, scan, reciprocate) is available [source]. QR *login*, which
  moves a secrets bundle, is refused (S3.6). The UI must offer both SAS and QR verification and
  never offer "sign in with QR".
- **Failure modes and what the UI says:**
  - *No other device is online:* "Open chat on one of your other devices to approve this one."
    D2 stays locked. Nothing times out on the server, and the person can come back later.
  - *The person rejects, or the emoji don't match:* abort. D2 stays unverified. Offer "This
    wasn't me", which deletes D2 through the backend admin route (§2.4).
  - *Every other device is lost:* "Reset your chat identity" (§3.4), with the D-RECOVERY
    consequences in plain words:
    - no earlier messages anywhere;
    - each contact sees a warning and must accept it before you can talk again;
    - messages sent to you in the meantime may be lost.
  - *D1 cannot reach D2 within the hold* (S3.6 holds an untrusted device's messages for 60 s):
    nothing is lost on the verification itself. Room messages sent to D2 before its signature
    arrived are taken from the session's current index [S3.6, "When trust arrives later"].
  - *A verification arrives that the person did not start:* "Someone is trying to add a device
    to your chat. If this wasn't you, decline and change your password." This is how an
    operator- or attacker-minted device shows itself.
- **No history notice** (D-RECOVERY default): "This browser can read messages from now on. It
  cannot show earlier ones."

---

## 6. Key-change warnings (S5's work; the backend has no part)

- **How the client learns.** The client learns of identity changes from `/sync`
  `device_lists.changed` → `/keys/query` → the crypto store's identity update. For each user
  sharing a room, it checks `identity_needs_user_approval()` /
  `has_pin_violation()` / `was_previously_verified()` (upstream API [source], gated by S3.6 as
  "blocked until acknowledged").
- **How it shows the change** (`docs/design-system.md` rules: plain text, not pills, not
  colour alone):
  - in each affected room's composer area: "<Name>'s identity changed. Messages to and from
    them are paused until you accept the change." Buttons: "Accept" and "Details";
  - Details shows the old and new safety codes and "Compare with <Name> in person or on a call";
  - for a verified contact the wording is stronger, "You had verified <Name>", and accepting
    calls `withdraw_verification()`, then offers to verify again;
  - for a pinned contact, accepting calls `pin_current_master_key()`.
- **While unacknowledged:** sending in any room that contains that user is disabled. S3.6
  stops the share with `VerifiedUserChangedIdentity`, so the UI must explain rather than fail.
  Their messages arriving after the 60 s hold are lost for this device until their session
  rotates (S3.6). Say so in Details.
- **Own identity changed elsewhere:** a full-screen alarm. "Your chat identity was reset from
  another device or by the server. If you did not do this, contact your administrator." The
  device is no longer trusted and must be verified against the new identity.
- **Backend:** none. It does not learn of, store, relay or acknowledge identity changes. The
  only event that touches it is the audited reset authorisation (§3.4).

---

## 7. Backend module shape

**Name:** `backend/src/modules/matrix-identity/`. It is descriptive, and "Matrix" names the
protocol, not the product. There is no product name in routes, tables, claims, issuer strings,
device names or JWT `iss`. The issuer is the install's API URL or a neutral constant such as
`matrix-identity`.

### 7.1 Files

| File | Contents |
|---|---|
| `matrix-identity.routes.ts` | The HTTP layer (below). |
| `matrix-identity.service.ts` | Facade: `ensureMatrixAccount`, `mintLoginToken`, `getMatrixAccount`, `deleteMatrixDevices`, `authorizeIdentityReset`, `deactivateForUser`, `resolveContacts`. |
| `matrix-identity.provision.ts` | Registration and idempotency (§2.3). |
| `matrix-identity.tokens.ts` | JWT minting (ES256 through `node:crypto` `sign` with `dsaEncoding: 'ieee-p1363'`, or `jose` if it is already a dependency; check before adding one). |
| `matrix-identity.reset.ts` | §3.4. |
| `matrix-identity.shared.ts` | Row types and localpart generation. |
| `lib/matrixHomeserver.ts` (kernel) | A thin homeserver admin client: `register`, `logout`, `deactivate`, `deleteDevices`, `deleteDevice`, `purgeMedia`. It uses the global `fetch` with a timeout, maps every non-2xx response to a typed error, and **never** passes homeserver error text on. It goes in `lib/` because the account-deletion job and the module both reach it only through the facade; alternatively keep it inside the module. Implementation's choice, but put it in `lib/` only if a second module needs it. |

Every service function takes `db: Db` and an injected `HomeserverAdmin`, and returns
`ServiceResult<T>`. Nothing touches `req` or `res`.

### 7.2 Routes

All are mounted at `/matrix`, behind `requireAuth`, and need a confirmed email. `userEmail` is
not used as a key here, but an unconfirmed address should not get chat.

| Route | Purpose | Notes |
|---|---|---|
| `GET /matrix/account` | `{enabled, user_id?, server_name, homeserver_url, state}` | Never provisions. `enabled:false` when not configured. |
| `POST /matrix/session` | Provision if needed, then `{homeserver_url, user_id, server_name, login_token, expires_in, new_account}` | Rate limit 10 per minute per user. `Cache-Control: no-store`. The token is never logged. |
| `DELETE /matrix/devices/:deviceId` | Admin delete of one of **the caller's** devices | `requireMfaIfEnrolled`. The device id is validated `^[A-Za-z0-9_-]{1,64}$`. Audited. |
| `POST /matrix/devices/sign-out-all` | Admin `delete_devices` for every device of the caller | Fresh authentication. Audited. |
| `POST /matrix/identity-reset` | §3.4 | Fresh authentication within 5 minutes plus MFA if enrolled. Rate limit 3 a day. Audited. Email notice. |
| `POST /matrix/contacts/resolve` | Body `{emails?: string[], user_ids?: uuid[]}` → Matrix ids **only** for accounts the caller already shares an organisation or project with (`lib/orgs`, `lib/access`) and only where they have an active Matrix account | Never provisions anyone. Never answers for strangers. Absence is indistinguishable from "not shared". This is how an invite finds a colleague without a public directory. |

**Not built:** no proxying of `/_matrix/*`; no message content; no room listing, creation or
directory; no organisation rooms (S9); no push gateway (S7); no mobile; no staging
configuration; no agent principals (S6).

### 7.3 Configuration and secrets

Secrets live in the deployment secret store, like `AUTH_HANDOFF_ENCRYPTION_SECRET` [doc]. Only
`MATRIX_HOMESERVER_PUBLIC_URL` and `MATRIX_SERVER_NAME` ever reach the browser, and then only
in API responses, never `NEXT_PUBLIC_*`.

| Setting | Purpose |
|---|---|
| `MATRIX_SERVER_NAME` | The home's server name. |
| `MATRIX_HOMESERVER_URL` | How the backend reaches the client and admin API. |
| `MATRIX_HOMESERVER_PUBLIC_URL` | Browser-reachable. |
| `MATRIX_REGISTRATION_SHARED_SECRET` | Provisioning. |
| `MATRIX_ADMIN_ACCESS_TOKEN` | The token of a dedicated admin service account. Used to deactivate, delete devices and purge media. |
| `MATRIX_LOGIN_JWT_PRIVATE_KEY` | ES256 PKCS#8 PEM. The public half goes in the homeserver's `jwt_config.secret`. |
| `MATRIX_LOGIN_JWT_ISSUER` | |
| `MATRIX_REAUTH_ENCRYPTION_KEY` | 32 bytes in base64, with a key-id prefix so it can be rotated (R1 only). |

The feature is **on only when all required settings are present**. Otherwise every route
except `GET /matrix/account` answers `503 {code:"chat_unavailable"}`. It joins the dormant
features in `docs/ci.md` until S5 ships.

> **Implementation note, 2026-12-11 (WP3).** The build departs from §7 in
> these ways.
>
> **Configuration** (`backend/src/lib/matrixIdentityConfig.ts`):
>
> - It is off unless `MATRIX_IDENTITY_ENABLED=true`.
> - When on, a missing or invalid setting stops startup
>   (`validateRuntimeConfiguration`). The routes stay inert in any case.
> - `MATRIX_REAUTH_ENCRYPTION_KEY` became `MATRIX_REAUTH_ENCRYPTION_SECRET`, at
>   least 32 characters, following `AUTH_HANDOFF_ENCRYPTION_SECRET`.
> - `MATRIX_IDENTITY_RESET=allowed|off` selects R1 or R2.
> - `MATRIX_HOMESERVER_TIMEOUT_MS` is optional.
> - The issuer is refused if it contains the product name.
>
> **Answers from the routes:**
>
> - Bridge off or incomplete: `404 chat_identity_unavailable`, not 503, as
>   for other switched-off features.
> - Homeserver failures go through `sendInternalError` as the generic 500.
>   The repository sanitises every 5xx body anyway, so a coded 503 could not
>   reach the client.
> - Busy: `409 chat_identity_busy`. Blocked: `409 chat_identity_blocked`.
> - An unconfirmed email: `403 email_unconfirmed`.
>
> **The session response** is `{homeserver_base_url, server_name, user_id,
> login_token, expires_in}`. There is no `new_account`; per §4.1 the client
> reads that from the homeserver.
>
> **Where the code lives:**
>
> - The homeserver client stays inside the module
>   (`matrixIdentity.homeserver.ts`), since no other module calls it.
> - The rate limit is a router-level limiter after `requireAuth`, keyed by
>   user id, like `computers`.
> - It is not a dormant *test* group: its unit and route tests run in CI. The
>   *feature* is off by default.
>
> **The opt-in harness suite** is `npm run test:matrix --prefix backend`.

### 7.4 Rate limits, errors and logging

- `makeLimiter` in `app.ts`, keyed by user id: `session` 10 per minute, `identity-reset` 3 per
  day, device deletion 20 per hour.
- Errors: `unavailable` (homeserver unreachable or 5xx) → 503 "Chat is temporarily
  unavailable." A homeserver 4xx on admin calls → 500 via `sendInternalError`, logged with
  `safeError` and redacted of tokens and secrets. `forbidden` → 403, `validation` → 400.
  Homeserver `errcode` and `error` strings never reach the client.
- Nothing in logs holds a JWT, an access token, the shared secret, a reauth secret or a
  password. Add these names to the redaction list.

### 7.5 Tests

1. **Unit** (`__tests__/`, fake `db`, fake `HomeserverAdmin`):
   - the localpart format, and that it never derives from the email, display name or brand;
   - idempotent provisioning, including the concurrent-insert race, a retry after
     `M_USER_IN_USE`, and that the registration device is logged out;
   - JWT claims: `sub`, `aud`, `iss`, `exp` ≤ 60 s, `jti` unique, ES256 signature checked with
     the public key;
   - reset gating (recency, MFA, rate limit, audit, email enqueued);
   - deactivation states;
   - contact resolution scope (strangers get nothing);
   - homeserver error text is never passed through;
   - a brand-name guard: no `BRAND.name` in the issuer, device names or localparts.
2. **Route integration** (`src/__tests__/integration/matrixIdentity.routes.test.ts`) against a
   stub homeserver (a local `http.createServer` serving the admin and register endpoints):
   status mapping, `no-store`, rate limits, `503` when unconfigured, authorisation (another
   user's device id → 404).
3. **Account-deletion job:** the step runs before the auth user is deleted, and an unreachable
   homeserver makes the job retry without deleting the auth user.
4. **Harness-backed, opt-in** (`npm run test:matrix --prefix backend`, `MIKE_TEST_GROUP=matrix`,
   not in the default run, like `test:stack`). It brings up `infra/matrix-local` with
   `jwt_config` and `password_config: only_for_reauth` added to `home-a.yaml` and
   `home-b.yaml` (and `[global.jwt]` on Tuwunel), with keys generated by `gen-secrets.sh` into
   `.state/`. It asserts:
   - provisioning, JWT `/login` → a device with an id, `/keys/upload` accepted;
   - JWT replay after `exp` + 120 s is refused;
   - first cross-signing upload with no interactive auth; replacement is refused without auth,
     **refused with the admin token's `reset_password` (403 under `only_for_reauth`)**, and
     accepted with the reauth secret;
   - a puppet token cannot pass interactive auth;
   - admin device deletion and `delete_devices`;
   - deactivate with erase; the localpart cannot be re-registered;
   - the Tuwunel run records that the JWT key can pass interactive auth there.

   Teardown is `down.sh`. `proof.mjs` keeps passing: it does not use password login [read].

### 7.6 Migration

Covered in §1.3. Run `migrationLedger.test.ts` after adding it.

---

## 8. Federation, the allowlist, and inviting someone on another home

### 8.1 The allowlist

- The source of truth is the **homeserver's own configuration**: `federation_domain_whitelist`
  on Synapse, `allowed_remote_server_names_experimental` on Tuwunel. Both are already proved in
  the harness [doc: README, proof item 7].
- It is deployment configuration, changed by the operator, and **not** stored in this
  application's database or editable through the backend. The bridge does not need to know
  the list.
- When an invite to a home not on the list fails, the client maps Synapse's 502 or 403 (the
  proof notes the two are indistinguishable from the client) to: "That person's server can't be
  reached from here. It may not be connected to this one."
- D-ORG-POLICY default stands: two allow-listed homes first, and open federation later.

### 8.2 Finding someone

There is no public directory. Synapse's user directory should be limited to users who share a
room: `user_directory.search_all_users: false`, which is the default [inferred]. Add it
explicitly to the staging blueprint.

- **Same install:** `POST /matrix/contacts/resolve`, scoped to people the caller already shares
  an organisation or project with.
- **Another home:** exact Matrix id entry (`@p…:home-b.test`). Display names are not
  searchable across homes.
- **A contact link** (recommended, S5): the user can copy a link of the form
  `https://<frontend>/chat/contact#u=@p…:home-a.test&k=<master key fingerprint>`.
  - The fragment is never sent to a server.
  - The recipient's client invites that id, and at first sight compares the fetched master key
    with `k`. If they match, it marks the identity verified rather than merely pinned. That
    closes the first-contact gap in §3.3 for people who exchange links out of band.
  - If they differ: "This person's key doesn't match the link they gave you." Do not proceed.
  - Nothing is signed by the backend. The fingerprint is the user's own key.

### 8.3 Consent before contact (S8)

Every contact is a Matrix invite. Nothing auto-joins. The bridge never joins, invites or
accepts on anyone's behalf.

---

## 9. Not tied to the workstation; room left for agents

- **No workstation dependency.** Nothing here reads `workstation_assignments`,
  `computer_devices` or any VM state:
  - the identity is keyed to the account (`auth.users.id`);
  - the keys live on the person's own devices;
  - the homeserver is configured by URL and server name.

  A Choir computer could later host the homeserver, the client or both without any change to
  this mapping.
- **S6 agent principals** (sketch only, not built). An agent is its **own Matrix user**
  (`kind='agent'`, localpart `a` + 20 base32 characters, `owner_user_id` set), provisioned by
  the same bridge.
  - Its cross-signing identity and device keys are generated where the agent runs (the agent
    runtime, or later a Choir computer). The JWT for it is minted only to that runtime.
  - The owner's client **signs the agent's master key with the owner's user-signing key**, so
    contacts can see "agent of <Name>, verified by <Name>" without the agent ever holding the
    owner's keys. The owner never holds the agent's keys either.
  - Human devices keep it out of human room-key sharing (the S6 rule), so it sends artifact
    embeds only on its own outbound session.

  Because the table keys on `id` with `kind` and `owner_user_id`, and the localpart prefix
  separates the namespaces, this needs a `check` widening and no reshaping. One constraint to
  keep: **no application-service namespace over `@p…`** (§3.1), so if S6 is ever done as an
  application service, its namespace must be `@a…` only.

---

## 10. Owner decisions, each with a conservative default

| Id | Question | Options | Default |
|---|---|---|---|
| D-S4-LOGIN | How does a browser get a Matrix device without a Matrix password? | (d) JWT login, ES256, 60 s; (c) MAS with this app as OIDC provider; (e) application service | **(d)**. (c) is the documented fallback. (e) is never used for people. |
| D-S4-RESET | What happens when every device is lost? | R1: backend-held reauth secret released after a fresh sign-in, audited and emailed; R2: no reset, a new Matrix account instead; R3: MAS reset page | **R1.** Contacts get a blocking warning either way. |
| D-S4-SSSS | May secret storage hold cross-signing private keys under a user-held recovery key? | (i) no; (ii) a 256-bit recovery key only; (iii) plus a passphrase | **(i) no**, because SPEC §12 routes own-device secrets only over hybrid sessions. Changing it needs a SPEC amendment and audit review. |
| D-S4-SIGNOUT | Does signing out here remove the browser's chat device? | Yes, history on that browser is lost (stated); no, the device and refresh token persist after sign-out | **Yes.** |
| D-S4-LOCALPART | The form of the localpart | Random and stored (`p` + 20 base32); the raw account UUID; an HMAC of the UUID | **Random and stored.** |
| D-S4-TUWUNEL | On a Tuwunel home the JWT key can also reset identities | Accept for the optional second home only; turn off JWT as an interactive stage if Tuwunel allows it; Synapse only for homes we run | **Synapse for our homes.** Tuwunel stays a federation peer in the harness, and the difference is recorded. |
| D-S4-ROOMNAMES | Room names and topics are visible to servers | S5 sets no name for DMs and warns on group names; encrypt state (not in stock Matrix) | **The first.** |

---

## 11. Work breakdown

Every package is red (two review seats), on its own `feat/…` branch, and depends on S3.7 (the
WASM binding surface) only where marked. Sizes are agent-hours of building, not counting
review.

| # | Package | Contents | Verify | Size |
|---|---|---|---|---|
| WP1 | Harness auth config | Add `jwt_config` (ES256 key pair made by `gen-secrets.sh`), `password_config: only_for_reauth` and `refreshable_access_token_lifetime` to both Synapse configs, and `[global.jwt]` to Tuwunel. A proof step: JWT login gives a device that can upload keys; admin `reset_password` gives 403; a puppet token cannot pass interactive auth. Record the Tuwunel difference in the README. | `infra/matrix-local/verify.sh` for both home B kinds | 3–5 h |
| WP2 | Migration and kernel client | `matrix_accounts` migration and `schema.sql`; `lib/matrixHomeserver.ts` with a timeout and typed errors; redaction entries. | `migrationLedger`, `architecture.test.ts`, unit tests | 3–4 h |
| WP3 | Module: provisioning and session | `matrix-identity` module, `GET /matrix/account`, `POST /matrix/session`, JWT minting, configuration gate, rate limit. | Unit tests, route integration against a stub homeserver | 5–7 h |
| WP4 | Devices, reset, deletion | Device delete and sign-out-all; identity reset (R1) with recency, MFA, audit and email; the account-deletion job step and the session-revocation hook. | Unit tests, integration, the deletion-job tests | 5–7 h |
| WP5 | Contact resolution | `POST /matrix/contacts/resolve`, scoped to shared organisations and projects. | Unit and integration tests, including the stranger case | 2–3 h |
| WP6 | Opt-in harness suite | `test:matrix` drives WP3–WP5 against the real homes; documented in `docs/ci.md` and `docs/safe-local-testing.md`. | `npm run test:matrix --prefix backend` both ways | 4–6 h |
| WP7 | Client bootstrap library (**needs S3.7**) | `frontend/src/app/lib/matrixSession.ts`: session → `/login` → store → key upload → cross-signing bootstrap → self-sign, resumable at every step (§4); device verification (SAS and QR) and secret request (§5); key-change state for S5 (§6). No UI beyond what S5 builds. | Unit tests with a fake `OlmMachine`; a headless-browser test against the harness: two browsers of one user, verify, secrets arrive, chat unlocks; a third device stays locked | 10–16 h |
| WP8 | Trust-boundary proof | A harness test as an operator: a backend-minted extra device gets **no room key** (`m.unverified` withheld) from a contact. A reset by reauth secret produces a pin violation that blocks both ways until `pin_current_master_key`. A puppet token can create rooms but cannot decrypt. The results go into S4's evidence. | Opt-in suite; needs S3.6 and S3.7 | 6–10 h |
| WP9 | Documents | `docs/matrix-identity.md` covering the trust boundary (§3, in the plain words of §3.3), deletion truth (§1.4), the staging blueprint additions (JWT public key, `only_for_reauth`, no application service over `@p…`, user directory limited), and the decisions. Update `docs/deletion-policy.md`'s "What deletion does today" table with chat rows. | `docsAudit.test.ts` | 2–3 h |

**Order:** WP1 → WP2 → WP3 → (WP4, WP5 in parallel) → WP6 → WP7 (after S3.7) → WP8 → WP9.

> **Correction, 2026-12-11 (WP2/WP3 review): WP4's entry criterion.** WP2
> ships `matrix_accounts.owner_user_id` with `on delete cascade`. While the
> bridge is on and WP4 has not landed, deleting an account here deletes its
> row and leaves the Matrix account live, with its devices, keys, rooms and
> messages, and with nothing left that records which account it was. So **the
> bridge must not be enabled for real users until WP4's account-deletion step
> lands**. `docs/matrix-identity.md` and `docs/deployment.md` say so, and an
> enabled bridge logs a warning at startup. WP4 starts from this:
>
> - The deletion step must deactivate the Matrix account (and delete its
>   devices) *before* the row can go. Whether that means changing the foreign
>   key, keeping a tombstone row in `deactivating`/`deactivated`, or both, is
>   WP4's decision.
> - Review note: a service-role delete-then-insert can also reassign a
>   localpart. The immutability trigger stops an update, not a delete followed
>   by an insert of a row with the same localpart for another owner. The
>   bridge's own path would refuse it (the account predates the new row, so
>   `conflict`), but a row written directly in `active` is not re-checked, and
>   its new owner would be minted tokens for the earlier person's account. A
>   tombstone that keeps the localpart reserved closes this. That decision also
>   belongs to WP4.
Total about 40–60 agent-hours. WP1 to WP6 do not wait for S3. They only need the harness,
which exists, so they can start now. WP7 and WP8 wait for the binding.

---

## What is verified and what is inferred

- **Verified by probe:**
  - admin login-as has no device, cannot upload keys, and survives the user's logout-all;
  - `get_token` answers 404;
  - the first cross-signing upload needs no interactive auth, and replacement needs a password;
  - the admin allow-replacement flag does nothing without MAS;
  - admin `reset_password` followed by interactive auth replaced the master key;
  - password login re-uses an existing device id;
  - registration always gives a device;
  - deactivate with erase works, and the localpart cannot be re-registered.
- **Verified by source:**
  - the JWT handler and settings, auto-creation, and that JWT is not an interactive stage on
    Synapse;
  - `only_for_reauth` refuses admin and user password changes and still allows registration
    with a password;
  - application services skip interactive auth for cross-signing;
  - what deactivation deletes;
  - QR verification exists upstream;
  - S3.6 leaves the cross-signing export and import functions open;
  - the trust rule text (S3.6 README).
- **Verified by binary strings (Tuwunel):** JWT login and JWT as an interactive stage,
  `m.login.token` through an existing session, and the presence of Synapse admin route
  patterns. None was exercised.
- **Inferred, not run:**
  - JWT login end to end with ES256 or EdDSA on either server (WP1 proves it);
  - a puppet token can do the first cross-signing upload;
  - erased users' events are hidden from later joiners;
  - the admin media purge route;
  - room state being visible to servers;
  - the user directory default;
  - verification messages being unencrypted to-device (from the absence of encryption calls in
    `verification/`);
  - GoTrue v2.189's ability to act as an OIDC provider (not checked).
