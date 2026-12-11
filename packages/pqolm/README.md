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
responder's state and to write any number of accepted first messages, with
what they carry, in one transaction (see "The responder's state");
integrating it into a Matrix client is the next step and is not here (see
"What the crate does not do").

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
| `src/lib.rs` | Names, errors, signed-object checks (6.1 to 6.8), `create_outbound` (6.9 to 6.12), `create_inbound`, `PendingInbound`, `PreparedBatch` and `PreparedInbound` (9.2 to 9.11), `SessionRecord` |
| `src/store.rs` | `PrekeyStore`, its pickle and the device pickle, the replay record's digest, the fallback keys read from the account, section 11's rotation and supply |
| `src/pickle.rs` | Serde helpers: the version tag, seeds, the replay record, JSON written without reallocation |
| `src/schedule.rs` | The key derivation (section 7) |
| `src/kem.rs` | The `Kem` trait and the shipped implementation (RustCrypto `ml-kem` 0.3.7); swap it here |
| `src/event.rs` | The to-device content of section 8 (`content`, the serde type `ToDeviceContent`) and the content checks of section 9 (`parse_content`, the same checks) |
| `src/maintenance.rs` | A client library's side of sections 5 and 11 around key upload and sync: a new device's prekeys, the home's reports (supply, use), the timers, the upload objects |
| `src/web.rs` | The WebAssembly test surface (wasm-bindgen), compiled only with the `wasm` feature |
| `src/kat.rs`, `src/vectors.rs`, `src/bin/vectors.rs` | Known-answer entry points and the vector tool (`kat` feature only) |
| `tests/` | Native tests: `handshake.rs` (positive), `negative.rs` (section 10), `two_phase.rs` (pending, batches, commit and recover, crash points, two exchanges and two processes on one stored state), `persistence.rs` (pickles), `rotation.rs` (section 11), `content.rs` (the serde content type against `parse_content`), `end_to_end.rs` (the vectors through the handshake functions, and the wrapper vectors through the public entry points), `initiator_send.rs` (`CT` in the record, `x.kem` on every pre-key message across a pickle and none after a reply, through `event::encrypt`), `kem_vectors.rs` (NIST, Wycheproof), `vectors.rs` (the committed files), `labels.rs` (name neutrality) |
| `wasm-tests/` | Node tests against the WebAssembly builds; `exports.mjs` checks a built module for this crate's exports |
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

// The responder: create, then fold into a write (see "Accepting first messages").
fn create_inbound<K: Kem>(account: &Account, local_user: &str, local_device: &str,
    store: &PrekeyStore<K>, initiator: &VerifiedDevice, pre_key: &PreKeyMessage,
    kem_key_id: &str, kem_ciphertext: &[u8]) -> Result<PendingInbound<K>, Error>
impl PendingInbound<K> {                       // nothing to persist, nothing released
    fn record(&self) -> &SessionRecord
    fn session_id(&self) -> String
    fn prepare(self, account: &Account, store: &PrekeyStore<K>) -> Result<PreparedInbound<K>, (Error, Self)>  // a write of this one exchange
}

// One write of the device's state, with any number of first messages folded in.
impl PreparedBatch<K> {
    fn new(account: &Account, store: &PrekeyStore<K>) -> Result<PreparedBatch<K>, Error>
    fn add(&mut self, store: &PrekeyStore<K>, pending: PendingInbound<K>) -> Result<&BatchEntry<K>, (Error, PendingInbound<K>)>
    fn entries(&self) -> &[BatchEntry<K>]
    fn write_id(&self) -> WriteId              // the write's random id, to ask a reloaded store
    fn base_generation(&self) -> u64           // the stored generation the write must find
    fn generation(&self) -> u64                // base + 1: what the write stores
    fn is_current(&self, account: &Account, store: &PrekeyStore<K>) -> bool  // MUST be true just before the write
    fn account_pickle(&self, account: &Account) -> Result<AccountPickle, Error>  // after each exchange's step 11; Stale if the account changed since
    fn prekey_store_pickle_without_replay(&self, store: &PrekeyStore<K>) -> Result<PrekeyStorePickle, Error>  // bounded; Stale unless store is the base value
    fn prekey_store_pickle(&self, store: &PrekeyStore<K>) -> Result<PrekeyStorePickle, Error>                 // replay records inline
    fn device_pickle_without_replay(&self, account: &Account, store: &PrekeyStore<K>) -> Result<DevicePickle, Error>  // both checks
    fn device_pickle(&self, account: &Account, store: &PrekeyStore<K>) -> Result<DevicePickle, Error>
    fn commit(self, account: &mut Account, store: &mut PrekeyStore<K>) -> Result<Vec<Inbound>, (Error, Self)>  // memory only; after the transaction committed
    fn recover(self, store: &PrekeyStore<K>) -> Result<Vec<Inbound>, Vec<PendingInbound<K>>>  // after a reload: did this write land?
    fn into_pending(self) -> Vec<PendingInbound<K>>
}
impl BatchEntry<K> {
    fn record(&self) -> &SessionRecord
    fn changes(&self) -> &InboundChanges       // removed_one_time_key, erased_kem_prekey, replay_entry: Option<ReplayEntry>, reusable_keys_used
    fn session_id(&self) -> String
    fn session_pickle(&self) -> SessionPickle
    fn plaintext_for_durable_write(&self) -> Zeroizing<Vec<u8>>  // the write's own transaction only, never the application
}
impl PreparedInbound<K> {                      // PreparedBatch with exactly one entry
    // record, changes, session_id, session_pickle, plaintext_for_durable_write: as BatchEntry
    // write_id, base_generation, generation, is_current, account_pickle, the four pickles: as PreparedBatch
    fn commit(self, account: &mut Account, store: &mut PrekeyStore<K>) -> Result<Inbound, (Error, Self)>
    fn recover(self, store: &PrekeyStore<K>) -> Result<Inbound, PendingInbound<K>>
    fn into_pending(self) -> PendingInbound<K>
}
// Inbound { session, record, plaintext }

