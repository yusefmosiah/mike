# S3.7 and S3.8: the two bindings — design and probes

Mission 21, station S3, work packages S3.7 (browser/WASM binding) and S3.8
(native Swift/Kotlin FFI binding). Written 2026-12-11 against local `main`
(`6ffa3384`), series at 1,683 upstream lines (1,647 matrix-rust-sdk, 36
matrix-sdk-crypto-wasm).

Every claim carries one of three marks:

- **[BUILT]**: built and run in scratch (`/private/tmp/s37`); output quoted.
- **[READ]**: read in source (upstream at the pins, matrix-js-sdk 45.3.0-rc.1,
  this repository).
- **[INFERRED]**: reasoned, not tested.

Nothing was written inside the repository. The scratch tree is a copy of
`packages/{pqolm,matrix-crypto,brand}` with `apply.sh` re-run (the
repository's own `.upstream/` clone was stale, at an older series; the
scratch one carries all 20 + 7 patches).

---

## 0. Answers in short

1. **Web client stack: (b), a thin client of our own** in TypeScript over the
   Matrix client-server API and our crypto binding, not matrix-js-sdk and not
   matrix-rust-sdk on WASM. The decisive reason is S7: with D-MOBILE-STORE's
   default, the mobile web view must not run the WASM crypto, so the client
   logic has to sit above a crypto interface that a native plugin can
   implement too. matrix-js-sdk cannot do that: its crypto backend is the
   wasm `OlmMachine` itself. It also breaks four caller rules without
   patches (§1).
2. **The thin-binding route works.** [BUILT] A crate of ours that depends on
   the patched `matrix-sdk-crypto-wasm` as an rlib is the cdylib. Every
   upstream export lands in our module: the export set is upstream's 125
   names plus our 5, nothing missing. Upstream's JS loaders (`index.mjs`,
   `node.mjs`) work unchanged because wasm-pack's `--out-name` keeps the file
   names. Two hybrid machines did the full flow through the built package,
   in debug and release: keys upload, cross-signing, two claims, share,
   encrypt, decrypt. A Next 16 production build bundles it, and it opens an
   IndexedDB store in Chrome. The same shape works for the FFI. [BUILT] A
   wrapper crate over `matrix-sdk-crypto-ffi` builds for macOS, the iOS
   simulator, iOS devices and Android arm64. `uniffi-bindgen` in library mode
   generates Swift and Kotlin for it and the upstream crates, and the Swift
   ran on macOS and inside an iOS 27 simulator.
3. **Upstream lines: 10 for S3.7 and 10 for S3.8** [BUILT, counted with `git
   diff --shortstat`]. In each binding, one line adds `rlib`/`lib` to
   `crate-type`, and an 8-line `#[cfg(feature = "x-hybrid-olm")]`
   `#[doc(hidden)]` accessor exposes the inner machine. The series goes from
   1,683 to **1,703**.
4. **Cross-tab: one owner tab, not a lock per operation.** The owner holds a
   Web Locks lock for its whole life. Other tabs show "open in another tab"
   and can take over. The new owner always re-creates its machine from the
   store. The compare-and-swap stays the safety net (§3.5). [BUILT] A
   two-tab headless Chrome probe covered the lock blocking a second tab, the
   hand-over with the same identity, steal (the old holder gets
   `AbortError`), a background tab keeping the lock, and a stale tab with no
   lock: its writes were absorbed by the compare-and-swap with no error.
5. **Replay records:** move the compare-and-swap head to a slot of its own
   now: about 25 to 35 upstream lines, inside S3.7. Defer moving the replay
   entries to rows of their own: about 80 to 120 lines. A probe gates the
   deferral: release-wasm IndexedDB write time at a full record (§4).
6. **Budget:** 1,703 with the bindings, about 1,735 with the head slot. That
   is about 265 left under 2,000. No overage, so no owner decision is needed
   on D-CONTAINMENT.
7. **New finding (item 42 is worse in the browser than recorded).** [BUILT]
   `encryptRoomEvent` with no shared session panics. On wasm that is a trap
   that killed the Node process (in a browser, the module instance is dead
   until reload). The wrapper crate adds `encryptRoomEventChecked`, which
   returns an error instead [BUILT]. On FFI the panic surfaces as
   `rustPanic` [BUILT, Swift].

---

## 1. Which client stack sits on top

### 1.1 What S5 needs

- 1:1 and group rooms, with create, invite and accept.
- Sending and receiving text, real-time sync and a timeline.
- Unread counts.
- Device verification by emoji (SAS) and QR.
- Key-change acknowledgement, with sending blocked until it is given.
- The first-login cross-signing bootstrap (S4b §4) and second-device
  verification (S4b §5).
- Plain-words notices for the D-RECOVERY consequences.

### 1.2 Option (a): matrix-js-sdk with our crypto build substituted

[READ] matrix-js-sdk 45.3.0-rc.1, the newest; it pins
`@matrix-org/matrix-sdk-crypto-wasm` at exactly `19.1.0`, and nothing
released pins 19.2.0 yet. Its `rust-crypto` adapter (7,586 lines) consumes
the binding's classes directly. What it does with a hybrid-only core:

| Place | What it does | Effect on a hybrid room |
|---|---|---|
| `rust-crypto.ts:1846` `onCryptoEvent` | Accepts `m.room.encryption` only if `algorithm === "m.megolm.v1.aes-sha2"`; otherwise logs "ignoring crypto event with invalid algorithm" and returns | The room never gets crypto settings or a `RoomEncryptor` |
| `client.ts:3200` `shouldEncryptEventForRoom` | `room.hasEncryptionStateEvent()` is true, so it encrypts | `encryptEvent` throws "Cannot encrypt event in unconfigured room". **Fails closed: no plaintext is sent** [READ], but no message is sent either |
| `rust-crypto.ts:459` `isEncryptionEnabledInRoom` | `Boolean(roomSettings?.algorithm)` | False for hybrid rooms, since the settings were never set |
| `RoomEncryptor.ts:197` | Throws unless `encryptionSettings.algorithm === "m.megolm.v1.aes-sha2"` | Must be patched |
| `RoomEncryptor.ts:259`, `libolm_migration.ts:391` | Sets `EncryptionAlgorithm.MegolmV1AesSha2` | Fine: S3.6 maps it to the hybrid algorithm |
| `device-converter.ts:65` | Reports device algorithms as stock names | Cosmetic |
| `KeyClaimManager.ts:79` | Calls `getMissingSessions` **once** per share | Violates the item-21 rule: the first share after a new device appears misses it |
| `sync.ts:882` and `sync.ts:2017` | `setSyncToken(data.next_batch)` **before** processing ("so if something barfs on an event we can skip it"); a failing `processSyncChanges` is logged and swallowed ("the sync token has already been advanced") | **Violates "do not advance past a failed `receive_sync_changes`"**; a refused write's to-device events are lost |
| `rust-crypto.ts:231` | `checkKeyBackupAndEnable()` at start; `PerSessionKeyBackupDownloader` on every UTD; `bootstrapSecretStorage`, `startDehydration`, QR login and secrets bundles on request | Backup stays disabled, so it is harmless noise. The secret storage and dehydration paths must never be called (S4b §4.3 default (i)); S3.6 refuses dehydration |
| Event decryption (`EventDecryptor`) | Passes raw JSON to `decryptRoomEvent`; no algorithm check in JS | Works [INFERRED from [BUILT] wasm decryption] |
| Multi-tab | matrix-js-sdk has no cross-tab ownership; Element Web adds its own session lock | We would write the lock anyway |

