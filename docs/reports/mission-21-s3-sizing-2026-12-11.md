# Mission 21 / S3 sizing: hybrid handshake in matrix-sdk-crypto

Research only. Nothing was written to the mike repository. Scratch: `/private/tmp/s3-research/`.

## Verdict: CONTAINED WITH CONDITIONS

The patch can stay bounded. It works best as a feature-gated patch series against a pinned upstream
commit, kept inside the mike repository. The patch follows the pattern of upstream's own
`experimental-algorithms` feature, which already adds a second Olm and Megolm algorithm across
18 files. Most logic goes into our own crates (`pqolm` plus a new glue crate), and the store
schema does not change. A pure wrapper with no fork cannot meet the spec: it cannot use the
device's identity keys for the responder, and it cannot make one durable transaction.

### Pinned sources

| Repo | Pin | Note |
| --- | --- | --- |
| matrix-rust-sdk | `615b381dbf0e39a0302d94133309b65dabf25f8d` (2026-12-03) | The exact SDK commit that matrix-sdk-crypto-wasm v19.2.0 locks. Its workspace `Cargo.toml:125` requires `vodozemac 0.12.0`. Its own `Cargo.lock` still says 0.11.2 and re-resolves to 0.12.0 on build. |
| matrix-rust-sdk (latest) | `e80ca8e8f2e1d3de4908219f6a0e34d33fa3d084` (2026-12-10) | `Cargo.lock` has vodozemac 0.12.0. Use it as the rebase-rehearsal target. |
| Last crates.io release | `matrix-sdk-crypto-0.20.0` = `bc1c5da3` (2026-11-25) | Pins `vodozemac = "0.11.2"`. A caret requirement excludes 0.12, so **no released crate uses 0.12.0**. Bump commit `058d6ce64` (2026-12-02) changes only `Cargo.toml`. |
| matrix-sdk-crypto-wasm | `d1d03af` = v19.2.0 (2026-12-07) | Git dependency on matrix-rust-sdk at `615b381` with vodozemac 0.12.0. Built by `scripts/build.sh` (wasm-pack `--target bundler`, then wasm-opt and babel to CJS). |
| matrix-sdk-crypto-ffi | `bindings/matrix-sdk-crypto-ffi` 0.1.0, inside matrix-rust-sdk | UniFFI. `bundled-sqlite` is on by default. Swift: `bindings/apple/build_crypto_xcframework.sh`. Kotlin: `xtask/src/kotlin.rs`. CI builds and tests it (`xtask/src/ci.rs:201,351`). |
| matrix-sdk-ffi | 0.20.0 | The full SDK (Element X). Not needed if mobile uses only crypto-ffi. |
| ruma | 0.18.0 (via crates.io) | |
| vodozemac | 0.12.0 (`a2e2723`) | |

### Verified by building in scratch

The pqolm crate (S2 candidate, rev 3) was added as a path dependency of `matrix-sdk-crypto` at
`615b381`, with a `pub use pqolm` in `lib.rs`.

- `cargo check -p matrix-sdk-crypto` passes on native and on `wasm32-unknown-unknown --features js`.
- `matrix-sdk-indexeddb` (wasm32, e2e-encryption) and `matrix-sdk-crypto-ffi` (native) also pass.
- The lockfile has a single vodozemac 0.12.0.
- matrix-sdk-crypto-wasm v19.2.0, with a `[patch]` pointing at the probe tree, passes `cargo check` on wasm32.
- `cargo test -p matrix-sdk-crypto --lib` passes: **474 passed, 0 failed, 1 ignored**.

These checks show that dependency compatibility is solved: pqolm's `=0.12.0`, `wasm-bindgen =0.2.130` and
`ml-kem 0.3.7` all resolve together with upstream. They do not show that any S3 behaviour works.

## Q2 Patch surface (all line numbers at 615b381)

### (a) Algorithms and events

- ruma `EventEncryptionAlgorithm`, `OneTimeKeyAlgorithm` and `DeviceKeyAlgorithm` all carry
  `_Custom(PrivOwnedStr)` and `From<&str>` (ruma `crates/ruma-common/src/identifiers/crypto_algorithms.rs:42,82`).
  **No ruma patch is needed.**