// The prekey store.
impl PrekeyStore<K> {
    fn new(account: &Account) -> Self           // records the account's identity key; generation 0 = nothing stored
    fn identity_key(&self) -> Curve25519PublicKey
    fn generation(&self) -> u64                 // of the stored state memory was loaded from or last committed as
    fn has_unwritten_changes(&self) -> bool     // this store changed in memory since
    fn holds_write(&self, id: &WriteId) -> bool  // the write is among the last WRITE_HISTORY stored
    fn copy_beside(&self, account: &Account) -> Result<Self, Error>  // a copy in memory: same generation, writes and unwritten changes; a new instance
    fn replay_rows_to_delete(&self) -> &[String]  // leftover rows found at load (see "Replay rows")
    fn needs_retirement(&self) -> bool          // fallback keys moved behind the store's back
    fn require_retirement(&mut self)            // the caller knows the stored state went back: needs_retirement until retire_after_restore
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
    fn from_pickle(pickle: PrekeyStorePickle, account: &Account) -> Result<Self, Error>
    fn from_pickle_with_replay(pickle: PrekeyStorePickle, entries: impl IntoIterator<Item = ReplayEntry>, account: &Account) -> Result<Self, Error>
    // `kat` builds only (snapshots, not writes): fn pickle(&self), fn pickle_without_replay(&self)
}
// ReusableKeys { kem_key_id, kem_public, fallback_key, erased_kem_prekeys: Vec<String> }
fn unpickle_device<K: Kem>(pickle: DevicePickle) -> Result<(Account, PrekeyStore<K>), Error>
fn unpickle_device_with_replay<K: Kem>(pickle: DevicePickle, entries: impl IntoIterator<Item = ReplayEntry>) -> Result<(Account, PrekeyStore<K>), Error>
// `kat` builds only (snapshots): fn pickle_device, fn pickle_device_without_replay
PrekeyStorePickle::{to_json(&self) -> Result<Zeroizing<String>, Error>, from_json(&str) -> Result<Self, Error>, generation(&self) -> u64}
PrekeyStorePickle::follows(&self, stored: Option<&PickleHead>) -> bool  // the next generation, prepared from the state whose last write `stored` names
PickleHead::generation(&self) -> u64  // PickleHead: a stored pickle's generation and write ids, deserialized without the rest
DevicePickle::{to_json, from_json, generation}  // the same
fn fallback_keys(account: &Account) -> Result<FallbackKeys, Error>  // { current, previous }, read from the account
fn is_fallback_key(account: &Account, key: &Curve25519PublicKey) -> Result<bool, Error>
fn supply_shortfall(reported_on_home: u64, unpublished: usize) -> usize
const MAX_TIME: u64 = 253_402_300_799;   // 9999-12-31T23:59:59Z; a later `now` or stored time is refused
const MAX_COUNTER: u64 = 2^53 - 1;       // generation and creation counter
const WRITE_HISTORY: usize = 16;         // write ids a stored state keeps, for recover

// Section 8's content (module `event`). The serde type and the parser refuse
// the same contents: no or several ciphertexts, `x.kem` on a normal message,
// `x.kem` null, mistyped, with any other member, or a ciphertext of the wrong
// length (`BadKemCiphertextLength`).
event::content(sender_key, recipient_key, &OlmMessage, kem: Option<(&str, &[u8])>) -> Result<Value, Error>
event::parse_content(content: &str, own_identity_key) -> Result<Incoming, Error>  // also: addressed to this device
event::ToDeviceContent { sender_key, recipient_key, message: OlmMessage, message_id: Option<String>, kem: Option<KemFields> }  // serde, without `algorithm`
event::KemFields { key_id: String, ciphertext: Vec<u8> }  // serde: exactly these members

// A client library's upkeep (module `maintenance`), around key upload and sync.
maintenance::new_device<K>(account: &mut Account, now: u64) -> Result<PrekeyStore<K>, Error>  // adopt(), then 50 one-time prekeys
maintenance::on_report(store, account, one_time_count: Option<u64>, unused_fallback_kinds: Option<&[&str]>, now) -> Result<Upkeep, Error>
maintenance::upkeep(store, account, now) -> Result<Upkeep, Error>  // NeedsRetirement: nothing rotates until retire()
maintenance::retire(store, account, now) -> Result<ReusableKeys, Error>  // retire_after_restore; WaitingForUpload while a key is unpublished
maintenance::waiting_for_upload(store, account) -> bool  // any prekey, Curve25519 one-time or fallback key unpublished: make nothing
maintenance::health(store, account, last_error: Option<Error>) -> Health  // { needs_retirement, waiting_for_upload, last_error, waiting_reports, rotation_held_back }; the last two are the caller's
maintenance::upload_objects(store, account, user_id, device_id) -> Result<UploadObjects, Error>  // { one_time_keys, fallback_keys }
PrekeyStore::adopt(account: &mut Account, now: u64) -> Result<PrekeyStore<K>, Error>  // a store and a new pair; the account's fallback key is kept through the grace
MAX_ONE_TIME_PREKEYS = 5000  // held at most; the oldest is erased to make one more

