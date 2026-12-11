# matrix-crypto: the upstream crypto patch series

This directory carries a small patch series against two upstream Matrix
repositories. The series adds an experimental hybrid Olm session set-up
(`packages/pqolm/`, specified in `packages/pqolm/SPEC.md`) to
`matrix-sdk-crypto` behind an off-by-default cargo feature, `x-hybrid-olm`.
There is no fork repository. The pins and the patches live here, and
`apply.sh` builds the patched trees from them.

**Unaudited.** Neither the session set-up crate nor this series has had an
independent review. Nothing built from here is fit to protect real
conversations yet.

## Status: incomplete, tests only

The series carries work packages S3.0 (the scaffold), S3.2 (names and
records) and S3.3 (prekeys) of
`docs/reports/mission-21-s3-sizing-2026-12-11.md`, and nothing after them. **A build with `x-hybrid-olm` on is not a working client and not
a safe one. Use it in tests only.** With the feature on it can neither set up
nor accept a hybrid session, and it encrypts and decrypts nothing in a room
under the hybrid room algorithm. **It is still a classical client in every
other respect, and nothing classical is refused yet:**

- It lists only the hybrid algorithms in its device keys. That stops only
  peers that check the list; it does not stop this build.
- It uploads and replenishes ML-KEM one-time prekeys and a last-resort
  prekey, and makes and retires the Curve25519 fallback key only together
  with it, but nothing claims or uses them yet.
- It still uploads Curve25519 one-time keys and accepts a new classical Olm
  pre-key message from anyone who claims one, storing the stock room keys
  that arrive in it.
- It still claims a classical one-time key from, and starts a new classical
  Olm session with, any peer whose device keys list classical Olm.
- It still sends and accepts stock room keys in stock rooms, and decrypts
  stock-labelled events in any room, including a room whose state names the
  hybrid room algorithm (the crate refuses that room setting, so it never
  learns the room is hybrid).

One thing is refused already, because it would break the prekeys rather
than only stay classical: **dehydrated devices.** Creating, rehydrating and
uploading one return `DehydrationError::HybridOlm` before anything is made
(the FFI reports it as a store error). The rest of dehydration's refusal and
trust work remains S3.6.

With the feature off, nothing changes.

What must land before a feature-on build is a client at all:

- **S3.4 initiator:** the two key claims and their pairing; hybrid session
  creation; sending on hybrid sessions only (with `x.kem` on every pre-key
  message); hybrid-only session choice and missing-session detection.
- **S3.5 responder and durable transaction:** accepting a first message;
  account, prekeys, replay record, session, record and room keys committed
  in one transaction with a generation check, on every store.
- **S3.6 refusals and trust:** classical Olm in and out, backup, dehydrated
  devices, key imports and history bundles, stock room algorithm; room keys
  of a hybrid room only over sessions carrying a hybrid record; forced
  identity-based sharing and the responder trust gate; negative tests for
  `packages/pqolm/SPEC.md` sections 10 and 12.

### Rules for anyone building with the feature

- **Never open a store written by a feature-on build with a feature-off (or
  older) build.** That build ignores the session record, re-saves the session
  without it, and from then on the hybrid session is reported as classical.
