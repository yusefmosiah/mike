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

The series is at the scaffold stage (work package S3.0 in
`docs/reports/mission-21-s3-sizing-2026-12-11.md`). It wires the dependency
and forwards the feature, and nothing more. With the feature on,
`matrix-sdk-crypto` links the crate and a single unit test calls into it.
There are no new algorithm names, key uploads, sessions or store changes, and
behaviour does not change with the feature off or on. Later work packages add
those as further patches.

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
| `.upstream/` (gitignored) | The clones that `apply.sh` makes: `matrix-rust-sdk/` and `matrix-sdk-crypto-wasm/` |
| `target/` (gitignored) | Build output: `target/sdk/` and `target/wasm/` |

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
   The feature-on run must pass exactly one more test, the link check.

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

The current series changes 39 lines inside upstream files: 28 in
matrix-rust-sdk and 11 in matrix-sdk-crypto-wasm.

## CI

`.github/workflows/matrix-crypto.yml` runs `verify.sh` when this directory or
`packages/pqolm/` changes. It does not gate the deploy and is not part of the
gating `CI` workflow. It clones upstream from GitHub on every run. It caches
downloaded crates and `target/`, keyed on the pins, series, lockfiles,
toolchain and the linked crate. See `docs/ci.md`.