// The session record.
SessionRecord::to_json(&self) -> Value; SessionRecord::from_json(&Value) -> Result<SessionRecord, Error>
impl Serialize, Deserialize for SessionRecord   // the same form
SessionRecord::kem_ciphertext: Option<Vec<u8>>  // CT: the initiator's, until a reply
SessionRecord::forget_kem_ciphertext_if_answered(&mut self, &Session) -> bool

// Sending on a session of this protocol (module `event`): x.kem from the
// record on every pre-key message, none on a normal one; the record forgets
// CT once the session has decrypted a reply. A pre-key message with no CT in
// the record is MissingKem, refused before the ratchet moves.
event::encrypt(session: &mut Session, record: &mut SessionRecord, sender_key, plaintext: &[u8], message_id: Option<String>) -> Result<ToDeviceContent, Error>
```

**Changed for S3.4** (nothing has shipped): `SessionRecord` has a new
public member, `kem_ciphertext`: `create_outbound` puts `CT` there as well
as in `Outbound::kem_ciphertext`, so a client that stores the record with
the session (as it must) keeps `x.kem` across restarts, and section 8's
"every pre-key message until a reply" needs nothing else stored. It is
written only while it is held, so a responder's record, and an initiator's
after a reply, keep the nine-member form. `SessionRecord::forget_kem_ciphertext_if_answered`
and `event::encrypt` are new. Wire format, labels, derivation and vectors are
unchanged.

**Changed in S3.1b** (nothing has shipped): `PreparedBatch` and
`BatchEntry` are new, and `PreparedInbound` is now a batch of one. The
pickles a prepared value gives take the account, the store or both, and
are `Stale` unless the account is unchanged (by digest) and the store is
the very value in memory the write was prepared from (a reload of the same
stored state is not). `add` names a later message of a session the batch
is accepting (`Error::SessionPendingInBatch { session_id }`, new). `plaintext_for_durable_write` and `recover` are new. The generation
moves on every write and no longer on every change; with that,
`PrekeyStore::record_account_change` is removed (nothing needs reporting),
and `commit` no longer has a second, write-id path (that is `recover`).
The snapshot pickles (`PrekeyStore::pickle`, `pickle_without_replay`,
`pickle_device`, `pickle_device_without_replay`) exist in `kat` builds only:
a snapshot keeps the generation, so writing one over stored state would
defeat the compare-and-swap. `PrekeyStore::has_unwritten_changes`,
`replay_rows_to_delete` and `WRITE_HISTORY` are new. The pickle's
`last_accept` became `writes`, and each last-resort prekey carries
`replay_digest`. Earlier: `PrekeyStore::generate(last_resort)`,
`generate_fallback_key`, `forget_fallback_key`, the `fallback_keys` and
`is_fallback_key` methods, `remove`, `retire_reusable_keys` and
`PrekeyStore::default` were removed; the errors `UnknownPickleVersion(u32)`,
`Inconsistent(&str)`, `NeedsRetirement`, `Stale`, `TimeOutOfRange` and
`Exhausted` were added.

**Changed for S3.3** (nothing has shipped): `event::ToDeviceContent` is
new, the serde form a client library's event type holds (it moved here
from the matrix-sdk-crypto patch series), and `KemFields` is serde with
unknown members refused. `parse_content` now runs the same checks as the
serde type: it refuses a ciphertext of the wrong length at parse
(`BadKemCiphertextLength`, as step 9.3 does later), an `x.kem` with any
other member, and a `ciphertext` map with other than exactly one message
(section 8 addresses one device); it used to look its own key up among
several. The `maintenance` module, `PrekeyStore::adopt`,
`MAX_ONE_TIME_PREKEYS` and `Error::WaitingForUpload` are new; the store
holds at most 5,000 one-time prekeys and erases the oldest to make one more
(a prekey erased so is refused as unknown). Wire format, labels, derivation
and vectors are unchanged.

**The WebAssembly surface** (`src/web.rs`) is a test and known-answer
surface, not a persistent client. It is compiled only with the cargo
feature `wasm` (off by default; this package's own wasm-pack builds turn it
on), so a crate that links this one, such as the matrix-sdk-crypto binding,
gets none of its exports. `PqAccount.create_inbound` returns a
`PqPendingInbound` (`session_id`, `record`, nothing else) and changes
nothing; `PqAccount.commit_inbound(pending)` prepares it against the device
as it is now and commits it **to memory only**, returning the `PqSession`,
whose `first_plaintext` is readable only then. Nothing is written anywhere
and no pickle is exposed, so the write-before-release protocol below does
not apply to it: it keeps the device in memory for the tests. A refusal
leaves the pending value as it was (a duplicate is refused as such); a
pending value commits at most once. `rotate_reusable_keys(now)` and
`retire_after_restore(now)` return both signed reusable objects as one map;
`generate_kem_prekey(now)` makes one-time prekeys only.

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
  "generation": <u64>,                // the write that stored it (+1 per write); ≤ 2^53 − 1
  "made": <u64: the last creation counter>,   // ≤ 2^53 − 1
  "writes": ["<base64 of 16 bytes>", ...],    // the last ≤ 16 writes' ids, oldest first
  "prekeys": [                        // ordered by "made"
    { "key_id": "<kid>",
      "seed": [64 numbers],           // d || z
      "made": <u64>, "created_at": <u64 now, ≤ MAX_TIME>, "published": <bool>,
      "last_resort": null | {
          "fallback_key": "<base64>",   // the Curve25519 fallback key made with it (a check value)
          "used": <bool>, "retired_at": null | <u64, created_at ≤ it ≤ MAX_TIME>,
          "replay_len": <entries in the replay record, ≤ 10,000>,
          "replay_digest": "<base64 of 32 bytes>",   // which entries (see "Replay rows")
          "replay": "<base64 of the sorted 32-byte entries>"   // or null when kept separately
      } } ] }
```