- `olm/account.rs:185` `StaticAccountData::ALGORITHMS` sets the signed `algorithms` list in the
  device object. Under the feature it becomes `x.olm-mlkem768.v3`, with no `m.olm.v1`.
- `types/events/room/encrypted.rs:92` `ToDeviceEncryptedEventContent` (OlmV1, OlmV2 behind a feature, and Unknown)
  needs a new variant carrying `x.kem`. Its serde helper is in the same file.
- `olm/session.rs:110` derives `Session::algorithm()` from the vodozemac session config.
  **Hazard:** a pqolm session uses `SessionConfig::version_2()`. With `experimental-algorithms` on,
  upstream would label it `OlmV2Curve25519AesSha2`, and without the feature it would label it Olm v1.
  The algorithm must come from the stored record instead.
- `olm/session.rs:221` `build_encrypted_event` needs a new arm that adds `x.kem` to every pre-key message.
- `olm/group_sessions/outbound.rs:345` `session_config()` and `:534` `encrypt()` must map
  `x.megolm.v1.aes-sha2.olm-mlkem768` to Megolm v1. `EncryptionSettings` at `:121,146,172` parses the room algorithm as `_Custom`.
- `identities/device.rs:766` `supports_olm()` changes to "supports the hybrid algorithm".

### (b) Upload, replenish and claim

- Unknown algorithms reach the wire and come back unchanged:
  - ruma `upload_keys` takes `one_time_keys` and `fallback_keys` as `BTreeMap<OwnedOneTimeKeyId, Raw<OneTimeKey>>` (`upload_keys.rs:43,47`).
  - The response carries counts as `BTreeMap<OneTimeKeyAlgorithm, UInt>` (`:55`).
  - Sync carries `device_one_time_keys_count` and `device_unused_fallback_key_types` keyed by `OneTimeKeyAlgorithm` (`sync_events/v3.rs:131,138`).
  - Synapse 1.143.0 stores, counts, claims and serves a fallback of `x.mlkem768` (appendix U, run, not by me).
- **Claim:** the claim request maps one algorithm per device (`session_manager/sessions.rs:257,275`,
  `BTreeMap<DeviceId, OneTimeKeyAlgorithm>`). Both kinds therefore need **two `/keys/claim` requests**,
  with the results paired per device. This changes the shape of `get_missing_sessions` (`sessions.rs:204`)
  and `create_sessions` (`:483`). It is a public API break in `OlmMachine::get_missing_sessions` and both bindings.
- `types/one_time_keys.rs:103` `OneTimeKey` is untagged and supports only `SignedKey`. It needs an
  ML-KEM variant for upload, or a raw passthrough.
- `olm/account.rs:553` `update_key_counts` reads only `SignedCurve25519` and ignores which fallback types are unused.
  It needs: the `x.mlkem768` count, the 50/25 policy, rotation when a fallback type is no longer in the unused list
  (spec: within 1 h), 7-day rotation of both reusable keys together, and the 14-day `forget`.
  Upstream never calls `forget_fallback_key`.
- `:640` `generate_fallback_key_if_needed` calls `self.inner.generate_fallback_key()` directly. This is
  the S2 wrinkle, and the fix is one call site: route it through `PrekeyStore::generate_fallback_key`.
  vodozemac has no public way to ask whether a key is a fallback key, so the record must live in the PrekeyStore.
- `:700` `keys_for_upload` and `:912/925` `signed_one_time_keys` / `signed_fallback_keys` must add the ML-KEM prekeys.
  `mark_keys_as_published` must cover them as well, and pqolm needs a "published" flag for this.

### (c) Session creation and decryption

- Outbound: `olm/account.rs:1062` `create_outbound_session` and `:1006` `find_pre_key_bundle` call `pqolm::create_outbound`.
  The signed device object comes from `DeviceData`. `DeviceKeys` keeps unknown fields (`types/device_keys.rs:85`),
  so canonical re-serialisation works the same way as upstream's own signature checks.
