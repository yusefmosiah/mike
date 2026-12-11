#!/usr/bin/env bash
# The one entry point that checks packages/matrix-crypto end to end: apply the
# series to the pinned upstream commits, enforce the containment tripwires,
# build every crate that matters with and without the x-hybrid-olm feature,
# run upstream's own matrix-sdk-crypto unit tests with the feature off and
# on, and run the series' own tests (series-tests/) both ways. Run it from
# anywhere; it stops at the first failure and exits non-zero.
#
#   packages/matrix-crypto/verify.sh       everything
#   npm run verify -- matrix-crypto        the same, from the repository root
#
# Needs: git, rustup (the toolchain is pinned in rust-toolchain.toml and
# installed on first use, with the wasm32 target), and network access to
# github.com (apply.sh clones upstream anonymously over https) and crates.io.
# Build output goes to target/ in this directory; the clones to .upstream/.
set -euo pipefail
. "$(cd "$(dirname "$0")" && pwd)/lib.sh"
cd "$here"

# ---- Tripwires. The series stops being "contained" (and this script fails)
# past these limits; see README.md "Containment".
max_upstream_lines=2000
# Store schema migrations in upstream. A patch that touches any of these, or
# changes a schema version or migration list line in the stores, is a schema
# change: rebases would collide with upstream's numbering every release.
schema_paths=(
	crates/matrix-sdk-indexeddb/src/crypto_store/migrations/
	crates/matrix-sdk-indexeddb/src/state_store/migrations.rs
	crates/matrix-sdk-indexeddb/src/event_cache_store/migrations.rs
	crates/matrix-sdk-indexeddb/src/media_store/migrations.rs
	crates/matrix-sdk-sqlite/migrations/
	crates/matrix-sdk-base/src/store/migration_helpers.rs
)
# Lines that set a schema version or wire a migration, in store files that
# also hold code later patches must change (crypto_store.rs and friends).
schema_line_pattern='DATABASE_VERSION|SCHEMA_VERSION|set_db_version|include_str!\("\.\./migrations/'
schema_line_files=(crates/matrix-sdk-sqlite/src/ crates/matrix-sdk-indexeddb/src/)

started=$SECONDS
step=0
summary=()

run() {
	local label=$1 t0=$SECONDS
	shift
	step=$((step + 1))
	printf '\n▶ [%s] %s\n' "$step" "$label" >&2
	"$@"
	summary+=("$(printf '%4ss  %s' $((SECONDS - t0)) "$label")")
}

command -v git >/dev/null || die "git is not on PATH"
command -v cargo >/dev/null || die "cargo is not on PATH (install rustup: https://rustup.rs)"
# rustup installs the pinned toolchain on first use; resolve it from here.
echo "rust: $(rustc --version)  $(git --version)"

# ---- 1. Apply the series.
run "apply.sh: clone the pins and apply the series" ./apply.sh

sdk=$(repo_dir sdk)
tests_crate="$here/series-tests"
wasm=$(repo_dir wasm)