`DevicePickle` is `{"version": 1, "account": <vodozemac AccountPickle>,
"prekeys": <PrekeyStorePickle>}`, for a caller that wants one value.

Nothing has shipped, so the format changed in place and stays version 1
(this revision replaced `last_accept` with `writes` and added
`replay_digest`): there is no earlier version 1 in any store to read. The
first release fixes it; any later change bumps the number.

- **Versions.** The `version` member is read by its own type, which
  accepts only the version this build writes: any other number is an
  error, through `from_json` (`Error::UnknownPickleVersion(n)`, checked
  before the rest is parsed) and through serde directly. There is no
  default and no missing-version reading.
- **Strict.** Unknown members, a repeated member, trailing bytes, a seed
  of other than 64 bytes, a repeated key id or counter, two current (or two
  previous) last-resort prekeys, a previous pair without a current one, a
  replay record out of order or longer than 10,000 entries, more than 16
write ids or a repeated one, an undecodable or missing replay digest, base64 in
  write ids, replay digests or replay records that is padded or otherwise
  not the one canonical unpadded spelling, a counter past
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
- **Replay records inline or apart.** A write's `prekey_store_pickle` and
  `device_pickle` put the replay records inline; the `_without_replay`
  forms write only each record's `replay_len` and `replay_digest`, so
  their size is bounded by the prekeys held. A caller storing the records
  as rows writes each entry's `changes().replay_entry`, keeps
  `replay_entries()` (one `ReplayEntry { kem_key_id, tag }` each) for a
  full copy, and loads with `from_pickle_with_replay` /
  `unpickle_device_with_replay` (see "Replay rows" next). A pickle without
  its records refuses to load through `from_pickle` rather than load empty
  records. The rows to delete come back from the calls that erase a
  last-resort prekey: `ReusableKeys::erased_kem_prekeys` (rotate, retire)
  and `erase_expired_reusable_keys`'s `Some(id)`; rows a write left behind
  anyway come back at load (below).
- **Replay rows: which, not only how many.** Each last-resort prekey's
  pickle entry carries `replay_digest`, an order-independent digest of its
  record, checked on every load (inline or as rows) and updated entry by
  entry on accept. Loading with rows requires, per last-resort prekey,
  exactly `replay_len` distinct entries whose digest is the stored one;
  otherwise `Error::Inconsistent("replay entries: count")` or
  `("replay entries: digest")`. Before, a row replaced by a different tag
  (count unchanged) loaded, and the original message was accepted again
  (the reviewer's probe, now in `replay_records_can_be_kept_outside_the_pickle`).
  The digest is the sum modulo 2^256 of HKDF-SHA-256-Expand(K, tag), 32
  bytes (HMAC-SHA-256 under K: a pseudorandom function), over the
  entries, where K is HKDF-SHA-256-Extract with the salt
  `x.mlkem768 replay record digest` from the prekey's 64-byte seed (the
  bytes are a stored format: `the_replay_digest_is_pinned` fixes them for
  a fixed seed and entries, against an independent computation, and the
  label guard in `tests/labels.rs` scans private string constants too). Why
  this one: it is a set function (order-independent, one value however
  the rows are stored) and incremental (one HKDF expansion per accept,
  nothing proportional to the record). The key is secret, because the seed
  is only in the encrypted pickle; someone who can change the rows but not
  read the pickle knows no entry's term, so matching the digest after
  removing or swapping rows means guessing 256 bits. An unkeyed XOR or sum
  of SHA-256 values was rejected: with up to 10,000 entries the attacker
  chooses, XOR falls to linear algebra over GF(2) and a modular sum to the
  generalized-birthday attack, so rows could be swapped with the digest
  kept. A sorted hash is collision-resistant but must be recomputed over
  the whole record on every accept. Someone who can read the pickle holds
  the seeds and can rewrite the digest itself; no digest stored beside the
  rows can stop that, and none is claimed. K is derived from the seed with
  a label of its own, so it reveals nothing about the seed; it lives and
  dies with the seed. Rows naming a one-time prekey are
  `Error::Inconsistent("replay entries: one-time prekey")`. **Repair:**
  rows naming a prekey that is not in the pickle at all (a rotation erased
  it and the write did not delete its rows) are not an error: they are
  ignored and listed by `replay_rows_to_delete()`, and the next write
  deletes them; committing that write to memory empties the list (a write
  that lands without `commit` is settled by a reload, which finds no
  leftovers; deleting a row twice is harmless).
- **Secrets.** Seeds are held in `Box<Zeroizing<[u8; 64]>>` in the store
  and in the pickle, so they are erased on drop and a growing map moves a
  pointer, never the seed (`a_seed_lives_at_one_heap_address_while_the_map_grows`);
  they are read from serde straight into that box. `to_json` measures the
  JSON first and writes it into a buffer of exactly that size, erased on
  drop, so no reallocation leaves a copy. `Debug` on the store and both
  pickles shows counts only. What a caller's serializer or database does
  with the bytes is the caller's.
- **The session record** is stored as `SessionRecord::to_json` writes it
  (the same through serde): exactly its nine members, plus
  `kem_ciphertext` (base64 of `CT`) on the initiator's record until the
  session has decrypted a reply. Its `algorithm` member is its version;
  reading a record of another algorithm is `Error::WrongAlgorithm`, and an
  unknown member, a `kem_ciphertext` of other than 1,088 bytes or one on a
  responder's record is refused (`null` reads as absent).