- Inbound: `:1282` `decrypt_to_device_event` dispatches on algorithm. Refuse OlmV1 and OlmV2 and add the hybrid arm.
  `:1329` `decrypt_olm_message` chooses a session from `store.get_sessions(sender_key)`. It must restrict the choice to
  sessions whose record names the algorithm and the peer. Its pre-key branch (`:1393-1440`) calls
  `create_inbound_session` and then **immediately** `store.save_changes(sessions + device)`. The hybrid branch must
  instead return the session and its record into the caller's `Changes`.
- `:1115` `create_inbound_session` gets replaced by `pqolm::create_inbound(&mut self.inner, ..., &mut prekeys, ...)`,
  which needs `&mut` access to the vodozemac account.
- Spec step 9.1 requires the sender's device object and a hold of up to 60 s. Upstream decrypts without a known device,
  so there is nothing to reuse. Add a typed error plus `mark_user_as_changed` and a retry queue.
- `identities/device.rs:451` `Device::encrypt` and `:781` `get_most_recent_session` must pick only hybrid-recorded sessions.
  `session_manager/sessions.rs:110,231` handle wedging and "missing session" detection, and must count only hybrid sessions.
- `session_manager/group_sessions/mod.rs:324` `encrypt_session_for` and `:681` `share_room_key` follow automatically from
  `Device::encrypt` once session choice is gated.

### (d) Store and transaction (the crux)

- Today one sync makes **three separate durable writes**, in `machine/mod.rs:1916-1946` `receive_sync_changes_impl`:
  1. `save_changes` of the new Olm session inside `decrypt_olm_message` (`olm/account.rs:1438`);
  2. `save_changes(changes)`, which holds the inbound group sessions (`machine/mod.rs:1943`);
  3. `StoreTransaction::commit()`, which writes the **account** through `save_pending_changes` (`store/mod.rs:472`, `:1944`).

  Plaintext goes back to the caller only after all three, which already satisfies the release-after-commit rule.
  The three writes are not atomic, though, so the deleted one-time key (in the account) and the new session can
  diverge after a crash.
- Each backend already makes one transaction per call:
  - IndexedDB: `save_changes` uses one `readwrite_durable` transaction (`matrix-sdk-indexeddb/src/crypto_store/mod.rs:869-889`), and `save_pending_changes` writes `CORE/account` (`:831-866`).
  - SQLite: `with_immediate_transaction` (`matrix-sdk-sqlite/src/crypto_store.rs:1172,1202`).
- **Minimal fix:** add `account: Option<Account>` to `Changes` (`store/types.rs:78`), or add a `StoreTransaction::commit_with(Changes)`.
  Each backend then writes the account pickle in the same transaction: memory store, IDB (add CORE to the touched stores),
  and SQLite (`set_kv("account")` inside the same closure).
- Keep the seeds, the fallback record and the replay records **inside the account pickle**, or under an extra key in the
  existing CORE / kv stores (for example `pq_replay`). Either way there is **no schema migration**.
  That matters because upstream IDB version numbers and SQLite migration numbers would collide on every rebase.
- `PickledSession` (`olm/session.rs:326`) and `PickledAccount` take new `#[serde(default)]` fields. The stores serialise
  these structs whole, so the stores need no change for the session record.
- **Locks that exist:**
  - `StoreTransaction` holds the in-process cache `RwLock` write guard (`store/mod.rs:431-444`). Its comment reads
    "TODO hold onto the cross-process crypto store lock".
  - The cross-process **leased** lock is `matrix-sdk-common/src/cross_process_lock.rs`: 500 ms lease and a 50 ms heartbeat
    (`:285,292`). It is backed by `try_take_leased_lock` in IDB (`:1703`) and SQLite (`:1862`), and created by
    `Store::create_store_lock` (`store/mod.rs:1447`).
  - Cache invalidation after another process writes lives **outside the crypto crate**, in matrix-sdk
    (`crates/matrix-sdk/src/encryption/mod.rs:2076-2201`, `spin_lock_store`, plus `OlmMachine::maintain_crypto_store_generation`
    at `machine/mod.rs:3105`).
  - The WASM bindings expose none of this.