- **Call `OlmMachine::hybrid_retire_after_restore` after restoring a
  device from a copy of its store**, or whenever a restore cannot be ruled
  out, and whenever `OlmMachine::hybrid_prekey_health` reports
  `needs_retirement` (the account's fallback keys moved behind the prekey
  store's back). Until then the device does not rotate its fallback key.
  The retirement is refused while keys wait for upload; send the key upload
  first. Read `hybrid_prekey_health` for what the prekeys' upkeep could not
  do (it never fails the sync it runs in): `waiting_reports` counts the
  reports in a row that found keys waiting for upload (an upload that never
  succeeds keeps it growing), and `rotation_held_back` names a rotation the
  wait holds back. The bindings expose neither yet
  (S3.7, S3.8). An account that was classical needs nothing: it gets its
  store when it is loaded.
- **Turn on each binding's `x-hybrid-olm` whenever matrix-sdk-crypto's is on**
  (matrix-sdk-crypto-ffi, matrix-sdk-crypto-wasm, and the stores forward it).
  The bindings build `PickledSession` values behind their own feature, so a
  binding with its feature off does not compile against a matrix-sdk-crypto
  with it on.

## The series

| Patch | Lines | What it does (feature on) |
| --- | --- | --- |
| sdk 0001 crypto: add the off-by-default x-hybrid-olm feature | 13 | Links `pqolm` as an optional dependency |
| sdk 0002 stores, crypto-ffi: forward the x-hybrid-olm feature | 7 | `matrix-sdk-indexeddb`, `matrix-sdk-sqlite`, `matrix-sdk-crypto-ffi` |
| sdk 0003 crypto: list only the hybrid algorithms in the device keys | 18 | The signed `algorithms` list is exactly `x.olm-mlkem768.v3` and `x.megolm.v1.aes-sha2.olm-mlkem768`. Four upstream session-manager tests that build a classical Olm session are ignored with the feature on |
| sdk 0004 crypto: to-device content for the hybrid Olm session algorithm | 34 | `ToDeviceEncryptedEventContent::XOlmMlkem768V3`, holding `pqolm::event::ToDeviceContent` (the crate's serde type: one Olm message plus `x.kem` on pre-key messages, with the crate's own checks); malformed content is an error. Decrypting it fails as an unsupported algorithm until S3.5 |
| sdk 0005 crypto: keep the hybrid session record with an Olm session | 63 | `Session::hybrid_record()` and `PickledSession::hybrid_record` (optional, serde-defaulted, skipped when absent); `Session::algorithm()` comes from the record; a record that does not match its session refuses to load; sending on a session with a record is refused before the ratchet moves |
| sdk 0006 crypto: name room events under the hybrid room algorithm, fail closed | 48 | `RoomEventEncryptionScheme::XMegolmV1AesSha2OlmMlkem768` (Megolm v1 content under its own name). No group session is created for the hybrid room algorithm (as upstream) and room settings refuse it; its events never decrypt, their key is reported unavailable and is never requested |
| sdk 0007 crypto: hybrid prekeys: upload, counts and rotation through the prekey store | 382 | `Account` owns a `pqolm::PrekeyStore`, pickled inside `PickledAccount` (`hybrid_prekeys`, optional). New accounts make 50 ML-KEM one-time prekeys and the first reusable pair, and an account loaded without a store gets the same; `keys_for_upload` adds the crate's signed objects (or uploads nothing if it cannot); `mark_keys_as_published` marks them; `update_key_counts` reads the `x.mlkem768` count (absent from a key upload response: 0) and the unused fallback kinds, and makes nothing of any kind while any key waits for upload; the fallback key is made and retired only with the last-resort prekey (upstream's timer is off and its test ignored). `hybrid_retire_after_restore` and `hybrid_prekey_health` on `Account` and `OlmMachine`; `StoreTransaction::commit` prepares the crate's write once per save. Nothing added panics |
| sdk 0008 crypto: refuse dehydrated devices with the hybrid set-up | 26 | `DehydratedDevices::create`, `rehydrate` and `DehydratedDevice::keys_for_upload` return `DehydrationError::HybridOlm` first; the FFI maps it to its store error. Upstream's four dehydration tests are ignored with the feature on |
| wasm 0001 build against the sibling patched matrix-rust-sdk checkout | 8 | `[patch]` to `../matrix-rust-sdk` |
| wasm 0002 forward the x-hybrid-olm feature | 3 | |
| wasm 0003 libolm migration: migrated sessions carry no hybrid record | 3 | Compiles against the new `PickledSession` field |
| wasm 0004 libolm migration: migrated accounts carry no hybrid prekeys | 3 | Compiles against the new `PickledAccount` field |

Lines are added plus removed inside upstream files. Every name comes from the
`pqolm` constants (`ALGORITHM`, `ROOM_ALGORITHM`, `KEM_CONTENT_FIELD`,
`KEM_CIPHERTEXT_LEN`); the crate's own `EventEncryptionAlgorithm` keeps no
new variant, because its names must be string literals, so the hybrid names
are matched as custom values.

### The prekey store, and why no store changes