### Accepting first messages

`create_inbound` takes the account and the store by shared reference and
changes nothing. It runs steps 9.2 to 9.10 in the same order as before:
every check runs before the tag, and the plaintext is only decrypted, not
released. Step 9.6's `FB` test removes the one-time key from a working copy
of the account, which is dropped. The result, `PendingInbound`, holds the
session, its record, the plaintext, and the delta step 11 must apply: the
one-time key and `FB`, the prekey id and `LR`, and the replay tag. It
holds no copy of the account or the store, and nothing in it can be
persisted or read.

**A write.** `PreparedBatch` is one write of the device's state: the
account and the store as they are in memory, with any number of first
messages folded in. `PreparedBatch::new(&account, &store)` captures the
state; `add(&store, pending)` reruns the state checks of 9.2 to 9.6 for one
exchange against that state *with the earlier exchanges of the batch
applied* (their spent one-time keys, erased seeds and new replay entries),
then folds in its step 11. So two copies of one first message in a batch
give one accept and one refusal (`Replay` for `LR` = 1, `UnknownKemPrekey`
for `LR` = 0), and a message whose one-time key an earlier message of the
batch spent is `UnknownOneTimeKey`. A refusal hands the pending value back
and leaves the batch as it was; it spends nothing. The batch exposes one
`base_generation()`, one `generation()` (base + 1), one set of pickles, and
one `BatchEntry` per accepted exchange (session, record, changes, and the
plaintext for the transaction). `PendingInbound::prepare` is the same thing
for one message: it returns a `PreparedInbound`, a batch of one.

**The generation counts writes.** The stored state carries the generation
of the write that stored it (0 means nothing stored yet).
`PrekeyStore::generation()` is the generation memory was loaded from or
last committed as. Changes in memory (new prekeys, rotations, publication,
the account's own new keys) do not move it; every write stores the next
one, under a compare-and-swap on the current one. A batch with no exchange
is how any other change is written.

**The caller's protocol**, once per sync (or per message), holding the
lock that section 9 requires, which excludes every other user of the same
stored state (threads, processes, tabs, copies):

1. Make the sync's other changes to the account and store first (new
   one-time keys, rotation), then `PreparedBatch::new(&account, &store)`.
   A change made after this makes the batch stale (step 4).
2. For each first message: `create_inbound(...)`, then
   `batch.add(&store, pending)`. A refusal of either spends nothing; go on
   with the next message.