The patch for (a) is small in lines: about 60 to 120, in a fork or with
`patch-package`. Of that, `sync.ts`'s token ordering is the hard part: the
token has to be committed after successful crypto processing, in both the
v2 and sliding-sync paths. But it is a second patch series, against a
75k-line SDK that releases every two weeks. It pulls in features we must
keep switched off (backup, 4S, dehydration, RTC, threads), and it binds the
UI to wasm classes the native path cannot provide.

### 1.3 Option (c): matrix-rust-sdk (`matrix-sdk` and `matrix-sdk-ui`) on WASM

[READ] README open item 44: ruma's typed enums reject
`x.megolm.v1.aes-sha2.olm-mlkem768` ("unknown variant"), and `matrix-sdk`'s
base and UI timeline parse encrypted events with them. That needs patches
in `matrix-sdk-base`/`-ui`, which count against the limit. Open item 18
(dehydration in `matrix-sdk` overwrites the 4S pickle key) also needs a
patch. And it is a third, much larger binding (`matrix-sdk-ffi` on mobile).
I did not build it; it is rejected on containment grounds alone.

### 1.4 Option (b): a thin client of our own

The feature set above is small. Estimated in TypeScript, [INFERRED]:

| Part | Lines (est.) |
|---|---|
| HTTP client (login via S4b JWT, refresh, `/sync` v2 long-poll, `/send` with txn ids, `/createRoom`, `/invite`, `/join`, `/messages`, `/keys/*`, `/sendToDevice`, `/receipts`) | 450 |
| Sync engine (single flight, token commit after crypto, room state reduction, timelines, invites) | 600 |
| Crypto driver (the caller rules, §3.4) | 400 |
| Verification flows (SAS emoji; QR show and scan; the binding's state machines do the protocol) | 300 |
| Identity-change tracking and acknowledgement | 150 |
| Unread counts (server `unread_notifications` plus local read markers) | 100 |
| Local persistence of the sync token, room summaries and timeline window (IndexedDB) | 250 |
| **Total, excluding UI** | **about 2,250** |

Plus tests: unit tests against a fake homeserver like the one in
`probe/e2e.mjs`, which took 125 lines, and integration against
`infra/matrix-local`.

### 1.5 Recommendation

**(b) for the web**, with the crypto behind a platform-neutral port.

**S7's native path:** the same TypeScript client runs in the Capacitor web
view, but its `CryptoPort` is a Capacitor plugin over the FFI wrapper crate
with SQLite (D-MOBILE-STORE default). The iOS Notification Service
Extension links the same xcframework directly (§5).

The port, sketched (every value crosses as JSON or strings, so a Capacitor
bridge can carry it):

```ts
interface CryptoPort {
  open(user: string, device: string): Promise<{ identityKeys: { ed25519: string; curve25519: string } }>;
  close(): Promise<void>;
  // sync: the only entry point that writes to-device state
  receiveSync(input: { toDevice: unknown[]; changed: string[]; left: string[];
                       otkCounts: Record<string, number>; unusedFallback: string[] | null })
    : Promise<{ toDevice: ProcessedToDevice[] }>;          // throws: do not advance the token
  outgoingRequests(): Promise<OutgoingRequest[]>;           // {id, type, body}
  markRequestSent(id: string, type: RequestType, response: string): Promise<void>;
  updateTrackedUsers(users: string[]): Promise<void>;
  // rooms
  setRoomEncrypted(roomId: string, opts: { rotationMs?: number; rotationMsgs?: number }): Promise<void>;
  missingSessions(users: string[]): Promise<OutgoingRequest | null>;
  shareRoomKey(roomId: string, users: string[]): Promise<OutgoingRequest[]>;
  encrypt(roomId: string, type: string, content: string): Promise<string>;   // the checked variant
  decrypt(event: string, roomId: string): Promise<{ clearEvent: string; senderDevice?: string;
                                                    verified: boolean; algorithm: string }>;
  // trust
  bootstrapCrossSigning(): Promise<OutgoingRequest[]>;
  identity(user: string): Promise<IdentityState>;           // needsApproval, pinViolation, previouslyVerified, verified
  acknowledgeIdentity(user: string): Promise<void>;         // pin_current_master_key or withdraw_verification
  verification: VerificationPort;                           // request, accept, start SAS, emoji, confirm, cancel, QR
  // hybrid upkeep
  prekeyHealth(): Promise<HybridPrekeyHealth>;
  retireAfterRestore(): Promise<void>;
}
```

`WasmCrypto implements CryptoPort` lives in our TypeScript package and adds
the Web Locks ownership. `NativeCrypto implements CryptoPort` is the
Capacitor plugin's JS facade. The sync engine, the caller rules and the UI
are shared.

---

## 2. The WASM binding as a thin crate of ours

### 2.1 What was built [BUILT]

The scratch crate `packages/matrix-crypto/wasm-binding/`, named
`hybrid-crypto-wasm` (name-neutral), is 85 lines of Rust plus a 39-line
`Cargo.toml`. Its parts:

- `crate-type = ["cdylib"]`.
- A path dependency on `../.upstream/matrix-sdk-crypto-wasm` with
  `x-hybrid-olm`.
- The same `[patch."https://github.com/matrix-org/matrix-rust-sdk"]` section
  as wasm patch 0001, pointing at `../.upstream/matrix-rust-sdk/crates/*`.
- An empty `[workspace]`.
- `Cargo.lock` seeded from `locks/wasm.Cargo.lock`.
- Upstream's release profile (`opt-level = 'z'`, `lto`, one codegen unit),
  because profiles are only read from the top crate.

The upstream change, the whole of it (`git diff --shortstat`: 2 files, +9
−1 = 10):

```diff
--- Cargo.toml
-crate-type = ["cdylib"]
+crate-type = ["cdylib", "rlib"]
--- src/machine.rs
+#[cfg(feature = "x-hybrid-olm")]
+impl OlmMachine {
+    #[doc(hidden)]
+    pub fn inner(&self) -> &matrix_sdk_crypto::OlmMachine {
+        &self.inner
+    }
+}
+
```

The accessor sits in a plain `impl`, not the `#[wasm_bindgen]` one, so it
is not exported to JS. No field or `From` was public before: `inner` is
private, and `RoomId` and friends are `pub(crate) inner`. Our functions
therefore take room ids as strings and parse them with ruma.

Build: `wasm-pack build --no-pack --target bundler --out-dir pkg
--out-name matrix_sdk_crypto_wasm --weak-refs [--release]`. This is
upstream's `scripts/build.sh` line plus `--out-name`.

### 2.2 What was observed [BUILT]

- **The dependency's exports land in our module.** The `.d.ts` export names
  are upstream's 125 classes, functions and enums plus our 5:
  `HybridPrekeyHealth`, `hybridPrekeyHealth`, `hybridRetireAfterRestore`,
  `hybridRoomAlgorithm` and `encryptRoomEventChecked`. That is a strict
  superset (`diff` of the export lists), and the `.wasm.d.ts` raw exports
  likewise.
- `#[wasm_bindgen(start)]` from the dependency still runs, and
  `__wbindgen_start` is present.
- **Foreign classes as parameters work.** Our `fn
  hybrid_prekey_health(machine: &matrix_sdk_crypto_wasm::machine::OlmMachine)`
  takes upstream's JS `OlmMachine` object, because the ABI traits live in the
  dependency and both sides' glue is generated into one `_bg.js`.
- **Upstream's JS glue carries over.** `index.mjs`, `node.mjs` and
  `index.d.ts` were copied verbatim; the file names are unchanged thanks to
  `--out-name`, and the wasm import module name `./matrix_sdk_crypto_wasm_bg.js`
  is the same. The babel CJS step and the `wasm-opt --strip-debug` step of
  `build.sh` apply unchanged; the strip step was run by hand.
- **The two-machine flow, in Node** (`probe/e2e.mjs`, a fake homeserver in
  memory), both in the debug build and in the release build with
  `wasm-opt --strip-debug`:

```
uploaded OTK algs for bob: [ 'signed_curve25519', 'x.mlkem768' ] fallbacks: [ 'signed_curve25519', 'x.mlkem768' ]
health A: { needsRetirement: false, waitingForUpload: false, waitingReports: 0, lastError: undefined, rotationHeldBack: undefined }
getMissingSessions rounds: 2 [ '... claimed signed_curve25519 one-time', '... claimed x.mlkem768 one-time' ]
share requests: 1 inbox types: [ 'm.room.encrypted/x.olm-mlkem768.v3' ]
room event algorithm: x.megolm.v1.aes-sha2.olm-mlkem768
bob decrypted: hello hybrid senderDevice ALICE
stock share refused: Error: the Encrypted message has been encrypted with a unsupported algorithm.
exportRoomKeys: []
retire ok
checked encrypt without share -> Error: no shared, unexpired room key for this room: share first
checked encrypt in shared room -> x.megolm.v1.aes-sha2.olm-mlkem768
```

  `getMissingSessions` needed two rounds for one new device: the item-21
  loop, observed. The stock-algorithm share error message is misleading;
  the wrapper maps it.
- **Raw `encryptRoomEvent` without a share:**
  `panicked at ... group_sessions/mod.rs:217:54: Session wasn't created nor
  shared`, then `RuntimeError: unreachable`, and the Node process exited. A
  later call on the same machine never ran.
- **A Next 16.4.2 production build** (scratch app, same `next` and `react`
  versions as `frontend/`, Turbopack) bundled the package. The wasm was
  emitted as `.next/static/media/matrix_sdk_crypto_wasm_bg.<hash>.wasm`
  through upstream's `new URL(..., import.meta.url)`. Headless Chrome then
  rendered `ok alg=x.megolm.v1.aes-sha2.olm-mlkem768 reqs=2 waiting=true
  open=92ms`: a new machine on IndexedDB, health read, release build.

### 2.3 Package layout and size [BUILT]

```
hybrid-crypto-wasm/          (npm package, private, in our tree)
  package.json              exports: types → pkg/matrix_sdk_crypto_wasm.d.ts (+ hybrid.d.ts), import → index.mjs, node → node.mjs
  index.mjs, node.mjs, index.cjs, node.cjs, index.d.ts   copied from upstream at the pin (Apache-2.0)
  pkg/matrix_sdk_crypto_wasm_bg.{js,cjs,wasm,wasm.d.ts}, pkg/matrix_sdk_crypto_wasm.d.ts
  LICENSE (Apache-2.0, upstream) + NOTICE (AGPL-3.0 for pqolm/glue, see §7)
```

| wasm | raw | gzip -9 | brotli 11 |
|---|---|---|---|
| upstream 19.2.0 from npm | 4,927,423 | 1,798,524 | 1,320,483 |
| ours, release, `-Oz -g` (wasm-pack) | 8,482,824 | 2,312,615 | 1,599,884 |
| ours, release, then `--strip-debug` (as `build.sh` ships) | 5,331,996 | 1,958,974 | 1,438,968 |

That is +8 % raw and +9 % brotli over upstream, for ML-KEM, pqolm and the
glue.

### 2.4 Fallback routes, if the rlib route had failed

It did not fail, but the counts for the record:

- An `include!` of our file from one patched line in `lib.rs` costs about 2
  upstream lines. It keeps our code out of the counter while making it part
  of upstream's crate: against the spirit of the limit, since a rebase
  conflict there is ours to resolve all the same.
- Patching the exports in place costs 200 to 350 lines (the sizing's
  estimate).

The rlib route is better than both: the counted change is 10 lines and
cannot grow with the surface.

---

## 3. The exported surface, and the TypeScript wrapper

### 3.1 What crypto-wasm 19.2.0 already exports [READ, generated `.d.ts`]

- `UserIdentity.pinCurrentMasterKey()`, `withdrawVerification()`,
  `wasPreviouslyVerified()`, `hasVerificationViolation()` and
  `identityNeedsUserApproval()`: the acknowledgement surface exists;
  nothing to add.
- The SAS and QR verification classes, and `bootstrapCrossSigning`.
- `InboundGroupSession` has a **private constructor**: the
  provenance-bypassing constructors (`from_room_key_content`, `new`,
  `from_export`) are not reachable from JS. ✓
- Stay exported but are refused or empty by S3.6:
  - `exportRoomKeys` (returns `[]` [BUILT]), `importRoomKeys`,
    `importExportedRoomKeys` and `importBackedUpRoomKeys`;
  - the backup calls, `exportSecretsBundle` and `importSecretsBundle`;
  - `dehydratedDevices()` and `buildRoomKeyBundle`.
- `Migration.migrateBaseData` and friends (the libolm migrations) are
  patched by S3.6 but are not wanted at all.

### 3.2 What our crate adds

Built: the first five rows. Designed: the rest.

| Export | Why | Status |
|---|---|---|
| `hybridPrekeyHealth(machine)` → `{needsRetirement, waitingForUpload, waitingReports, lastError, rotationHeldBack}` | Rules section: surface it | [BUILT] |
| `hybridRetireAfterRestore(machine)` | Restore rule | [BUILT] |
| `hybridRoomAlgorithm()` | The name for `m.room.encryption` and for labelling decrypted events | [BUILT] |
| `encryptRoomEventChecked(machine, roomId, type, content)` | Item 42: checks the store's outbound session is present, `shared()` and not `expired()`, then encrypts; otherwise an error. The check and the encrypt are two awaits; with one owner tab nothing else rotates in between [INFERRED] | [BUILT] |
| `hybridPrekeyCounts(machine)` (unpublished, published and record sizes) | Diagnostics (item 10) | designed; `Account::hybrid_prekeys` is public |
| `hybridNextDeadline(machine)` | Item 11's timer | designed (glue) |

**Algorithm naming.** The binding cannot name the hybrid algorithm as an
enum variant without an upstream change, which is a counted line in
`encryption.rs`, several with the `From` arms. Keep S3.6's mapping: in a
feature-on build `MegolmV1AesSha2` means the hybrid algorithm, and
`Unknown` means stock, which is refused. The TypeScript wrapper never shows
the enum. It writes `hybridRoomAlgorithm()` into `m.room.encryption`
content and room settings.

**`EncryptionInfo` for hybrid events, in the binding layer.** In a
feature-on build only hybrid room events decrypt (S3.6), so the wrapper's
`decrypt()` returns `algorithm: hybridRoomAlgorithm()` for every success.
It reads `content.algorithm` of the raw event and asserts it, which costs
nothing. No `matrix-sdk-common` change is needed. Open item 5 can close as
"done in the binding layer". [INFERRED; the decrypt success itself is
[BUILT]]

**Never expose** from our TypeScript facade:

- the import, export, backup, secrets-bundle, dehydration, history-bundle,
  QR-login (`qr_login`) and libolm-migration calls;
- the raw `encryptRoomEvent`;
- `setRoomSettings` with an enum chosen by the caller.

They stay in the raw module, which is acceptable because the facade, not
the module, is the API S5 imports. An architecture test in `frontend/` can
forbid importing the raw module outside the crypto driver.

### 3.3 The FFI equivalent

See §5. It also needs `hybrid_set_room_encrypted` and
`hybrid_share_room_key`, because the FFI's enum cannot name the hybrid
algorithm at all and its `get_room_settings` errors on a hybrid room
[BUILT].

### 3.4 The TypeScript crypto driver (our tree), enforcing the caller rules

- **Single-flight sync pump.** One loop; at most one `/sync` in flight. For
  each response, call `port.receiveSync(...)` **first**. Only if it
  resolves, process the rooms and *then* persist `next_batch`. If it
  throws, keep the old token and retry with back-off: the server redelivers
  the to-device events, as the series assumes. Room timeline events from
  the failed batch are processed only on the retry, to keep one order.
  Persist the token in the same IndexedDB database, in a store of our own,
  not the crypto store.
- **Outgoing requests loop.** After each sync and after each crypto call
  that can enqueue requests (share, verification, cross-signing), drain
  `outgoingRequests()`. Send each request and call `markRequestSent` with
  the response. Only one `KeysUpload` may be in flight (open item 17):
  track it by id and skip a new upload while one is outstanding.
- **Before every share:** call `missingSessions(users)` in a loop until
  `null`, sending each claim and marking it sent (item 21; the probe needed
  2 rounds). Then call `shareRoomKey`, send its to-device requests, and only
  then `encrypt` (the checked variant). If the share fails with
  `VerifiedUserChangedIdentity` or `CrossSigningNotSetup`, surface it to the
  UI (S4b §6); never encrypt after a failed share (item 42).
- **Kept events seen twice.** Dedupe released to-device events by
  `(sender, type, content hash)`. For verification events also key on
  `transaction_id`. Keep a bounded LRU persisted next to the sync token, so
  a restart does not re-show a verification prompt. Room events are deduped
  by `event_id` as usual.
- **Rotation timer** at `hybridNextDeadline`, if built, and **health
  polling** after each sync. When `needsRetirement` is set, or on the first
  start after a store restore, call `retireAfterRestore`. If keys are
  waiting, send the upload first, then retire.
- **Identity changes:** after each `/keys/query` response, recompute the
  per-room "paused" state from `identityNeedsUserApproval` and
  `hasVerificationViolation`. Acknowledging calls `pinCurrentMasterKey` or
  `withdrawVerification`, then re-shares.

### 3.5 The cross-tab design

**Recommendation: one owner tab, and machine re-creation at every
hand-over.**

- On start a tab calls `navigator.locks.request("<namespace>-crypto-owner",
  cb)`. The callback creates the machine with
  `OlmMachine.initialize(user, device, storeName, passphrase)` and holds the
  lock until the tab unloads. The namespace must be name-neutral and
  per-account, for example `chat-crypto:<user id>`.
- A second tab waits on the same request and shows "Chat is open in another
  tab", with a "Use here" button.
- "Use here" first posts on a `BroadcastChannel`, asking the owner to
  release. The owner stops its pump, awaits in-flight calls, calls
  `machine.close()` and resolves the lock. Only if that does not happen
  within about 5 s does the second tab request with `{steal: true}`.
- An owner whose lock is stolen gets an `AbortError` on its request promise
  [BUILT]. It must stop issuing crypto calls at once and show the notice.
- The new owner always initializes from the store, so no cached account,
  session or outbound group session is stale.

Why one owner rather than locking each store-writing operation:

- **Safety beyond the account.** The compare-and-swap protects the
  account's prekeys only. Two tabs with live machines also hold cached Olm
  ratchets and **outbound Megolm sessions**. Two tabs encrypting on the same
  outbound session from the same cached index would reuse a message index.
  Element Web forbids a second tab for this reason. A per-operation lock
  does not fix stale caches; only re-creating the machine on every
  acquisition would, and that costs an init per operation: 51 to 123 ms
  debug in the probe, plus all caches cold.
- **Liveness.** With a single writer, the contention the series measured
  (three writers losing syncs) cannot occur in normal use.
- **Background tabs.** Web Locks do not depend on timers. The probe held
  the lock with its page in the background for 3 s and
  `navigator.locks.query()` still showed it held. This removes sizing risk 2
  (leased locks throttled in background tabs) for the browser.

The BroadcastChannel leader-and-proxy alternative (one tab owns the
machine, the others proxy every call) gives several live chat tabs. It
needs request/response plumbing for every port method, and a failover that
is the hand-over above anyway. It is more code and more failure modes for a
feature S5 does not need. Defer it.

The compare-and-swap stays the backstop for the windows the lock cannot
close: a steal during an in-flight IndexedDB transaction, or a tab that
ignores the lock (bug or old build).

**The probe** [BUILT]: `probe/tabs.mjs` and `probe/tab.html`, headless
Chrome via Playwright, two pages on one origin, release build:

```
A own: owner
B own while A holds: still waiting
A open ms: 411                       (new account on IndexedDB, debug)
A mark uploaded: ok / A sync: ok
B open (no lock) ms: 123             (a misbehaving tab with a stale machine)
A sync (low counts -> new keys, account write): ok; A mark uploaded: ok
B (stale) sync with low counts: ok   (its write was refused by the CAS and redone internally)
B (stale) second sync: ok
B pending upload: n=80; B mark uploaded: ok; B health: no error
B own after A released: owner
B re-open ms: 51 same identity: true
B pending upload after hand-over: null   (A's upload state is in the store)
A steal: owner  B lost: AbortError: Lock broken by another request with the 'steal' option.
locks held after 3 s with A in background: {"held":[{... "name":"chat-crypto-owner"}]}
```

The stale-tab run is a liveness observation, not a proof. The series'
idb-tests already prove that nothing is accepted twice.

---

## 4. Replay records and the compare-and-swap head (open item 16)

**Today** [READ]: each store's `hybrid_check_generation` reads `CORE/account`
inside the write transaction (IndexedDB `crypto_store/mod.rs:570`, SQLite
`crypto_store.rs:235`). It decrypts the whole value (store cipher) and
deserializes it as `StoredGeneration`; serde skips the other fields but
still scans them. Then it writes the whole new pickle. The cost is
therefore one full read, decrypt and parse plus one full write per account
write. The reviewer measured: 15 KB fresh, 442 KB with one full replay
record; IndexedDB debug-wasm writes of 60 ms grew to 159 ms.

**A full record is attacker-reachable** [INFERRED]. Anyone can drain a
device's one-time keys with `/keys/claim`, after which first messages go to
the last-resort prekey. Each accepted one adds an entry, up to 10,000
before the forced rotation. So the bad case is an availability attack
(slower syncs), bounded, not a correctness issue.

**Design A: the head slot. Recommended now, in S3.7.**

- Each backend writes a second small value in the same transaction:
  - IndexedDB: `CORE` under key `x-hybrid-olm.head`;
  - SQLite: `kv` row `x-hybrid-olm.head`;
  - memory store: unchanged, it is in memory.
- The value holds only the `PickleHead` (generation and last write id),
  encrypted with the store cipher like any value.
- The check reads the head slot. If it is absent (a store written before
  this change, or by a build without it), it falls back to reading the
  account as today. That is the only migration and costs no schema change.
- The encoding, the fallback decision and the comparison go in the glue:
  `responder::head_value(pickle)` and `check_generation_head`.
- A build without the feature rewrites the account without updating the
  head. The next feature-on write then sees a head that disagrees with the
  account's own head; the rule is "if both exist and differ, trust the
  account". That needs one read of the account in that rare case only. Or
  simpler: the feature-off build drops the prekeys anyway, and the
  `PREKEYS_MARK` path already handles that state at load.
- Upstream lines [INFERRED from the shape of the existing calls]: IndexedDB
  about 12 (one more `put` and a changed `get` key, behind `cfg`), SQLite
  about 10, plus 3 to 5 in shared call sites. **About 25 to 35.** It
  removes the read, decrypt and parse of the large blob. The write stays.
- Test: an idb-tests and series-tests case that a stale write is refused
  through the head slot alone, and that an old store (no head) still works.

**Design B: replay entries as rows. Defer, with a gate.**

pqolm already supports it [READ]: `InboundChanges::replay_entry`,
`PrekeyStore::from_pickle_with_replay`, `pickle_without_replay`,
`replay_rows_to_delete`. Each backend would write one row per accepted
first message under a last-resort prekey (`x-hybrid-olm.replay.<key
id>.<tag hex>` in `CORE` or `kv`), delete rows for erased records, and on
load prefix-scan them into the store. That is about 25 to 35 lines per
backend, plus `Account` load and pickle plumbing: **about 80 to 120** in
all.

**Gate for the deferral.** Measure one IndexedDB `save_changes` in the
**release** wasm build, which is what users run; the 159 ms was debug, and
release wasm is typically several times faster [INFERRED]. Measure at 0,
1,000 and 10,000 entries with design A in place. If the 10,000-entry write
exceeds about 50 ms per sync in release, do design B before S5's first real
users; otherwise leave it in the audit list. This is an idb-tests timing
probe, kept out of CI per the flaky-test rules.

---

## 5. The native FFI binding (S3.8)

### 5.1 What was built [BUILT]

The scratch crate `packages/matrix-crypto/ffi-binding/`, named
`hybrid-crypto-ffi`, is 118 lines of Rust plus 26 of `Cargo.toml`. It is
`crate-type = ["cdylib", "staticlib"]`, with path dependencies on the
patched `matrix-sdk-crypto-ffi` and `matrix-sdk-crypto` (`x-hybrid-olm`),
uniffi 0.32.2 (the workspace's version), and `Cargo.lock` from
`locks/sdk.Cargo.lock`.

The upstream change (+9 −1 = 10):

```diff
--- bindings/matrix-sdk-crypto-ffi/Cargo.toml
-crate-type = ["cdylib", "staticlib"]
+crate-type = ["cdylib", "staticlib", "lib"]
--- bindings/matrix-sdk-crypto-ffi/src/machine.rs
+#[cfg(feature = "x-hybrid-olm")]
+impl OlmMachine {
+    #[doc(hidden)]
+    pub fn inner(&self) -> (&InnerMachine, &Runtime) {
+        (&self.inner, &self.runtime)
+    }
+}
+
```

The runtime has to come out with the machine: the SQLite pool must be
dropped and driven inside tokio.

Exports, all `#[uniffi::export]` free functions taking upstream's
`Arc<OlmMachine>` as an external type:

- `hybrid_prekey_health`, `hybrid_retire_after_restore` and
  `hybrid_room_algorithm`;
- `hybrid_set_room_encrypted`: room settings with the hybrid algorithm,
  which upstream's `set_room_algorithm` cannot express;
- `hybrid_share_room_key`: builds `matrix_sdk_crypto::EncryptionSettings`
  with the hybrid default and returns upstream's FFI `Request` values;
  upstream's `share_room_key` would map `MegolmV1AesSha2` to the *stock*
  algorithm, which is refused;
- `hybrid_encrypt_checked`.

Results:

| Target | Result |
|---|---|
| macOS host `cargo build` (dylib and staticlib) | ✓ |
| `uniffi-bindgen generate --library ... --language swift` and `kotlin` | ✓ Four modules each: `hybrid_crypto_ffi`, `MatrixSDKCrypto` (upstream's), `matrix_sdk_crypto` and `matrix_sdk_common`. Our Swift `hybridPrekeyHealth(machine: OlmMachine)` takes upstream's class; Kotlin packages `uniffi.hybrid_crypto_ffi` and `org.matrix.rustcomponents.sdk.crypto` (upstream's `uniffi.toml` package name is honoured) |
| Swift compiled against the macOS dylib and run | ✓ (output below) |
| `aarch64-apple-ios-sim` staticlib | ✓ |
| `aarch64-apple-ios` | ✓ with `IPHONEOS_DEPLOYMENT_TARGET=16.0`. Without it, upstream's own `matrix-sdk-crypto-ffi` **cdylib** fails to link (`___chkstk_darwin` from blake3 NEON; the default target is iOS 10). Our build script must set it; upstream's script does not hit this because it builds only staticlibs [INFERRED] |
| `xcodebuild -create-xcframework` (device and simulator, headers and merged modulemap, as in upstream's `build_crypto_xcframework.sh`) | ✓ `HybridCryptoFFI.xcframework` with `ios-arm64` and `ios-arm64-simulator` |
| Swift probe compiled for `arm64-apple-ios16.0-simulator` and run inside an iPhone 17e iOS 27.1 simulator (`simctl spawn`) | ✓ Same output as on macOS, store under the simulator's tmp |
| Android `cargo ndk -t arm64-v8a build` (NDK 27.3 in `~/Library/Android/sdk`) | ✓ `libhybrid_crypto_ffi.so` |
| Kotlin compiled and run | ✗ Not attempted: no `kotlinc` here and no Gradle project; an emulator and system images exist |
| Release-size measurement of the native libraries | ✗ Not done; the debug staticlibs are about 1 GB and say nothing |
| An app, an NSE target, signing | ✗ Not attempted (S7) |

The Swift probe's output (macOS, and identical in the simulator):

```
room algorithm: x.megolm.v1.aes-sha2.olm-mlkem768
outgoing requests: 2
health: needsRetirement=false waitingForUpload=true waitingReports=0
upstream getRoomSettings on a hybrid room: Serialization(message: "Unsupported algorithm x.megolm.v1.aes-sha2.olm-mlkem768")
checked encrypt without share: Failed(message: "no shared, unexpired room key for this room: share first")
upstream encrypt without share: rustPanic("Session wasn't created nor shared")
```

Upstream's `getRoomSettings` fails on a hybrid room, so S3.8 should add
`hybrid_get_room_settings`. The plugin must use the hybrid functions,
never upstream's `share_room_key`, `set_room_algorithm` or
`get_room_settings`.

### 5.2 App and Notification Service Extension on one store

The NSE and the app are two processes on one SQLite store
(D-MOBILE-STORE). The compare-and-swap keeps writes correct. For liveness:

- **The lock upstream offers natively** [READ]: `matrix_sdk_crypto::Store::
  create_store_lock(key, config) -> CrossProcessLock<LockableCryptoStore>`
  (`store/mod.rs:1505`). It is the lease lock of
  `matrix-sdk-common/src/cross_process_lock.rs`, backed by each store's
  `try_take_leased_lock` (SQLite `crypto_store.rs:1894`). It lives in the
  **crypto** crate; `matrix-sdk`'s `spin_lock_store` only drives it. Our FFI
  wrapper can expose it with no upstream line through
  `machine.inner().0.store()`. It should do that as
  `hybrid_with_store_lock(holder, timeout)`, or as explicit
  acquire/release with a generation: if the lock generation moved, the
  holder must re-create its machine, as Element X's NSE does.
- **What the NSE does** (recommended):
  - open the store with the shared App Group path;
  - take the lease lock for reading only if writes might happen (they will
    not, below);
  - fetch the event by `event_id` from the homeserver and call
    `decrypt_room_event`, and nothing else;
  - **never** call `receive_sync_changes`, `outgoing_requests`,
    `mark_request_as_sent`, `share_room_key` or anything that writes.

  [READ] `decrypt_room_event_inner` (machine `mod.rs:2615`) writes nothing
  to the store. Its only side effect was the key request, which S3.6
  refuses. A machine opened on an existing account does not save at open,
  except an account that lost its prekeys to a feature-off build
  (`PREKEYS_MARK` path) [READ]. The plugin must not let the NSE open a store
  in that state: check `hybrid_prekey_health` or a "store ready" flag the
  app writes.
- **A first Olm message while only the NSE runs.** With `event_id_only`
  push, the NSE gets room events, never to-device events, so it never sees
  a first message and spends no keys. If the room key has not reached the
  store yet (it arrives by to-device, which only the app processes), the
  decrypt fails and the NSE shows the harmless "New message" fallback.
  **Recommendation: the NSE does not process to-device events at all.**
  Doing so would need the full sync transaction under the lease lock and a
  shared sync token between the two processes. That is possible (the
  compare-and-swap makes it safe), but it adds a sync owner to the NSE's
  30-second budget, so it is a later improvement, not the first release.

### 5.3 S7's plugin shape [INFERRED]

`mobile/plugins/` already holds a local plugin (`plugins/speech/`).
`plugins/chat-crypto/` would have:

- iOS: Swift over the xcframework, with the store in the App Group
  container;
- Android: Kotlin over the `.so` and the generated Kotlin;
- one JS facade implementing `CryptoPort`.

The NSE target links the same xcframework, not the plugin.

---

## 6. Line budget

| Change | Upstream lines | Where |
|---|---|---|
| S3.7: `crate-type` and accessor | 10 [BUILT, counted] | matrix-sdk-crypto-wasm |
| S3.8: `crate-type` and accessor | 10 [BUILT, counted] | matrix-rust-sdk/bindings |
| S3.7: compare-and-swap head slot (design A) | 25 to 35 [INFERRED] | indexeddb and sqlite crypto stores |
| **Total after S3.7 and S3.8** | **about 1,728 to 1,738** of 2,000 | |
| Deferred: replay rows (design B) | 80 to 120 [INFERRED] | would make it about 1,810 to 1,860 |

It fits, with about 260 lines left for S3.9's rebase fix-ups and the
audit's findings. No overage, so no D-CONTAINMENT escalation is needed. The
`verify.sh` counter needs no change: it already counts both trees.

One trim is possible: drop the `#[cfg]` and the blank line, 8 lines each.
It is not recommended, because the accessor should not exist with the
feature off.

Everything else lives in our tree:

| Part | Size |
|---|---|
| The two wrapper crates | about 100 + 150 lines of Rust in production form |
| The TypeScript driver | about 400 lines |
| The sync engine and client (S5) | about 2,000 lines |

---

## 7. Packaging into this repository

**Crates** (the names are name-neutral):

- `packages/matrix-crypto/wasm-binding/` (`hybrid-crypto-wasm`) and
  `packages/matrix-crypto/ffi-binding/` (`hybrid-crypto-ffi`).
- Each has its own `[workspace]` and a committed `Cargo.lock` seeded from
  `locks/*.Cargo.lock`. `verify.sh` gets a guard that they resolve as the
  locks do, as it does for `series-tests/`.
- Path dependencies point into `.upstream/`. They are build roots of ours,
  like `series-tests/`.
- The upstream JS loaders are copied in with a header naming the source
  commit.

**The TypeScript side.**
`packages/chat-crypto/` (name-neutral) holds:

- the `CryptoPort` interface;
- `WasmCrypto` with the ownership lock;
- the caller-rule driver;
- its unit tests, run with vitest against the built package in Node, like
  `probe/e2e.mjs`.

**How `frontend/` consumes it** (the AGENTS rule: a `paths` alias whose
target the Dockerfile copies). Choose a **checked-in build artefact plus a
reproducibility check**, not a Rust builder stage:

- `packages/chat-crypto/dist/` holds the built wasm package: about 5.3 MB
  `.wasm`, 0.5 MB JS, the `.d.ts` files, and a `BUILD-INFO` file recording
  the pins, the series hash, the toolchain, wasm-pack, wasm-opt and the
  sha256 of each file.
- `frontend/tsconfig.json` gets `"@chat-crypto": ["../packages/chat-crypto/index.ts"]`.
- `frontend/Dockerfile` gets `COPY packages/chat-crypto /packages/chat-crypto`.
- `architecture.test.ts` already checks that the alias and the COPY agree.
- [BUILT] Next 16 bundles the package's `new URL(..., import.meta.url)` wasm
  with Turbopack. For an aliased path outside `frontend/`, `turbopack.root`
  may need to be the repository root. This must be checked in the real
  frontend; it is a known Turbopack constraint: the scratch probe failed
  with a symlinked `node_modules` outside the root, then passed with the
  package inside it.

Why not a builder stage:

- the Rust and wasm toolchain plus cloning both upstreams would add an
  estimated 10 to 15 minutes to every cold frontend image build (the debug
  wasm build alone took 1 m 08 s warm, and release 3 m 23 s on this
  machine);
- it would put GitHub and crates.io on the image's critical path.

The trade-off is a 6 MB binary in git per rebuild. Keep rebuilds rare (only
when the series, the pins or the wrapper change), and enforce that with the
check below.

**The reproducibility check** (in `matrix-crypto.yml` and in `verify.sh`):

- rebuild the package from the pins with the pinned toolchain and wasm-pack
  0.14.0 and the same wasm-opt;
- compare the sha256 of the JS and `.d.ts` files exactly;
- compare the `.wasm` exactly where the build is deterministic (rustc and
  wasm-opt usually are, with `--remap-path-prefix` for the scratch path)
  [INFERRED: not tested twice];
- fail if `dist/` is stale relative to the series hash.

**CI and `verify.sh` steps to add:**

1. Build both wrapper crates (wasm32; host) `--locked`.
2. The Node end-to-end test (two machines, fake homeserver), which is
   `probe/e2e.mjs` turned into a test.
3. A headless-Chrome test of the ownership lock and a two-machine exchange
   on IndexedDB, which is `probe/tabs.mjs`. Use Playwright with Chrome, as
   the repository's e2e does, or `wasm-pack test --headless --chrome`, as
   idb-tests does.
4. `uniffi-bindgen` generation for both languages, to prove the bindings
   generate.
5. On macOS runners only (optional): the iOS simulator Swift probe.
6. The upstream line counter, unchanged.

**Licences.** Upstream is Apache-2.0; `packages/pqolm` is
`AGPL-3.0-only` [READ `Cargo.toml`]; the glue has no licence field, so give
it one; the repository is AGPL. The built artefact links all of them.
Ship:

- upstream's `LICENSE` (Apache-2.0) and a `NOTICE` listing
  matrix-rust-sdk, matrix-sdk-crypto-wasm and vodozemac (Apache-2.0),
  ml-kem (Apache-2.0/MIT) and pqolm and the glue (AGPL-3.0);
- set the package's own `license` to `AGPL-3.0-only`. The combined work is
  AGPL, consistent with the repository, so the browser bundle's source
  offer is the repository itself;
- the store question stays D-LICENCE's (default: record for counsel in
  S10).

---

## 8. Work breakdown (red station: two review seats each unless marked)

| # | Package | What it proves | Review |
|---|---|---|---|
| S3.7a | Upstream accessor and `rlib` (10 lines, wasm patch 0008); `wasm-binding/` crate with the five exports; build script (wasm-pack `--out-name`, wasm-opt strip, babel CJS); `verify.sh` builds it | Exports superset (scripted diff of export names against an upstream build); our exports reachable; counter at 1,693 | two |
| S3.7b | Node end-to-end test (two machines, fake homeserver): upload, cross-sign, claim loop, share, checked encrypt, decrypt, refusal of stock share, empty export, retire, health | The binding is usable from JS for the whole flow; item 42 guarded | two |
| S3.7c | Head slot (design A) in the IndexedDB and SQLite stores, glue helpers, series-tests and idb-tests cases; release-wasm IndexedDB timing probe at 0, 1k and 10k entries | Item 16 read-cost fix; the numbers that gate design B | two |
| S3.7d | `packages/chat-crypto/`: `CryptoPort`, `WasmCrypto`, the driver (single-flight pump, token-after-crypto, request loop with one upload in flight, claim loop, dedupe, health, retire), unit tests | The caller rules enforced in code, each with a test that fails without it | two |
| S3.7e | Ownership lock and hand-over; headless-Chrome two-tab test (block, release hand-over with re-creation, steal, background) | Cross-tab liveness; no second live machine | two |
| S3.7f | Checked-in `dist/`, `BUILD-INFO`, reproducibility check in CI, licence `NOTICE`; `frontend` alias, Dockerfile COPY, architecture test; a page-free smoke import in the frontend build | Packaging under the repository's rules; `docker build -f frontend/Dockerfile .` passes | one (orange-ish, mechanical) |
| S3.8a | FFI accessor and `lib` (10 lines, sdk patch 0021); `ffi-binding/` crate with health, retire, algorithm, set/get room settings, share, checked encrypt and the store lease lock; `cargo test` with two machines on SQLite through the wrapper | Native surface; hybrid rooms usable through FFI | two |
| S3.8b | Build script: xcframework (device and simulator, `IPHONEOS_DEPLOYMENT_TARGET`), AAR or `jniLibs` with `cargo ndk`, generated Swift and Kotlin; Swift simulator probe in CI on macOS; Kotlin compile in a Gradle stub | Artefacts S3 must "produce"; release sizes | two |
| S3.8c | NSE rules: decrypt-only API, two-process SQLite test (app syncing while a second process decrypts under the lease lock), "store ready" flag | D-MOBILE-STORE's shape holds | two |

What S5 can start before S3.7 finishes:

- the HTTP client and sync engine against `infra/matrix-local` with a
  `FakeCrypto` behind `CryptoPort`;
- room state and timelines, invites, unread counts;
- the UI in `frontend/` following `docs/design-system.md`;
- the plain-words D-RECOVERY and trust texts.

Everything except real encryption can be built and tested now. Crypto
plugs in at S3.7d, behind the interface sketched in §1.5.

---

## 9. Risks, each with its smallest probe

| # | Risk | Smallest probe |
|---|---|---|
| 1 | **wasm panics are fatal** (item 42 observed). Any other upstream `expect`, `assert` or `unreachable` on a path the hybrid refusals make reachable kills the module | Grep `expect(`/`assert!`/`unreachable!`/`panic!` on paths reachable from the exported methods with the feature on; fuzz the Node end-to-end test with refusals (stock rooms, unacknowledged identity, missing claims). The wrapper reloads the module (and the page's chat) on `RuntimeError: unreachable` |
| 2 | Turbopack in the real `frontend/` refuses an aliased path outside its root, or the wasm URL breaks under the app's asset prefix or CSP (`wasm-unsafe-eval`) | Add the alias, import the package and run `next build` and one page in Playwright; check the CSP header in `next.config.ts` |
| 3 | The `.wasm` is not reproducible across machines, making the checked-in artefact unverifiable | Build twice in two clean directories, and on CI versus a laptop, then compare sha256; use `--remap-path-prefix` |
| 4 | **The sync-token rule** interacts with the server's to-device delivery (Synapse deletes to-device messages once a *later* token is used) | Against `infra/matrix-local`: make `receiveSync` fail once, re-sync with the old token, and check the same to-device events arrive again |
| 5 | Kept events seen twice reach verification UIs twice after a restart | Driver test: crash after handle and before forget (the series' faulty store has the hook); assert one prompt |
| 6 | Outbound-session reuse if a second machine ever runs (lock bypassed) | Two tabs deliberately bypassing the lock both send in one room; the receiver checks for duplicate message indexes. It documents why the lock is mandatory |
| 7 | NSE memory (24 MB limit) with the crypto library and SQLite | Release `.a` size, then a minimal NSE that decrypts one event under Instruments |
| 8 | iOS deployment-target and link issues in release (blake3 NEON, `___chkstk_darwin`) | Release device build with the chosen minimum iOS; already seen in debug |
| 9 | matrix-js-sdk later becomes attractive again (for example, a team prefers it) | The table in §1.2 is the patch list; without the sync-token change it violates a correctness rule, so that patch is a precondition |
| 10 | Design-B deferral wrong: release IndexedDB writes still slow at a full record | The S3.7c timing probe |
| 11 | Web Locks unavailable (old Safari, before 15.4) or broken in private modes | Feature-detect; without Web Locks refuse to open chat ("browser not supported") rather than run unlocked |

None of these, as probed, makes "the web client on our crypto build"
unviable: the full hybrid flow ran in Node and the package ran in Chrome
under a Next production build. Risk 1 is the one to work first.

---

## 10. Owner decisions, with defaults

| Decision | Default |
|---|---|
| Web stack | Thin client of our own over `CryptoPort` (not matrix-js-sdk) |
| Cross-tab | One owner tab with hand-over; no multi-tab proxy in the first release |
| Built wasm in git | Yes, with a reproducibility check; no Rust builder stage in the frontend image |
| Replay rows (design B) | Deferred behind the S3.7c release timing probe; head slot now |
| NSE | Decrypt-only, never processes to-device; "New message" fallback when the key is not there yet |
| Package licence | `AGPL-3.0-only` for the combined artefacts, with upstream notices; store distribution stays D-LICENCE |
| D-CONTAINMENT | No change needed: about 1,735 of 2,000 after both bindings and the head slot |

---

## Appendix: scratch files

- `/private/tmp/s37/packages/matrix-crypto/wasm-binding/`: crate, `pkg/`
  (debug) and `pkg-rel/` (release).
- `/private/tmp/s37/relroot/`: release package with stripped wasm and the
  upstream loaders.
- `/private/tmp/s37/packages/matrix-crypto/ffi-binding/`: crate, `gen/swift`,
  `gen/kotlin`, `gen/xc/HybridCryptoFFI.xcframework` and `swiftprobe/`.
- `/private/tmp/s37/probe/`: `e2e.mjs` (Node, two machines), `tabs.mjs` and
  `tab.html` (two tabs), `serve.mjs`.
- `/private/tmp/s37/nextprobe/`: Next 16.4.2 app that bundles and runs the
  release package.
- `/private/tmp/s37/jssdk/package/`: matrix-js-sdk 45.3.0-rc.1 source.
- `/private/tmp/s37/env.sh`: build environment. It removes anaconda's
  `ar`/`ranlib` from `PATH` and points `AR_`/`RANLIB_wasm32_unknown_unknown`
  at rustup's `llvm-ar`. Without it ring's wasm build fails with "LLVM
  error: section too large". `verify.sh` may hit the same on machines with
  conda on `PATH`.
- Upstream changes: the scratch clone's wasm commit `probe: rlib + hidden
  accessor`, and the uncommitted FFI diff in
  `.upstream/matrix-rust-sdk/bindings`.
