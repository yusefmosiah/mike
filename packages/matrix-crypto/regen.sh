#!/usr/bin/env bash
# Regenerate patches/ (and locks/) from the working clones in .upstream/.
#
# The workflow for changing the series:
#   1. ./apply.sh                      the clones carry the current series
#   2. edit and `git commit` in .upstream/matrix-rust-sdk or
#      .upstream/matrix-sdk-crypto-wasm (amend, rebase, add commits: anything
#      on top of the pin), and let cargo update Cargo.lock if it needs to
#   3. ./regen.sh                      rewrite patches/<repo>/ and locks/
#   4. ./verify.sh                     re-apply from scratch and check
#
#   packages/matrix-crypto/regen.sh          both repositories
#   packages/matrix-crypto/regen.sh sdk      one (sdk or wasm)
#
# Each series is every commit from the pin to HEAD, one patch per commit,
# written without the git version trailer and with zeroed "From" hashes so
# that an unchanged commit regenerates to an identical file. Refuses to run
# while a clone has uncommitted changes (other than Cargo.lock) or a git am in
# progress.
set -euo pipefail
. "$(cd "$(dirname "$0")" && pwd)/lib.sh"

names=${*:-$repos}
for name in $names; do
	case $name in sdk | wasm) ;; *) die "unknown repository $name (sdk or wasm)" ;; esac
	dir=$(repo_dir "$name")
	sha=$(repo_sha "$name")
	[ -d "$dir/.git" ] || die "$name: no clone at $dir; run apply.sh first"
	[ -d "$dir/.git/rebase-apply" ] && die "$name: a git am is in progress in $dir"
	[ -z "$(local_changes "$name")" ] || die "$name: commit or discard these changes in $dir first:
$(local_changes "$name")"
	git -C "$dir" merge-base --is-ancestor "$sha" HEAD || die "$name: HEAD in $dir does not descend from the pin $sha"

	out=$(series_dir "$name")
	mkdir -p "$out"
	find "$out" -maxdepth 1 -name '*.patch' -delete
	git -C "$dir" format-patch -q --zero-commit --no-signature --no-numbered \
		--output-directory "$out" "$sha..HEAD"
	cp "$dir/Cargo.lock" "$(lock_file "$name")"
	printf '%s %s\n%s\n' "$sha" "$(series_hash "$name")" "$(git -C "$dir" rev-parse HEAD)" >"$(stamp_file "$name")"
	echo "• $name: $(series_files "$name" | grep -c . || true) patch(es) in patches/$name/, lockfile in locks/$name.Cargo.lock"
done