- **Consequence:** two tabs or processes, each with its own cached `Account`, can resurrect a spent OTK or seed by
  overwriting the account pickle. This is a lost update. The lock alone is not enough: every holder must also reload state
  after acquiring the lock.
- **Recommendation:** inside the same write transaction, compare-and-swap a plaintext `account_generation` counter in
  CORE / kv. IDB readwrite transactions with overlapping scope serialise across connections, and SQLite uses
  `BEGIN IMMEDIATE`. On a mismatch, refuse the commit: the plaintext is discarded, the cache reloads, and the batch is retried.
  For exclusion and liveness, add a lock around it: Web Locks (`navigator.locks`) in the browser wrapper, and the leased lock
  on native (app plus iOS NSE).

### (e) Refusal switches

| Refusal | Where | Notes |
| --- | --- | --- |
| Classical Olm inbound | `olm/account.rs:1290` match arm | |
| Classical Olm outbound | Session choice and creation (above) | |
| Backup | `backups/mod.rs:384` `enable_backup_v1`, `:446` `backup` | Return an error under the feature. |
| Dehydration | Feature `unstable-msc3814` | Leave it off. The WASM binding turns it on (`Cargo.toml` features) and has `src/dehydrated_devices.rs`. crypto-ffi turns it on too (`Cargo.toml:60`). Both bindings need a patch. Receiving from dehydrated devices is already refused (`machine/mod.rs:1849`). |
| Imports and history bundles | `import_room_keys` and similar; `receive_room_key_bundle_data` `machine/mod.rs:1113`; `share_room_key_bundle_data` `:1444` | Refuse under the feature. |
| Stock room algorithm | `OutboundGroupSession::session_config` (refuse stock Megolm under the feature) and `decrypt_room_event` | Room settings live in the store. |

Room keys, forwarded keys, secrets and bundle keys only ever arrive inside a decrypted Olm payload
(`AnyDecryptedOlmEvent`, handled from `machine/mod.rs:~1500`). Gating Olm decryption therefore gates all of them.
This one choke point keeps the refusal patch small.

### (f) Device trust and pinning

The pieces exist upstream:

- `CollectStrategy::IdentityBasedStrategy` (`session_manager/group_sessions/share_strategy.rs:~75`) shares only with
  devices signed by their owner.
- `identity_needs_user_approval` (`identities/user.rs:471`) handles pinning and change warnings.
- `Device::is_cross_signed_by_owner` (`identities/device.rs:305`).

Gaps:

- The strategy is the caller's choice, so force it under the feature.
- Nothing gates **Olm decryption or session acceptance** on trust. "Exclude insecure devices" mode still allow-lists
  `m.room_key` (`machine/mod.rs` docs at `preprocess_sync_changes`). Add a check at responder step 9.1 and at
  outbound session creation.

## Q3 Integration shapes

| Shape | What it is | Satisfies | Fails |
| --- | --- | --- | --- |
| A. Pure wrapper, no fork (as in the experiment) | Own vodozemac account beside `OlmMachine` | Inbound filtering of classical to-device events; not calling backup APIs | The responder needs the **machine's** identity and OTK secrets (not exposed), so it would need a second account and a mismatched device object. The device `algorithms` list is built and signed inside the crate (`account.rs:185,295`) and cross-signed by the machine. Room keys would go in through `import_*` (they lose provenance). The outbound Megolm key is not exposed, so the wrapper would have to rewrite group sharing. **No single transaction across two stores.** This amounts to rewriting the crypto client. Rejected. |
| B. Thin feature-gated patch series plus our own crates (recommended) | Upstream diff is call sites plus a feature flag. pqolm and a new glue crate hold the protocol, policy, rotation and records. App wrappers hold Web Locks and restore detection. | Everything in the spec, including the one transaction (in-crate) and refusal at the choke points | Carries a rebase cost (Q4). |
| C. Full fork with logic inline | As B, but the logic lives in the upstream files | Everything | Larger conflict surface for no benefit. Requires a fork repository, which needs the owner's word. |

