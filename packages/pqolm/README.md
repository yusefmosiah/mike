# pqolm: a hybrid X25519 + ML-KEM-768 session set-up for Olm

This package implements [`SPEC.md`](SPEC.md), revision 3: two Matrix
devices agree the first keys of an Olm session from Olm's three X25519
agreements plus one ML-KEM-768 (FIPS 203) encapsulation, and everything
after that is Olm, unchanged. It sits outside vodozemac, on vodozemac's
`low-level-api` feature.

**Unaudited.** Neither the specification nor this code has been reviewed
by an independent cryptographer. Do not describe anything built on it to
users in terms of its security properties until that audit is done.

It is a library and its checks only: Rust (native and WebAssembly), a Go
second implementation of the key derivation used as a cross-check, and
the vectors. It gives a client's crypto store what it needs to persist the
responder's state and commit an accepted first message in one transaction
(see "The responder's state"); integrating it into a Matrix client is the
next step and is not here (see "What the crate does not do").

## Names (revision 3)

| What | Value |
| --- | --- |
| Session algorithm | `x.olm-mlkem768.v3` |
| Derivation label (first field of the HKDF `info`, 32 bytes) | `x.olm-mlkem768.v3 root and chain` |
| ML-KEM prekey algorithm | `x.mlkem768` (unchanged) |
| Room algorithm | `x.megolm.v1.aes-sha2.olm-mlkem768` (unchanged) |
| Content member carrying `kid` and `CT` | `x.kem` (unchanged) |

All are product-neutral; `tests/labels.rs` fails if any label constant,
or any string literal in `src/`, names the product (read from
`packages/brand/brand.json`) or its earlier names.

**What changed from revision 2.1** (SPEC.md section 0): the Curve25519
fallback flag `FB` is bound into the derivation as one byte directly after
`OTK_B` (`... ‖ EK_A ‖ OTK_B ‖ FB ‖ LP("x.mlkem768") ‖ LP(kid) ‖ LR ‖ ...`),
taken by the initiator from the signed Curve25519 object's `fallback`
member and by the responder from its own record. Because the derivation
changed, the session algorithm and the label moved from `v2` to `v3`. The
signed prekey freshness time the same review raised is deferred.

## Layout

| Path | What |
| --- | --- |
| `SPEC.md` | The specification, revision 3, with the change note against 2.1 |
| `src/lib.rs` | Names, errors, signed-object checks (6.1 to 6.8), `create_outbound` (6.9 to 6.12), `create_inbound`, `PendingInbound` and `PreparedInbound` (9.2 to 9.11), `SessionRecord` |
| `src/store.rs` | `PrekeyStore`, its pickle and the device pickle, the fallback keys read from the account, section 11's rotation and supply |
| `src/pickle.rs` | Serde helpers: the version tag, seeds, the replay record, JSON written without reallocation |
| `src/schedule.rs` | The key derivation (section 7) |
| `src/kem.rs` | The `Kem` trait and the shipped implementation (RustCrypto `ml-kem` 0.3.7); swap it here |
| `src/event.rs` | The to-device content of section 8 and the content checks of section 9 |
| `src/web.rs` | The WebAssembly surface (wasm-bindgen) |
| `src/kat.rs`, `src/vectors.rs`, `src/bin/vectors.rs` | Known-answer entry points and the vector tool (`kat` feature only) |
| `tests/` | Native tests: `handshake.rs` (positive), `negative.rs` (section 10), `two_phase.rs` (pending, prepare, commit, and two exchanges from one state), `persistence.rs` (pickles), `rotation.rs` (section 11), `end_to_end.rs` (the vectors through the handshake functions, and the wrapper vectors through the public entry points), `kem_vectors.rs` (NIST, Wycheproof), `vectors.rs` (the committed files), `labels.rs` (name neutrality) |
| `wasm-tests/` | Node tests against the WebAssembly builds |
| `gocross/` | The Go implementation (standard library only, so no `go.sum`) |
| `vectors/` | NIST ACVP, Wycheproof, and the handshake vectors |
| `verify.sh` | The one entry point that runs every check |
| `rust-toolchain.toml` | Pins Rust 1.99.1 with rustfmt, clippy and the wasm32 target |

Dependencies are pinned: `vodozemac =0.12.0`, `ml-kem =0.3.7`,
`wasm-bindgen =0.2.130`, the rest by the committed `Cargo.lock`. `serde`
(derive) is a direct dependency for the pickles; it was already in the
build through vodozemac.

## API

Everything is in the crate root. `K: Kem` defaults to the shipped ML-KEM;
`now` is seconds since the Unix epoch, from the caller's clock (the crate
reads none).

