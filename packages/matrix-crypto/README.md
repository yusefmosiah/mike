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

The series carries work packages S3.0 (the scaffold) and S3.2 (names and
records) of `docs/reports/mission-21-s3-sizing-2026-12-11.md`, and nothing
after them. **A build with `x-hybrid-olm` on is not a working client and not
a safe one. Use it in tests only.** With the feature on it can neither set up
nor accept a hybrid session, and it encrypts and decrypts nothing in a room
under the hybrid room algorithm. **It is still a classical client in every
other respect, and nothing classical is refused yet:**

- It lists only the hybrid algorithms in its device keys. That stops only
  peers that check the list; it does not stop this build.
- It still uploads Curve25519 one-time keys and accepts a new classical Olm
  pre-key message from anyone who claims one, storing the stock room keys
  that arrive in it.
- It still claims a classical one-time key from, and starts a new classical
  Olm session with, any peer whose device keys list classical Olm.
- It still sends and accepts stock room keys in stock rooms, and decrypts
  stock-labelled events in any room, including a room whose state names the
  hybrid room algorithm (the crate refuses that room setting, so it never
  learns the room is hybrid).

With the feature off, nothing changes.

What must land before a feature-on build is a client at all:

- **S3.3 prekeys:** upload and replenish ML-KEM one-time and last-resort
  prekeys beside the Curve25519 keys; the fallback key through the prekey
  store; rotation and retirement.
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
| sdk 0004 crypto: to-device content for the hybrid Olm session algorithm | 105 | `ToDeviceEncryptedEventContent::XOlmMlkem768V3`: Olm content plus `x.kem` on pre-key messages; malformed `x.kem` is an error. Decrypting it fails as an unsupported algorithm until S3.5 |
| sdk 0005 crypto: keep the hybrid session record with an Olm session | 63 | `Session::hybrid_record()` and `PickledSession::hybrid_record` (optional, serde-defaulted, skipped when absent); `Session::algorithm()` comes from the record; a record that does not match its session refuses to load; sending on a session with a record is refused before the ratchet moves |
| sdk 0006 crypto: name room events under the hybrid room algorithm, fail closed | 48 | `RoomEventEncryptionScheme::XMegolmV1AesSha2OlmMlkem768` (Megolm v1 content under its own name). No group session is created for the hybrid room algorithm (as upstream) and room settings refuse it; its events never decrypt, their key is reported unavailable and is never requested |
| wasm 0001 build against the sibling patched matrix-rust-sdk checkout | 8 | `[patch]` to `../matrix-rust-sdk` |
| wasm 0002 forward the x-hybrid-olm feature | 3 | |
| wasm 0003 libolm migration: migrated sessions carry no hybrid record | 3 | Compiles against the new `PickledSession` field |

Lines are added plus removed inside upstream files. Every name comes from the
`pqolm` constants (`ALGORITHM`, `ROOM_ALGORITHM`, `KEM_CONTENT_FIELD`,
`KEM_CIPHERTEXT_LEN`); the crate's own `EventEncryptionAlgorithm` keeps no
new variant, because its names must be string literals, so the hybrid names
are matched as custom values.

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
events are unknown; a relabelled room event does not decrypt) and on (15
tests: the device algorithms, checked by the session set-up crate's own
device check; to-device content byte for byte against `pqolm::event`; the
session record through JSON, named MessagePack and the memory store, old
pickles, mismatches and a refused send leaving the ratchet unchanged; room
events under the hybrid room algorithm keeping their name and failing closed
in both directions).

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
- The only series lines left in upstream test code are the four attributes
  that ignore upstream's classical-session tests with the feature on, and
  one match arm in an upstream test helper (`load_session` in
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
8. **Content type in `pqolm`.** The to-device content type, its base64 helper
   and the `x.kem` checks (about 70 lines in 0004) could move into `pqolm`
   with a serde form, leaving the patch a variant and one arm. Worth doing
   when `pqolm` is next changed; it would cut the series by about 70 lines.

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
   must report every one of those tests with the same outcome, except the four
   in `ignored_with_feature`, which are ignored: a test that vanishes,
   appears, fails or is ignored without being listed fails the check. At this
   revision feature on is 470 passed, 0 failed, 5 ignored.
8. **The series' tests.** It runs `series-tests/` with the feature off and
   on and requires exactly the tests named in `series_tests_off` and
   `series_tests_on` to run and pass (4 and 15 at this revision).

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

The current series changes 254 lines inside upstream files: 240 in
matrix-rust-sdk and 14 in matrix-sdk-crypto-wasm; 248 production lines and 6
test lines. (Before the series' tests moved to `series-tests/` it was 749,
about 480 of them tests.)

## CI

`.github/workflows/matrix-crypto.yml` runs `verify.sh` when this directory or
`packages/pqolm/` changes. It does not gate the deploy and is not part of the
gating `CI` workflow. It clones upstream from GitHub on every run. It caches
downloaded crates and `target/`, keyed on the pins, series, lockfiles,
toolchain and the linked crate. See `docs/ci.md`.