# ---- 2. Containment counter and tripwires (no compiling).
# Lines of the series inside upstream test code: whole files under tests/
# directories or named *tests.rs / test_helpers.rs, plus the attributes that
# ignore an upstream test with the feature on. Everything else counts as
# production code.
test_paths=('*/tests/*' '*tests.rs' '*test_helpers.rs')
test_lines() {
	local dir=$1 sha=$2 in_files attrs
	in_files=$(git -C "$dir" diff --numstat "$sha" HEAD -- "${test_paths[@]}" | awk '{s += $1 + $2} END {print s + 0}')
	attrs=$(git -C "$dir" diff -U0 "$sha" HEAD -- . "${test_paths[@]/#/:!}" |
		grep -cE '^[+-][^+-].*cfg_attr\(feature = "x-hybrid-olm", ignore' || true)
	echo $((in_files + attrs))
}
containment() {
	local total=0 tests=0 name dir sha stat ins del tst
	for name in $repos; do
		dir=$(repo_dir "$name")
		sha=$(repo_sha "$name")
		# The committed series only: Cargo.lock is copied in from locks/
		# and is not part of any patch.
		stat=$(git -C "$dir" diff --shortstat "$sha" HEAD)
		ins=$(echo "$stat" | sed -n 's/.* \([0-9][0-9]*\) insertion.*/\1/p')
		del=$(echo "$stat" | sed -n 's/.* \([0-9][0-9]*\) deletion.*/\1/p')
		ins=${ins:-0}
		del=${del:-0}
		tst=$(test_lines "$dir" "$sha")
		echo "  $name: ${stat:- no changes} → $((ins + del)) lines ($((ins + del - tst)) production, $tst test)"
		total=$((total + ins + del))
		tests=$((tests + tst))
	done
	echo "containment counter: $total lines added+removed inside upstream files (limit $max_upstream_lines): $((total - tests)) production, $tests test"
	echo "  outside upstream, not counted: the series' glue crate, $(cat "$here"/glue/src/*.rs | wc -l | tr -d ' ') lines (glue/src)"
	[ "$total" -le "$max_upstream_lines" ] ||
		die "the series changes $total lines inside upstream files, over the $max_upstream_lines-line tripwire: not contained, escalate (README.md)"

	local touched
	touched=$(git -C "$sdk" diff --name-only "$SDK_SHA" HEAD -- "${schema_paths[@]}")
	[ -z "$touched" ] || die "the series touches upstream store schema migrations (tripwire):
$touched"
	touched=$(git -C "$sdk" diff -U0 "$SDK_SHA" HEAD -- "${schema_line_files[@]}" |
		grep -E '^[+-][^+-]' | grep -E "$schema_line_pattern" || true)
	[ -z "$touched" ] || die "the series changes a store schema version or migration line (tripwire):
$touched"
	echo "store schema: untouched (${#schema_paths[@]} migration paths and the version lines checked)"
}
run "containment counter and store-schema tripwire" containment

# ---- 3. The series and lockfiles say what they should.
series_guards() {
	local brand files
	brand=$(sed -n 's/^ *"name": *"\([^"]*\)".*/\1/p' "$here/../brand/brand.json")
	# The patches, and the crates of ours they build with.
	files=$(series_files sdk; series_files wasm; find "$here/glue" "$here/series-tests" -type f \( -name '*.rs' -o -name 'Cargo.toml' \) -not -path '*/target/*')
	# Protocol and code identifiers stay free of the product name (and of any
	# claim the audit has not cleared).
	# shellcheck disable=SC2086
	if [ -n "$files" ] && grep -n -i -w -E "${brand:-mike}|mike|choir|post-quantum|quantum" $files; then
		die "the series names the product or makes a claim it must not (lines above)"
	fi
	local name lock count
	for name in $repos; do
		lock=$(lock_file "$name")
		[ -f "$lock" ] || die "locks/$name.Cargo.lock is missing; run regen.sh"
		count=$(grep -c '^name = "vodozemac"$' "$lock" || true)
		[ "$count" = 1 ] || die "locks/$name.Cargo.lock has $count vodozemac packages, not exactly one"
		grep -A1 '^name = "vodozemac"$' "$lock" | grep -q '^version = "0.12.0"$' ||
			die "locks/$name.Cargo.lock does not resolve vodozemac 0.12.0"
		grep -q '^name = "pqolm"$' "$lock" || die "locks/$name.Cargo.lock does not contain pqolm"
		echo "  $name: one vodozemac 0.12.0, pqolm by path"
	done
	if grep -q 'git+https://github.com/matrix-org/matrix-rust-sdk' "$(lock_file wasm)"; then
		die "locks/wasm.Cargo.lock still resolves a matrix-rust-sdk crate from git, not from the patched checkout"
	fi
	echo "  wasm: every matrix-rust-sdk crate comes from the patched checkout"
	# The series' own test crate resolves every crate it shares with the
	# patched workspace to exactly the same package as locks/sdk.Cargo.lock.
	local extra
	extra=$(comm -23 <(lock_entries "$tests_crate/Cargo.lock") <(lock_entries "$(lock_file sdk)") |
		grep -v '^name = "matrix-crypto-series-tests"' || true)
	[ -z "$extra" ] || die "series-tests/Cargo.lock resolves packages that locks/sdk.Cargo.lock does not:
$extra"
	echo "  series-tests: every package as in locks/sdk.Cargo.lock"
}
# One line per [[package]] entry of a lockfile: name, version and source.
lock_entries() { awk '/^\[\[package\]\]/ {if (e) print e; e = ""; next} /^(name|version|source) = / {e = e $0 " "} END {if (e) print e}' "$1" | sort; }
run "series and lockfile guards" series_guards