The account's prekey store (seeds, publication and rotation state, the
replay records of the last-resort prekeys inline, its generation and write
ids) is pickled as the optional `hybrid_prekeys` member of `PickledAccount`.
Every store serializes `PickledAccount` whole and writes it as one value:
the memory store as JSON, IndexedDB under `CORE/account` in one
`readwrite_durable` transaction, SQLite as named MessagePack under the
`account` key-value row in one immediate transaction. So the account and
its prekeys are always one store write, there is no new row, key or table,
and no migration. A pickle without the member (written by an upstream or
older build, or by a binding's libolm migration) gets its store when it is
loaded, as a new account does (`pqolm::maintenance::new_device`, through
`PrekeyStore::adopt`): 50 one-time prekeys and a new pair, waiting for the
next upload. The account's old Curve25519 fallback key, which upstream makes
wherever the homeserver supports fallback keys, is not erased: it becomes
the previous pair's, kept through the 14-day grace (or until the next
rotation) beside a stand-in last-resort prekey that is never published.
Retiring it at once instead, as after a restore, would lose the pre-key
messages queued for the device on it: a sync's key counts are processed
before its to-device events. `OlmMachine` saves such an account as it sets
up, before it can build an upload, so every later load (another process on
the same store included) finds the same keys. Two processes that load the
unsaved pickle at the same moment can still each make their own; the
second save wins, and keys the other uploaded are refused as unknown
(availability only) until S3.5's compare-and-swap. Replay records stay inline for now because a separate row would
need a store change; S3.5 decides their final shape (sizing Q6 risk 4: the
account is rewritten on every sync).

Every pickle of the account comes from the crate's `PreparedBatch` (with no
accepted exchange in this package): `StoreTransaction::commit` prepares one
write per save (`Account::hybrid_pending_write` gives its base generation
and the generation it stores), the cache's copy is loaded from the same
pickles, so memory then equals the stored state, and a pickle taken outside
a transaction prepares its own. What S3.5 adds is the comparison inside
each backend's transaction: the stored generation must equal the base.

**Counts the homeserver leaves out.** Homeservers omit an algorithm that
holds no keys, on every sync flavour. A missing `x.mlkem768` count is
therefore 0 whenever the counts give the Curve25519 count, on classic and
sliding sync (MSC4186) alike, and in a key upload response; only a report
with no counts at all leaves the supply untouched.

**Rotation and the clock.** The prekey store's rules run on
`update_key_counts`, so after every key upload response and every sync,
with the time from `MilliSecondsSinceUnixEpoch::now()`, the clock upstream
already uses for the fallback key's timestamp (`hybrid_receive_key_counts`
takes the time explicitly, for tests). The crate itself reads no clock.
**Nothing of any kind is made while any key waits for upload.** A
successful upload's response marks every key held as published, of every
kind (vodozemac marks the account's keys all at once, and the prekey store
does the same), so a key made while a request is in flight would be marked
published by that request's response without having been sent. So no
Curve25519 one-time key, ML-KEM one-time prekey or reusable pair is made
while any key of any kind is unpublished
(`pqolm::maintenance::waiting_for_upload`); the answer is taken once per
report, before either kind is made, so both kinds made for one report go
into the same request. This holds while one key upload is outstanding at a
time; two outstanding requests can still mark keys published unsent (open
item 17). Exact marking (the ids each request carried) was the
alternative; it would need vodozemac to mark Curve25519 keys by id, which it
cannot.

**A bound on the prekeys held.** The store holds at most 5,000 one-time
ML-KEM prekeys (`pqolm::MAX_ONE_TIME_PREKEYS`, as vodozemac bounds
Curve25519 one-time keys) and erases the oldest to make one more; a peer
naming an erased prekey is refused as unknown. A homeserver that reports a
count of zero on every sync, truthfully or not, makes the device generate
and upload 50 prekeys per sync and turn the oldest over, never hold more.
Its worst case for an honest device is availability only: up to 50 key
generations per sync, an upload of about 85 KB each time, and the account
pickle at its largest (see open item 16). A homeserver that reports the
fallback key handed out on every sync forces a rotation per sync once the
pair is uploaded; each rotation erases the pair before the previous one at
once, so a pre-key message in flight to it is refused (README of `pqolm`,
"Rotation"), and nothing is ever accepted that should not be.

The session record needs no store change: every store serializes
`PickledSession` whole as a named structure (JSON in the memory and IndexedDB
stores, named MessagePack in SQLite), so a stored session without the member
loads with no record, and a session without a record pickles exactly as
upstream does.