```rust
// Signed objects (section 6, steps 1 to 8): unchanged.
VerifiedDevice::from_signed_json(json, expected_user, expected_device) -> Result<VerifiedDevice, Error>
CurveOneTimeKey::from_signed_json(json, &VerifiedDevice) -> Result<CurveOneTimeKey, Error>
KemPrekey::from_signed_json(json, key_id, &VerifiedDevice) -> Result<KemPrekey, Error>

// The initiator: unchanged.
fn create_outbound<K: Kem>(account: &Account, local_user: &str, local_device: &str,
    device: &VerifiedDevice, one_time_key: &CurveOneTimeKey, kem: &KemPrekey<K>) -> Result<Outbound, Error>

// The responder: create, prepare, commit (see "Accepting a first message").
fn create_inbound<K: Kem>(account: &Account, local_user: &str, local_device: &str,
    store: &PrekeyStore<K>, initiator: &VerifiedDevice, pre_key: &PreKeyMessage,
    kem_key_id: &str, kem_ciphertext: &[u8]) -> Result<PendingInbound<K>, Error>
impl PendingInbound<K> {                       // nothing to persist yet
    fn record(&self) -> &SessionRecord
    fn session_id(&self) -> String
    fn prepare(self, account: &Account, store: &PrekeyStore<K>) -> Result<PreparedInbound<K>, (Error, Self)>
}
impl PreparedInbound<K> {                      // the only source of state to write
    fn base_generation(&self) -> u64           // the stored generation the write must find
    fn generation(&self) -> u64                // the generation the write stores
    fn is_current(&self, account: &Account, store: &PrekeyStore<K>) -> bool  // MUST be true just before the write
    fn record(&self) -> &SessionRecord
    fn changes(&self) -> &InboundChanges       // removed_one_time_key, erased_kem_prekey, replay_entry: Option<ReplayEntry>, reusable_keys_used
    fn session_id(&self) -> String
    fn session_pickle(&self) -> SessionPickle
    fn account_pickle(&self) -> AccountPickle  // the account after step 9.11
    fn prekey_store_pickle_without_replay(&self) -> PrekeyStorePickle  // bounded size
    fn device_pickle_without_replay(&self) -> DevicePickle
    fn prekey_store_pickle(&self, store: &PrekeyStore<K>) -> Result<PrekeyStorePickle, Error>  // replay inline; Stale unless store is the base
    fn device_pickle(&self, store: &PrekeyStore<K>) -> Result<DevicePickle, Error>
    fn commit(self, account: &mut Account, store: &mut PrekeyStore<K>) -> Result<Inbound, (Error, Self)>  // Inbound { session, record, plaintext }
    fn into_pending(self) -> PendingInbound<K>
}

// The prekey store.
impl PrekeyStore<K> {
    fn new(account: &Account) -> Self           // records the account's identity key
    fn identity_key(&self) -> Curve25519PublicKey
    fn generation(&self) -> u64                 // +1 on every change; the caller's CAS value
    fn record_account_change(&mut self) -> Result<u64, Error>  // for account changes made outside the store
    fn needs_retirement(&self) -> bool          // fallback keys moved behind the store's back
    fn generate_one_time_prekey(&mut self, now: u64) -> Result<(String, Vec<u8>), Error>
    fn rotate_reusable_keys(&mut self, account: &mut Account, now: u64) -> Result<ReusableKeys, Error>
    fn erase_expired_reusable_keys(&mut self, account: &mut Account, now: u64) -> Result<Option<String>, Error>
    fn retire_after_restore(&mut self, account: &mut Account, now: u64) -> Result<ReusableKeys, Error>
    fn rotation_due(&self, now: u64) -> Option<RotationReason>  // NeedsRetirement | Missing | ReplayRecordFull | Used | Expired
    fn next_deadline(&self) -> Option<u64>
    fn mark_reusable_keys_used(&mut self) -> Result<(), Error>
    fn one_time_prekeys_to_generate(&self, reported_on_home: u64) -> usize
    fn signed_prekey(&self, account: &Account, user_id: &str, device_id: &str, key_id: &str) -> Result<Value, Error>
    fn unpublished_signed_prekeys(&self, account: &Account, user_id: &str, device_id: &str) -> Result<Value, Error>
    fn mark_published(&mut self) -> Result<(), Error>
    fn unpublished_ids(&self) -> Vec<String>
    fn last_resort_ids(&self) -> Vec<String>
    fn current_last_resort_id(&self) -> Option<&str>
    fn remove_one_time_prekey(&mut self, key_id: &str) -> Result<bool, Error>
    fn len(&self) -> usize; fn is_empty(&self) -> bool; fn replay_record_len(&self, key_id: &str) -> usize
    fn replay_entries(&self) -> Vec<ReplayEntry>  // { kem_key_id, tag }, sorted
    fn check_consistency(&self, account: &Account) -> Result<(), Error>
    fn pickle(&self) -> PrekeyStorePickle                // replay records inline
    fn pickle_without_replay(&self) -> PrekeyStorePickle // counts only
    fn from_pickle(pickle: PrekeyStorePickle, account: &Account) -> Result<Self, Error>
    fn from_pickle_with_replay(pickle: PrekeyStorePickle, entries: impl IntoIterator<Item = ReplayEntry>, account: &Account) -> Result<Self, Error>
}
// ReusableKeys { kem_key_id, kem_public, fallback_key, erased_kem_prekeys: Vec<String> }
fn pickle_device<K: Kem>(account: &Account, store: &PrekeyStore<K>) -> DevicePickle
fn pickle_device_without_replay<K: Kem>(account: &Account, store: &PrekeyStore<K>) -> DevicePickle
fn unpickle_device<K: Kem>(pickle: DevicePickle) -> Result<(Account, PrekeyStore<K>), Error>
fn unpickle_device_with_replay<K: Kem>(pickle: DevicePickle, entries: impl IntoIterator<Item = ReplayEntry>) -> Result<(Account, PrekeyStore<K>), Error>
PrekeyStorePickle::{to_json(&self) -> Result<Zeroizing<String>, Error>, from_json(&str) -> Result<Self, Error>, generation(&self) -> u64}
DevicePickle::{to_json, from_json, generation}  // the same
fn fallback_keys(account: &Account) -> Result<FallbackKeys, Error>  // { current, previous }, read from the account
fn is_fallback_key(account: &Account, key: &Curve25519PublicKey) -> Result<bool, Error>
fn supply_shortfall(reported_on_home: u64, unpublished: usize) -> usize
const MAX_TIME: u64 = 253_402_300_799;   // 9999-12-31T23:59:59Z; a later `now` or stored time is refused
const MAX_COUNTER: u64 = 2^53 - 1;       // generation and creation counter

// The session record.
SessionRecord::to_json(&self) -> Value; SessionRecord::from_json(&Value) -> Result<SessionRecord, Error>
impl Serialize, Deserialize for SessionRecord   // the same form
```

Removed: `PrekeyStore::generate(last_resort)`, `generate_fallback_key`,
`forget_fallback_key`, `fallback_keys`, `is_fallback_key` (methods),
`remove`, `retire_reusable_keys`, `PrekeyStore::default` (a store needs its
account: `PrekeyStore::new`). New errors: `UnknownPickleVersion(u32)`,
`Inconsistent(&str)`, `NeedsRetirement`, `Stale`, `TimeOutOfRange`,
`Exhausted`.

The WebAssembly surface (`src/web.rs`) follows: `PqAccount.create_inbound`
returns a `PqPendingInbound` (`session_id`, `record`, nothing else) and
changes nothing; `PqAccount.commit_inbound(pending)` prepares it against the
device as it is now and commits it, returning the `PqSession`, whose
`first_plaintext` is readable only then. A refusal leaves the pending value
as it was (a duplicate is refused as such); a pending value commits at
most once. `retire_kem_prekey` now returns a result. `rotate_reusable_keys(now)`
and `retire_after_restore(now)` return both signed reusable objects as one
map; `generate_kem_prekey(now)` makes one-time prekeys only. The surface
keeps the device in memory and exposes no pickle (a plaintext secret
pickle in JavaScript is the client's decision, with its store's
encryption).

## The responder's state

### Pickles

`PrekeyStorePickle` is a plain serde value, like vodozemac's
`AccountPickle`: the client stores it under its own at-rest encryption, in
the same place and transaction as the account, never in a backup that
leaves the device (section 13). The crate adds no cipher of its own. JSON
form, version 1:

