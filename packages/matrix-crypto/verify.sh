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
	files=$(series_files sdk; series_files wasm)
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
# classical Olm session with a device that lists only the hybrid algorithm;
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
	classical::test_pins_current_behaviour_a_hybrid_only_peer_is_classed_as_non_olm
	dehydration::test_creating_a_dehydrated_device_is_refused
	dehydration::test_rehydrating_is_refused_before_the_data_is_read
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
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
crypto_tests() {
	local out=$1
	shift
	sdk_cargo test -p matrix-sdk-crypto --lib "$@" 2>&1 | tee "$out"
	[ "${PIPESTATUS[0]}" = 0 ]
}
series_tests() {
	local out=$1
	shift
	(cd "$tests_crate" && CARGO_TARGET_DIR="$here/target/tests" cargo test --lib --locked "$@") 2>&1 | tee "$out"
	[ "${PIPESTATUS[0]}" = 0 ]
}
counts() { grep -E '^test result: ' "$1" | tail -1 | sed -E 's/^test result: [a-zA-Z]+\. //; s/; finished.*//'; }
# Every test a run reports, one "<outcome> <name>" line each, sorted.
outcomes() { sed -nE 's/^test (.*) \.\.\. (ok|ignored)(,.*)?$/\2 \1/p' "$1" | sort; }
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
run "matrix-sdk-crypto unit tests, feature on" crypto_tests "$tmp/on.log" --features x-hybrid-olm
# Feature off: exactly upstream's own result at the pin.
[ "$(counts "$tmp/off.log" | cut -d';' -f1-3)" = "$baseline_passed passed; 0 failed; 1 ignored" ] ||
	die "feature off: expected upstream's baseline ($baseline_passed passed, 0 failed, 1 ignored), got: $(counts "$tmp/off.log")"
[ "$(outcomes "$tmp/off.log" | grep '^ignored ')" = "ignored $baseline_ignored" ] ||
	die "feature off: the ignored test is not upstream's own $baseline_ignored"
# Feature on: exactly the same upstream tests, each with the same outcome,
# except the listed ones, which are ignored. A test that vanishes, appears,
# fails or is ignored without being listed fails here.
same_but_listed() {
	local label=$1 off=$2 on=$3 upstream_ignored=$4
	shift 4
	printf '%s\n' "$@" >"$tmp/listed"
	local expected
	expected=$(outcomes "$off" | awk 'NR == FNR { skip[$0] = 1; next }
		{ if ($2 in skip) print "ignored " $2; else print }' "$tmp/listed" - | sort)
	same "$label" "$expected" "$(outcomes "$on")"
	[ "$(echo "$expected" | grep -c '^ignored ')" = $((upstream_ignored + $#)) ] ||
		die "$label: an entry of the ignored list is not an upstream test that passes with the feature off"
	echo "$label: every upstream test accounted for; $# ignored as listed"
}
same_but_listed "matrix-sdk-crypto, feature on" "$tmp/off.log" "$tmp/on.log" 1 "${ignored_with_feature[@]}"

run "matrix-sdk-crypto unit tests, bindings' features, feature off" crypto_tests "$tmp/b-off.log" --features "$bindings_features"
run "matrix-sdk-crypto unit tests, bindings' features, feature on" crypto_tests "$tmp/b-on.log" --features "$bindings_features,x-hybrid-olm"
[ "$(outcomes "$tmp/b-off.log" | grep -c '^ignored ')" = 1 ] ||
	die "bindings' features, feature off: expected only upstream's own ignored test"
same_but_listed "matrix-sdk-crypto, bindings' features, feature on" "$tmp/b-off.log" "$tmp/b-on.log" 1 \
	"${ignored_with_feature[@]}" "${ignored_with_feature_bindings[@]}"

run "series tests, feature off" series_tests "$tmp/series-off.log"
run "series tests, feature on" series_tests "$tmp/series-on.log" --features x-hybrid-olm
same "series tests, feature off" "$(expect ok "${series_tests_off[@]}" | sort)" "$(outcomes "$tmp/series-off.log")"
same "series tests, feature on" "$(expect ok "${series_tests_on[@]}" | sort)" "$(outcomes "$tmp/series-on.log")"

echo
echo "upstream matrix-sdk-crypto tests: feature off: $(counts "$tmp/off.log")"
echo "upstream matrix-sdk-crypto tests: feature on:  $(counts "$tmp/on.log")"
echo "  with the bindings' features ($bindings_features):"
echo "                                  feature off: $(counts "$tmp/b-off.log")"
echo "                                  feature on:  $(counts "$tmp/b-on.log")"
echo "series tests:                     feature off: $(counts "$tmp/series-off.log")"
echo "series tests:                     feature on:  $(counts "$tmp/series-on.log")"
echo
echo "step times:"
printf '  %s\n' "${summary[@]}"
echo
echo "✓ packages/matrix-crypto: all $step checks passed in $((SECONDS - started))s"
