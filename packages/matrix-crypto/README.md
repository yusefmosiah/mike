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
records), S3.3 (prekeys), S3.4 (the initiator) and S3.5 (the responder and
the single write) of `docs/reports/mission-21-s3-sizing-2026-12-11.md`, and
nothing after them. **A build with `x-hybrid-olm` on is not a working client
and not a safe one. Use it in tests only.** With the feature on, two builds of
this series set up hybrid sessions with each other and exchange to-device
messages and room keys on them, but nothing classical is refused yet (S3.6),
it encrypts and decrypts nothing in a room under the hybrid room algorithm,
and neither binding exposes what an application needs (S3.7, S3.8).

**Upstream's own tests run on hybrid sessions.** With the feature on,
upstream's test helpers set up hybrid sessions (S3.5), and all but 2 of
`matrix-sdk-crypto`'s unit tests pass (3 with the bindings' feature set).
Those fail by design, each pinned in `verify.sh` to its cause and paired with
the series test that covers what it meant to check (see "The series'
tests"). All of them pass with the feature off.

What the responder does now (S3.5):

- A first message (`x.olm-mlkem768.v3` pre-key message) is accepted as
  section 9 of `packages/pqolm/SPEC.md` says: the content must name our own
  identity key; the sender's one device with that key is looked up in the
  store (9.1); `pqolm` verifies the device and accepts it
  (`hybrid_olm_glue::responder::initiator_device`, then the account's
  `PrekeyStore` through the glue's `Prekeys::accept`).
- **A first message not accepted yet** is not refused: one from a device
  the store does not know yet (9.1), or one that arrives while the kept
  events are full (below). It is held in memory
  (`hybrid_olm_glue::responder::Held`), and the sender's devices are
  queried. The hold is bounded per user, per server name and in all: at
  most 256 messages and 1 MiB per user, 512 and 4 MiB per server, 1,024
  and 8 MiB in all (bytes are the held events' JSON), each for 60 seconds.
  "Per user", not per device, in the code and here: the device key is the
  sender's to name before the device is known. The per-user count lets a
  new device's first burst through, one room key per room it shares with
  us (a pre-key message with `x.kem` is about 3 KB): a user in up to 256
  encrypted rooms with us, within the 1 MiB that is the real bound. Past a
  bound, the newest message of the user holding the most (by count, or by
  bytes when a byte bound is exceeded) among those that bound covers goes:
  a user flooding the hold loses its own messages first, and once users
  hold as many, they lose alike. A dropped or expired message comes out
  undecryptable; nothing of it was spent, so its sender's next message, on
  a new session, works. The 60 seconds are by the wall clock: a clock set
  back lengthens a hold (within the bounds), one set forward ends it at
  once. A user's devices are asked for once while any message of theirs is
  held, whatever device keys their messages name (the marks of one user
  coalesce into one `/keys/query`). A held message is processed again only
  once the store has a device with its sender key (the user's devices were
  refreshed), and reported at expiry
  otherwise. A retry, expiry or drop takes effect only when the write of
  the pass that saw it committed (`Held::due` reads, `Held::settle`
  applies after the commit); a pass whose write is refused leaves the hold
  as it was.
- Every refusal looks the same from outside: the event comes out as
  undecryptable, nothing is sent back, nothing is spent, and no session is
  made.
- **One write per sync.** Every first message a sync accepts is folded into
  the account's one prepared write (`pqolm::PreparedBatch`). The sync's
  `Changes` carry the account (`Changes::account`), and each store writes
  it in the same transaction as the new sessions, their room keys and
  everything else: the memory store under its locks, SQLite in one
  `BEGIN IMMEDIATE` transaction, IndexedDB in one `readwrite` transaction.
  There is no schema change.
- **Compare-and-swap.** Inside that transaction each store reads the head
  of the stored account's prekey pickle and refuses the whole write unless
  it follows it (`hybrid_olm_glue::responder::check_generation`, through
  `pqolm::PrekeyStorePickle::follows`): the write stores exactly the next
  generation and was prepared from the state whose last write the store
  names. A copy whose counter started again from an older state, or a
  process that slept through other writes, is refused even at the right
  generation number. A write that was refused or whose outcome is unknown
  is checked against the reloaded store by its id
  (`pqolm::PrekeyStore::holds_write`): if it landed, the sync goes on; if
  not, the cached account and sessions are dropped, and the sync is
  processed again, up to 3 times in all; after that the error is
  returned. After a refused write, each sync start reads the stored
  account and, if another writer moved its generation, starts from the
  stored one instead of the cached one.
- **Nothing a first message carries is lost once its session is stored.**
  What a first message carries besides the room key stored with it (under
  `packages/pqolm/SPEC.md` section 16, "The plaintext in the storage
  transaction", and the note after it), and the later events of the same
  sender in that sync (more pre-key messages on the session it opened,
  `SessionPendingInBatch`, or anything else from that sender), are kept in
  the account's pickle (`PickledAccount::hybrid_kept`,
  `hybrid_olm_glue::prekeys::Kept`) and so are stored by the sync's own
  write, with the sessions, under its compare-and-swap. After it
  committed, each kept first message is handled in a save of its own
  (without the account: nothing can refuse it) that also stores a mark
  that it was handled (`Pending::handled_mark`: its message hash under
  another sender name), and is released in its place among the sync's
  events; the later events kept after it are then processed in a second
  pass, in the order they arrived. The released ones are forgotten in one
  write of the account.

  So the events of one sender come out, and are handled, in the order
  they arrived; other senders' events are not held back, so the order
  across senders can change: arrival `p0 a p1 b p2 c p3`, where `a` is a
  first message and `b`, `c` and `p2` come from its sender, comes out as
  `p0 a p1 p3 b p2 c` (series test
  `test_a_senders_events_come_out_in_the_order_they_arrived`).

  A process releases a kept message once: it remembers in memory what it
  released until the forget lands (`Held::to_release`, `attempted`,
  `unforgotten`). A refused forget is logged and tried again at the next
  sync's start; the sync itself succeeds. A kept message whose handling
  fails (its save fails) is tried again at the next sync's start; after
  3 failed attempts in one process, or at a failure once it is over 24
  hours old (it is kept with its time, so this holds across restarts), it
  is released as undecryptable and forgotten, so one bad message never
  stops the syncs (`KEPT_TRIES`, `KEPT_GIVE_UP_SECS`).

  What is kept is bounded (`KEPT_MAX`): 32 events and 512 KiB (each event
  as received, plus a first message's plaintext). Every write of the
  account rewrites them, so they stay small. While they are full, no
  further first message is accepted: it is held as above, nothing spent,
  and accepted by the next sync, once they were handled. A later event of
  a sender that would be kept is then processed at once instead, out of
  its sender's order. One first message can pass the byte bound by its own
  size.

  At each crash point:
  - before the sync's write lands: nothing is stored; the redelivered sync
    accepts the first message again;
  - after the sync's write, before a content is handled: the next sync
    start handles and releases it first;
  - after it was handled and saved, before it was forgotten: the next
    start releases it to the application again, without handling it again
    (its mark is stored): the verification and gossip machines and the
    stores see it once;
  - another writer between the two writes: the forget is refused, and
    tried again by the next sync; the same sync returned the events, once;
  - every forget refused: each is released once by this process, every
    sync succeeds, and what was kept stays stored until a forget lands.

  Nothing a first message carries is released, gossiped or verified before
  its write landed. (Events on sessions that already existed are handled
  as upstream handles them: in memory during the sync, released after its
  write. When a write is refused and the sync processed again, those are
  handled a second time, as upstream would on a redelivered sync.)
- **Sessions enter the cache only once stored.** A new session is added to
  the sessions cache after the store's save returned; a refused write
  leaves the cache without it.
- **Prekeys dropped by a build without the feature are replaced at once.**
  Once an account with prekeys was saved, the store keeps a mark in a
  custom value (`x-hybrid-olm.prekeys`, in each store's own key-value
  slot: no schema change). A build without the feature rewrites the
  account without its prekeys, and without what it kept (`hybrid_kept`),
  but leaves the mark. An account loaded with no prekeys gets new ones at
  the load, as an account new to them does: 50 one-time prekeys and a new
  reusable pair, saved at once and sent with the first upload. Where the
  mark is set the loss is certain, and it is logged. The old one-time
  prekeys on the homeserver cannot be withdrawn (no request removes
  uploaded one-time keys), so up to 50 first messages to them are refused
  (undecryptable, nothing spent on our side) until senders have used them
  up; the old reusable one is replaced by the upload. The mark is written
  after the account's first save, in a write of its own: a crash between a
  brand-new account's first save and the mark, then a downgrade, goes
  unlogged (the keys are replaced all the same). A restore of the whole
  store restores the mark with it, so the mark cannot tell that case: the
  compare-and-swap's lineage refuses a restored copy's writes against a
  newer stored state, and a restored device still needs
  `hybrid_retire_after_restore`. Tested with real builds of both kinds on
  one store (`offon`, "The series' tests").
- Normal hybrid messages open only hybrid sessions whose record names their
  sender; classical messages never open a hybrid session.
- A stored session whose hybrid record does not match it is skipped with a
  warning when loading (`Session::from_stored`, in all three stores), and
  refused when saving.
- The second claim of a pair is handed out once, and `get_missing_sessions`
  returns a pending one before anything else (see open item 21).

What the initiator does now (S3.4):

- A device whose signed keys list `x.olm-mlkem768.v3` counts as able to
  receive Olm. When it has no session with a hybrid record, it gets two key
  claims: a `signed_curve25519` claim, in the request
  `get_missing_sessions` returns (beside any classical claims), and an
  `x.mlkem768` claim, handed out by `OlmMachine::outgoing_requests()` as an
  ordinary key-claim request. The two answers are paired per device in
  either order (see "The two claims" below). Every route that asks for a
  claim (a missing session, a wedged one, a key or secret request we could
  not serve) goes through the same pair of claims, with upstream's
  failure back-off; none ever asks for a Curve25519 key alone for such a
  device.
- The session is made only by `pqolm`: the device keys, both claimed
  objects and their signatures are checked by the crate, then
  `pqolm::create_outbound`. A refusal makes no session and marks the device
  failed with upstream's back-off (`SessionCreationError::Hybrid`).
- The SDK `Session` carries its `pqolm::SessionRecord`, which now keeps the
  KEM ciphertext `CT` until the session has decrypted a reply, across
  restarts (it is pickled with the session).
- `Session::encrypt` on a hybrid session sends `x.olm-mlkem768.v3` content
  through `pqolm::event::encrypt`, with `x.kem` on every pre-key message and
  on none after a reply.
- A device that lists the hybrid algorithm is sent to only on a session with
  a hybrid record: a classical session with it is never chosen, and does not
  count as its session. Nor does a hybrid session that could not send (an
  initiator's session that lost `CT` before any reply, which only corrupt or
  foreign state can show): it is replaced.

**It is still a classical client toward everything else, and nothing
classical is refused yet:**

- It lists only the hybrid algorithms in its device keys. That stops only
  peers that check the list; it does not stop this build.
- It uploads and replenishes ML-KEM one-time prekeys and a last-resort
  prekey, and makes and retires the Curve25519 fallback key only together
  with it.
- It still uploads Curve25519 one-time keys and accepts a new classical Olm
  pre-key message from anyone who claims one, storing the stock room keys
  that arrive in it.
- It still claims a classical one-time key from, and starts a new classical
  Olm session with, any peer whose device keys list classical Olm and not
  the hybrid algorithm.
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

- **S3.6 refusals and trust:** classical Olm in and out, backup, dehydrated
  devices, key imports and history bundles, stock room algorithm; room keys
  of a hybrid room only over sessions carrying a hybrid record; forced
  identity-based sharing and the responder trust gate; negative tests for
  `packages/pqolm/SPEC.md` sections 10 and 12.
- **S3.7, S3.8 the bindings:** their surface, a Web Locks lock for the
  browser binding, and the bindings' callers (open item 21).

### Rules for anyone building with the feature

- **Never open a store written by a feature-on build with a feature-off (or
  older) build.** That build ignores the session record, re-saves the session
  without it, and from then on the hybrid session is reported as classical.
  It also drops the account's prekeys and what the account kept
  (`hybrid_kept`: first messages' contents not yet handled are lost); a
  feature-on build that opens the store again replaces the prekeys at once
  (see above), but the sessions' records and the kept contents are lost.
- **Do not advance the sync token past a failed `receive_sync_changes`.**
  "Nothing lost on error" assumes the client hands the same to-device
  events in again after an error, as `matrix-sdk` does. A caller in S3.7 or
  S3.8 that moves its token on regardless loses what the failed sync held.
- **Handlers may see a kept event twice, in these cases only.** The
  application can be handed one of the events a first message carries
  (anything but its room key) a second time after a restart (the process
  stopped after it was handled and saved, before it was forgotten), or
  from a second process on the same store. The SDK's own handling (the
  verification and gossip machines, the stores) happens once per store,
  except when the save of that handling fails and is tried again (at most
  3 times in one process, the machines seeing it at each attempt), and
  when two processes on one store both start after a crash and handle it
  before either saved its mark (open item 35). Make handlers of such
  events idempotent.
- **Call `get_missing_sessions` until it returns `None` before every room
  key share and before serving key requests** (S3.7, S3.8 callers): a new
  hybrid device needs both claims of its pair before it has a session (open
  item 21).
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
  wait holds back. Surface it, to the user or the logs. The bindings
  expose neither yet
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
| sdk 0005 crypto: keep the hybrid session record with an Olm session | 63 | `Session::hybrid_record()` and `PickledSession::hybrid_record` (optional, serde-defaulted, skipped when absent); `Session::algorithm()` comes from the record; a record that does not match its session refuses to load; sending on a session with a record is refused before the ratchet moves (until 0010) |
| sdk 0006 crypto: name room events under the hybrid room algorithm, fail closed | 48 | `RoomEventEncryptionScheme::XMegolmV1AesSha2OlmMlkem768` (Megolm v1 content under its own name). No group session is created for the hybrid room algorithm (as upstream) and room settings refuse it; its events never decrypt, their key is reported unavailable and is never requested |
| sdk 0007 crypto: hybrid prekeys: upload, counts and rotation through the prekey store | 382 | `Account` owns a `pqolm::PrekeyStore`, pickled inside `PickledAccount` (`hybrid_prekeys`, optional). New accounts make 50 ML-KEM one-time prekeys and the first reusable pair, and an account loaded without a store gets the same; `keys_for_upload` adds the crate's signed objects (or uploads nothing if it cannot); `mark_keys_as_published` marks them; `update_key_counts` reads the `x.mlkem768` count (absent from a key upload response: 0) and the unused fallback kinds, and makes nothing of any kind while any key waits for upload; the fallback key is made and retired only with the last-resort prekey (upstream's timer is off and its test ignored). `hybrid_retire_after_restore` and `hybrid_prekey_health` on `Account` and `OlmMachine`; `StoreTransaction::commit` prepares the crate's write once per save. Nothing added panics |
| sdk 0008 crypto: refuse dehydrated devices with the hybrid set-up | 26 | `DehydratedDevices::create`, `rehydrate` and `DehydratedDevice::keys_for_upload` return `DehydrationError::HybridOlm` first; the FFI maps it to its store error. Upstream's four dehydration tests are ignored with the feature on |
| sdk 0009 crypto: keep the hybrid prekeys' account code in the series' glue crate | 285 (counter −197) | The account's prekey store, prepared write and upkeep state become one `hybrid_olm_glue::Prekeys` (in `glue/`, outside the upstream tree), which does the work 0007's delegating `impl Account` block did; `Account` keeps its public methods as one-line delegations. Adds the glue crate as a path dependency behind `x-hybrid-olm` |
| sdk 0010 crypto: send on hybrid sessions, with x.kem until a reply | 62 | `Session::encrypt` on a session with a record sends through `pqolm::event::encrypt` (replacing 0005's refusal); `decrypt` forgets `CT` once a reply is in; `OlmError::Hybrid`; `Device`'s session choice (`get_most_recent_session`, through `session_manager/hybrid.rs`'s `most_recent`) skips a session without a record for a device that lists the hybrid algorithm, and a hybrid session whose record cannot send (`pqolm::SessionRecord::can_send`) |
| sdk 0011 crypto: claim both keys of a hybrid device and create its session | 163 | The pairing is `hybrid_olm_glue::claims` (outside the tree); upstream keeps the call sites. `SessionManager::get_missing_sessions` counts a device as missing a session by 0010's rule, routes every device that lists the hybrid algorithm (including upstream's re-claim set) to the two claims with the usual back-off, and starts the pairs; the gossip machine's own claim leaves such devices out; `receive_keys_claim_response` hands both answers to the pairing; a pair that times out marks its device failed; `OlmMachine::outgoing_requests` adds the second claims; `DeviceData::supports_olm` is true for such a device; `Account::create_outbound_session` makes its session through `hybrid_olm_glue::create_outbound`; `SessionCreationError::Hybrid` |
| sdk 0012 crypto: hand each hybrid pair's second claim out once | 8 | `get_missing_sessions` returns a pending second claim (`hybrid_olm_glue::claims::Claims::next_request`) before anything else; `outgoing_requests` hands out the rest, once |
| sdk 0013 crypto, stores: accept hybrid first messages in one write per sync | 632 | The responder (`Account::decrypt_hybrid`, `hybrid_accept`), the hold for unknown devices and the in-order release after the commit (`OlmMachine::hybrid_held_events`, `hybrid_hold`, `hybrid_commit`), `Changes::account` and the generation check inside each store's transaction (memory, SQLite, IndexedDB), the reload after a write that did not land, `Account::deep_clone` as an in-memory copy, `Session::from_stored` and the save-time record check, `OlmError::HybridUnknownDevice`; classical messages skip hybrid sessions. Upstream's store integration test reloads the account after its first save (one line) |
| sdk 0014 crypto: test helpers set up hybrid sessions with the feature on | 110 | `build_session_for_pair`, `create_session`, `get_prepared_machine_test_helper` and `Account::create_session_for_test_helper` claim a hybrid pair and set up a hybrid session; `encrypt_plaintext` builds whichever content a session sends; two upstream tests take it |
| sdk 0015 crypto, stores: keep a first message's contents until its write committed | 600 | What a first message carries and the later events of its write ride in the account's pickle (`PickledAccount::hybrid_kept`) and are handled after the write, then forgotten (`OlmMachine::hybrid_release`); the hold bounded, asked once, retried on a stored device, changed on commit (`hybrid_start`, `hybrid_hold`, `hybrid_commit`); up to 3 passes, with a reload of a moved account; the lineage compare-and-swap in the three stores; the prekeys' mark (set and read where every machine is opened, `OlmMachine::from_builder`); sessions cached once stored. Moves the test helpers' prekey pairing and the session record check into the glue (`hybrid_olm_glue::testing`, `record_fits`) and trims 0013's and 0014's code: the counter goes from 1,320 to 1,358 |
| wasm 0001 build against the sibling patched matrix-rust-sdk checkout | 8 | `[patch]` to `../matrix-rust-sdk` |
| wasm 0002 forward the x-hybrid-olm feature | 3 | |
| wasm 0003 libolm migration: migrated sessions carry no hybrid record | 3 | Compiles against the new `PickledSession` field |
| wasm 0004 libolm migration: migrated accounts carry no hybrid prekeys | 3 | Compiles against the new `PickledAccount` field |
| sdk 0016 crypto: release a kept first message once, and bound what is kept and held | 220 (counter ±0) | A kept content is handled in a save of its own with a handled mark (`OlmMessageHash` under another sender name) and released once per process (`Held::to_release`, `attempted`, `unforgotten`); a failing one is given up as undecryptable; a refused forget no longer fails the sync. `Account::hybrid_accept` holds a first message while the kept events are full (`Prekeys::kept_full`; `OlmError::HybridUnknownDevice` becomes `HybridNotYet`); a sender's later events of a sync are kept after a kept one (`hybrid_keep`, the glue's `Pass`); the hold asks once per user; a store whose prekeys a build without the feature dropped gets new ones at the load (no restore state). Moves the restore, the pass state and the release bookkeeping into the glue and trims 0015's code: the counter stays at 1,358 |
| wasm 0005 libolm migration: migrated accounts keep nothing beside their prekeys | 2 | Compiles against `PickledAccount::hybrid_kept` |

Lines are added plus removed inside upstream files. Every name comes from the
`pqolm` constants (`ALGORITHM`, `ROOM_ALGORITHM`, `KEM_CONTENT_FIELD`,
`KEM_CIPHERTEXT_LEN`); the crate's own `EventEncryptionAlgorithm` keeps no
new variant, because its names must be string literals, so the hybrid names
are matched as custom values.

### The two claims

A `/keys/claim` request names one algorithm per device, and a session needs
a Curve25519 key and an ML-KEM prekey of the same device, so there are two
requests. Both travel through the existing request API, so no binding and no
caller changes:

- The first claim is the request `get_missing_sessions` returns, with
  `signed_curve25519` for each hybrid device beside the classical devices.
- The second claim, `x.mlkem768` for the same devices, is queued and handed
  out by `outgoing_requests()` until it is answered or no pair waits for it.
  `mark_request_as_sent` already sends every key-claim answer to the session
  manager.

The pairing is `hybrid_olm_glue::claims` (`glue/src/claims.rs`), a state
machine with no upstream type in it, tested on its own with the clock passed
in; upstream keeps the call sites. Each device gets a pair recording the two
request ids it was claimed with.
An answer counts for a device only if its request id is one of that pair's,
and the first answer to each half stands (a repeat is logged and ignored).
When both halves are in, the two objects go together to
`create_outbound_session`; nothing is made from one half. Every device of a
hybrid claim, and every device with a pair, is taken out of the answer
before upstream's classical handling sees it, so a hybrid device's key is
never read as a classical claim, even when the answer is replayed after its
pair is gone (claim ids are remembered for twice `PAIR_TIMEOUT`, four
minutes). An answer that no claim asked for is handed on as upstream hands
one on, and a hybrid device in it gets a session only if it holds both of
the device's objects, which pass the same checks as answers to our claims.

Failures:

- A device left out of the first answer is marked failed by upstream's own
  handling, and its pair dropped; the second claim is withdrawn if no other
  pair waits for it.
- A device left out of the second answer is marked failed (unless its
  server is in the answer's `failures`, which upstream already backs off)
  and its pair dropped. The prekey the other answer spent on the homeserver
  is lost.
- A refusal by `pqolm` makes no session and marks the device failed.
- A new `get_missing_sessions` call supersedes every pair whose first claim
  was never answered, as upstream supersedes its own request (only one is
  in flight), so a lost first request wedges nothing. A pair that has its
  first answer keeps its device out of new claims until its second answer,
  for at most two minutes (`PAIR_TIMEOUT`); if it times out, the device is
  marked failed, so it is claimed again only at upstream's back-off.

Every place that builds a `/keys/claim` request, and why none asks for a
Curve25519 key alone for a device that lists the hybrid algorithm:

- `SessionManager::get_missing_sessions` (`session_manager/sessions.rs`):
  every such device the store knows, whether it was found missing a session
  or queued for a claim (upstream's `users_for_key_claim`, filled when a
  session looks wedged or a key or secret request cannot be served), is
  taken out of the request (`session_manager/hybrid.rs`'s `take`) and put
  back only if not backed off (failed device or server, or a pair waiting
  for its second answer), each one put back starting a pair. A wedged
  device is claimed even though it has a session, and the new session
  replaces the old one.
- `GossipMachine::outgoing_to_device_requests` (`gossiping/machine.rs`):
  upstream's own claim for the queued devices, rebuilt on every
  `outgoing_requests()` call and ignoring back-off. Such devices are taken
  out of it; `get_missing_sessions` claims them.
- `hybrid_olm_glue::claims::Claims::begin`: the second claim, `x.mlkem768`
  only, always paired with a first claim.
- A device the store does not know cannot be told apart, and gets
  upstream's claim; if it turns out to list the hybrid algorithm when the
  answer comes, `create_outbound_session` refuses one key alone
  (`Malformed("claimed keys")`) and marks it failed: no classical session is
  ever made for it.

Nothing else in `matrix-sdk-crypto`, the bindings or `matrix-sdk` builds a
claim (the wasm binding's two are in its tests); they send the requests the
crate hands out.

### Where `CT` lives

`pqolm::SessionRecord` holds `kem_ciphertext` on the initiator's side. It is
set by `create_outbound`, pickled with the session (an optional member of
the record's JSON; no store change), sent as `x.kem` with every pre-key
message, and dropped once the session has decrypted a reply: when that reply
is decrypted, and otherwise at the next send. A pre-key message to send
without it is refused before the ratchet moves (`MissingKem`).

### What lives outside the upstream tree

`glue/` is a crate of ours, `hybrid-olm-glue`, which the patched
`matrix-sdk-crypto` depends on by path behind `x-hybrid-olm` (it never
depends on `matrix-sdk-crypto`: no cycle). It holds everything that needs no
crate-private upstream type: the claim pairing (`claims`), the prekeys'
side of an account (`prekeys::Prekeys`: upload, counts, rotation,
retirement, the prepared write, health) and the session made from two
claimed objects (`create_outbound`). Its unit tests run from
`series-tests/` on that crate's lockfile (it has no dev-dependencies). What
stays inside upstream needs upstream's private types: the fields of
`Account`, `Session` and `SessionManager`, the store, the failure caches,
the session choice over `Session` values, and the request types the crate
hands out.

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
second save's generation check refuses it (S3.5), so one set of keys wins.

**Replay records stay inline** (decided in S3.5, measured). A separate row
per entry would need a new key space in each store (no new table is allowed,
so rows in the SQLite `kv` table and IndexedDB `core` store), deletion
bookkeeping on three backends, and more upstream lines, to save work only
once records are large. Measured in a release build (`pqolm`, two
last-resort prekeys each holding the same number of entries, plus 50
one-time prekeys; pickle = `PrekeyStorePickle` to JSON, load = from JSON
with the digest check):

| Entries per record | Pickle bytes | Pickle | Load |
| --- | --- | --- | --- |
| 0 | 18,042 | 98 µs | 199 µs |
| 100 | 26,586 | 118 µs | 249 µs |
| 1,000 | 103,363 | 304 µs | 679 µs |
| 10,000 (full) | 871,404 | 2.3 ms | 5.0 ms |

Without the records the pickle stays at about 18 KB and 100 µs. A record
grows only with first messages under the last-resort prekey (when the
one-time supply is empty), and a full one forces a rotation; the previous
record is erased after 14 days. The worst case, both records full, adds
about 2 ms to each account write and 5 ms to each load. The store's write
of the larger value was not timed separately.

Every pickle of the account comes from the crate's `PreparedBatch`:
`StoreTransaction::commit` prepares one write per save
(`Account::hybrid_pending_write` gives its base generation and the
generation it stores), with the sync's accepted first messages folded in,
and once it committed the cache holds the account loaded from the same
pickles (`Account::hybrid_written`), so memory then equals the stored
state. `Account::deep_clone` is a copy in memory at the same generation, not
a write. Each backend compares, inside its transaction, the stored
generation with the write's: equal to the stored one plus one, or anything
when nothing is stored yet (a new account). A pickle without prekeys may
only be written over generation 0.

**Account saves outside the sync's transaction** (open item 15):
`OlmMachine` saving a new or rehydrated account and the bindings' libolm
migrations write a new account where nothing is stored, which the check
allows. Any other save of a stale cached account is refused by the check
(once), and the next access reloads the account from the store: a save
outside a transaction is compare-and-swap-safe, not single-writer.

**Lock and compare-and-swap.** `packages/pqolm/SPEC.md` section 9 runs the
responder's steps under a lock that excludes every other user of the store.
This series rests correctness on the compare-and-swap alone: two machines on
one store, with no lock, accept each first message exactly once (series
tests `two_machines_*`). Without a lock a machine whose write was refused
redoes its work; that costs liveness, not safety. Upstream's cross-process
lock is taken by `matrix-sdk` (`Encryption::spin_lock_store`) around sync
processing when an application turns it on; `matrix-sdk-crypto` and its two
bindings take none, so the series wires none. A Web Locks lock for the
browser binding is S3.7's. The departure is recorded in `packages/pqolm/SPEC.md`
section 16 ("The lock of section 9 in the SDK series").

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
events are unknown; a relabelled room event does not decrypt) and on (91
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
rotation; and dehydration refused; and, in `initiator.rs`, 22 tests of the
initiator: a claim of each kind for a hybrid device and none for a
classical-only one; the two answers paired in either order; the claims
waiting for a pending key query; a device left out of the first or the
second answer (either order), a failed server, invalid objects, repeated and
replayed answers, a new call superseding unanswered claims, an unanswered
first claim wedging nothing, and a device waiting for its second answer not
claimed again; sessions from the real claimed objects of a second machine's
upload in all four `LR`/`FB` combinations, each first message decrypted by
the `pqolm` responder (`create_inbound`, `prepare`, `commit`) on that
machine's stored account and prekeys; `x.kem` on repeated pre-key messages,
across a save and load, and gone after a reply; every initiator-side refusal
of `packages/pqolm/SPEC.md` section 10, each checked against `pqolm`'s own
error and then through the claims (no session, device failed); the session
choice, including a hybrid session that lost `CT` before any reply being
replaced; the first message after a restart carrying `x.kem`; and every route
to a claim, counted over many rounds of `get_missing_sessions` and
`outgoing_requests`: a session made to look wedged by a forged classical
message in every round costs one pair of the peer's keys and is replaced by
a new hybrid session, after which nothing more is claimed; a secret request
from our own hybrid device with no session gets one pair, a hybrid session,
and its secret sent on it; a device whose objects are refused every time is
claimed once and then only at its back-off; and answers no claim asked for
make no classical session; and calling `get_missing_sessions` until `None`
sends both claims of a pair before a room key share).

`responder.rs` (27 tests) runs two SDK machines through their syncs, on
real uploads and claims: a first message accepted in all four `LR`/`FB`
combinations, the session then working both ways; first messages of one
sync sharing one write (one generation step) and the events they carry, and
later messages on their sessions, released after it in arrival order; a
repeated first message refused in the same sync, in a later one and after a
restart, and refused by the stored prekeys alone where the session is gone
(all four combinations); one first message failing its tag in a sync of
three without spoiling the others' write, and accepted as sent later; every
other responder row of `packages/pqolm/SPEC.md` section 10 through the sync
(another recipient, the pre-key message's identity key not the device's, an
unknown `kid`, no `x.kem`, `CT` of the wrong length: undecryptable, nothing
sent back, nothing spent, no session); a sender the store does not know held
until its devices are queried and learned; a room key forwarded to our own
hybrid device with no session (open item 29); the store failing before and
after the write, every time and once, on the memory store and on SQLite
(`faulty_store.rs`, a wrapper around any store): no message is accepted twice,
nothing is released from a write that did not land, and the message is
accepted once the store works; two machines on one memory store and on one
SQLite store, with no lock, each accepting the same first messages: each is
accepted once; and each store refusing a write of a replaced generation.
S3.5's second round added: a forwarded room key and a secret, each in a
first message, surviving a crash just after the sync's write, a crash after
their save and before they are forgotten, a crash before the write, another
writer between the two writes, and every forget refused, on the memory store
and on SQLite (`faulty_store.rs` now also crashes a save and interposes a
writer); a held first message asking for its sender's devices once and
waiting for a stored device; a held message retried by a pass whose write
was refused being retried again; a new session kept out of the cache until
its write landed (it fails without that change); two SQLite instances
racing (open item 32); and prekeys dropped by a build without the feature
replaced at the load, on SQLite: the stored account is rewritten as such a
build writes it (the same pickle without the hybrid members). S3.5's third
round added: a kept message released once by a process while every forget
is refused, every sync succeeding; one handled and saved before a crash
released again without the verification machine seeing it again; one whose
save always fails given up as undecryptable while the syncs go on
(`faulty_store.rs` now also refuses forgets and fails every save that marks
a kept message handled); a first message past the kept bound held, nothing
spent, and accepted by the next sync; a sender's events in arrival order;
and a user's devices asked for once while any of their messages is held.

`offon.rs` (3 tests, ignored in the ordinary runs) is the same sequence with
real builds: `verify.sh` runs one test of a feature-on build, one of a
feature-off build and one of a feature-on build again, in order, on one
SQLite store. The feature-off build syncs and uploads, which rewrites the
account without the prekeys; the last finds new prekeys made at the load
(50 one-time, a new reusable one, none of the old ones), no restore state,
and nothing more made at the next start. IndexedDB runs in a browser
(`idb-tests/`, open item 13), now also with a kept first message whose
forget is refused, and one that a second tab releases and forgets between
the first tab's write and its forget (with a custom event type: the
forwarded key and the secret are covered on the memory store and SQLite).

How `packages/pqolm/SPEC.md` section 10's responder rows map to tests:

| Failure | Series test (`responder::`) |
| --- | --- |
| Pre-key message's identity key is not the device's (9.2) | `test_every_refused_first_message_is_undecryptable_answers_nothing_and_spends_nothing` |
| `CT` of the wrong length; unknown `kid` (9.3, 9.4) | the same |
| Content naming another recipient (8) | the same |
| `CT` altered (9.10) | `test_a_first_message_failing_its_tag_spends_nothing_and_does_not_poison_the_write` |
| A repeat of an accepted first message (9.4 to 9.6) | `test_a_repeated_first_message_is_refused_later_after_a_restart_and_in_the_same_sync`, `test_the_stored_prekeys_refuse_a_repeat_where_the_session_is_gone` |
| Unknown sender device (9.1: held, not refused) | `test_a_first_message_from_an_unknown_device_waits_for_its_keys`, `test_a_held_first_message_asks_once_and_waits_for_its_device`, `test_held_first_messages_of_one_user_ask_for_their_devices_once`; expiry after 60 s and the bounds in the glue's `a_held_message_is_retried_once_its_device_is_known_until_its_time_runs_out`, `a_user_holds_a_new_devices_burst_and_past_the_bounds_loses_its_newest` and `past_a_shared_bound_the_user_holding_the_most_loses_its_newest` |

The rest of section 10 (unknown one-time key, bound values altered, a wrong
party, an all-zero X25519 result) is `pqolm`'s and tested there (`pqolm`
README, "Section 10, test by test").

The claim pairing's own unit tests (10) are in the glue crate
(`glue/src/claims.rs`), with the clock passed in: the answers in either
order, classical devices passing through, each failure, repeats and replays,
supersession, and the timeout (a pair without its second answer fails its
device at `PAIR_TIMEOUT`, a late answer is still recognised, and the claim
ids are forgotten at twice that; a second claim handed out once), and so are
the responder's (12, `glue/src/responder.rs`): the lineage
compare-and-swap, the one stored device with the sender's key, a held
message retried once its device is known until its time runs out, nothing
changing until the pass that saw it committed, a new device's burst held
and a user's newest dropped past its bounds, the user holding the most
losing its newest past a shared bound (by count and by bytes), kept
contents and events kept apart and forgotten by event, a kept content
restored with its handled mark, the kept bound never refusing a content,
a sender's later events deferred once one was kept, a kept message
released once per process and given up after its tries, and released
events going back where they arrived. `verify.sh`
runs them from `series-tests/`.

The four upstream session-manager tests ignored with the feature on
(`test_session_creation`, `test_session_creation_waits_for_keys_query`,
`test_failure_handling`, `test_failed_devices_handling`) build a classical
session for a peer that lists only the hybrid algorithm, which this build
now refuses. They stay ignored; their hybrid equivalents are
`test_both_answers_pair_in_either_order`,
`test_the_claims_wait_for_a_pending_keys_query`,
`test_a_failed_server_in_the_second_answer_drops_the_pair`, and the tests of
a device left out of an answer or sent invalid objects. (Upstream's
`test_failure_handling` also lets the server back-off expire; the failures
cache is not reachable through the public API, so the series test checks only
that the server is backed off.)

The series' crate builds matrix-sdk-crypto with `unstable-msc3814`, as both
bindings do, so the dehydration refusal is tested. `verify.sh` also runs
upstream's unit tests with the bindings' feature set
(`unstable-msc3814,automatic-room-key-forwarding,qrcode`) off and on, and
compares them by name as for the default set.

One of the feature-on tests, in `classical.rs`, **pins today's classical
behaviour and is to be inverted by S3.6**: a stock peer still gets a
classical one-time key claim. S3.4 inverted the other: a peer listing only
the hybrid algorithm now counts as able to receive Olm and gets a claim of
each kind (`test_a_hybrid_only_peer_gets_a_claim_of_each_kind`).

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
- The series lines in upstream test code are the ten attributes that ignore
  upstream tests with the feature on (four classical-session tests,
  upstream's test of its own fallback timer, a test that expects no further
  upload after a response without the hybrid count, and four dehydration
  tests), one match arm in an upstream test helper (`load_session` in
  `machine/tests/decryption_verification_state.rs`) that must cover the new
  room-event variant to compile, and S3.5's test helpers
  (`machine/test_helpers.rs`: a hybrid pair for `build_session_for_pair`,
  `create_session` and `get_prepared_machine_test_helper`, and
  `encrypt_plaintext`; the prekeys they pair come from
  `hybrid_olm_glue::testing`), with the two tests that use it and one line
  in the store integration tests that reloads the account after its first
  save.
  `Account::create_session_for_test_helper` (in `olm/account.rs`) and
  `test_resend_session_after_unwedging` (in
  `session_manager/group_sessions/mod.rs`) also take a hybrid pair; they
  count as production lines because of their files' names.
- **2 upstream tests fail with the feature on (3 with the bindings'
  features), by design, and `verify.sh` lists each with its cause**
  (`failing_with_feature`, `failing_with_feature_bindings`: "name | cause",
  the cause a stable part of the test's output, which must appear in it once
  whitespace is collapsed; a listed test that passes or fails for another
  reason fails the check). Before S3.5 there were 43 (50).
  `test_encrypted_to_device_from_deleted_device` and
  `test_receive_custom_encrypted_to_device_with_no_sender_device_keys_fails_if_device_unknown`
  send a first message from a device the recipient's store does not know:
  section 9.1 holds it and queries the sender's devices instead of
  decrypting it, so no event comes out (pinned to the hold's log line; series
  test `test_a_first_message_from_an_unknown_device_waits_for_its_keys`).
  `test_key_share_cycle_without_session` expects the gossip machine's own
  one-key claim, which a hybrid device never gets (open item 23; pinned to
  its assertion; series test
  `test_a_room_key_is_forwarded_to_an_own_hybrid_device_without_a_session`).

## Open items for later packages

1. **Withheld notices for a hybrid room.** `RoomKeyWithheldContent::new`
   given the hybrid room algorithm builds a notice under the stock room
   algorithm name (`m.megolm.v1.aes-sha2`), and withheld notices travel
   unencrypted. Nothing produces one yet, because no group session exists for
   a hybrid room. The label is not specified in `packages/pqolm/SPEC.md`;
   decide it in S3.6.
2. ~~A mismatched session record.~~ Done in S3.5: the stores skip that one
   session with a warning (`Session::from_stored`), and a bad record is
   refused when saved.
3. ~~Which recipient the to-device content is for.~~ Done in S3.5: the
   hybrid arm refuses content whose recipient key is not our own.
4. **Session choice by kind.** Sending is done (S3.4): a device that lists
   the hybrid algorithm is sent to only on a session with a hybrid record.
   Done in S3.5: classical messages never open a hybrid session, and hybrid
   ones open only a hybrid session whose record names the sender. Still
   open: a stock device is still sent to on a classical session (S3.6). With the feature on and `experimental-algorithms` off, an
   Olm v2 session without a record is an anomaly S3.6 should refuse.
5. **Encryption info.** `EncryptionInfo` would report stock Megolm for hybrid
   room events, so applications cannot tell them apart. S3.6 or S3.7.
6. ~~The initiator's KEM ciphertext.~~ Done in S3.4:
   `pqolm::SessionRecord::kem_ciphertext` (see "Where `CT` lives").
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
9. ~~Compare-and-swap on the stored generation.~~ Done in S3.5, inside
   each backend's transaction (see "The prekey store, and why no store
   changes").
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
13. ~~IndexedDB is compiled, not run.~~ Done in S3.5's second round:
    `verify.sh` (and so CI) runs `idb-tests/` (outside the upstream tree)
    and upstream's `matrix-sdk-indexeddb` suite with the feature off and on
    in headless Chrome through `wasm-pack test --headless --chrome`. The
    series' tests open two store instances on one database (two tabs, no
    lock): a write from an instance holding a replaced state stores nothing
    (with and without the store cipher); a put or a request that fails
    after the check stores nothing of the write; two tabs accept two first
    messages at once; two tabs given the same first message accept it once.
    So the check's read stays inside the active `readwrite` transaction
    across its await. Upstream's suite gives 97 passed, 0 failed, 3 ignored
    both ways, test by test. Firefox was tried and could not start here
    (geckodriver's new session failed with a macOS sandbox error, also
    outside this tool's sandbox), so Chrome is the browser `verify.sh`
    requires; without wasm-pack or Chrome it fails unless
    `MATRIX_CRYPTO_SKIP_BROWSER=1` acknowledges the skip.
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
15. ~~Account saves outside a store transaction.~~ Done in S3.5: with
    nothing stored any write is allowed, so a new account, a rehydrated one
    and the libolm migrations save as before; a save over a stored account
    must be at the next generation. A save of a stale cached account
    (another process wrote since) is refused once and the next access
    reloads.
16. **The account pickle's size** (S3.7 decides). Replay records stay
    inline (decided in S3.5, measured: see "The prekey store, and why no
    store changes"). At the bound of 5,001 prekeys the pickle is about
    1.7 MB, and about 2.6 MB with two full replay records; only a homeserver
    that keeps reporting low counts falsely reaches the prekey bound. The
    review's measurements of one account write, by replay record size: the
    stored blob 15, 20, 58 and 442 KB; SQLite (release build) 2.7, 2.7, 3.2
    and 8.4 ms; IndexedDB (debug wasm build, Chrome) 60, 59, 72 and 159 ms.
    Every sync that accepts a first message writes it. Every sync's write
    now also reads the stored account's whole blob inside its transaction
    (decrypting and parsing it, for the compare-and-swap) before
    rewriting it. Before real use, move the replay records to key-value
    slots of their own, or at least the compare-and-swap's head (the
    generation and the last write's id) to a slot of its own, so the check
    reads a few bytes; S3.7 decides.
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
19. **Containment headroom.** S3.4 moved what needs no crate-private type
    out of the upstream tree into the series' glue crate (`glue/`, see "What
    lives outside the upstream tree"): 0007's delegating account code and
    S3.4's claim pairing and session creation. The counter went from 972 to
    604 lines. What remains inside is call sites and the code that needs
    upstream's private types. S3.5 followed the same rule (the generation
    check, the sender's device, the hold and the in-order release are in
    `glue/src/responder.rs`) and still added 716 lines (623 production, 93
    test), over its aim of about 400: the responder's arm needs the SDK's
    sessions and store, the single write needs a line in each of three
    stores and the sync loop, and the test helpers are new. The counter was
    1,320 of 2,000 after S3.5's first round. Its second round (the kept
    contents, the bounded hold, the passes, the mark) first took it to
    1,473; moving the test helpers' prekeys, the record check and the
    pending content's encoding into the glue and trimming the new and the
    first round's code brought it to 1,358 (1,278 production, 80 test): 38
    over the aim of no net growth, all production. The glue grew from 1,359
    to 1,848 lines. What follows, from the sizing report
    (`docs/reports/mission-21-s3-sizing-2026-12-11.md`, Q4) and this
    series' rate: S3.7's wasm binding about 200 to 350 lines and S3.8's ffi
    binding about 150 to 250, inside upstream files; S3.6's refusals (call
    sites in the backup, import, share-strategy and trust paths) about 200
    to 350 by this series' rate. That is 550 to 950 more, for about 1,900
    to 2,300 in all: **the 2,000-line tripwire is likely to fire in S3.7 or
    S3.8** unless the bindings' surface is kept in the bindings' own
    wrapper crates or the glue, which their patches should aim for. Decide
    before S3.7 whether to raise the tripwire or narrow the surface.
    S3.5's third round (patch 0016: release once, the handled mark, the
    give-up, the kept bound, per-sender order, the fair hold, replacement
    after a downgrade) netted to zero: 1,358 again, by moving the restore,
    the pass state and the release bookkeeping into the glue (now 2,215
    lines). Both reviewers of S3.5 estimate about 1,850 to 2,450 lines in
    all if S3.7 and S3.8 patch the bindings in place. Reviewer A's route,
    which S3.7 and S3.8 must take unless the owner raises the limit
    (mission decision D-CONTAINMENT; its default holds the limit at
    2,000): a thin binding crate of ours that depends on the patched
    `matrix-sdk-crypto-wasm` (or `-ffi`) and is itself built as the cdylib
    and the npm package, with only a hidden accessor to the inner
    `OlmMachine` added upstream.
20. **Lost upstream coverage.** With the feature on,
    `test_dehydrated_device_pickle_key_cache` is ignored with the other
    dehydration tests, which drops coverage of the pickle-key cache; the
    cache itself does not depend on the feature and still works. The 43
    (50) failing upstream tests are down to 2 (3) by design (see "The
    series' tests"), each paired with a series test.
21. **The first room-key share after a new hybrid device appears can miss
    it** (narrowed in S3.5; must close before any real use: S3.7, S3.8).
    `get_missing_sessions` now returns a pending second claim before
    anything else, so a caller that calls it until it returns `None` before
    sharing (as the series test checks) sends both claims first. The
    callers that exist call it once: `matrix-sdk`'s `claim_one_time_keys`
    (`if let`, and `matrix-sdk` is not built with the feature) and the
    matrix-js-sdk path through the wasm binding. They still send only the
    first claim before a share, and have no session for the device yet.
    Each binding package must loop, or the share must wait for the pair.
    Upstream then sends it an `m.no_olm` withheld notice once per device
    (not sticky on the receiver), and the next share sends the key at the
    current ratchet index, so the messages sent in that window stay
    undecryptable for that device unless a key request recovers them. Fix:
    issue both claims in the same round (for example, `get_missing_sessions`
    returning both), or delay the share until the pair completes.
22. ~~`PAIR_TIMEOUT` is not tested by time.~~ Done: the pairing takes the
    clock from its caller, and its unit tests run the timeout; a pair that
    times out now marks its device failed (upstream's back-off) instead of
    being claimed again at once.
23. ~~A device queued for a claim got one Curve25519 claim.~~ Fixed after
    S3.4's review: upstream's re-claim set (`users_for_key_claim`) made the
    gossip machine and `get_missing_sessions` ask for a Curve25519 key alone
    for a hybrid device, on every `outgoing_requests()` call and past the
    back-off, so a forged classical message spent the peer's keys without
    end and a wedged hybrid session could never be replaced. Such a device
    now goes through the two claims with the usual back-off ("The two
    claims"); the series tests count the claims.
24. **Upstream's one-time-key exhaustion check** runs only on first-claim
    answers (`handle_otk_exhaustion_failure` is skipped for a second claim's
    answer), so an exhausted ML-KEM prekey supply is reported only as a
    missing key (device failed), not through upstream's exhaustion log.
25. **The initiator run against two homeservers, by hand** (2026-12-11,
    Synapse 1.167.0 on both homes of `infra/matrix-local`, a scratch program
    outside the repository, not part of `verify.sh`). Bob's feature-on
    machine uploaded its real first key upload to home B; Alice's, on home A,
    queried Bob's keys over federation, sent its two claims to home A's
    `/keys/claim` (the second claim's answer fed in first), and made a
    hybrid session (`LR` false, `FB` false) from the answers. Alice then sent
    a to-device `m.room.encrypted` event with `x.kem` to Bob over
    federation; Bob's sync on home B delivered it, and the `pqolm` responder,
    on the account and prekeys Bob's machine had stored, decrypted the
    payload. Tuwunel was not tried.

26. **A replayed classical-only device object** (S3.6). A homeserver can
    hand out an old self-signed device object with the same keys that lists
    only the classical algorithms (one from before the device turned the
    feature on, for example), and this build then claims a classical key
    from it and starts a classical session. S3.6 must refuse classical Olm
    whatever a device advertises, and should consider remembering that a
    device has listed the hybrid algorithm, so that a later classical-only
    list is refused.

27. ~~The second claim is re-sent on every `outgoing_requests()` call.~~
    Done in S3.5: each second claim is handed out once
    (`Claims::next_request`), so a client that re-sends unanswered requests
    spends no more of the peer's prekeys.
28. **The unwedge dummy message is never sent** (already so in upstream at
    this pin). `check_if_unwedged` queues it in
    `SessionManager::outgoing_to_device_requests`, which
    `OlmMachine::outgoing_requests` never collects, and it runs before the
    new session is saved. The wedged hybrid session is still replaced and
    the next real send goes on the new one. S3.6 decides whether to send it.
29. ~~No series test for key forwarding to a hybrid device with no
    session.~~ Done in S3.5:
    `test_a_room_key_is_forwarded_to_an_own_hybrid_device_without_a_session`.
    Serving such a request still depends on the client calling
    `get_missing_sessions` between syncs, since hybrid devices are left out
    of the gossip machine's own claim.
30. ~~Pinned failures share a generic cause.~~ Done in S3.5: the two (three)
    remaining failures are pinned to specific causes, and the feature-off
    count under the bindings' features is pinned (498 passed, 0 failed, 1
    ignored).
31. **The hold is in memory only** (S3.5). A first message held for its
    sender's device (or while the kept events are full) is lost if the
    process stops within its 60 seconds, and with it anything it carried,
    including a room key: the messages sent under that key stay
    undecryptable for this device unless a key request recovers them.
    Nothing was spent, so the sender's next message under a new session
    works. Persisting a bounded part of the hold (for example each user's
    two oldest messages, as received, in a store's custom value) was
    considered in S3.5's third round and left out: not in the account's
    record (every sync rewrites it), and a custom value of its own would
    cost upstream lines the containment counter has none left for; it can
    come with the S3.7 decision of item 16. Expiry is tested in the glue
    (`Held`), not through a machine (it would wait 60 seconds).
32. **Contention costs passes, not errors** (S3.5). Without a lock, a sync
    whose write was refused by the compare-and-swap is processed again from
    the stored state, up to 3 times. Measured with
    `responder::test_two_sqlite_instances_racing_accept_each_first_message_once`
    (two machines on one SQLite store, 20 rounds of two racing syncs each,
    80 racing syncs per run): with S3.5's first-round code 7, 11, 9 and 11
    of 80 failed (38 of 320, 12 %; the first review's probe counted 20 of
    40); with this code 0 of 80 in each of 4 runs (0 of 320). Each first
    message is still accepted exactly once. That holds for two writers:
    the third reviewer's probe ran three SQLite instances on one store and
    15 of 135 syncs failed (an error after 3 passes; redelivered, each
    first message was still accepted exactly once). Two processes syncing
    the same store at once still do the work twice; a lock (`matrix-sdk`'s own, or
    the browser binding's Web Locks in S3.7) would make that rare. Safety
    does not depend on it.
33. ~~A held event's second write.~~ Corrected in S3.5's second round: the
    first round stored what a first message carries (and later events of
    the same write) only in a second transaction, so a crash between the
    two lost it. Now they are stored by the sync's own write and forgotten
    after they were handled (see "What the responder does now" for each
    crash point). Series tests:
    `test_a_forwarded_key_and_a_secret_in_first_messages_survive_every_crash_and_writer`
    (memory store) and `..._on_sqlite`. S3.5's third round: a process
    releases one once even while its forget is refused, a restart releases
    it again without handling it again, a save that always fails ends in
    undecryptable instead of failing every sync, and what is kept is
    bounded.
34. **A classical pre-key message from a device that lists the hybrid
    algorithm is still accepted** (S3.6). The refusals of classical Olm are
    S3.6's.
35. **For the audit** (S3.5):
    - A tampered pre-key message whose session id matches a stored hybrid
      session wedges it: the device gets one pair of claims and an
      `m.dummy` (as upstream, at most hourly per device, and see item 28).
    - The key query a first message from an unknown device causes (step
      9.1) shows the sender's homeserver that this device received a first
      message from that device. Section 9.1 requires the lookup.
    - What a first message carries is handled once per store: the save of
      its handling stores a mark, and a later attempt (after a restart)
      only releases it to the application again. Two processes on one
      store that both start after a crash can both handle the same kept
      events (neither saved its mark yet); that is expected, as two
      processes do all of a sync's work twice.
    - Kept events carry the attribution computed when they were accepted
      (`EncryptionInfo`, stored with them), while trust decisions such as
      accepting a secret are made when they are handled, after the write,
      against the trust state then.
36. **Public API changes** (with the feature off unless marked):
    `Session::from_stored` (public) and `Session::opens_classical`
    (crate-private) exist with the feature off, and behave as
    `from_pickle` and `true` there. With the feature on: `PickledAccount::hybrid_prekeys` and
    `hybrid_kept`, `PickledSession::hybrid_record`,
    `Account::hybrid_prekeys`, `hybrid_prekey_health`,
    `hybrid_receive_key_counts`, `hybrid_retire_after_restore` and
    `hybrid_pending_write`, `OlmMachine::hybrid_retire_after_restore` and
    `hybrid_prekey_health`, `Session::hybrid_record`, `Changes::account`,
    `OlmError::Hybrid` and `HybridNotYet`,
    `SessionCreationError::Hybrid`, `SessionUnpickleError::HybridRecordMismatch`,
    `DehydrationError::HybridOlm`, the two event content variants, and the
    re-export `matrix_sdk_crypto::hybrid_olm_glue`. The memory store's error
    type becomes `CryptoStoreError` (its account write can be refused).
37. **The second claim is handed out once per pair** (S3.5). Upstream hands
    a key claim out again on every `outgoing_requests()` call until it is
    marked sent; the second claim departs from that contract: it is handed
    out once, so a client that drops it loses that pair until the pair
    times out and the device is claimed again after the back-off. Liveness
    only; it keeps a re-sending client from spending the peer's prekeys.
38. **The responder run against two homeservers, by hand** (2026-12-11,
    Synapse 1.167.0 on both homes of `infra/matrix-local`, its own scripts,
    a scratch program outside the repository, not part of `verify.sh`).
    Bob's feature-on machine, on SQLite, uploaded its keys to home B;
    Alice's, on home A, made a hybrid session from its two claims over
    federation and sent Bob a to-device message. Bob's machine had never
    seen Alice's device: `receive_sync_changes` on the real sync held the
    first message and returned nothing, and its next requests carried a
    key query for Alice, sent over federation. The next sync's pass
    accepted the held message and returned it decrypted. Bob's machine was
    then opened again on the same store and handed the same event: it came
    out undecryptable (a replay). (The program fed the syncs in without
    their key counts, so Bob's upkeep topped both kinds up to 99.) Tuwunel
    was not tried. Not repeated after S3.5's third round: it changed
    nothing on the wire.
39. **A refused first message and a fresh session** (S3.6 decides). When
    a first message is refused (for example one to the up to 50 old
    one-time prekeys after a downgrade, see "What the responder does
    now"), the
    sender learns nothing and keeps a session the responder never
    accepted, until it is wedged and replaced. S3.6 should decide whether a
    refusal prompts the responder to start a fresh session with the sender
    (as upstream's unwedging does), without revealing which step failed.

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
| `idb-tests/` | The series' IndexedDB tests, run in headless Chrome by `wasm-pack test`; its own workspace and committed `Cargo.lock`, seeded from `locks/sdk.Cargo.lock` as `series-tests/` is |
| `glue/` | `hybrid-olm-glue`, a crate of ours that the patched matrix-sdk-crypto depends on by path behind `x-hybrid-olm`: the prekeys' account code and the claim pairing (see "What lives outside the upstream tree") |
| `.upstream/` (gitignored) | The clones that `apply.sh` makes: `matrix-rust-sdk/` and `matrix-sdk-crypto-wasm/` |
| `target/` (gitignored) | Build output: `target/sdk/`, `target/wasm/`, `target/tests/`, `target/idb/` and `target/idb-upstream/` |

### How the pieces connect

- **matrix-rust-sdk.** The first patch declares `pqolm` once in the workspace
  `Cargo.toml`, as a path dependency: `../../../pqolm`, which is
  `packages/pqolm` seen from `.upstream/matrix-rust-sdk/`. `matrix-sdk-crypto`
  takes it as an optional dependency behind `x-hybrid-olm`. The second patch
  forwards the feature through `matrix-sdk-indexeddb` (with `e2e-encryption`),
  `matrix-sdk-sqlite` (with `crypto-store`) and `matrix-sdk-crypto-ffi`.
  Patch 0009 declares `hybrid-olm-glue` the same way (`../../glue`) and adds
  it to the feature.
- **matrix-sdk-crypto-wasm.** The first patch adds a `[patch]` section that
  points the binding's matrix-rust-sdk git dependencies at
  `../matrix-rust-sdk/crates/...`, the patched sibling checkout. The second
  patch forwards `x-hybrid-olm` to `matrix-sdk-crypto` and
  `matrix-sdk-indexeddb`.
- **The build roots are the patched upstream workspaces themselves**, not a
  workspace of our own. Upstream crates inherit `workspace = true` fields and
  cannot join another workspace. `packages/pqolm` and `glue/` are never
  copied, so a change there is built straight away.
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
github.com (apply clones upstream read-only) and to crates.io. `verify.sh`
also needs wasm-pack (0.14.0) and Google Chrome for its browser step; without
them it fails, unless `MATRIX_CRYPTO_SKIP_BROWSER=1` acknowledges the skip,
which the result then prints.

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
   - `series-tests/Cargo.lock` and `idb-tests/Cargo.lock` resolve every
     package as `locks/sdk.Cargo.lock` does.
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
   in `ignored_with_feature`, which are ignored, and the 2 in
   `failing_with_feature`, which fail: a test that vanishes, appears, fails
   or is ignored without being listed, or a listed test that passes, fails
   the check. Each listed failure is pinned by its cause: the entry is
   `name | cause`, and the check also fails if the test's output no longer
   contains that cause (a listed test that starts failing for another
   reason is caught). At this revision feature on is 466 passed, 2 failed, 7
   ignored. It runs them again with the bindings' feature set
   (`unstable-msc3814,automatic-room-key-forwarding,qrcode`): off, only
   upstream's own test is ignored and the counts are pinned (498 passed, 0
   failed, 1 ignored); on, the same comparison by name with the four
   dehydration tests of `ignored_with_feature_bindings` also ignored and the
   one of `failing_with_feature_bindings` also failing (485 passed, 3
   failed, 11 ignored).
8. **The series' tests.** It runs `series-tests/` with the feature off and
   on and requires exactly the tests named in `series_tests_off` and
   `series_tests_on` to run and pass (4 and 91 at this revision), and the
   three `offon` steps to be ignored there. It then runs those steps in
   order, each alone in its own build (feature on, off, on) on one SQLite
   store in a temporary directory. A further step runs the glue crate's
   unit tests (`cargo test -p hybrid-olm-glue`, on `series-tests/`'s
   lockfile) and requires the 22 named in `glue_tests`.
9. **IndexedDB in a browser.** `wasm-pack test --headless --chrome` runs
   `idb-tests/` and requires the 8 named in `idb_tests`, then upstream's
   `matrix-sdk-indexeddb` tests (`e2e-encryption,testing`) with the feature
   off, which must give upstream's 97 passed, 0 failed, 3 ignored, and on,
   which must give the same outcome test by test.
   `WASM_BINDGEN_TEST_TIMEOUT` defaults to 900 seconds (a debug build takes
   longer than wasm-bindgen-test's 20).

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
   identical file. If `locks/sdk.Cargo.lock` changed, re-seed
   `series-tests/Cargo.lock` and `idb-tests/Cargo.lock` from it (copy it
   over each, then run `cargo metadata` there to prune it).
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

The current series changes 1,358 lines inside upstream files: 1,339 in
matrix-rust-sdk and 19 in matrix-sdk-crypto-wasm; 1,278 production lines and
80 test lines. Another 2,215 lines live in `glue/src` outside the upstream
tree. S3.5's third round added none net (0016; see open item 19). S3.5's
second round added 38 net (0015 and wasm 0005; see open item
19). S3.5's first round added 716 (623 production, 93 test): 8 for the second claim
(0012), 632 for the responder and the single write (0013) and 110 for the
test helpers (0014), as counted per patch. (Before S3.5 it was 604: 592
production, 12 test.) The IndexedDB tripwire did not fire: the account,
sessions and room keys are committed in one `readwrite` transaction with the
generation check, with no schema change, and `verify.sh` runs that in
headless Chrome (open item 13). S3.4 added 10 production lines net: 0009 moves S3.3's account code into the
glue crate (counter −197), sending adds 38 (0010) and the claims and session
creation 169 (0011). (S3.4's first round, before its review, had 972: 960
production, 12 test. Before S3.4 it was 594: 582 production, 12 test. After
S3.3's first review round it was 550: 538 production, 12 test; before it,
422: 415 production, 7 test. Before S3.3 it was 254: 248 production, 6 test.)
(Before the series' tests moved to `series-tests/` it was 749, about 480 of
them tests.)

## CI

`.github/workflows/matrix-crypto.yml` runs `verify.sh` when this directory or
`packages/pqolm/` changes. It does not gate the deploy and is not part of the
gating `CI` workflow. It clones upstream from GitHub on every run. It caches
downloaded crates and `target/`, keyed on the pins, series, lockfiles,
toolchain and the linked crate. See `docs/ci.md`.