```text
{ "version": 1,
  "identity": "<base64>",             // the account's Curve25519 identity key
  "generation": <u64>,                // +1 on every change; ≤ 2^53 − 1
  "made": <u64: the last creation counter>,   // ≤ 2^53 − 1
  "last_accept": null | "<base64 of 16 bytes>",  // the last accepted exchange's write id
  "prekeys": [                        // ordered by "made"
    { "key_id": "<kid>",
      "seed": [64 numbers],           // d || z
      "made": <u64>, "created_at": <u64 now, ≤ MAX_TIME>, "published": <bool>,
      "last_resort": null | {
          "fallback_key": "<base64>",   // the Curve25519 fallback key made with it (a check value)
          "used": <bool>, "retired_at": null | <u64, created_at ≤ it ≤ MAX_TIME>,
          "replay_len": <entries in the replay record, ≤ 10,000>,
          "replay": "<base64 of the sorted 32-byte entries>"   // or null when kept separately
      } } ] }
```

`DevicePickle` is `{"version": 1, "account": <vodozemac AccountPickle>,
"prekeys": <PrekeyStorePickle>}`, for a caller that wants one value.

Nothing has shipped, so the format changed in place and stays version 1:
there is no earlier version 1 in any store to read. The first release
fixes it; any later change bumps the number.

- **Versions.** The `version` member is read by its own type, which
  accepts only the version this build writes: any other number is an
  error, through `from_json` (`Error::UnknownPickleVersion(n)`, checked
  before the rest is parsed) and through serde directly. There is no
  default and no missing-version reading.
- **Strict.** Unknown members, a repeated member, trailing bytes, a seed
  of other than 64 bytes, a repeated key id or counter, two current (or two
  previous) last-resort prekeys, a previous pair without a current one, a
  replay record out of order or longer than 10,000 entries, a counter past
  2^53 − 1 (`made` at `u64::MAX` used to load and then overflow), a time
  past `MAX_TIME` (`created_at` at `u64::MAX` made a pair that never
  expired), a pair retired before it was made: `Error::Malformed`. The
  `account` member is vodozemac's `AccountPickle`, which skips members it
  does not know (and refuses a member given twice); that is recorded in
  `unknown_members_inside_the_account_are_vodozemacs_and_are_skipped`.
- **Bound to its account.** The store records the account's identity key.
  Loading it beside another account is `Error::Inconsistent("identity
  key")`, even for a store with no reusable keys, whose fallback-key notes
  would otherwise match any account that has none; so are
  `create_inbound`, `prepare`, the rotations and `signed_prekey` given
  another account.
- **A fallback key moved behind the store's back loads.** If the account's
  fallback keys no longer match the store's notes (the client library
  rotated its own fallback key, say), loading succeeds with
  `needs_retirement()` set; see "Fallback keys". Only an unrecoverable
  state (malformed, out of range, another account, replay entries that do
  not match) refuses to load.
- **Replay records inline or apart.** `pickle()` and `pickle_device` put
  the replay records inline; `pickle_without_replay()` and
  `pickle_device_without_replay` write only each record's `replay_len`, so
  their size is bounded by the prekeys held. A caller storing the records
  as rows keeps `replay_entries()` (one `ReplayEntry { kem_key_id, tag }`
  each) and loads with `from_pickle_with_replay` /
  `unpickle_device_with_replay`, which require exactly `replay_len`
  distinct entries per last-resort prekey and refuse an entry under any
  other id (`Error::Inconsistent`). A pickle without its records refuses
  to load through `from_pickle` rather than load empty records. The rows
  to delete come back from the calls that erase a last-resort prekey:
  `ReusableKeys::erased_kem_prekeys` (rotate, retire) and
  `erase_expired_reusable_keys`'s `Some(id)`.
- **Secrets.** Seeds are held in `Box<Zeroizing<[u8; 64]>>` in the store
  and in the pickle, so they are erased on drop and a growing map moves a
  pointer, never the seed (`a_seed_lives_at_one_heap_address_while_the_map_grows`);
  they are read from serde straight into that box. `to_json` measures the
  JSON first and writes it into a buffer of exactly that size, erased on
  drop, so no reallocation leaves a copy. `Debug` on the store and both
  pickles shows counts only. What a caller's serializer or database does
  with the bytes is the caller's.
- **The session record** is stored as `SessionRecord::to_json` writes it
  (the same through serde): exactly its nine members. Its `algorithm`
  member is its version; reading a record of another algorithm is
  `Error::WrongAlgorithm`, and an unknown member is refused.

### Accepting a first message

`create_inbound` takes the account and the store by shared reference and
changes nothing. It runs steps 9.2 to 9.10 in the same order as before:
every check runs before the tag, and the plaintext is only decrypted, not
released. Step 9.6's `FB` test removes the one-time key from a working copy
of the account, which is dropped. The result, `PendingInbound`, holds the
session, its record, the plaintext, and the delta step 11 must apply: the
one-time key and `FB`, the prekey id and `LR`, and the replay tag. It
holds no copy of the account or the store, and nothing in it can be
persisted.

`PendingInbound::prepare(&account, &store)` checks the delta against the
state given and builds step 11 from that state. It reruns the state checks
of 9.2 to 9.6: the account is the store's and the exchange's; the prekey is
still held, as the same kind; for a last-resort prekey, the tag is not in
its record and the record is not full; the account still holds the one-time
key, as the same kind. It then builds the account after step 11 (a copy of
the given account with the one-time key removed) and the store pickle after
step 11 without the replay records. It records the store's generation as
`base_generation()`, with `generation()` = base + 1, and a digest of the
given account. Because `prepare` works from whatever state it is given,
preparing again after another exchange committed is correct. A different
exchange succeeds. The same exchange already accepted gets `Replay`,
`UnknownKemPrekey` or `UnknownOneTimeKey`. On refusal the pending value
comes back with the error.

`PreparedInbound` is the only value that hands out state to write.

**The caller's protocol**, for every first message:

1. Take the lock that section 9 requires. It excludes every other user of
   the same stored state: other threads, processes, tabs and copies.
2. `create_inbound(...)`, then `pending.prepare(&account, &store)`.
3. Immediately before writing, `prepared.is_current(&account, &store)`
   (mandatory). If it is false, do not write: `prepared.into_pending()`,
   then go back to `prepare` against the current state.
4. Write, in one transaction: `account_pickle()`, the store pickle
   (`prekey_store_pickle_without_replay()` plus the
   `changes().replay_entry` row, or the full
   `prekey_store_pickle(&store)`), `session_pickle()` and `record()`.
   The transaction must succeed only if the stored generation equals
   `base_generation()` (compare-and-swap), and it stores `generation()`.
   For a one-time prekey (`changes().erased_kem_prekey`), a caller keeping
   rows deletes that prekey's row in the same transaction.
5. If the transaction failed because the stored generation moved, reload
   the stored state and redo step 2 for the same message. `create_inbound`
   again, or `into_pending()` then `prepare`, both work. This gives success
   for a different exchange and `Replay` / `UnknownKemPrekey` /
   `UnknownOneTimeKey` for one that was already accepted. If the
   transaction failed for any other reason, drop the value: nothing was
   spent.