# ---- 4. Builds. Every cargo call is --locked against the committed lockfile.
sdk_cargo() { (cd "$sdk" && CARGO_TARGET_DIR="$here/target/sdk" cargo "$@" --locked); }
wasm_cargo() { (cd "$wasm" && CARGO_TARGET_DIR="$here/target/wasm" cargo "$@" --locked); }

run "matrix-sdk-crypto native, feature off" sdk_cargo check -p matrix-sdk-crypto
run "matrix-sdk-crypto native, feature on" sdk_cargo check -p matrix-sdk-crypto --features x-hybrid-olm
run "matrix-sdk-crypto wasm32, feature on" sdk_cargo check -p matrix-sdk-crypto --target wasm32-unknown-unknown --features js,x-hybrid-olm
run "matrix-sdk-indexeddb wasm32, feature on" sdk_cargo check -p matrix-sdk-indexeddb --target wasm32-unknown-unknown --features x-hybrid-olm
run "matrix-sdk-sqlite native, feature on" sdk_cargo check -p matrix-sdk-sqlite --features x-hybrid-olm
run "matrix-sdk-crypto-ffi native, feature on" sdk_cargo check -p matrix-sdk-crypto-ffi --features x-hybrid-olm
run "matrix-sdk-crypto-wasm binding wasm32, feature off" wasm_cargo check --target wasm32-unknown-unknown
run "matrix-sdk-crypto-wasm binding wasm32, feature on" wasm_cargo check --target wasm32-unknown-unknown --features x-hybrid-olm

# ---- 4b. pqolm's wasm-bindgen exports (its own WebAssembly test surface)
# compile only with its `wasm` feature. Nothing in the binding's graph may
# turn that on, or the binding's module would export them. Checked on the
# feature graph, which needs no build; reading the built module's export
# section (packages/pqolm/wasm-tests/exports.mjs) needs a full wasm build of
# the binding and was done by hand for work package S3.1b.
pqolm_wasm_exports_off() {
	local tree
	tree=$(wasm_cargo tree --target wasm32-unknown-unknown --features x-hybrid-olm -e features -i pqolm)
	echo "$tree" | grep -q '^pqolm v' || die "pqolm is not in the binding's graph with x-hybrid-olm on"
	if echo "$tree" | grep -q 'pqolm feature "wasm"'; then
		die "the binding's graph turns on pqolm's \`wasm\` feature: its wasm-bindgen exports would land in the binding"
	fi
	echo "  pqolm in the binding: $(echo "$tree" | grep -o 'pqolm feature "[a-z]*"' | sort -u | tr '\n' ' ')(no \`wasm\`)"
}
run "pqolm's wasm exports stay out of the binding (feature graph)" pqolm_wasm_exports_off