### The series' tests

The series' tests live in `series-tests/`, a crate of ours, not in upstream
files: tests inside upstream test modules count against the containment
limit and are the part of a rebase most likely to conflict. It tests
matrix-sdk-crypto through its public API and `testing` helpers, with the
feature off (4 tests: upstream's device algorithms; hybrid content and room
events are unknown; a relabelled room event does not decrypt) and on (41
tests: the device algorithms, checked by the session set-up crate's own
device check; to-device content byte for byte against `pqolm::event`; the
session record through JSON, named MessagePack and the memory store, old
pickles, mismatches and a refused send leaving the ratchet unchanged; room
events under the hybrid room algorithm keeping their name and failing closed
in both directions; the prekeys: the first upload's signed objects verified
by the crate against the device keys of the same upload and its JSON shape,
the 50/25 supply from sync counts, an omitted count, a failed upload
re-sending the same objects, an upload response without the hybrid count,
rotation after use (at the account and through a sync) and after 7 days with
the previous pair erased after 14, nothing made while a request carrying the
pair or one-time keys of either kind is in flight, retirement after a
restore and its health report, save and load through the memory store and a
second machine, JSON and named MessagePack, every pickle a prepared write,
a classical account's load and first sync after migration, and the same
upstream-format account loaded twice through a store getting the same
keys (through `upstream_format_store.rs`, a memory store that holds an
upstream-format account pickle, its delegation copied from upstream);
sliding sync's missing count; the health report's waiting count and held
rotation; and dehydration refused).

The series' crate builds matrix-sdk-crypto with `unstable-msc3814`, as both
bindings do, so the dehydration refusal is tested. `verify.sh` also runs
upstream's unit tests with the bindings' feature set
(`unstable-msc3814,automatic-room-key-forwarding,qrcode`) off and on, and
compares them by name as for the default set.

Two of the feature-on tests, in `classical.rs`, **pin today's classical
behaviour and are to be inverted by S3.4/S3.6**: a stock peer still gets a
classical one-time key claim, and a peer listing only the hybrid algorithm
is classed as a device without Olm.

- It is its own cargo workspace (an empty `[workspace]` table) with path
  dependencies on the patched checkout in `.upstream/`, so it builds only
  after `apply.sh`. It copies the upstream workspace's `[patch]` entry for
  the one patched crate it uses.
- Its `Cargo.lock` is committed. It was seeded from `locks/sdk.Cargo.lock`, so
  every crate it shares with the patched workspace resolves to the same
  version; `verify.sh` checks that every package in it appears identically
  in `locks/sdk.Cargo.lock`, and runs it `--locked` into `target/tests/`.
  After a lockfile change in the series, re-seed it: copy
  `locks/sdk.Cargo.lock` to `series-tests/Cargo.lock` and run
  `cargo metadata` there to prune it.
- The only series lines left in upstream test code are the ten attributes
  that ignore upstream tests with the feature on (four classical-session
  tests, upstream's test of its own fallback timer, a test that expects no
  further upload after a response without the hybrid count, and four
  dehydration tests), and one match arm in an upstream test helper (`load_session` in
  `machine/tests/decryption_verification_state.rs`) that must cover the new
  room-event variant to compile.

## Open items for later packages

1. **Withheld notices for a hybrid room.** `RoomKeyWithheldContent::new`
   given the hybrid room algorithm builds a notice under the stock room
   algorithm name (`m.megolm.v1.aes-sha2`), and withheld notices travel
   unencrypted. Nothing produces one yet, because no group session exists for
   a hybrid room. The label is not specified in `packages/pqolm/SPEC.md`;
   decide it in S3.6.
2. **A mismatched session record.** A pickle whose record does not match its
   session fails to load with `HybridRecordMismatch`. In SQLite and IndexedDB
   that fails loading every session for that sender key, and the memory store
   panics. S3.5 should skip that one session with a warning instead (equally
   fail-closed) and reject a bad record when it is saved.
3. **Which recipient the to-device content is for.** The SDK's content parser
   takes the first entry of the `ciphertext` map, where `pqolm` looks up its
   own identity key, and the SDK accepts and re-serializes
   `org.matrix.msgid`. S3.5 must check the recipient key against our own in
   the hybrid arm, or delegate to `pqolm::event::parse_content`.