3. For each entry, derive what the first message carries from
   `entry.plaintext_for_durable_write()` (for a room key: the inbound group
   session) into the same transaction. Do not hand it to the application,
   emit an event, share a key or reply (see "The plaintext before the
   commit").
4. Immediately before writing, `batch.is_current(&account, &store)`
   (mandatory). If it is false, do not write: `batch.into_pending()`, then
   start again from step 1 on the current state.
5. Write, in one transaction that succeeds only if the stored generation
   equals `base_generation()` (compare-and-swap) and stores
   `generation()`: `account_pickle(&account)`; the store pickle
   (`prekey_store_pickle_without_replay(&store)` plus each entry's
   `changes().replay_entry` row, or the full `prekey_store_pickle(&store)`);
   each entry's `session_pickle()` and `record()`; the state derived in
   step 3; and the deletion of any rows `store.replay_rows_to_delete()`
   names.
6. Then, by the outcome of the transaction:
   - **Committed:** `batch.commit(&mut account, &mut store)` applies the
     write to memory in place (memory then equals what was written) and
     returns each exchange's `Inbound` (session, record, plaintext). Only
     now may the application see anything.
   - **Refused by the compare-and-swap** (another writer moved the
     generation): nothing was written. Reload the stored state,
     `batch.into_pending()`, and fold the same pending values into a new
     batch (step 1). An exchange another writer accepted meanwhile is
     refused as a duplicate; its derived state was stored by that writer
     (or its keys were removed meanwhile; see "If the write fails").
   - **Failed, and known not to have written** (the transaction aborted
     before committing): the same as a refused compare-and-swap, or drop
     the batch: nothing was spent.
   - **Outcome unknown** (the write may or may not have landed): never
     `commit` on the old memory and never drop the value blindly. Reload,
     then `batch.recover(&reloaded_store)`: `Ok(inbound)` means the write
     landed (its derived state is stored; release to the application);
     `Err(pending)` means it is not there: fold the pending values into a
     new batch, which accepts them if the write did not land. A refusal
     (`Replay`, `UnknownKemPrekey`, `UnknownOneTimeKey`) means the message
     was accepted by some write, or its keys are gone (see "If the write
     fails").
   - **`commit` returned `Stale`** (memory changed between the write and
     the commit, or `commit` was given a reload rather than the memory the
     batch was made from): the same as an unknown outcome: reload,
     `recover`.

**The plaintext before the commit** (decision D-ACCEPT-ATOMIC, its
default). Section 9 releases the plaintext "to the caller only after that
commit succeeds". Read strictly, the room key a first message carries could
then only be stored in a second transaction, after the first committed, and
a crash between the two would lose it for good: the keys are spent, the
message is refused if it comes again, and the stored session cannot open
message 0 a second time (`MissingMessageKey(0)`). The crate reads "the
caller" as the application: the plaintext may enter the caller's storage
transaction, never the application, before the commit.
`plaintext_for_durable_write()` is that access, named narrowly: derive from
it only state written in the same transaction as this write's pickles; act
on nothing until the transaction committed and `commit` (or `recover`)
returned. If the transaction fails, what was derived goes with it. SPEC.md
section 16 records this reading as an open item the audit must accept.

**Crash behaviour**, at each point
(`the_room_key_is_stored_with_the_spent_keys_at_every_crash_point`, all
four `LR`/`FB` combinations):

- **Before the transaction commits:** nothing stored changed. The keys are
  unspent, no session and no derived state are stored, and the message, if
  it is delivered again, is accepted again. (Whether it is delivered again
  is the client's: it must not move its sync position past the message
  before the write.)
- **After the transaction committed, before `commit`:** the keys are spent,
  and the session, its record and the caller's derived state (the room key)
  are stored, all in the one transaction. Nothing is lost. The message, if
  delivered again, is refused as a duplicate. The plaintext itself is not
  recoverable later and need not be: what it carried is stored. What does
  not happen is the in-process release to the application, which learns of
  the room key from the store.
- **After `commit`:** the same as above.

**What `commit` can and cannot know.** `commit` sees memory only, so it
cannot know whether the write landed: a caller that ignores a failed
compare-and-swap and commits on its old memory gets the plaintext anyway
(`the_in_memory_commit_cannot_see_a_failed_write_and_recover_can`). What
it does check is that the memory is the very value the batch was made
from: each `PrekeyStore` in memory carries an instance number (a process
counter, never stored), and a batch records it. A reload of the stored
state is another instance, however alike, so `commit` on a reload is
`Stale` and pushes the caller to `recover`
(`a_commit_on_a_reloaded_store_is_refused`), and a batch made on one load
is `Stale` on another at every step
(`a_batch_is_tied_to_the_memory_it_was_made_from`). The account is
vodozemac's and carries no such number; it is checked by digest, and
`account_pickle` and the device pickles refuse an account that changed
after the batch was made
(`the_account_pickle_of_a_batch_is_refused_after_the_account_changed`).

**If the write fails** and the exchange is prepared again, a refusal
(`Replay`, `UnknownKemPrekey`, `UnknownOneTimeKey`) says the message cannot
be accepted now: either a write accepted it (and stored what it carried
in the same transaction), or *its keys are gone*. The second happens only
if this write did not land and, before the reload, another write removed
the one-time key or ML-KEM prekey the message names:
`remove_one_time_prekey`, two rotations of the reusable keys, or a
fallback key forgotten. Then the message is refused and its room key was
never stored, and the refusal alone does not tell the two apart. Under
the section 9 lock the reload follows the uncertain write at once, with no
write between, so this is rare; a client that wants certainty looks for
the session id in its session store.

**Recovery matches the write id.** Each batch draws a random 16-byte write
id, and the stored state keeps the ids of its last `WRITE_HISTORY` (16)
writes, oldest first: every write appends its own and drops the oldest
beyond 16. Loading, changes in memory, and other writes of any kind keep
the list; only the 16th later write drops an id. So `recover` recognises
its write even after other correct writers moved the generation
(`a_landed_write_is_recognised_after_other_writers_moved_the_generation`,
the reviewer's probe). The limit, stated: if more than 16 writes land
between an uncertain write and the reload, `recover` cannot tell "did not
land" from "landed too long ago" and returns the exchanges pending;
preparing them again refuses them (accepted, or their keys are gone, as
above); when the write did land, their derived state is in storage and
only the release to the application is missed.
Under the section 9 lock, a reload follows an uncertain write at once, so
16 intervening writes means the lock failed.

What `commit` is still for, after a landed write: it applies the write to
memory in place, which saves a reload, and it releases the plaintext to the
application. The earlier second path of `commit` (a reloaded store at
exactly `generation()` with a matching `last_accept`) protected the
plaintext, which is no longer at stake after a landed write; it was removed
and replaced by `recover`, which matches the id and nothing else, and does
not depend on the generation.

**Account changes need no report.** vodozemac 0.12.0's `Account` changes
through `generate_one_time_keys`, `generate_fallback_key`,
`forget_fallback_key`, `mark_keys_as_published`, `remove_one_time_key`
(`low-level-api`) and `create_inbound_session` (which removes the one-time
key; this crate never calls it, section 12). `create_outbound_session` and
`sign` take it by shared reference. The previous version asked the caller
to call `record_account_change()` after each such change, so that the
generation moved; a caller that forgot could have the change overwritten by
another process's accept (one-time keys already uploaded lost, vodozemac's
key-id counter rolled back, a forgotten fallback key back). Two ways out
were considered and not taken. A type owning the account would have to
replace matrix-sdk-crypto's own `olm::Account`, which holds the vodozemac
account (`inner: Box<vodozemac::olm::Account>`) and changes it directly
(`olm/account.rs` lines 529, 642, 711 and 1130 at the pinned commit): far
more upstream change than the containment budget allows. Verifying the
account digest at every pickle and refusing (`UnrecordedAccountChange`)
would turn a forgotten report into an error, but would still depend on the
report. Instead the generation moves with every write and with nothing
else: a write carries the account as it is in memory, whatever changed it,
and always stores the next generation, so another process's write prepared
from the older state fails its compare-and-swap
(`account_changes_from_another_process_survive_an_accept`, the reviewer's
two-process probe: the uploaded keys survive, the accept is retried and
succeeds). `record_account_change` is gone. The rule left is one that the
type system cannot enforce from here: **every write of the account goes
through a `PreparedBatch`**. A write of the account made any other way
keeps the stored generation, and the next writer's compare-and-swap cannot
see it. The client's own account write (matrix-sdk-crypto's
`save_pending_changes`, which writes `CORE/account`) must take its account
and store from a batch (S3.5); its `PickledAccount` wraps vodozemac's
`AccountPickle` with fields of its own and is built from `account_pickle()`.

**What the in-memory check covers, and what it does not.** `is_current`
and `commit` see this process's memory only: the generation, the store's
in-memory changes since the last load or commit, and a digest of the
account's pickle (the account is vodozemac's and cannot count its own
changes). They catch a race lost inside one process. They cannot protect
the stored state from a second process or a second copy of the device,
each of which passes the check against its own memory. That protection is
the caller's: the lock across processes and the compare-and-swap in step 5.
`two_exchanges_from_one_stored_state_in_two_processes_are_each_accepted_once`
and `a_batch_beside_a_concurrent_writer_loses_nothing` run this with a
compare-and-swap "disk". Two different messages accepted from one state,
with the second write landing last, cannot happen under this order: the
second `is_current` is false, its pickles can no longer be had (`Stale`),
and its compare-and-swap fails
(`two_exchanges_from_one_state_in_one_process_are_each_accepted_once`).