What the wrapper layer in B owns (app or bindings side):

- Web Locks around `receiveSyncChanges`, and re-creating the machine on a generation change.
- Restore detection: call `retire_reusable_keys`, for example on a first launch after an OS restore.
- Timers to call the rotation tick.
- UI for trust and pinning.

The crate stays authoritative for safety: CAS, refusal and the transaction.

## Q4 Size of shape B (estimated, not built)

| Area | Upstream lines changed (est.) |
| --- | --- |
| matrix-sdk-crypto: account.rs, session.rs, machine/mod.rs, sessions.rs, device.rs, encrypted.rs, one_time_keys.rs, outbound.rs, store/{mod,types,traits,memorystore}.rs, backups/mod.rs, share_strategy.rs, Cargo.toml | about 700 to 1,100 across about 15 files |
| matrix-sdk-indexeddb crypto_store/mod.rs and matrix-sdk-sqlite crypto_store.rs (account in the same transaction, generation CAS, replay kv key) | about 100 to 150 |
| matrix-sdk-crypto-wasm (d1d03af): new and changed bindings for two-claim, counts, rotation and retire APIs, record getters; dehydration and backup removed; feature flags | about 200 to 350 |
| matrix-sdk-crypto-ffi: the same | about 150 to 250 |
| **Total inside upstream** | **about 1,150 to 1,850 lines, about 20 files** |

New code in our own crates:

- pqolm: about 300. Pickle and serde for `PrekeyStore` (seeds, LR flag, replay sets, fallback record, published flags),
  `SessionRecord::from_json`, a published flag and an injectable clock-free rotation API.
- Glue crate: about 800 to 1,200. Content types, record type, rotation policy, claim pairing.
- TypeScript Web Locks wrapper: about 150.
- Tests: about 1,500 to 2,500.

Public API breaks (about 4):

1. `OlmMachine::get_missing_sessions` returns two claim requests.
2. `Changes` / `CryptoStore` gains an account field (third-party stores would need it; ours are patched).
3. `PickledAccount` / `PickledSession` gain public fields. Data stays compatible through `serde(default)`, but struct literals break.
4. A new `ToDeviceEncryptedEventContent` variant (the enum is not `#[non_exhaustive]`).

The bindings also lose their backup and dehydration surface.

Upstream churn, as non-merge commits on main (2025-12-11 to 2026-12-10):

| File | Lines | 6 months | 12 months |
| --- | --- | --- | --- |
| olm/account.rs | 2,226 | 9 | 16 |
| olm/session.rs | 426 | 2 | 3 |
| machine/mod.rs | 3,521 | 18 | 29 |
| session_manager/sessions.rs | 1,030 | 1 | 3 |
| group_sessions/mod.rs | 1,906 | 4 | 10 |
| share_strategy.rs | 3,402 | 6 | 7 |
| identities/device.rs | 1,310 | 8 | 9 |
| events/room/encrypted.rs | 574 | 1 | 1 |
| one_time_keys.rs | 191 | 1 | 1 |
| outbound.rs | 1,172 | 1 | 3 |
| store/mod.rs | 2,603 | 11 | 27 |
| store/types.rs | 631 | 6 | 12 |
| store/traits.rs | 764 | 3 | 11 |
| memorystore.rs | 1,714 | 6 | 14 |
| backups/mod.rs | 924 | 5 | 8 |
| gossiping/machine.rs | 2,585 | 3 | 10 |
| indexeddb crypto_store/mod.rs | 2,362 | 11 | 21 |
| sqlite crypto_store.rs | 2,789 | 22 | 39 |
| crypto-ffi machine.rs | 1,602 | 4 | 9 |

The whole crypto crate had 146 commits in 6 months and 246 in 12.

The **functions** actually edited churn far less (12 months, `git log -L`):