4. **Session choice by kind.** `decrypt_with_existing_sessions` tries hybrid
   sessions on classical messages, and `Device::encrypt` takes the most
   recent session whatever its kind. S3.4, S3.5 and S3.6 must filter by
   algorithm. With the feature on and `experimental-algorithms` off, an
   Olm v2 session without a record is an anomaly S3.6 should refuse.
5. **Encryption info.** `EncryptionInfo` would report stock Megolm for hybrid
   room events, so applications cannot tell them apart. S3.6 or S3.7.
6. **The initiator's KEM ciphertext.** `x.kem` goes with every pre-key message
   until a reply arrives, so the initiator must persist the ciphertext with
   the session; `pqolm::SessionRecord` does not hold it. S3.4.
7. **Room keys of a hybrid room.** S3.4 to S3.6 enable the room algorithm
   both ways: group sessions for it, its room keys carried (and accepted)
   only over sessions with a hybrid record, and its events decrypted only
   with keys received that way. Until then `set_room_settings` refuses the
   hybrid room algorithm, so the crate does not know such a room is hybrid
   and still decrypts stock-labelled events sent into it; S3.6 must refuse
   stock-labelled events in a room whose state names the hybrid algorithm.
8. ~~Content type in `pqolm`.~~ Done in S3.3: 0004 went from 105 to 34
   lines. `pqolm::event::parse_content` now runs the same checks, and also
   requires exactly one message in the `ciphertext` map; the serde type
   still does not compare the recipient with the device's own key (item 3).
9. **Compare-and-swap on the stored generation** (S3.5). Each backend's
   `save_pending_changes` writes the account pickle without comparing the
   stored generation with `Account::hybrid_pending_write`'s base. Two
   processes or tabs with their own cached account still overwrite each
   other.
10. **The bindings' surface** (S3.7, S3.8): `hybrid_retire_after_restore`,
    `hybrid_prekey_health` and the prekey counts are not exposed
    by the wasm or ffi bindings, so an application cannot yet retire a
    restored device's keys or read what the upkeep could not do.
11. **Rotation runs only when key counts arrive.** With no sync, no tick
    runs; section 11's hour after use and the 14-day erasure are met at the
    next upload response or sync. A client timer at
    `PrekeyStore::next_deadline` is S3.7's, if wanted.
12. **Failures are recorded, not returned.** `update_key_counts` and
    `keys_for_upload` are infallible upstream. A refusal from the prekey
    store there is a `warn!`, the keys are not made, and the error is kept
    for `hybrid_prekey_health` (with `needs_retirement` and whether keys
    wait for upload) until an upkeep succeeds. If the prekeys cannot be
    added to an upload, nothing is uploaded, so no response can mark them
    published. If a write cannot be prepared (2^53 writes, or the system's
    randomness failing), the account is pickled without its store: it then
    loads as a classical account would, and every prekey it held is refused
    as unknown (fail closed). Nothing added panics.
13. **SQLite and IndexedDB** are checked by compiling, and the pickle by a
    JSON and named-MessagePack round trip; neither store was run with a
    prekey store in it. S3.5 adds the store integration tests.
14. **Run once against a homeserver, by hand** (2026-12-11, Synapse 1.167.0
    on both homes of `infra/matrix-local`, not part of `verify.sh`). A
    feature-on `OlmMachine`'s first upload body for a real account was
    accepted by `/keys/upload`, which answered
    `{"signed_curve25519":50,"x.mlkem768":50}`; sync listed
    `["signed_curve25519","x.mlkem768"]` as unused fallback types. All 50
    ML-KEM one-time keys (27 of them with `+` or `/` in the id) were claimed
    back from the other home over federation, each object identical to the
    one uploaded (canonical JSON) under the same name; the next claim
    returned the last-resort prekey (`fallback: true`). After that an
    incremental sync omitted `x.mlkem768` from both the counts and the
    unused fallback types, and an empty `/keys/upload` answered
    `{"signed_curve25519":50}`: an algorithm left out has none, as the code
    takes it. (A repeated initial sync without `since` returned Synapse's
    cached response with the old counts.) Tuwunel was not tried.