**Why a generation and not a digest.** An earlier version compared a
SHA-256 of the whole serialized account and store, replay records
included. That costs time in proportion to a record a sender can grow (up
to 2 × 10,000 entries), and it is no use as a stored compare-and-swap
value. The generation is one integer, stored in the pickle.

**What a write costs:**

- `create_inbound`: one account pickle round trip (the `FB` test), a hash
  lookup in the replay record, and the handshake itself.
- `PreparedBatch::new` (and `prepare`): one account pickle round trip (the
  account after step 11), one serialization of the account's pickle for
  `fallback_keys` and one for the digest.
- `add`: hash lookups in the replay record and the batch's own additions,
  one one-time key removal, and for `LR` = 1 one HKDF expansion (the
  replay digest's term).
- `is_current` and `commit`: one serialization of the account's pickle;
  `commit` then applies the delta in place.
- Writing: the bounded pickle (a copy of the prekeys' seeds) and one replay
  row per `LR` = 1 exchange. The full `prekey_store_pickle(&store)` copies
  and sorts the replay records (up to 2 × 10,000 × 32 bytes); a caller
  that writes it pays that per write.
- Loading with the replay records: one HKDF expansion per entry, to check
  the digest.

All of this is bounded by the device's own key counts (vodozemac keeps at
most 5,000 one-time keys; the store holds what the device generated) and,
per write, by the number of exchanges in the batch; none of the per-write
work grows with the replay records except the full pickle, which the
caller chooses. Nothing is measured or budgeted; first messages are rare
compared with normal messages, which do not pass through here.

### Later messages on a session accepted in the same batch

A sender that writes twice before any reply sends two pre-key messages on
one session: message 1 carries the same session id, base key, ML-KEM
prekey id and KEM ciphertext as message 0. Against the state in memory,
`create_inbound` accepts message 1 as a first message in its own right.
Once message 0 is in a batch, `add` refuses message 1 (outside a batch it
would be `UnknownKemPrekey` for `LR` = 0 or `Replay` for `LR` = 1, as for
any copy), and that is right as replay logic, but message 1 is a real
message. So when the refusal would be `Replay`, `UnknownKemPrekey` or
`UnknownOneTimeKey` and the message's session id is that of an entry
already in this batch, `add` returns
`Error::SessionPendingInBatch { session_id }` instead, and the batch is
unchanged.

The SDK integration must hold such a message until the batch is
committed, then decrypt it on that entry's session (`Inbound::session`
after `commit`, or the stored session): a second decrypt pass after the
write. A second copy of message 0 gets the same error; decrypting it on
the session then fails as an ordinary duplicate would. Nothing about the
message is trusted from the error: decrypting on the session
authenticates it
(`a_later_message_on_a_session_in_the_batch_is_named_and_opens_after_the_commit`,
all four `LR`/`FB` combinations).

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
in-flight exchanges to the retired keys. For the SDK integration this
means turning off matrix-sdk-crypto's own rotation
(`generate_fallback_key_if_needed`, driven by the home's unused-fallback
count) and routing it through the store.

**A home can force rotation.** The home reports which fallback kinds are
unused; reporting the reusable keys used makes `mark_reusable_keys_used`
right and `rotation_due` answer `Used`. A home that does this twice within
14 days makes the device rotate twice, and the second rotation erases the
oldest pair at once (below): exchanges in flight to it are refused and
their senders start again. That is an availability attack only, in the
same class as a home withholding or exhausting classical Olm keys; it
spends no secret and accepts nothing it should not.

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

