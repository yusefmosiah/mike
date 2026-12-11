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
the vectors. Integrating it into a Matrix client's crypto store is the next
step and is not here (see "What the crate does not do").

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
| `src/lib.rs` | Names, errors, signed-object checks (6.1 to 6.8), `create_outbound` (6.9 to 6.12), `PrekeyStore`, `create_inbound` (9.2 to 9.11), `SessionRecord` |
| `src/schedule.rs` | The key derivation (section 7) |
| `src/kem.rs` | The `Kem` trait and the shipped implementation (RustCrypto `ml-kem` 0.3.7); swap it here |
| `src/event.rs` | The to-device content of section 8 and the content checks of section 9 |
| `src/web.rs` | The WebAssembly surface (wasm-bindgen) |
| `src/kat.rs`, `src/vectors.rs`, `src/bin/vectors.rs` | Known-answer entry points and the vector tool (`kat` feature only) |
| `tests/` | Native tests: `handshake.rs` (positive), `negative.rs` (section 10), `kem_vectors.rs` (NIST, Wycheproof), `vectors.rs` (the committed files), `labels.rs` (name neutrality) |
| `wasm-tests/` | Node tests against the WebAssembly builds |
| `gocross/` | The Go implementation (standard library only, so no `go.sum`) |
| `vectors/` | NIST ACVP, Wycheproof, and the handshake vectors |
| `verify.sh` | The one entry point that runs every check |
| `rust-toolchain.toml` | Pins Rust 1.99.1 with rustfmt, clippy and the wasm32 target |

Dependencies are pinned: `vodozemac =0.12.0`, `ml-kem =0.3.7`,
`wasm-bindgen =0.2.130`, the rest by the committed `Cargo.lock`.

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
3. regenerates `rust.json` and `negative.json` and diffs them against the
   committed files, then recomputes all three vector files with the tool;
4. builds the shipped and known-answer WebAssembly packages with wasm-pack
   (Node), plus the shipped browser package, and runs `node --test
   wasm-tests/*.test.mjs`: the handshake both ways and its refusals, the
   export list, NIST ACVP and Wycheproof inside the wasm build, and the
   positive and negative handshake vectors;
5. `gofmt`, `go vet`, and the Go implementation recomputing every positive
   vector, every negative vector, and the NIST and Wycheproof vectors its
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
| Wycheproof ML-KEM-768, four files (575) | 397 valid matched, 178 invalid refused | the same | 566: 394 valid, 172 invalid; the 9 expanded-key vectors not run |
| Handshake, positive, made by Rust (8) | 8 | 8 | 8 |
| Handshake, positive, made by Go (8) | 8 | 8 | 8 |
| Handshake, negative (22) | 22 | 22 | 22 |

Go accepts only the 64-byte seed, which is also all the handshake stores.

### Handshake vectors