15. **Account saves outside a store transaction** (S3.5). Four places save
    an account without `StoreTransaction::commit`: `OlmMachine` when it
    rehydrates or creates a new account (`machine/mod.rs`), the dehydrated
    devices' own store (`dehydrated_devices.rs`, refused for now), the FFI's
    libolm migration (`bindings/matrix-sdk-crypto-ffi/src/lib.rs`) and the
    wasm binding's (`src/libolm_migration.rs`). Each pickle prepares a
    fresh write at the stored generation + 1, so S3.5's compare-and-swap
    must treat these as first writes (nothing stored yet), not as a
    mismatch.
16. **The account pickle's size** (S3.5). Replay records are inline in the
    account pickle, and the account is saved on every sync. At the bound
    of 5,001 prekeys (about 342 bytes each in the JSON pickle) the pickle is
    about 1.7 MB, and about 2.6 MB with two full replay records of 10,000
    entries. Measured in a release build: about 4 ms to pickle and 10 ms to
    load, on every sync. Only a homeserver that keeps reporting low counts
    falsely reaches the bound. S3.5 decides whether replay records move to a
    key-value slot of their own.
17. **Two outstanding key uploads** (S3.4/S3.5). `outgoing_requests()`
    builds a new key upload on every call while keys are unpublished. If
    two are outstanding, the first one's response can make new keys (its
    counts are low) and the second, stale response then marks them
    published unsent (the review's probe: 0 of 40 left pending).
    Availability only, and it heals at the next low count; upstream has the
    same race for Curve25519 keys. The fix is to mark only the ids a request
    carried, or to track the one request in flight.
18. **Dehydration in `matrix-sdk`** (S3.6). `matrix-sdk`'s
    `encryption/dehydrated_devices.rs` (`start()` with `create_new_key`,
    `load_key(create_if_missing = true)`) writes a new pickle key to Secret
    Storage through `reset_key` before `create()` returns the hybrid
    refusal, overwriting the key a classical sibling device's dehydrated
    device needs. Feature unification can reach it. S3.6 must refuse in
    `start()`.
19. **Containment headroom.** S3.3 added 408 upstream lines (patches 0007
    and 0008), 330 of them in `olm/account.rs`. For S3.4 and S3.5, the delegating `impl Account`
    block of the hybrid functions is the first candidate to shrink (move
    its bodies behind one call into `pqolm`).
20. **Lost upstream coverage.** With the feature on,
    `test_dehydrated_device_pickle_key_cache` is ignored with the other
    dehydration tests, which drops coverage of the pickle-key cache; the
    cache itself does not depend on the feature and still works.

## Pins

`UPSTREAM` names the exact commits:

| Repository | Commit | What it is |
| --- | --- | --- |
| [matrix-rust-sdk](https://github.com/matrix-org/matrix-rust-sdk) | `615b381dbf0e39a0302d94133309b65dabf25f8d` (2026-12-03) | The commit matrix-sdk-crypto-wasm v19.2.0 locks. Its workspace requires vodozemac 0.12.0. |
| [matrix-sdk-crypto-wasm](https://github.com/matrix-org/matrix-sdk-crypto-wasm) | `d1d03afa9895abe70075a575f0b50dc6302e5442` (2026-12-07) | The v19.2.0 release merge on main. Same tree as the `v19.2.0` tag (`65a38743`). |

## Layout

| Path | What it is |
| --- | --- |
| `UPSTREAM` | The pins and repository URLs, as shell assignments |
| `patches/sdk/*.patch` | The matrix-rust-sdk series, in `git format-patch` form, applied in name order |
| `patches/wasm/*.patch` | The matrix-sdk-crypto-wasm series, in the same form |
| `locks/sdk.Cargo.lock`, `locks/wasm.Cargo.lock` | The resolved lockfile of each patched tree. Every build runs `--locked` against them. |
| `rust-toolchain.toml` | Rust 1.99.1 with the wasm32 target, the same as `packages/pqolm` (upstream's own minimum is 1.96). rustup finds it from the clones below. |
| `apply.sh`, `regen.sh`, `verify.sh`, `lib.sh` | The scripts described below |
| `series-tests/` | The series' own tests, a crate of ours (see "The series' tests") |
| `.upstream/` (gitignored) | The clones that `apply.sh` makes: `matrix-rust-sdk/` and `matrix-sdk-crypto-wasm/` |
| `target/` (gitignored) | Build output: `target/sdk/`, `target/wasm/` and `target/tests/` |

### How the pieces connect

- **matrix-rust-sdk.** The first patch declares `pqolm` once in the workspace
  `Cargo.toml`, as a path dependency: `../../../pqolm`, which is
  `packages/pqolm` seen from `.upstream/matrix-rust-sdk/`. `matrix-sdk-crypto`
  takes it as an optional dependency behind `x-hybrid-olm`. The second patch
  forwards the feature through `matrix-sdk-indexeddb` (with `e2e-encryption`),
  `matrix-sdk-sqlite` (with `crypto-store`) and `matrix-sdk-crypto-ffi`.
- **matrix-sdk-crypto-wasm.** The first patch adds a `[patch]` section that
  points the binding's matrix-rust-sdk git dependencies at
  `../matrix-rust-sdk/crates/...`, the patched sibling checkout. The second
  patch forwards `x-hybrid-olm` to `matrix-sdk-crypto` and
  `matrix-sdk-indexeddb`.
- **The build roots are the patched upstream workspaces themselves**, not a
  workspace of our own. Upstream crates inherit `workspace = true` fields and
  cannot join another workspace. `packages/pqolm` is never copied, so a change
  there is built straight away.
- **Lockfiles.** The pin's own `Cargo.lock` still lists vodozemac 0.11.2 and
  re-resolves on any build. Most of the lockfile difference comes from that,
  plus the crate's ML-KEM dependencies. The resolved files are committed under
  `locks/` rather than inside a patch. `apply.sh` copies them over each clone's
  `Cargo.lock`. Both resolve to exactly one vodozemac 0.12.0, which
  `verify.sh` checks.

## Apply, verify, regenerate

```bash
packages/matrix-crypto/apply.sh     # clone the pins into .upstream/ and apply the series
packages/matrix-crypto/verify.sh    # apply, then every check below
npm run verify -- matrix-crypto     # the same, from the repository root (opt-in)
```

Each script needs `git` and rustup. They also need anonymous https access to
github.com (apply clones upstream read-only) and to crates.io.

**`apply.sh`** fetches each pinned commit at depth 1, checks that the
checkout is exactly the pin, and runs `git am --3way` on the series. The
resulting commits are deterministic. If a patch does not apply, the script
exits non-zero. Re-running is safe:

- A clone that already carries the current series is left alone.
- A clone that carries an older series is reset to the pin and re-applied.
- A clone with uncommitted edits, or commits that are not the applied series,
  is never discarded. Keep that work with `regen.sh`, or drop it with
  `FORCE=1 ./apply.sh`.

**`verify.sh`** runs these steps in order and prints the time of each one:

1. `apply.sh`.
2. **The containment counter.** It totals the lines added and removed inside
   upstream files by the committed series (`git diff --shortstat` against
   each pin; the lockfiles are not counted). It fails above 2,000.
3. **The store-schema tripwire.** It fails if the series touches any of the
   upstream store migration paths listed at the top of `verify.sh`, or
   changes a schema-version or migration line in the SQLite or IndexedDB
   stores.
4. **Guards on the series and lockfiles.**
   - No product name and no claims in the patches.
   - One vodozemac, at 0.12.0.
   - `pqolm` is present.
   - No matrix-rust-sdk crate left on its git source in the binding's lock.
5. **Checks, all `--locked`.**
   - `matrix-sdk-crypto` native, feature off and on.
   - `matrix-sdk-crypto` and `matrix-sdk-indexeddb` on wasm32 with the
     feature.
   - `matrix-sdk-sqlite` and `matrix-sdk-crypto-ffi` native with the feature.
   - The matrix-sdk-crypto-wasm binding on wasm32, off and on.
6. **pqolm's exports stay out of the binding.** The handshake crate's
   wasm-bindgen exports (its own WebAssembly test surface) compile only
   with its `wasm` feature. The step fails if the binding's feature graph
   (`cargo tree -e features`, with `x-hybrid-olm`) turns that feature on.
   For S3.1b the built binding's export section was also read by hand with
   `packages/pqolm/wasm-tests/exports.mjs`: none of the crate's exports
   with the feature off, and 55 of them when it was forced on.
7. **Upstream's tests.** It runs `matrix-sdk-crypto`'s own unit tests
   (`cargo test --lib`) with the feature off and on, as the regression gate.
   Feature off must be exactly upstream's result at the pin: 474 passed, 0
   failed, and upstream's own ignored test (named in `verify.sh`). Feature on
   must report every one of those tests with the same outcome, except the six
   in `ignored_with_feature`, which are ignored: a test that vanishes,
   appears, fails or is ignored without being listed fails the check. At this
   revision feature on is 468 passed, 0 failed, 7 ignored. It runs them again with the bindings'
   feature set (`unstable-msc3814,automatic-room-key-forwarding,qrcode`):
   off, only upstream's own test is ignored (498 passed, 0 failed, 1 ignored); on, the same
   comparison by name with the four dehydration tests of
   `ignored_with_feature_bindings` also ignored (488 passed, 0 failed, 11 ignored).
8. **The series' tests.** It runs `series-tests/` with the feature off and
   on and requires exactly the tests named in `series_tests_off` and
   `series_tests_on` to run and pass (4 and 41 at this revision).

The containment step prints the counter split into production and test
lines: test lines are those in upstream files under `tests/` directories or
named `*tests.rs` or `test_helpers.rs`, plus the attributes that ignore an
upstream test with the feature on. The 2,000-line limit is on the total.

### Changing the series

1. Run `./apply.sh` so the clones carry the current series.
2. Edit in `.upstream/matrix-rust-sdk` or `.upstream/matrix-sdk-crypto-wasm`
   and `git commit` there. Amend, reorder, or add commits; one commit is one
   patch. Commit with a neutral identity, as the existing patches do (see
   their `From:` line). If cargo changes `Cargo.lock`, leave the change in
   place. Do not commit it.
3. Run `./regen.sh` (or `./regen.sh sdk`, `./regen.sh wasm`). This rewrites
   `patches/<repo>/` from the commits between the pin and HEAD, and copies
   `Cargo.lock` into `locks/`. An unchanged commit regenerates to an
   identical file.
4. Run `./verify.sh`, then commit `patches/` and `locks/` here.

### Rebasing onto a new upstream commit

1. With the clones on the current series, fetch the new commit into the
   clone. In `.upstream/matrix-rust-sdk`, for example:
   ```bash
   git fetch --depth 1 origin <new sha>
   git rebase --onto <new sha> <old sha>
   ```
   Resolve any conflicts there.
2. Put the new SHA in `UPSTREAM`.
3. Let cargo re-resolve `Cargo.lock` with a plain `cargo check` in the clone.
4. Run `./regen.sh` and then `./verify.sh`.
5. Record how long the rebase took (see the tripwires below).

For the wasm binding, move both pins together: the binding's `Cargo.lock`
names the matrix-rust-sdk commit it expects. The next rebase target recorded
by the sizing is matrix-rust-sdk `e80ca8e8f2e1d3de4908219f6a0e34d33fa3d084`.

## Containment

This approach is only worth keeping while it stays small. Any of these
tripwires means the series is **not contained**, and the work must escalate
(see the mission goal file, station S3):

- More than about 2,000 lines change inside upstream files. `verify.sh`
  enforces this.
- Any upstream store schema change or migration. `verify.sh` enforces this
  for the paths it lists. The account, prekey and replay state must ride in
  existing records.
- Rebasing onto one upstream release takes more than about a day. Record it
  in the rebase step.
- The account, session and replay state cannot be committed in one atomic
  transaction on IndexedDB.

The current series changes 594 lines inside upstream files: 577 in
matrix-rust-sdk and 17 in matrix-sdk-crypto-wasm; 582 production lines and 12
test lines. (After S3.3's first review round it was 550: 538 production, 12
test; before it, 422: 415 production, 7 test.
Before S3.3 it was 254: 248 production, 6 test.) (Before the series' tests moved to `series-tests/` it was 749,
about 480 of them tests.)

## CI

`.github/workflows/matrix-crypto.yml` runs `verify.sh` when this directory or
`packages/pqolm/` changes. It does not gate the deploy and is not part of the
gating `CI` workflow. It clones upstream from GitHub on every run. It caches
downloaded crates and `target/`, keyed on the pins, series, lockfiles,
toolchain and the linked crate. See `docs/ci.md`.