6. After the transaction committed, `prepared.commit(&mut account, &mut
   store)` applies the delta to memory in place and returns the session,
   its record and the plaintext.

`commit` refuses with `Error::Stale` and hands the prepared value back,
plaintext unread, if memory is not the base state. Its write may still
have landed. If so, reload the stored state and call `commit` again: the
store is then at `generation()`, its `last_accept` is this exchange's
random write id, and the plaintext is released without changing anything.
A different prepared value of the same message, whose write did not land,
does not match that write id and stays `Stale`. If the write did not land,
use `into_pending()` and step 5.

**What the in-memory check covers, and what it does not.** `is_current`
and `commit` see this process's memory only. They catch a race lost inside
one process. They cannot protect the stored state from a second process
or a second copy of the device, each of which passes the check against its
own memory. That protection is the caller's: the lock across processes and
the compare-and-swap on the stored generation in step 4. The generation
moves with every change to the store, and every write of the account must
go with one (`record_account_change()` for account-only changes such as
new one-time keys). So a second process's write, prepared from a
generation that has since moved, fails its compare-and-swap instead of
overwriting a spent key back into storage.
`two_exchanges_from_one_stored_state_in_two_processes_are_each_accepted_once`
runs this with a compare-and-swap "disk". The reviewer's probe, two
different messages accepted from one state with the second write landing
last, cannot happen under this order: the second `is_current` is false,
its pickles can no longer be had (`device_pickle(&store)` is `Stale`), and
its compare-and-swap fails. Both messages are accepted exactly once, in
all four `LR`/`FB` combinations
(`two_exchanges_from_one_state_in_one_process_are_each_accepted_once`).

**Why a generation and not a digest.** The previous version compared a
SHA-256 of the whole serialized account and store, replay records
included. That costs time in proportion to a record a sender can grow (up
to 2 × 10,000 entries), and it is no use as a stored compare-and-swap
value. The generation is one integer, stored in the pickle, compared in
constant time. The account is vodozemac's and cannot count its own
changes, so `is_current` also compares a digest of the account's pickle.
That catches an in-memory account change the caller did not record, and
its cost follows the account's size, never the replay records.

**What an accept costs**, after this change:

- `create_inbound`: one account pickle round trip (the `FB` test), a hash
  lookup in the replay record, and the handshake itself.
- `prepare`: one account pickle round trip (the account after step 11),
  one serialization of the account's pickle for `fallback_keys` and one
  for the digest, and a copy of the prekeys' seeds for the bounded store
  pickle. All of this is bounded by the device's own key counts (vodozemac
  keeps at most 5,000 one-time keys; the store holds what the device
  generated). None of it grows with the replay records.
- `is_current`: one serialization of the account's pickle.
- `commit`: constant work. The delta is applied in place: one removal, or
  one insertion into a hash set.
- Writing: the bounded pickle and one replay row. The full
  `prekey_store_pickle(&store)` copies and sorts the replay records (up to
  2 × 10,000 × 32 bytes); a caller that writes it pays that per accept.

What remains attacker-drivable is only that full pickle, which the caller
chooses. The record itself is still held in memory as a set and loaded
whole. Nothing is measured or budgeted; first messages are rare compared
with normal messages, which do not pass through here.

A crash after the write and before `commit` comes back from storage as
committed. A crash before the write comes back with nothing spent. Both
are in `tests/two_phase.rs`.

### Fallback keys: one source of truth

The account is the only record of which Curve25519 keys are fallback keys.

- **`FB` at step 9.6:** vodozemac keeps one-time keys and fallback keys in
  separate stores. `remove_one_time_key` on a working copy returns the key
  only if it is a one-time key, so a key the account holds
  (`find_one_time_key`) that does not come out is a fallback key. The same
  removal, on the copy `prepare` builds, is step 11's deletion.