# ---- 5. Upstream's own matrix-sdk-crypto unit tests, as the regression gate.
# Upstream's result at the pin (`cargo test -p matrix-sdk-crypto --lib`):
# 474 passed, 0 failed, and this one test ignored by upstream itself.
baseline_passed=474
baseline_ignored=store::memorystore::integration_tests::cryptostore_integration_tests::test_save_inbound_group_session_from_old_backup
# Upstream tests ignored with the feature on: the first four build a
# classical Olm session with a device that lists only the hybrid algorithm
# (series tests initiator::* test the hybrid equivalents);
# the fifth tests upstream's own timer rotation of the fallback key, which the
# prekey store replaces; the last expects no further upload after a key
# upload response that leaves the hybrid count out, which means none on the
# homeserver (series test prekeys::test_an_upload_response_without_the_hybrid_count_means_none).
ignored_with_feature=(
	session_manager::sessions::tests::test_session_creation
	session_manager::sessions::tests::test_session_creation_waits_for_keys_query
	session_manager::sessions::tests::test_failure_handling
	session_manager::sessions::tests::test_failed_devices_handling
	olm::account::tests::test_fallback_key_creation
	machine::tests::test_keys_for_upload
)
# Upstream tests that FAIL with the feature on, until the responder (S3.5),
# each pinned to its cause ("name | cause": after whitespace is collapsed,
# the test's output must contain the cause). Upstream's test helpers
# (`build_session_for_pair`, `create_session`,
# `Account::create_session_for_test_helper`) set up a session between two
# feature-on machines from one Curve25519 key. A feature-on device lists only
# the hybrid algorithm, and since S3.4 such a device gets a hybrid session or
# none (no classical fallback), so the helper makes none (`MissingSession`,
# `Hybrid(.., Malformed("claimed keys"))`, an empty session list, no session
# to unwrap, or a room key withheld where one was to be sent); and the peer
# could not accept a hybrid first message before S3.5 anyway. One more fails
# by design: `test_key_share_cycle_without_session` expects the gossip
# machine's own one-key claim for a device it has no session with, which a
# hybrid device never gets (the session manager claims both of its keys).
# Each must fail, and for its pinned cause: one that passes, or fails for
# another reason, fails the check.
failing_with_feature=(
	'gossiping::machine::tests::test_secret_broadcasting | called `Result::unwrap()` on an `Err` value: MissingSession'
	'gossiping::machine::tests::test_secret_share_cycle | Malformed("claimed keys")'
	'machine::tests::decryption_verification_state::test_backup_imported_session_stays_legacy_after_keys_query | called `Result::unwrap()` on an `Err` value: MissingSession'
	'machine::tests::decryption_verification_state::test_decryption_trust_requirement | called `Result::unwrap()` on an `Err` value: MissingSession'
	'machine::tests::decryption_verification_state::test_decryption_trust_with_identity_change | called `Result::unwrap()` on an `Err` value: MissingSession'
	'machine::tests::decryption_verification_state::test_decryption_verification_state | called `Result::unwrap()` on an `Err` value: MissingSession'
	'machine::tests::decryption_verification_state::test_verification_states_spoofed_sender_cross_signed | called `Result::unwrap()` on an `Err` value: MissingSession'
	'machine::tests::decryption_verification_state::test_verification_states_spoofed_sender_untrusted | called `Result::unwrap()` on an `Err` value: MissingSession'
	'machine::tests::interactive_verification::test_interactive_verification | called `Result::unwrap()` on an `Err` value: MissingSession'
	'machine::tests::interactive_verification::test_interactive_verification_started_from_request | called `Result::unwrap()` on an `Err` value: MissingSession'
	'machine::tests::megolm_sender_data::test_receive_megolm_session_from_known_device | called `Result::unwrap()` on an `Err` value: MissingSession'
	'machine::tests::megolm_sender_data::test_receive_megolm_session_from_unknown_device | called `Result::unwrap()` on an `Err` value: MissingSession'
	'machine::tests::megolm_sender_data::test_receive_megolm_session_with_bad_device_keys | called `Result::unwrap()` on an `Err` value: MissingSession'
	'machine::tests::megolm_sender_data::test_update_device_info_senderdata_on_keys_query | called `Result::unwrap()` on an `Err` value: MissingSession'
	'machine::tests::megolm_sender_data::test_update_unknown_device_senderdata_on_keys_query | called `Result::unwrap()` on an `Err` value: MissingSession'
	'machine::tests::olm_encryption::test_decrypt_to_device_message_with_unsigned_sender_keys | called `Result::unwrap()` on an `Err` value: MissingSession'
	'machine::tests::olm_encryption::test_getting_most_recent_session | olm_encryption.rs:131:76: called `Option::unwrap()` on a `None` value'
	'machine::tests::olm_encryption::test_olm_encryption | We should be able to encrypt a dummy event.: MissingSession'
	'machine::tests::olm_encryption::test_olm_encryption_with_fallback_key | We should be able to encrypt a dummy event.: MissingSession'
	'machine::tests::olm_encryption::test_session_creation | assertion failed: !session.lock().await.is_empty()'
	'machine::tests::send_encrypted_to_device::test_encrypted_to_device_from_deleted_device | Should have encrypted the content: MissingSession'
	'machine::tests::send_encrypted_to_device::test_excluding_insecure_does_not_prevent_key_events_being_processed | test_helpers.rs:265:57: called `Option::unwrap()` on a `None` value'
	'machine::tests::send_encrypted_to_device::test_excluding_insecure_means_custom_to_device_events_from_unverified_devices_are_utd | Should have encrypted the content: MissingSession'
	'machine::tests::send_encrypted_to_device::test_processed_to_device_variants | Should have encrypted the content: MissingSession'
	'machine::tests::send_encrypted_to_device::test_receive_custom_encrypted_to_device_with_no_sender_device_keys_fails_if_device_unknown | test_helpers.rs:265:57: called `Option::unwrap()` on a `None` value'
	'machine::tests::send_encrypted_to_device::test_send_encrypted_to_device | Should have encrypted the content: MissingSession'
	'machine::tests::send_encrypted_to_device::test_send_olm_encryption_info_unverified_identity | Should have encrypted the content: MissingSession'
	'machine::tests::send_encrypted_to_device::test_send_olm_encryption_info_verification_violation | Should have encrypted the content: MissingSession'
	'machine::tests::send_encrypted_to_device::test_send_olm_encryption_info_verified_identity | Should have encrypted the content: MissingSession'
	'machine::tests::send_encrypted_to_device::test_send_olm_encryption_info_verified_locally | Should have encrypted the content: MissingSession'
	'machine::tests::test_importing_private_cross_signing_keys_verifies_the_public_identity | called `Result::unwrap()` on an `Err` value: MissingSession'
	'machine::tests::test_megolm_decryption_keeps_the_sticky_marker | called `Result::unwrap()` on an `Err` value: MissingSession'
	'machine::tests::test_megolm_encryption | called `Result::unwrap()` on an `Err` value: MissingSession'
	'machine::tests::test_room_key_over_megolm | called `Result::unwrap()` on an `Err` value: MissingSession'
	'machine::tests::test_room_key_sharing | left: "m.room_key.withheld" right: "m.room.encrypted"'
	'machine::tests::test_room_key_with_fake_identity_keys | called `Result::unwrap()` on an `Err` value: MissingSession'
	'machine::tests::test_session_encryption_info_can_be_fetched | left: "m.room_key.withheld" right: "m.room.encrypted"'
	'machine::tests::test_to_device_messages_from_dehydrated_devices_are_ignored | left: "m.room_key.withheld" right: "m.room.encrypted"'
	'machine::tests::test_unsigned_decryption | called `Result::unwrap()` on an `Err` value: MissingSession'
	'machine::tests::test_withheld_unverified | called `Result::unwrap()` on an `Err` value: MissingSession'
	'session_manager::group_sessions::tests::test_resend_session_after_unwedging | Malformed("claimed keys")'
	'session_manager::group_sessions::tests::test_room_key_bundle_sharing | called `Result::unwrap()` on an `Err` value: MissingSession'
	'store::crypto_store_wrapper::test::test_cache_cleared_after_device_update | called `Result::unwrap()` on an `Err` value: MissingSession'
)
# The same with the bindings' feature set: these as well.
failing_with_feature_bindings=(
	'gossiping::machine::tests::test_key_share_cycle_megolm_v1 | Malformed("claimed keys")'
	'gossiping::machine::tests::test_key_share_cycle_without_session | left: 0 right: 1'
	'gossiping::machine::tests::test_reject_forward_from_another_user | Malformed("claimed keys")'
	'gossiping::machine::tests::test_secret_push_receive | called `Result::unwrap()` on an `Err` value: MissingSession'
	'gossiping::machine::tests::test_secret_push_receive_untrusted | called `Result::unwrap()` on an `Err` value: MissingSession'
	'gossiping::machine::tests::test_secret_pushing | called `Result::unwrap()` on an `Err` value: MissingSession'
	'machine::tests::test_query_ratcheted_key | called `Result::unwrap()` on an `Err` value: MissingSession'
)
# The bindings' feature set: both bindings build matrix-sdk-crypto with
# unstable-msc3814 (dehydrated devices), and the FFI with these two as well.
# Upstream's tests are run off and on with it too. With the feature on,
# dehydration is refused (series tests dehydration::*), so upstream's tests
# that dehydrate or rehydrate are ignored, beside the ones above.
bindings_features=unstable-msc3814,automatic-room-key-forwarding,qrcode
ignored_with_feature_bindings=(
	dehydrated_devices::tests::test_dehydrated_device_creation
	dehydrated_devices::tests::test_dehydrated_device_rehydration
	dehydrated_devices::tests::test_dehydrated_device_pickle_key_cache
	dehydrated_devices::tests::test_legacy_dehydrated_device_rehydration
)
# The series' own tests, in series-tests/, by the feature they run with.
series_tests_off=(
	algorithms::test_device_keys_list_upstreams_algorithms_without_the_feature
	room::test_a_hybrid_labelled_room_event_does_not_decrypt_with_a_stock_room_key
	room::test_a_hybrid_room_event_is_unknown_without_the_feature
	to_device::test_hybrid_content_is_unknown_without_the_feature
)
series_tests_on=(
	algorithms::test_device_keys_list_only_the_hybrid_algorithms
	classical::test_pins_current_behaviour_a_stock_peer_still_gets_a_classical_claim
	classical::test_a_hybrid_only_peer_gets_a_claim_of_each_kind
	dehydration::test_creating_a_dehydrated_device_is_refused
	dehydration::test_rehydrating_is_refused_before_the_data_is_read
	initiator::test_a_classical_only_device_gets_no_hybrid_claim
	initiator::test_a_classical_session_is_never_chosen_for_a_hybrid_device
	initiator::test_a_device_waiting_for_its_second_answer_is_not_claimed_again
	initiator::test_a_failed_server_in_the_second_answer_drops_the_pair
	initiator::test_a_first_answer_without_the_device_drops_the_pair_and_fails_the_device
	initiator::test_a_hybrid_device_gets_a_claim_of_each_kind
	initiator::test_a_new_call_supersedes_unanswered_claims
	initiator::test_a_second_answer_without_the_device_fails_the_device_in_either_order
	initiator::test_a_session_from_real_claimed_objects_in_all_four_flag_combinations
	initiator::test_an_unanswered_first_claim_does_not_wedge_the_device
	initiator::test_both_answers_pair_in_either_order
	initiator::test_every_refusal_makes_no_session_and_fails_the_device
	initiator::test_invalid_answers_make_no_session_and_fail_the_device
	initiator::test_repeated_and_replayed_answers_change_nothing
	initiator::test_the_claims_wait_for_a_pending_keys_query
	initiator::test_x_kem_goes_with_every_pre_key_message_across_a_restart_and_none_after_a_reply
	initiator::test_a_wedged_hybrid_session_costs_one_pair_of_keys_and_is_replaced
	initiator::test_a_secret_request_from_our_own_hybrid_device_gets_one_pair_and_its_secret
	initiator::test_a_device_that_keeps_failing_is_claimed_only_at_its_back_off
	initiator::test_answers_no_claim_asked_for_make_no_classical_session
	initiator::test_a_hybrid_session_that_lost_its_ct_before_a_reply_is_replaced
	initiator::test_the_first_message_after_a_restart_carries_x_kem
	prekeys::test_the_first_upload_carries_the_signed_prekeys
	prekeys::test_the_upload_body_has_the_shape_homeservers_accept
	prekeys::test_counts_below_25_top_up_to_50_and_25_or_more_upload_nothing
	prekeys::test_a_count_the_homeserver_omits_is_zero
	prekeys::test_an_upload_response_without_the_hybrid_count_means_none
	prekeys::test_a_failed_upload_marks_nothing_and_the_next_request_resends_the_same_objects
	prekeys::test_the_pair_rotates_after_use
	prekeys::test_a_sync_reporting_the_fallback_key_handed_out_rotates_the_pair
	prekeys::test_the_pair_rotates_after_7_days_and_the_previous_pair_is_erased_after_14
	prekeys::test_nothing_is_made_while_a_request_carrying_the_pair_is_in_flight
	prekeys::test_the_pair_is_not_replaced_while_a_request_carrying_one_time_keys_is_in_flight
	prekeys::test_curve25519_and_hybrid_keys_wait_for_each_other
	prekeys::test_retire_after_restore_replaces_both_reusable_keys_at_once
	prekeys::test_needing_retirement_is_reported_until_retired
	prekeys::test_the_prekeys_survive_save_and_load_on_the_memory_store
	prekeys::test_every_pickle_is_a_prepared_write
	prekeys::test_the_pickle_round_trips_through_json_and_named_messagepack
	prekeys::test_a_classical_account_gets_its_store_when_loaded
	prekeys::test_a_migrated_account_uploads_a_new_pair_on_its_first_sync
	prekeys::test_an_upstream_format_account_is_saved_before_its_prekeys_can_be_uploaded
	prekeys::test_sliding_sync_tops_up_a_supply_the_homeserver_leaves_out
	prekeys::test_health_counts_reports_waiting_and_a_rotation_held_back
	room::test_a_hybrid_labelled_room_event_does_not_decrypt_with_a_stock_room_key
	room::hybrid::test_a_hybrid_room_event_keeps_its_own_name
	room::hybrid::test_a_hybrid_room_event_does_not_decrypt_with_its_megolm_session
	room::hybrid::test_no_room_key_is_made_or_shared_for_a_hybrid_room
	room::hybrid::test_a_withheld_notice_for_a_hybrid_room_does_not_panic
	session_record::test_record_survives_the_pickle
	session_record::test_a_session_without_a_record_is_never_hybrid
	session_record::test_an_old_pickle_without_the_record_member_loads
	session_record::test_a_record_that_does_not_match_its_session_is_refused
	session_record::test_record_survives_the_memory_store
	session_record::test_a_refused_send_leaves_the_session_unchanged
	to_device::hybrid::test_pre_key_content_round_trips_against_the_session_crate
	to_device::hybrid::test_normal_content_round_trips_against_the_session_crate
	to_device::hybrid::test_content_with_a_malformed_x_kem_is_refused
)
# The series' glue crate's unit tests (glue/, outside upstream), run on the
# series tests' lockfile.
glue_tests=(
	claims::tests::a_device_left_out_of_the_first_answer_drops_its_pair
	claims::tests::a_device_left_out_of_the_second_answer_fails_unless_its_server_did
	claims::tests::a_new_call_supersedes_unanswered_claims_and_not_answered_ones
	claims::tests::a_pair_whose_first_claim_was_never_answered_is_not_failed_at_the_timeout
	claims::tests::a_pair_without_its_second_answer_fails_its_device_at_the_timeout
	claims::tests::both_answers_pair_in_either_order
	claims::tests::classical_devices_of_a_first_claim_pass_through
	claims::tests::nothing_is_begun_without_a_first_claim_or_devices
	claims::tests::repeated_and_replayed_answers_change_nothing
)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
crypto_tests() {
	local out=$1
	shift
	sdk_cargo test -p matrix-sdk-crypto --lib "$@" 2>&1 | tee "$out"
	[ "${PIPESTATUS[0]}" = 0 ]
}
# Feature on: listed tests fail, so the run's status is not the verdict; the
# by-name comparison below is. The run must still have reached its result.
crypto_tests_on() {
	local out=$1
	shift
	sdk_cargo test -p matrix-sdk-crypto --lib "$@" 2>&1 | tee "$out" || true
	grep -qE '^test result: ' "$out" || die "the upstream tests did not run to a result: $out"
}
series_tests() {
	local out=$1
	shift
	(cd "$tests_crate" && CARGO_TARGET_DIR="$here/target/tests" cargo test --lib --locked "$@") 2>&1 | tee "$out"
	[ "${PIPESTATUS[0]}" = 0 ]
}
glue_unit_tests() {
	(cd "$tests_crate" && CARGO_TARGET_DIR="$here/target/tests" cargo test --locked -p hybrid-olm-glue --lib) 2>&1 | tee "$1"
	[ "${PIPESTATUS[0]}" = 0 ]
}
counts() { grep -E '^test result: ' "$1" | tail -1 | sed -E 's/^test result: [a-zA-Z]+\. //; s/; finished.*//'; }
# Every test a run reports, one "<outcome> <name>" line each, sorted.
outcomes() { sed -nE 's/^test (.*) \.\.\. (ok|ignored|FAILED)(,.*)?$/\2 \1/p' "$1" | sort; }
# The same from names: outcome, then names.
expect() {
	local outcome=$1
	shift
	printf "$outcome %s\n" "$@"
}
same() {
	diff <(echo "$2") <(echo "$3") >"$tmp/diff" ||
		die "$1: the tests run differ from the expected ones (< expected, > run):
$(cat "$tmp/diff")"
}

