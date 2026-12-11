#!/usr/bin/env bash
# Clone each pinned upstream commit into .upstream/ (read-only, anonymous
# https from GitHub), check the checkout is exactly the pin in UPSTREAM, and
# apply the series in patches/ with git am. Then copy the committed lockfile
# from locks/ over the clone's Cargo.lock.
#
#   packages/matrix-crypto/apply.sh            apply both series
#   FORCE=1 packages/matrix-crypto/apply.sh    discard local work in .upstream/
#
# Re-running is safe: a clone that already carries the current series is left
# alone; one that carries an older series is reset to the pin and re-applied.
# A clone with commits or edits that are not the series (work in progress,
# see regen.sh) is never discarded without FORCE=1. A patch that does not
# apply stops the run with a non-zero exit.
set -euo pipefail
. "$(cd "$(dirname "$0")" && pwd)/lib.sh"

command -v git >/dev/null || die "git is not on PATH"
mkdir -p "$upstream_dir"

apply_one() {
	local name=$1 url sha dir stamp want files head
	url=$(repo_url "$name")
	sha=$(repo_sha "$name")
	dir=$(repo_dir "$name")
	stamp=$(stamp_file "$name")
	want="$sha $(series_hash "$name")"

	if [ ! -d "$dir/.git" ]; then
		echo "• $name: cloning $url at $sha"
		rm -rf "$dir"
		git init -q "$dir"
		git -C "$dir" remote add origin "$url"
		git -C "$dir" fetch -q --depth 1 --no-tags origin "$sha"
		git -C "$dir" checkout -q --detach FETCH_HEAD
		rm -f "$stamp"
	fi

	[ "$(git -C "$dir" remote get-url origin)" = "$url" ] ||
		die "$name: $dir has origin $(git -C "$dir" remote get-url origin), UPSTREAM says $url"
	if ! git -C "$dir" cat-file -e "$sha^{commit}" 2>/dev/null; then
		echo "• $name: fetching the new pin $sha"
		git -C "$dir" fetch -q --depth 1 --no-tags origin "$sha"
	fi
	[ -d "$dir/.git/rebase-apply" ] && die "$name: a git am is in progress in $dir; finish it (git am --continue) or abort it (git am --abort) first"

	head=$(git -C "$dir" rev-parse HEAD)
	if [ -f "$stamp" ] && [ "$(sed -n 1p "$stamp")" = "$want" ] &&
		[ "$(sed -n 2p "$stamp")" = "$head" ] && [ -z "$(local_changes "$name")" ]; then
		echo "• $name: series already applied on $sha ($head)"
	else
		# Anything other than the pin itself or the series apply.sh last
		# applied is someone's work in progress.
		if [ "${FORCE:-}" != 1 ]; then
			local applied=""
			[ -f "$stamp" ] && applied=$(sed -n 2p "$stamp")
			if [ -n "$(local_changes "$name")" ]; then
				die "$name: $dir has uncommitted changes:
$(local_changes "$name")
Commit them and run regen.sh to keep them, or re-run with FORCE=1 to discard them."
			fi
			if [ "$head" != "$sha" ] && [ "$head" != "$applied" ]; then
				die "$name: $dir is at $head, which is neither the pin nor the series apply.sh applied.
Run regen.sh to keep those commits as the series, or re-run with FORCE=1 to discard them."
			fi
		fi
		git -C "$dir" checkout -q --detach --force "$sha"
		git -C "$dir" clean -q -fd
		[ "$(git -C "$dir" rev-parse HEAD)" = "$sha" ] ||
			die "$name: the checkout in $dir is $(git -C "$dir" rev-parse HEAD), not the pin $sha"
		files=$(series_files "$name")
		if [ -n "$files" ]; then
			echo "• $name: applying $(echo "$files" | wc -l | tr -d ' ') patch(es) on $sha"
			# shellcheck disable=SC2086
			if ! git -C "$dir" am -q --3way --committer-date-is-author-date $files; then
				git -C "$dir" am --abort || true
				die "$name: a patch in $(series_dir "$name") does not apply to $sha (see the git am output above)"
			fi
		else
			echo "• $name: the series is empty; $dir is the pin"
		fi
		head=$(git -C "$dir" rev-parse HEAD)
		printf '%s\n%s\n' "$want" "$head" >"$stamp"
	fi

	local lock
	lock=$(lock_file "$name")
	if [ -f "$lock" ] && ! cmp -s "$lock" "$dir/Cargo.lock"; then
		cp "$lock" "$dir/Cargo.lock"
		echo "• $name: Cargo.lock from locks/$(basename "$lock")"
	fi
}

for name in $repos; do
	apply_one "$name"
done