- **Current and previous (`fallback_keys`):** read from the account's own
  pickle. It takes the secret halves under
  `fallback_keys.fallback_key.key` and
  `fallback_keys.previous_fallback_key.key` (vodozemac 0.12.0's layout) and
  computes the public halves. No randomness is drawn and the account is not
  touched. The current key is checked against vodozemac's own
  `fallback_key()` whenever that returns it. `fallback_keys_read_the_pinned_account_pickle_layout`
  pins the layout, so a vodozemac upgrade that moves it fails a test, and
  at run time an unknown layout is `Error::Malformed`, never a guess. The
  earlier method (generate twice on a copy and read what is pushed out)
  drew randomness and so could panic in vodozemac if the system's random
  source failed. It survives only as a cross-check test
  (`fallback_keys_agree_with_what_vodozemacs_api_reveals_on_a_copy`).

The store keeps no list of fallback keys. Beside each last-resort prekey
it notes the fallback key made with it, as a check value only.

**A fallback key generated or forgotten behind the store's back** (for
example by the client library's own fallback-key rotation) is a
recoverable state, not a corrupt one:

- Loading succeeds, with `needs_retirement()` true. A rotation or erasure
  that notices the mismatch at run time sets it too.
- `rotation_due` answers `NeedsRetirement` before any other reason.
  `rotate_reusable_keys` and `erase_expired_reusable_keys` refuse with
  `Error::NeedsRetirement` and change nothing.
- Accepting and sending keep working. `FB` is read from the account and
  `LR` from the store, each from its owner. An exchange to a fallback key
  the account no longer holds is refused (`UnknownOneTimeKey`) and spends
  nothing. One to the account's own new fallback key is accepted with
  `FB` = 1.
- `retire_after_restore` is the way out. It erases every last-resort
  prekey and both fallback keys, makes a new pair, and clears the flag;
  ordinary rotation works again from there.

`the_whole_recovery_path_after_the_client_rotated_its_own_fallback_key`
runs the whole path, through a save and a reload. **The client must route
every fallback-key generate and forget through `PrekeyStore`**
(`rotate_reusable_keys`, `erase_expired_reusable_keys`,
`retire_after_restore`) and switch off its library's own fallback-key
rotation. Otherwise every such rotation costs a retirement and the
in-flight exchanges to the retired keys.

### Rotation (section 11)

Pure functions of `now`; the client's timer calls them, at the latest at
`next_deadline()`.

| Rule (section 11) | Implemented as |
| --- | --- |
| Replace the last-resort prekey and the fallback key together | `rotate_reusable_keys` makes both in one call; there is no way to make either alone |
| Within one hour of next being online after either was used | an accepted exchange under the current pair, or `mark_reusable_keys_used` (the home reports the kind claimed), sets `used`; `rotation_due` then answers `Used` at once. `ROTATE_AFTER_USE_SECS` = 3,600 is the deadline the caller's tick must meet |
| Otherwise every 7 days | `rotation_due(now)` is `Expired` from `created_at` + 604,800 s; a clock earlier than `created_at` counts as not expired |
| Keep the previous pair 14 days, then erase seed, fallback secret and replay record | rotating marks the old pair `retired_at = now` (never before it was made, if the clock went back); `erase_expired_reusable_keys(now)` erases it from `retired_at` + 1,209,600 s, on both the store and the account |
| At most two of each | a rotation while a previous pair is held erases that previous pair at once (see below) |
| A full replay record accepts nothing more and is replaced at once | refused at 9.5 (`ReplayRecordFull`); `rotation_due` answers `ReplayRecordFull` |
| After a restore, retire both reusable keys and their records at once, no grace, publish new ones | `retire_after_restore(now)`: erases every last-resort prekey with its record, both fallback keys on the account, and makes a new pair; it does not require consistency first, and clears `needs_retirement` |
| Keep 50 of each one-time kind, top up below 25 | `supply_shortfall(reported, unpublished)`: 0 if the home reports 25 or more, else 50 − reported − unpublished (not below 0); `one_time_prekeys_to_generate` applies it to the ML-KEM prekeys |

**Two rotations within 14 days.** Section 11 asks for both "keep the
previous pair for 14 days" and "at most two of each"; a third pair within
14 days cannot satisfy both. vodozemac holds two fallback slots and drops
the previous key when a new one is generated, so the crate keeps "at most
two": the oldest pair is erased at once and a first message still in
flight to it is refused (`UnknownKemPrekey`; the sender starts again with
new keys). Tested in `a_second_rotation_within_the_grace_period_erases_the_oldest_pair_at_once`.
Deferring the rotation until the grace ends would instead keep a used
reusable pair in service longer, which section 11 also forbids.

**Where the specification is silent or ambiguous** (nothing invented;
the choice made is the simplest reading, and listed for the owner):

1. "Used" is not defined: an exchange accepted locally, or the home
   reporting the key claimed (Matrix's unused-fallback-key types). Both
   are supported (`used` is set by either); the client decides when to
   call `mark_reusable_keys_used`.
2. "Within one hour of next being online": the crate cannot know when the
   device came online; it reports `Used` at once and leaves the hour to
   the caller's tick.
3. The 50/25 supply: whether a shortfall of one kind tops up both, and
   whether keys made but not yet uploaded count, are not said. The crate
   tops up each kind by its own count and subtracts unpublished keys.
4. Unused one-time prekeys that the home handed out but no one used (the
   section itself notes stock clients claim Curve25519 keys and never use
   them) are never erased by any rule, so their seeds accumulate. vodozemac
   caps its own one-time keys; the specification gives no cap or age for
   ML-KEM ones. Not implemented; `remove_one_time_prekey` exists for a
   client policy.
5. After a restore, only the reusable keys are retired. One-time keys
   restored from an older copy may already have been used, so a first
   message under them could be replayed to the restored device; the
   specification does not ask for them to be retired. Recorded as an open
   item for the owner in SPEC.md section 16, with the trade-off.
6. Whether `retired_at` grace runs from the rotation or from publication
   of the new pair is not said; the crate uses the rotation's `now`.


## Builds

- **Shipped**: `cargo build`, or `wasm-pack build --target web` for the
  browser. No known-answer entry point is compiled in;
  `wasm-tests/surface.test.mjs` checks the exact export list.
- **Known-answer** (`--features kat`): adds raw-secret entry points, the
  ML-KEM operations with caller-chosen randomness and imported expanded
  keys (which section 3 forbids in the handshake), and an object signer for
  the WebAssembly tests. For vectors and tests only. The native tests turn
  it on through a dev-dependency on the package itself.

## Verifying

```bash
packages/pqolm/verify.sh        # or, from the repository root:
npm run verify -- pqolm
```

It needs rustup (the toolchain installs itself from `rust-toolchain.toml`),
wasm-pack 0.14+, the wasm-bindgen CLI at the version `Cargo.lock` pins
(`cargo install wasm-bindgen-cli --version 0.2.130 --locked`), Go 1.26+ and
Node 22+. It runs, stopping at the first failure:

1. `cargo fmt --check`; `cargo clippy -D warnings` on all targets with all
   features, and on the library natively and for wasm32, with and without
   `kat`;
2. `cargo test --locked`: the positive and negative handshake tests, NIST
   ACVP and Wycheproof through the `Kem` trait, the committed vector files,
   the name-neutrality guard;
3. regenerates `rust.json`, `wrappers.json` and `negative.json` and diffs
   them against the committed files, then recomputes all four vector files
   with the tool;
4. builds the shipped and known-answer WebAssembly packages with wasm-pack
   (Node), plus the shipped browser package, and runs `node --test
   wasm-tests/*.test.mjs`: the handshake both ways and its refusals, the
   export list, NIST ACVP and Wycheproof inside the wasm build, and the
   positive and negative handshake vectors;
5. `gofmt`, `go vet`, and the Go implementation recomputing every positive
   vector (`wrappers.json` included), every negative vector, and the NIST and Wycheproof vectors its
   seed-only API accepts.

CI: `.github/workflows/pqolm.yml` runs `verify.sh` when this package
changes. It does not gate the staging deploy (`docs/ci.md`).

The vectors are not run in a browser page, only in the WebAssembly build
under Node; the scratch experiment's headless-browser run needed two live
homeservers and was not deterministic, so it was not carried over.

## Vectors

### Counts

| Set | Native Rust | WebAssembly (Node) | Go `crypto/mlkem` |
| --- | --- | --- | --- |
| NIST ACVP ML-KEM-768 key generation (25) | 25 | 25 | 25 (encapsulation key only) |
| NIST ACVP encapsulation (25) | 25 | 25 | 25 |
| NIST ACVP decapsulation, modified ciphertexts included (10) | 10 | 10 | not run: needs an expanded key |
| NIST ACVP encapsulation key check (10) | 10 | 10 | 10 |
| NIST ACVP decapsulation key check (10) | 10 | 10 | not run: needs an expanded key |
| Wycheproof ML-KEM-768, four files (575) | 397 valid matched, 178 invalid refused; per file `mlkem_768_test` 161/40, `keygen_seed` 100/0, `encaps` 133/132, `semi_expanded_decaps` 3/6, each asserted | the same, per file | 566: 394 valid, 172 invalid; the 9 expanded-key vectors not run |
| Handshake, positive, made by Rust (8) | 8 | 8 | 8 |
| Handshake, positive, made by Go (8) | 8 | 8 | 8 |
| Handshake, negative (22) | 22 | 22 | 22 |
| Handshake, positive, through `create_outbound`/`create_inbound`'s code (16: both files) | 16 | not run | not run |
| Handshake, positive, real Ed25519 keys, through the public entry points (`wrappers.json`, 8) | 8 recomputed, and 8 through the entry points | 8 recomputed | 8 recomputed |

Go accepts only the 64-byte seed, which is also all the handshake stores.

### Handshake vectors

`vectors/handshake/rust.json` is made by `vectors gen 8` from fixed inputs
(SHA-256 of a counter), so `verify.sh` regenerates it byte for byte.
`go.json` was made once by `pqolmcross hs-gen 8` from random inputs and is
committed. `wrappers.json` is made by `vectors gen-wrappers 8` from fixed
inputs of its own (see below). All three cover all four combinations of
`LR` and `FB`; the first two are unchanged by this work, byte for byte. Vector 1 of
`rust.json` is the one printed in SPEC.md section 14 (a test checks it).

**Through the handshake functions.** `tests/end_to_end.rs` runs all 16
positive vectors through the code behind `create_outbound` and
`create_inbound` (`vectors::end_to_end`, `kat` feature only, not in either
WebAssembly build's exports). vodozemac's API gives no way to choose an
account's keys or a handshake's randomness, so the vector's identity keys,
one-time key (as a one-time or a fallback key, by `FB`) are put into
accounts through vodozemac's own pickle format, the prekey seed into the
store under the vector's `kid`, and the base key, `m` and a fixed ratchet
seed through a randomness seam that the shipped path fills from the
system. One more substitution is unavoidable: the vectors' Ed25519 keys
are arbitrary 32-byte values with no secret (12 of the 16 in
`rust.json` are not even valid Ed25519 points), so no account or signed device object
can carry them; they are passed in where the account's and the verified
device's keys enter the derivation. Everything else is the shipped code,
and `LR` and `FB` are what the responder read from its own store and
account. The test builds reference Olm sessions from the published
`root_key` and `chain_key` with vodozemac directly and requires the
handshake's sessions to be identical to them, pickle for pickle, after the
first message, and checks `EK_A`, `IK_A`, `OTK_B` and `SHA256(CT)` against
the published bytes. All 16 match, covering all four `LR`/`FB`
combinations; a one-bit change to a published root key is noticed. Because
of the Ed25519 substitution, these 16 do not run through `create_outbound`
or `create_inbound` themselves, nor the signed-object checks around them.

**Through the public entry points.** `wrappers.json` closes that gap. Its
eight vectors are ordinary positive vectors (Rust, Go and the WebAssembly
build recompute them like the others), except that each Ed25519 public key
is the real public key of a seed, SHA-256 of a counter, and the two seeds
are extra members (`initiator_ed25519_seed`, `responder_ed25519_seed`)
that other implementations ignore. `vectors::through_wrappers` puts the
seeds into both accounts and signs the responder's device object, one-time
(or fallback) key and ML-KEM prekey, and the initiator's device object,
with them. It then calls the public functions as a client does:
`VerifiedDevice`, `CurveOneTimeKey` and `KemPrekey::from_signed_json`,
`create_outbound` (through its randomness seam only), then
`create_inbound`, `prepare`, `is_current` and `commit`.
`wrapper_vectors_through_the_public_entry_points` requires the sessions to
equal sessions built from the published root and chain keys, as above, for
all eight vectors. A one-bit change to either seed is refused
(`a_wrapper_vector_with_a_wrong_ed25519_seed_is_refused`).

The vectors' raw secrets and derived keys look like credentials to the
repository's secret scan; each value is allowlisted exactly in
`.gitleaks.toml`, and `tests/vectors.rs` fails if a regenerated file has a
value missing there.

`negative.json` holds 22 vectors, each the fixed inputs of vector 100 plus a
`mutation` and an `expect`ed outcome: `refused:encapsulation_key_invalid`,
`refused:x25519_all_zero`, `refused:ciphertext_length`, or `keys_differ`
(the two sides derive different keys, so the first message's tag fails at
9.10). The expectations are written by hand in `src/vectors.rs`; the
generator refuses to emit a case whose computed outcome differs. Mutations:

| `kind` | Meaning |
| --- | --- |
| `initiator_sees_kem_public` | the initiator encapsulates to `value` (hex) instead of the seed's key |
| `initiator_sees_one_time_key` | the initiator uses `value` as `OTK_B` |
| `initiator_sees_responder_identity` | the initiator uses `value` as `IK_B` |
| `responder_sees_base_key` | the responder uses `value` as `EK_A` |
| `responder_sees_initiator_identity` | the responder uses `value` as `IK_A` |
| `ciphertext_length` | the responder receives `CT` cut or zero-padded to `length` |
| `ciphertext_flip` | the responder receives `CT` with byte `byte` XOR `mask` |
| `responder_view` | the responder binds `field` = `value` instead of the input's value (a name, a signing key, `kem_key_id`, `kem_last_resort` or `one_time_fallback`) |

### Third-party vector files

Copied unmodified. The git blob hashes match the upstream trees at the
commits named (checked 2026-12-11 with `gh api`).

| File | Source | Upstream path | Git blob | Licence |
| --- | --- | --- | --- | --- |
| `vectors/nist/key-gen.json` | NIST ACVP-Server, commit `c719d09ba78c58c8a2083f0967c23fafb2e088bc` | `gen-val/json-files/ML-KEM-keyGen-FIPS203/internalProjection.json` | `e44d0d0d661b45e4feff80cea83dbd55ddc926b1` | NIST software notice, kept in `vectors/nist/NOTICE`; not subject to copyright in the United States |
| `vectors/nist/encap-decap.json` | the same | `gen-val/json-files/ML-KEM-encapDecap-FIPS203/internalProjection.json` | `95d3aef93c4e183152e93992610190d00e05efdf` | the same |
| `vectors/wycheproof/mlkem_768_test.json` | C2SP Wycheproof, commit `c0cfeee0654850a5f407628a00381e6e685227cd` | `testvectors_v1/mlkem_768_test.json` | `dfe2ab614162847803077e91001eef167a917cef` | Apache-2.0, `vectors/wycheproof/LICENSE` |
| `vectors/wycheproof/mlkem_768_keygen_seed_test.json` | the same | `testvectors_v1/mlkem_768_keygen_seed_test.json` | `9396a3ea0ef9e2334c3ba599dfdfe0ad4c8820ba` | the same |
| `vectors/wycheproof/mlkem_768_encaps_test.json` | the same | `testvectors_v1/mlkem_768_encaps_test.json` | `9ad1bc5acc08ca769345e9744b1ad4a07de0c234` | the same |
| `vectors/wycheproof/mlkem_768_semi_expanded_decaps_test.json` | the same | `testvectors_v1/mlkem_768_semi_expanded_decaps_test.json` | `ef487115e2e78d0520ca0fbe9949eef05a76ec26` | the same |

To re-check: `git hash-object vectors/nist/key-gen.json` and compare with
`gh api repos/usnistgov/ACVP-Server/git/trees/<commit>?recursive=1`.

## Section 10, test by test

Native Rust tests are in `tests/negative.rs` unless named otherwise;
"wasm" is `wasm-tests/handshake.test.mjs`; "vector" is
`vectors/handshake/negative.json`, run by native Rust, WebAssembly and Go.
Each asserts the specific error.

| Section 10 failure | Step | Tests |
| --- | --- | --- |
| Device object names another user or device | 6.1 | `s6_1_device_object_for_another_user_is_refused`, `s6_1_device_object_for_another_device_is_refused` (`WrongUser`, `WrongDevice`); wasm "6.1" |
| Device does not list the algorithm; no classical session instead | 6.2 | `s6_2_device_listing_only_classical_olm_is_refused`, `s6_2_device_listing_only_the_previous_revision_is_refused`, `s6_2_device_with_no_or_malformed_algorithms_is_refused` (`AlgorithmNotOffered`); wasm "6.2" |
| Any signature fails, or is by another key | 6.4 to 6.6 | `s6_4_device_object_with_a_changed_field_fails_its_signature`, `s6_4_device_object_without_a_signature_is_refused`, `s6_4_device_object_signed_by_a_key_other_than_the_one_it_carries_is_refused`, `s6_5_curve25519_key_signed_by_another_device_is_refused`, `s6_5_curve25519_key_altered_after_signing_is_refused`, `s6_5_a_home_cannot_hide_or_add_the_fallback_mark`, `s6_6_kem_prekey_signed_by_another_key_is_refused`, `s6_6_kem_prekey_altered_after_signing_is_refused` (`BadSignature`); wasm "6.4 to 6.6". Also 6.3: `s6_3_device_object_missing_or_undecodable_keys_is_refused`; 6.5's boolean rule: `s6_5_curve25519_fallback_mark_must_be_a_boolean` |
| Prekey object's algorithm, user, device or id differs | 6.7 | `s6_7_prekey_algorithm_user_device_or_id_differing_is_refused`, `s6_7_a_signed_curve25519_key_offered_as_the_kem_prekey_is_refused`, `s6_7_a_prekey_signed_for_another_device_is_refused` (`PrekeyFieldMismatch`, `Malformed("fallback")`); wasm "6.7" |
| Encapsulation key of the wrong length or failing the modulus check | 6.8 | `s6_8_encapsulation_key_of_the_wrong_length_is_refused`, `s6_8_encapsulation_key_failing_the_modulus_check_is_refused` (`InvalidKemKey`); wasm "6.8"; vectors "kem public key fails the modulus check", "... one byte short", "... one byte long"; the NIST encapsulation-key-check and Wycheproof encaps vectors through the `Kem` trait |
| An all-zero X25519 result | 6.9, 9.7 | `s6_9_a_low_order_one_time_key_is_refused_before_anything_is_sent`, `s6_9_a_low_order_identity_key_is_refused_before_anything_is_sent`, `s9_7_a_low_order_base_key_is_refused_and_nothing_is_spent`, `s9_7_a_low_order_initiator_identity_key_is_refused_and_nothing_is_spent` (`NonContributory`); wasm "6.9"; five vectors (`refused:x25519_all_zero`) |
| Pre-key message's identity key is not the device's | 9.2 | `s9_2_identity_key_not_the_devices_is_refused_and_nothing_is_spent` (`IdentityMismatch`); wasm "9.2, 9.3, 9.4, 9.10" and "section 9" (a `sender_key` not the device's) |
| `CT` of the wrong length; unknown `kid`; unknown one-time key | 9.3, 9.4, 9.6 | `s9_3_ciphertext_of_the_wrong_length_is_refused_and_nothing_is_spent` (`BadKemCiphertextLength`), `s9_4_unknown_prekey_id_is_refused_and_nothing_is_spent` (`UnknownKemPrekey`), `s9_6_unknown_one_time_key_is_refused_and_nothing_is_spent`, `s9_6_a_forgotten_fallback_key_is_unknown` (`UnknownOneTimeKey`, with a nothing-spent snapshot); wasm; three vectors (`refused:ciphertext_length`). `FB` read from the account: `s9_6_fb_is_read_from_the_account_even_for_a_fallback_key_made_behind_the_stores_back` |
| `CT`, `kid`, or any bound value altered; a wrong party on either side | 9.10 | `s9_10_altered_ciphertext_fails_the_tag`, `s9_10_a_ciphertext_altered_and_a_bound_value_altered_fail_alike`, `s9_10_the_ciphertext_of_another_exchange_fails_the_tag`, `s9_10_another_held_prekey_id_fails_the_tag`, `s9_10_initiator_under_another_user_or_device_fails_the_tag`, `s9_10_initiator_with_another_signing_key_fails_the_tag`, `s9_10_responder_under_another_name_fails_the_tag`, `s9_10_last_resort_flag_disagreement_fails_the_tag`, `s9_10_last_resort_flag_claimed_for_a_one_time_prekey_fails_the_tag`, `s9_10_fallback_flag_hidden_from_the_initiator_fails_the_tag`, `s9_10_fallback_flag_claimed_for_a_one_time_key_fails_the_tag`, `s9_10_altered_inner_message_fails_the_tag` (`FirstMessage`, each checking nothing was spent, counts and the whole persisted state, and the true message still opens); wasm (altered `CT`); 11 vectors (`keys_differ`); and in `tests/handshake.rs`, `every_bound_value_changes_the_keys` |
| A repeat of an accepted first message | 9.4, 9.5, 9.6 | `replay_with_one_time_keys_of_both_kinds_is_refused_at_9_4`, `replay_with_a_one_time_prekey_and_the_fallback_key_is_refused_at_9_4` (`UnknownKemPrekey`), `replay_with_the_last_resort_prekey_and_a_one_time_key_is_refused_at_9_5_and_9_6`, `replay_with_both_reusable_keys_is_refused_at_9_5_by_the_record` (`Replay`); wasm "replays". Two accepts of one message from one state: `the_same_message_prepared_twice_from_one_state_commits_once` (`Stale`, then a duplicate when prepared again); two different messages from one state, in one process and in two: `two_exchanges_from_one_state_in_one_process_are_each_accepted_once`, `two_exchanges_from_one_stored_state_in_two_processes_are_each_accepted_once`; wasm "two phases". After a restore from the committed state: `a_crash_between_the_write_and_the_commit_comes_back_as_committed`, `a_store_mid_life_round_trips_exactly` |
| ML-KEM failure surfaces only at 9.10; no branch on it before | 10, note | `s9_10_a_ciphertext_altered_and_a_bound_value_altered_fail_alike` (an altered `CT` and a wrong name give the same `FirstMessage`); the code never inspects the shared secret. The NIST decapsulation vectors and Wycheproof's `mlkem_768_test.json` check implicit rejection in the KEM |
| A responder MUST NOT tell the sender which step failed | 10, note | **Not enforceable here: the client integration's (station S3).** The crate returns a detailed `Error` for local use and sends nothing; S3 must not put it on the wire |
| Refusing never falls back to another algorithm | 10, note | `s6_2_*`, `s12_*` below, wasm "6.2" and `surface.test.mjs` |

### Other refusals the crate is responsible for

| Requirement | Where | Tests |
| --- | --- | --- |
| Content under another `algorithm` is not processed | 9 | `s9_content_under_another_algorithm_is_not_processed` (`WrongAlgorithm`); wasm "section 9" |
| A pre-key message without `x.kem` that no session opens is refused | 9 | `s9_a_pre_key_message_without_x_kem_is_refused` (`MissingKem`); wasm "section 9" |
| `x.kem` is absent from normal messages | 8 | `s8_a_normal_message_carrying_x_kem_is_refused` |
| No classical session, in either direction | 1, 12 | `s12_stock_olm_cannot_open_a_hybrid_first_message`, `s12_a_classical_first_message_is_refused_by_the_responder_and_spends_nothing`, `s12_the_crate_never_makes_a_classical_session` (source guard: no `create_outbound_session`, `create_inbound_session`, Olm v1 config, or dehydrated device); `surface.test.mjs` (no classical export; the device object lists no classical algorithm) |
| The handshake starts only from whole, verified objects of one device | 6 | `objects_verified_against_different_devices_are_refused` (`ObjectsFromDifferentDevices`); no constructor takes bare keys |
| `LP` fields shorter than 65,536 bytes | 2 | `a_field_too_long_for_lp_is_refused` (`FieldTooLong`) |
| A full replay record (10,000) accepts no further exchange | 11 | `src/lib.rs` `a_full_replay_record_accepts_no_further_exchange` (`ReplayRecordFull`) |
| At most two last-resort prekeys and two fallback keys; a record dies with its seed | 11 | `src/lib.rs` `at_most_two_last_resort_prekeys_and_the_oldest_goes_with_its_record`, `fallback_keys_are_read_from_the_account_itself`; `tests/rotation.rs` |
| Retirement after use, 7 days, 14-day grace, after a restore; the 50/25 supply | 11 | `tests/rotation.rs` (each rule at its boundary second) |
| Nothing spent until committed; the plaintext only after the commit; a failed write spends nothing; a stale commit hands the plaintext back | 9 | `tests/two_phase.rs`; wasm "two phases"; `surface.test.mjs` (`PqPendingInbound` has no plaintext accessor) |
| Seeds, replay records (inline or as rows), the generation and the fallback pairing persisted; unknown versions, malformed, out-of-range or foreign pickles refused; a moved fallback key loads and asks for retirement | 11, 13 | `tests/persistence.rs` |
| No secret in `Debug` output | 13 | `src/lib.rs` `debug_output_carries_no_secret` (store and both pickles), `a_seed_lives_at_one_heap_address_while_the_map_grows` |
| Olm message version 4 (full tag) | 2 | `tests/handshake.rs` `round_trip_ratchet_and_records` |
| Labels free of product names | — | `tests/labels.rs` (wire names, every string literal and string constant in `src/`, and the member names of the stored pickles and record) |

## What the crate does not do (station S3)

These are the client crypto layer's, and the crate cannot enforce them:

- **Section 9's lock and the durable transaction itself.** The crate gives
  the prepared state as pickles, the generation to compare-and-swap on,
  and the in-memory check, and releases the plaintext only on `commit`.
  Writing the pickles, the session and its record in one transaction, the
  lock across processes and tabs, and the compare-and-swap on the stored
  generation are the client store's ("Accepting a first message").
- **Routing every fallback-key change through `PrekeyStore`**, and
  switching off the client library's own fallback-key rotation.
- **Encrypting the pickles at rest** and keeping them out of backups.
- **Section 9.1**: finding the device by `sender_key`, refusing duplicates,
  holding a message for 60 seconds.
- **Section 1**: trusting a device object (cross-signing, verification,
  pinning). The crate checks coherence only.
- **Choosing the session** that may open a message (section 9), storing
  the `SessionRecord` with every session, and never using a session
  without one.
- **Section 11's clock.** The rules are functions of `now`; the client
  calls them from a timer (at `next_deadline()` and on every sync that
  reports counts), signs and uploads what they make, marks it published,
  detects a restore, and calls `mark_reusable_keys_used` when the home
  reports a reusable key claimed.
- **Section 12 in the client**: refusing classical Olm, key backup,
  dehydrated devices, and room keys outside rooms with the room algorithm.
- Not telling a sender which step failed (section 10).

## Hygiene

- No `unsafe` (`unsafe_code = "forbid"`).
- Secrets are erased on drop: prekey seeds (in the store and its pickles,
  each at one heap address), encapsulation randomness, the ratchet seed,
  the shared secret, the HKDF input and output, root and chain keys, the
  held-back plaintext (`zeroize`); X25519 results and keys, including the
  working copies of the account, are erased by vodozemac, the
  decapsulation key by ml-kem. HKDF's internal key, stack copies inside the
  libraries, and serde_json's small formatting buffers were not inspected.
- No panic on attacker-controlled input: parsing returns `Error`; the one
  `unreachable!` is HKDF asked for 64 bytes, which cannot fail. Counters
  use checked arithmetic and refuse with `Error::Exhausted` at 2^53 − 1.
- Randomness: the read path (`fallback_keys`, `check_consistency`,
  loading a pickle) draws none. The crate's own draws go through
  `getrandom` and fail as `Error::Random`: prekey seeds and ids,
  `prepare`'s 16-byte write id, and the initiator's `m` and first ratchet
  seed. vodozemac's own generation panics if the system's random source
  fails: `generate_fallback_key` in `rotate_reusable_keys` and
  `retire_after_restore`, `Account::new`, the client's one-time keys, the
  initiator's base key, and an Olm session's next ratchet key. That
  surface is vodozemac's and is not reached from the read path.
- `Debug` on `PrekeyStore`, `PrekeyStorePickle`, `DevicePickle`,
  `KemPrekey`, `Outbound`, `PendingInbound`, `PreparedInbound` and `Inbound` shows public
  values only.
- Constant-time comparison: the tag is checked by vodozemac; the replay
  record compares SHA-256 values of public data. The specification asks for
  no other comparison of secrets.
- The responder takes `LR` from its own prekey store and `FB` from its
  own account, never from the message, and recomputes the encapsulation
  key from the seed.
