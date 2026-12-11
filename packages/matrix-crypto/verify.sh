#!/usr/bin/env bash
# The one entry point that checks packages/matrix-crypto end to end: apply the
# series to the pinned upstream commits, enforce the containment tripwires,
# build every crate that matters with and without the x-hybrid-olm feature,
# and run upstream's own matrix-sdk-crypto unit tests with the feature off and
# on. Run it from anywhere; it stops at the first failure and exits non-zero.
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
wasm=$(repo_dir wasm)

# ---- 2. Containment counter and tripwires (no compiling).
containment() {
	local total=0 name dir sha stat ins del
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
		echo "  $name: ${stat:- no changes} → $((ins + del)) lines"
		total=$((total + ins + del))
	done
	echo "containment counter: $total lines added+removed inside upstream files (limit $max_upstream_lines)"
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
}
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
# Upstream's result at the pin (`cargo test -p matrix-sdk-crypto --lib`).
baseline_passed=474
baseline_ignored=1
baseline="$baseline_passed passed; 0 failed; $baseline_ignored ignored"
# The tests the series adds; each must run and pass with the feature on.
series_tests=(
	test::hybrid_olm_crate_links
	olm::account::tests::test_hybrid_device_keys_list_only_the_hybrid_algorithms
	types::events::room::encrypted::tests::hybrid::test_hybrid_pre_key_content_round_trips_against_the_session_crate
	types::events::room::encrypted::tests::hybrid::test_hybrid_normal_content_round_trips_against_the_session_crate
	types::events::room::encrypted::tests::hybrid::test_hybrid_content_with_a_malformed_x_kem_is_refused
	olm::session::tests::hybrid::test_hybrid_session_record_survives_the_pickle
	olm::session::tests::hybrid::test_session_without_a_record_is_never_hybrid
	olm::session::tests::hybrid::test_an_old_pickle_without_the_record_member_loads
	olm::session::tests::hybrid::test_a_record_that_does_not_match_its_session_is_refused
	olm::session::tests::hybrid::test_hybrid_session_record_survives_the_memory_store
	olm::session::tests::hybrid::test_sending_on_a_hybrid_session_is_not_supported_yet
	machine::tests::test_hybrid_room_algorithm_encrypts_and_decrypts_with_megolm_v1
)
# Upstream tests ignored with the feature on: they build a classical Olm
# session with a device that lists only the hybrid algorithm.
ignored_with_feature=(
	session_manager::sessions::tests::test_session_creation
	session_manager::sessions::tests::test_session_creation_waits_for_keys_query
	session_manager::sessions::tests::test_failure_handling
	session_manager::sessions::tests::test_failed_devices_handling
)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
crypto_tests() {
	local out=$1
	shift
	sdk_cargo test -p matrix-sdk-crypto --lib "$@" 2>&1 | tee "$out"
	[ "${PIPESTATUS[0]}" = 0 ]
}
counts() { grep -E '^test result: ' "$1" | tail -1 | sed -E 's/^test result: [a-zA-Z]+\. //; s/; finished.*//'; }
passed() { counts "$1" | sed -E 's/^([0-9]+) passed.*/\1/'; }

run "matrix-sdk-crypto unit tests, feature off" crypto_tests "$tmp/off.log"
run "matrix-sdk-crypto unit tests, feature on" crypto_tests "$tmp/on.log" --features x-hybrid-olm
# Feature off: exactly upstream's own result at the pin.
[ "$(counts "$tmp/off.log" | cut -d';' -f1-3)" = "$baseline" ] ||
	die "feature off: expected upstream's baseline ($baseline), got: $(counts "$tmp/off.log")"
# Feature on: nothing fails (the test run's exit code), at least as many pass
# as upstream's baseline, every test the series adds ran and passed, and the
# only upstream tests not run are upstream's own ignored one and those listed
# in ignored_with_feature.
on_passed=$(passed "$tmp/on.log")
on_ignored=$(counts "$tmp/on.log" | sed -E 's/.* ([0-9]+) ignored.*/\1/')
[ -n "$on_passed" ] && [ "$on_passed" -ge "$baseline_passed" ] ||
	die "feature on: ${on_passed:-?} tests passed, fewer than upstream's $baseline_passed"
[ "$on_ignored" = $((baseline_ignored + ${#ignored_with_feature[@]})) ] ||
	die "feature on: $on_ignored tests ignored, expected $baseline_ignored + ${#ignored_with_feature[@]} (ignored_with_feature)"
for t in "${series_tests[@]}"; do
	grep -qxF "test $t ... ok" "$tmp/on.log" || die "feature on: the series test $t did not run and pass"
done
for t in "${ignored_with_feature[@]}"; do
	grep -qE "^test ${t//./\\.} \.\.\. ignored" "$tmp/on.log" || die "feature on: $t was expected to be ignored"
done
echo "feature on: ${#series_tests[@]} series tests passed; ${#ignored_with_feature[@]} upstream tests ignored as listed"

echo
echo "upstream matrix-sdk-crypto tests: feature off: $(counts "$tmp/off.log")"
echo "upstream matrix-sdk-crypto tests: feature on:  $(counts "$tmp/on.log")"
echo
echo "step times:"
printf '  %s\n' "${summary[@]}"
echo
echo "✓ packages/matrix-crypto: all $step checks passed in $((SECONDS - started))s"