| Function | Commits |
| --- | --- |
| `decrypt_olm_message` | 1 |
| `update_key_counts` | 2 |
| `create_inbound_session` | 1 |
| `create_outbound_session` | 2 |
| `receive_sync_changes_impl` | 4 |
| `get_missing_sessions` | 1 |
| `create_sessions` | 0 |
| `build_encrypted_event` | 0 |
| `StoreTransaction` | 0 |
| `Device::encrypt` | 2 |
| IDB `save_changes` | 3 |
| SQLite `save_changes` | 7 |

Expected rebase cost: crypto releases come about every 2 to 3 months (0.18 in June, 0.19 in September, 0.20 in November).
Expect a few textual conflicts per release, concentrated in machine/mod.rs and the SQLite store. That is hours per
release, not days, provided there is no schema migration.

## Q5 Reusable test infrastructure

- `store/integration_tests.rs:34` `cryptostore_integration_tests!` and `:1629` `..._time!` run against memory
  (`memorystore.rs:1712`), SQLite (`crypto_store.rs:2587,2620`) and IndexedDB (`crypto_store/mod.rs:2294,2326`, wasm-bindgen-test).
  Add the atomic account+session+replay round-trip and CAS tests there once, and they run on all three backends.
- `memorystore.rs:1375` `PersistentMemoryStore` (an `Arc` store that survives "restart") can serve as a crash simulator.
  A fault-injecting `CryptoStore` wrapper around it can fail `save_changes` after N writes. The trait is public, and
  `EraseCryptoStoreError` (`traits.rs:453`) shows the pattern.
- `machine/test_helpers.rs:118-353` (`get_machine_pair*`, `create_session`) and `machine/tests/{olm_encryption,send_encrypted_to_device}.rs`
  provide two-machine end-to-end tests. Extend them with hybrid claim responses.
- Two OlmMachines over one SQLite file give the two-process test. Two machines over one IDB database in wasm-bindgen-test,
  or Playwright with two tabs, give the two-tab test.
- `matrix-sdk-common/src/cross_process_lock.rs` has 5 tests, and `crates/matrix-sdk/src/encryption/mod.rs:2632-2674` has
  `spin_lock_store` tests, as templates.
- The upstream suite passes with pqolm linked (474 tests), so it works as a regression gate for every patch in the series.

## Q6 Risks that could breach containment, each with its smallest probe

| # | Risk | Smallest probe |
| --- | --- | --- |
| 1 | A lost update across tabs or processes resurrects a spent OTK or seed (cached Account) | Two `OlmMachine`s on one IDB and one SQLite store each accept the same pre-key message: the second must fail. About 1 day once the CAS exists. |
| 2 | Leased-lock expiry in throttled background tabs (500 ms lease, 50 ms heartbeat). Browsers clamp background timers to 1 s or more. | Headless Chromium with a background tab holding the lock; observe a steal. Mitigated by Web Locks plus CAS. |
| 3 | Atomic commit needs a store schema migration (rebase-hostile) | Implement "account plus kv replay key in the same transaction" on IDB first. If CORE cannot hold it within one transaction, escalate. |
| 4 | Replay-record size in the account write path (worst case 2 × 10,000 × 32 B; the account is rewritten **every sync**) | Benchmark an IDB `save_changes` at 10k entries. If too slow, move to a separate kv key written only when dirty. |
| 5 | Pickle round-trip of sessions built by `from_root_key_material[_inbound]` with config v2 | Unit test: pickle, unpickle, decrypt the next message. About 1 hour. |
| 6 | Pairing two `/keys/claim` responses; one kind exhausted | Unit test in `sessions.rs` with a mocked response. Synapse behaviour was already run in appendix U. Other homeservers are unverified (S4). |
| 7 | Upstream issue #2624, which merges `Changes` and `PendingChanges` (`store/types.rs:55-60`), lands and rewrites our commit path | Watch it. If it lands, it helps: there would be one change set. `StoreTransaction` had 0 commits in 12 months. |
| 8 | **Mobile store split.** If the Capacitor WebView runs the WASM+IDB build and the iOS NSE runs native+SQLite, the device has two divergent accounts | Owner/S7 decision. The app and NSE must share one native SQLite store, which means a Capacitor plugin around crypto-ffi. |
| 9 | Step 9.1's 60 s hold has no upstream mechanism | Design it in the glue crate as a typed error plus a retry queue. Not a containment risk. |
| 10 | Licence: AGPL pqolm linked into Apache SDK artefacts | mike is already AGPL. App Store distribution of AGPL is an owner or legal question, not a patch-size one. |