run "matrix-sdk-crypto unit tests, feature off" crypto_tests "$tmp/off.log"
run "matrix-sdk-crypto unit tests, feature on" crypto_tests_on "$tmp/on.log" --features x-hybrid-olm
# Feature off: exactly upstream's own result at the pin.
[ "$(counts "$tmp/off.log" | cut -d';' -f1-3)" = "$baseline_passed passed; 0 failed; 1 ignored" ] ||
	die "feature off: expected upstream's baseline ($baseline_passed passed, 0 failed, 1 ignored), got: $(counts "$tmp/off.log")"
[ "$(outcomes "$tmp/off.log" | grep '^ignored ')" = "ignored $baseline_ignored" ] ||
	die "feature off: the ignored test is not upstream's own $baseline_ignored"
# Feature on: exactly the same upstream tests, each with the same outcome,
# except the listed ones: those in the file named by `failing` fail, the
# rest of the arguments are ignored. A test that vanishes, appears, fails or
# is ignored without being listed, or a listed one that passes, fails here.
same_but_listed() {
	local label=$1 off=$2 on=$3 upstream_ignored=$4 failing=$5
	shift 5
	printf '%s\n' "$@" >"$tmp/listed"
	local expected nfail
	nfail=$(grep -c . "$failing" || true)
	expected=$(outcomes "$off" | awk 'FILENAME == ARGV[1] { skip[$0] = 1; next }
		FILENAME == ARGV[2] { fail[$0] = 1; next }
		{ if ($2 in skip) print "ignored " $2; else if ($2 in fail) print "FAILED " $2; else print }' \
		"$tmp/listed" "$failing" - | sort)
	same "$label" "$expected" "$(outcomes "$on")"
	[ "$(echo "$expected" | grep -c '^ignored ')" = $((upstream_ignored + $#)) ] ||
		die "$label: an entry of the ignored list is not an upstream test that passes with the feature off"
	[ "$(echo "$expected" | grep -c '^FAILED ')" = "$nfail" ] ||
		die "$label: an entry of the failing list is not an upstream test that passes with the feature off"
	echo "$label: every upstream test accounted for; $# ignored and $nfail failing as listed"
}
# Each listed failure must show its pinned cause (see failing_with_feature).
pinned_causes() {
	local label=$1 log=$2
	shift 2
	local entry name cause body
	for entry in "$@"; do
		name=${entry%% | *}
		cause=${entry#* | }
		body=$(awk -v start="---- $name stdout ----" '$0 == start { on = 1; next }
			on && (/^---- / || /^failures:$/) { exit } on' "$log" | tr -s ' \t\n' ' ')
		[[ "$body" == *"$cause"* ]] ||
			die "$label: $name fails, but not for its pinned cause ($cause): $(echo "$body" | cut -c1-600)"
	done
	echo "$label: each of the $# listed failures has its pinned cause"
}
printf '%s\n' "${failing_with_feature[@]%% | *}" >"$tmp/failing"
same_but_listed "matrix-sdk-crypto, feature on" "$tmp/off.log" "$tmp/on.log" 1 "$tmp/failing" "${ignored_with_feature[@]}"
pinned_causes "matrix-sdk-crypto, feature on" "$tmp/on.log" "${failing_with_feature[@]}"

run "matrix-sdk-crypto unit tests, bindings' features, feature off" crypto_tests "$tmp/b-off.log" --features "$bindings_features"
run "matrix-sdk-crypto unit tests, bindings' features, feature on" crypto_tests_on "$tmp/b-on.log" --features "$bindings_features,x-hybrid-olm"
[ "$(outcomes "$tmp/b-off.log" | grep -c '^ignored ')" = 1 ] ||
	die "bindings' features, feature off: expected only upstream's own ignored test"
printf '%s\n' "${failing_with_feature[@]%% | *}" "${failing_with_feature_bindings[@]%% | *}" >"$tmp/b-failing"
same_but_listed "matrix-sdk-crypto, bindings' features, feature on" "$tmp/b-off.log" "$tmp/b-on.log" 1 "$tmp/b-failing" \
	"${ignored_with_feature[@]}" "${ignored_with_feature_bindings[@]}"
pinned_causes "matrix-sdk-crypto, bindings' features, feature on" "$tmp/b-on.log" \
	"${failing_with_feature[@]}" "${failing_with_feature_bindings[@]}"

run "series tests, feature off" series_tests "$tmp/series-off.log"
run "series tests, feature on" series_tests "$tmp/series-on.log" --features x-hybrid-olm
same "series tests, feature off" "$(expect ok "${series_tests_off[@]}" | sort)" "$(outcomes "$tmp/series-off.log")"
same "series tests, feature on" "$(expect ok "${series_tests_on[@]}" | sort)" "$(outcomes "$tmp/series-on.log")"
run "the series' glue crate's unit tests" glue_unit_tests "$tmp/glue.log"
same "glue crate tests" "$(expect ok "${glue_tests[@]}" | sort)" "$(outcomes "$tmp/glue.log")"

echo
echo "upstream matrix-sdk-crypto tests: feature off: $(counts "$tmp/off.log")"
echo "upstream matrix-sdk-crypto tests: feature on:  $(counts "$tmp/on.log")"
echo "  with the bindings' features ($bindings_features):"
echo "                                  feature off: $(counts "$tmp/b-off.log")"
echo "                                  feature on:  $(counts "$tmp/b-on.log")"
echo "series tests:                     feature off: $(counts "$tmp/series-off.log")"
echo "series tests:                     feature on:  $(counts "$tmp/series-on.log")"
echo "glue crate unit tests:                         $(counts "$tmp/glue.log")"
echo
echo "step times:"
printf '  %s\n' "${summary[@]}"
echo
echo "✓ packages/matrix-crypto: all $step checks passed in $((SECONDS - started))s"