`vectors/handshake/rust.json` is made by `vectors gen 8` from fixed inputs
(SHA-256 of a counter), so `verify.sh` regenerates it byte for byte.
`go.json` was made once by `pqolmcross hs-gen 8` from random inputs and is
committed. Both cover all four combinations of `LR` and `FB`. Vector 1 of
`rust.json` is the one printed in SPEC.md section 14 (a test checks it).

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
| `CT` of the wrong length; unknown `kid`; unknown one-time key | 9.3, 9.4, 9.6 | `s9_3_ciphertext_of_the_wrong_length_is_refused_and_nothing_is_spent` (`BadKemCiphertextLength`), `s9_4_unknown_prekey_id_is_refused_and_nothing_is_spent` (`UnknownKemPrekey`), `s9_6_unknown_one_time_key_is_refused_and_nothing_is_spent`, `s9_6_a_forgotten_fallback_key_is_unknown` (`UnknownOneTimeKey`); wasm; three vectors (`refused:ciphertext_length`) |
| `CT`, `kid`, or any bound value altered; a wrong party on either side | 9.10 | `s9_10_altered_ciphertext_fails_the_tag`, `s9_10_a_ciphertext_altered_and_a_bound_value_altered_fail_alike`, `s9_10_the_ciphertext_of_another_exchange_fails_the_tag`, `s9_10_another_held_prekey_id_fails_the_tag`, `s9_10_initiator_under_another_user_or_device_fails_the_tag`, `s9_10_initiator_with_another_signing_key_fails_the_tag`, `s9_10_responder_under_another_name_fails_the_tag`, `s9_10_last_resort_flag_disagreement_fails_the_tag`, `s9_10_last_resort_flag_claimed_for_a_one_time_prekey_fails_the_tag`, `s9_10_fallback_flag_hidden_from_the_initiator_fails_the_tag`, `s9_10_fallback_flag_claimed_for_a_one_time_key_fails_the_tag`, `s9_10_fallback_key_generated_behind_the_stores_back_fails_closed`, `s9_10_altered_inner_message_fails_the_tag` (`FirstMessage`, each checking nothing was spent and the true message still opens); wasm (altered `CT`); 11 vectors (`keys_differ`); and in `tests/handshake.rs`, `every_bound_value_changes_the_keys` |
| A repeat of an accepted first message | 9.4, 9.5, 9.6 | `replay_with_one_time_keys_of_both_kinds_is_refused_at_9_4`, `replay_with_a_one_time_prekey_and_the_fallback_key_is_refused_at_9_4` (`UnknownKemPrekey`), `replay_with_the_last_resort_prekey_and_a_one_time_key_is_refused_at_9_5_and_9_6`, `replay_with_both_reusable_keys_is_refused_at_9_5_by_the_record` (`Replay`); wasm "replays" |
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
| At most two last-resort prekeys and two fallback keys; a record dies with its seed | 11 | `src/lib.rs` `at_most_two_last_resort_prekeys_and_the_oldest_goes_with_its_record`, `the_store_tracks_current_and_previous_fallback_keys_like_the_account` |
| No secret in `Debug` output | 13 | `src/lib.rs` `debug_output_carries_no_secret` |
| Olm message version 4 (full tag) | 2 | `tests/handshake.rs` `round_trip_ratchet_and_records` |
| Labels free of product names | — | `tests/labels.rs` |

## What the crate does not do (station S3)

These are the client crypto layer's, and the crate cannot enforce them:

- **Section 9's lock and one durable transaction** for steps 4 to 11, and
  releasing the plaintext only after that commit. The crate changes the
  account and store in memory, only after the tag verified, and returns the
  plaintext (as `Zeroizing`) for the caller to hold until it has committed.
- **Persisting** the prekey seeds, replay records and the fallback-key
  record with the account, under the account's at-rest encryption, never in
  a backup. `PrekeyStore` has no serialisation yet.
- **Section 9.1**: finding the device by `sender_key`, refusing duplicates,
  holding a message for 60 seconds.
- **Section 1**: trusting a device object (cross-signing, verification,
  pinning). The crate checks coherence only.
- **Choosing the session** that may open a message (section 9), storing
  the `SessionRecord` with every session, and never using a session
  without one.
- **Section 11's timers** (retire after use, 7 days, 14-day grace, after a
  restore) and the 50/25 supply. The functions exist; nothing calls them on
  a clock.
- **Section 12 in the client**: refusing classical Olm, key backup,
  dehydrated devices, and room keys outside rooms with the room algorithm.
- Not telling a sender which step failed (section 10).

## Hygiene

- No `unsafe` (`unsafe_code = "forbid"`).
- Secrets are erased on drop: prekey seeds, encapsulation randomness, the
  ratchet seed, the shared secret, the HKDF input and output, root and chain
  keys (`zeroize`); X25519 results and keys are erased by vodozemac, the
  decapsulation key by ml-kem. HKDF's internal key and stack copies inside
  the libraries were not inspected.
- No panic on attacker-controlled input: parsing returns `Error`; the one
  `unreachable!` is HKDF asked for 64 bytes, which cannot fail.
- `Debug` on `PrekeyStore`, `KemPrekey`, `Outbound` and `Inbound` shows
  public values only.
- Constant-time comparison: the tag is checked by vodozemac; the replay
  record compares SHA-256 values of public data. The specification asks for
  no other comparison of secrets.
- The responder takes `LR` and `FB` from its own records, never from the
  message, and recomputes the encapsulation key from the seed.