## Q7 Work packages, and where the patch lives

**Location:** keep it inside mike, with no fork repository.

- `packages/matrix-crypto/UPSTREAM` pins the SHAs: matrix-rust-sdk `615b381` and matrix-sdk-crypto-wasm `d1d03af`.
- `packages/matrix-crypto/patches/sdk/*.patch` and `.../wasm/*.patch` hold the series in `git format-patch` form.
- `apply.sh` clones the pinned SHA (shallow, read-only from GitHub) into a gitignored `packages/matrix-crypto/.upstream/`
  and runs `git am`.
- A small workspace there uses `[patch."https://github.com/matrix-org/matrix-rust-sdk"]` and `[patch.crates-io]`
  to point at the patched paths.
- Rebasing is `git am` onto a new SHA, then regenerating the series.

A vendored subtree of the needed crates is the alternative: about 121k Rust lines (crypto 72k, common 16k, indexeddb 18k,
sqlite 12k, ffi 5k, and others). It is self-contained for Docker builds, but it hides the diff and makes rebases worse.
Use it only if builds must be offline.

**Stations:**

- **S3.0 Scaffold.** Pins, apply script, a CI job that applies the series, plus checks on native, wasm32, IDB, crypto-ffi
  and wasm-binding (the probe already run here) and the upstream test suite as a gate.
- **S3.1 pqolm persistence** (our crate). Serde pickles of `PrekeyStore` (seeds, LR, replay, fallback record, published
  flags), `SessionRecord::from_json`, rotation helpers taking `now`. Vectors unchanged.
- **S3.2 Patch 1: names and records.** Feature `x-hybrid-olm`; `ALGORITHMS`; to-device variant with `x.kem`; `Session`
  record plus pickle field; record-based `algorithm()`; room-algorithm mapping to Megolm v1.
- **S3.3 Patch 2: prekeys.** Upload of 50 ML-KEM OTKs plus LR beside the Curve25519 fallback; fallback through the
  `PrekeyStore`; counts from sync and upload responses (25 threshold); rotation on use (1 h), after 7 d and 14 d grace;
  a `retire_after_restore()` API.
- **S3.4 Patch 3: initiator.** Two claims and pairing; `pqolm::create_outbound`; hybrid-only session choice in
  `Device::encrypt` and missing-session detection; tests with two-machine helpers.
- **S3.5 Patch 4: responder and durability.** `pqolm::create_inbound` in `decrypt_olm_message`; one atomic
  `save_changes` (account, prekeys, replay, session, record, group sessions); generation CAS in memory, SQLite and IDB;
  fault-injection crash tests; integration tests on all three backends.
- **S3.6 Patch 5: refusals and trust.** Classical Olm in and out; backup; dehydration (feature off); imports and history
  bundles; stock room algorithm; forced `IdentityBasedStrategy`; responder trust gate; negative tests for spec §10 and §12.
- **S3.7 WASM.** Binding patch series, TypeScript Web Locks wrapper with machine re-creation on generation change,
  two-tab replay test in headless Chromium.
- **S3.8 Native.** crypto-ffi patch, Swift xcframework and Kotlin builds, two-process SQLite replay test.
- **S3.9 Containment measurement.** Rebase the whole series onto the newest upstream main (`e80ca8e8` or later).
  Record conflicts and the lines inside upstream.

**Tripwires that mean "not contained, escalate":**

- More than about 2,000 lines inside upstream files.
- Any required upstream store schema migration.
- A rebase onto one release taking more than about a day.
- The CAS or transaction cannot be made atomic on IDB.