- **Shipped**: `cargo build`. The WebAssembly test surface needs the
  `wasm` feature (`wasm-pack build --target web -- --features wasm`); no
  known-answer entry point is compiled in, and
  `wasm-tests/surface.test.mjs` checks the exact export list. Without
  `wasm`, a wasm32 build carries none of this crate's exports
  (`wasm-tests/exports.mjs`), which is how a crate linking this one gets
  it.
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
   features, on the library natively, and for wasm32 without features, with
   `wasm`, and with `wasm` and `kat`;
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
   positive and negative handshake vectors; then builds the library for
   wasm32 without and with `wasm` and checks the module carries none, and
   then some, of this crate's exports;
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
| A repeat of an accepted first message | 9.4, 9.5, 9.6 | `replay_with_one_time_keys_of_both_kinds_is_refused_at_9_4`, `replay_with_a_one_time_prekey_and_the_fallback_key_is_refused_at_9_4` (`UnknownKemPrekey`), `replay_with_the_last_resort_prekey_and_a_one_time_key_is_refused_at_9_5_and_9_6`, `replay_with_both_reusable_keys_is_refused_at_9_5_by_the_record` (`Replay`); wasm "replays". Two accepts of one message from one state: `the_same_message_prepared_twice_from_one_state_commits_once` (`Stale`, then a duplicate when prepared again); two different messages from one state, in one process and in two: `two_exchanges_from_one_state_in_one_process_are_each_accepted_once`, `two_exchanges_from_one_stored_state_in_two_processes_are_each_accepted_once`; in one batch: `two_copies_of_one_message_in_a_batch_give_one_accept_and_one_refusal`; wasm "two phases". After a restore from the committed state: `the_room_key_is_stored_with_the_spent_keys_at_every_crash_point`, `a_store_mid_life_round_trips_exactly` |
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
| Nothing spent until committed; the plaintext to the application only after the commit, to the write's own transaction before it; a failed write spends nothing; every crash point; an unknown write outcome settled by the write id; several first messages in one write | 9 | `tests/two_phase.rs`; wasm "two phases"; `surface.test.mjs` (`PqPendingInbound` has no plaintext accessor) |
| Seeds, replay records (inline or as rows, bound by their digest), the generation, the write history and the fallback pairing persisted; unknown versions, malformed, out-of-range or foreign pickles refused, and none panics; leftover rows reported, not refused; a moved fallback key loads and asks for retirement | 11, 13 | `tests/persistence.rs` |
| No secret in `Debug` output | 13 | `src/lib.rs` `debug_output_carries_no_secret` (store and both pickles), `a_seed_lives_at_one_heap_address_while_the_map_grows` |
| Olm message version 4 (full tag) | 2 | `tests/handshake.rs` `round_trip_ratchet_and_records` |
| Labels free of product names | — | `tests/labels.rs` (wire names, every string literal and string constant in `src/`, and the member names of the stored pickles and record) |

## What the crate does not do (station S3)

These are the client crypto layer's, and the crate cannot enforce them:

- **Section 9's lock and the durable transaction itself.** The crate gives
  each write as pickles, the generation to compare-and-swap on, the
  in-memory check, the plaintext for the transaction, and the write id to
  recover by; it releases the plaintext to the application only on
  `commit` or `recover`. Writing the pickles, the sessions and records and
  the derived room keys in one transaction, routing every write of the
  account through a `PreparedBatch`, keeping the plaintext from the
  application until the commit, the lock across processes and tabs, and
  the compare-and-swap on the stored generation are the client store's
  ("Accepting first messages").
- **Routing every fallback-key change through `PrekeyStore`**, and
  switching off the client library's own fallback-key rotation
  (`maintenance` does the routing; the patch series in
  `packages/matrix-crypto/` calls it and switches the other off).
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
  reports counts), uploads what they make, marks it published, and detects
  a restore. `maintenance::on_report` takes what the home reported and
  calls `mark_reusable_keys_used` when it shows a reusable key claimed;
  the clock and the restore detection stay the client's.
- **Section 12 in the client**: refusing classical Olm, key backup,
  dehydrated devices, and room keys outside rooms with the room algorithm.
- Not telling a sender which step failed (section 10).

## Hygiene

- No `unsafe` (`unsafe_code = "forbid"`).
- Secrets are erased on drop: prekey seeds (in the store and its pickles,
  each at one heap address), encapsulation randomness, the ratchet seed,
  the shared secret, the HKDF input and output, root and chain keys, the
  held-back plaintext and the copy `plaintext_for_durable_write` hands out
  (`zeroize`); X25519 results and keys, including the
  working copies of the account, are erased by vodozemac, the
  decapsulation key by ml-kem. HKDF's internal key, stack copies inside the
  libraries, and serde_json's small formatting buffers were not inspected.
- The replay digest's key is held in `hkdf`'s HMAC state, which is not
  zeroized, while a record is checked or an entry added. Acceptable: it is
  a one-way function of the seed (HKDF-Extract under its own label), so
  it reveals nothing about the seed or the session keys, and it only lets
  its holder forge that prekey's replay digest, which anyone who can read
  the seed in the same memory could do anyway.
- No panic on attacker-controlled input or a malformed pickle: parsing
  returns `Error` (`mutated_pickles_never_panic` replaces every scalar of a
  stored pickle with awkward values and runs every operation); the two
  `unreachable!` are HKDF asked for 64 and 32 bytes, which cannot fail. Counters
  use checked arithmetic and refuse with `Error::Exhausted` at 2^53 − 1.
- Randomness: the read path (`fallback_keys`, `check_consistency`,
  loading a pickle) draws none. The crate's own draws go through
  `getrandom` and fail as `Error::Random`: prekey seeds and ids, each
  write's 16-byte id, and the initiator's `m` and first ratchet
  seed. vodozemac's own generation panics if the system's random source
  fails: `generate_fallback_key` in `rotate_reusable_keys` and
  `retire_after_restore`, `Account::new`, the client's one-time keys, the
  initiator's base key, and an Olm session's next ratchet key. That
  surface is vodozemac's and is not reached from the read path.
- `Debug` on `PrekeyStore`, `PrekeyStorePickle`, `DevicePickle`,
  `KemPrekey`, `Outbound`, `PendingInbound`, `PreparedBatch`, `BatchEntry`,
  `PreparedInbound` and `Inbound` shows public values only.
- Constant-time comparison: the tag is checked by vodozemac; the replay
  record compares SHA-256 values of public data. The specification asks for
  no other comparison of secrets.
- The responder takes `LR` from its own prekey store and `FB` from its
  own account, never from the message, and recomputes the encapsulation
  key from the seed.
