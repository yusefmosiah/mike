#!/usr/bin/env bash
# Build the browser binding (this directory's crate, hybrid-crypto-wasm) into
# an npm-shaped package: the WebAssembly module with every export of
# upstream's matrix-sdk-crypto-wasm and this crate's additions, upstream's
# JavaScript loaders, the generated types, LICENSE, NOTICE and BUILD-INFO.
#
#   wasm-binding/build.sh                 release build (what would ship)
#   wasm-binding/build.sh --dev           debug build, no wasm-opt (faster)
#   wasm-binding/build.sh --out DIR       output directory (default:
#                                         ../target/binding-pkg/<profile>)
#   wasm-binding/build.sh --upstream DIR  instead, upstream's binding from the
#                                         clone with x-hybrid-olm off, as a
#                                         debug build: the export check's
#                                         reference (export-check.mjs)
#
# The output is build output (under target/, ignored); checking a built
# package into the repository is a later work package (S3.7f).
#
# Needs apply.sh to have run (.upstream/), rustup (the toolchain of
# ../rust-toolchain.toml, with wasm32-unknown-unknown), wasm-pack 0.14.0,
# binaryen's wasm-opt (release only), Node 22 and npm (Babel for the
# CommonJS glue, from package-lock.json here), clang with the wasm32 target
# (ring's C), and an LLVM archiver (see pick_ar). On a GitHub ubuntu runner:
# clang and llvm-ar-<N> are preinstalled; install wasm-pack and binaryen.
set -euo pipefail
binding=$(cd "$(dirname "$0")" && pwd)
. "$binding/../lib.sh"

profile=release
out=""
upstream_out=""
while [ $# -gt 0 ]; do
	case $1 in
	--dev) profile=dev ;;
	--release) profile=release ;;
	--out) out=$2; shift ;;
	--upstream) upstream_out=$2; shift ;;
	*) die "unknown argument $1 (--dev, --release, --out DIR, --upstream DIR)" ;;
	esac
	shift
done

wasm_clone=$(repo_dir wasm)
[ -f "$wasm_clone/Cargo.toml" ] || die "no patched binding at $wasm_clone; run apply.sh first"
for tool in cargo wasm-pack node npm; do
	command -v "$tool" >/dev/null || die "$tool is not on PATH"
done
case $(wasm-pack --version) in
"wasm-pack 0.14."*) ;;
*) die "wasm-pack 0.14 is required, found $(wasm-pack --version)" ;;
esac

# ring builds C for wasm32 and archives it. cc-rs picks the archiver from
# AR_wasm32_unknown_unknown, else `ar` on PATH, which may be one that writes
# archives rust-lld rejects (anaconda's: "LLVM error: section too large").
# So name a known-good LLVM archiver explicitly: one already given, the
# toolchain's own (rustup's llvm-tools component), llvm-ar on PATH, a
# versioned llvm-ar-<N> (Debian/Ubuntu packages), or Homebrew's LLVM.
pick_ar() {
	local sysroot host candidate
	if [ -n "${AR_wasm32_unknown_unknown:-}" ]; then
		echo "$AR_wasm32_unknown_unknown"
		return
	fi
	sysroot=$(cd "$binding" && rustc --print sysroot)
	host=$(cd "$binding" && rustc -vV | sed -n 's/^host: //p')
	for candidate in "$sysroot/lib/rustlib/$host/bin/llvm-ar" "$(command -v llvm-ar || true)" \
		$(compgen -c llvm-ar- | grep -E '^llvm-ar-[0-9]+$' | sort -t- -k3 -n -r | while read -r c; do command -v "$c"; done) \
		/opt/homebrew/opt/llvm/bin/llvm-ar /usr/local/opt/llvm/bin/llvm-ar; do
		if [ -n "$candidate" ] && [ -x "$candidate" ]; then
			echo "$candidate"
			return
		fi
	done
	die "no LLVM archiver found for wasm32: install rustup's llvm-tools component (rustup component add llvm-tools), or LLVM, or set AR_wasm32_unknown_unknown"
}
AR_wasm32_unknown_unknown=$(pick_ar)
export AR_wasm32_unknown_unknown

# Paths in the module (panic locations) name no build machine.
repo_root=$(cd "$binding/../../.." && pwd)
cargo_home=${CARGO_HOME:-$HOME/.cargo}
export RUSTFLAGS="--remap-path-prefix=$repo_root=/src --remap-path-prefix=$cargo_home=/cargo ${RUSTFLAGS:-}"
export SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH:-0}

# wasm-pack's own build step, with --out-name so that the generated files
# keep upstream's names and upstream's loaders load them unchanged. No pack
# (the package.json is written below) and no wasm-opt (run below, once).
pack() {
	local crate=$1 dest=$2 target=$3 mode=$4
	shift 4
	(cd "$crate" && CARGO_TARGET_DIR="$here/target/$target" wasm-pack build --no-pack --no-opt \
		--target bundler --out-dir "$dest" --out-name matrix_sdk_crypto_wasm --weak-refs "$mode" "$@")
}

if [ -n "$upstream_out" ]; then
	rm -rf "$upstream_out"
	mkdir -p "$(dirname "$upstream_out")"
	upstream_out=$(cd "$(dirname "$upstream_out")" && pwd)/$(basename "$upstream_out")
	echo "• upstream's binding (feature off), debug, into $upstream_out (archiver $AR_wasm32_unknown_unknown)"
	pack "$wasm_clone" "$upstream_out/pkg" binding-upstream --dev -- --locked
	exit 0
fi

out=${out:-$here/target/binding-pkg/$profile}
mkdir -p "$(dirname "$out")"
out=$(cd "$(dirname "$out")" && pwd)/$(basename "$out")
staging="$out.partial"
rm -rf "$staging"
mkdir -p "$staging/pkg"
echo "• hybrid-crypto-wasm ($profile) into $out (archiver $AR_wasm32_unknown_unknown)"
pack "$binding" "$staging/pkg" binding "--$profile" -- --locked

wasm="$staging/pkg/matrix_sdk_crypto_wasm_bg.wasm"
wasm_opt_version="none (debug build)"
if [ "$profile" = release ]; then
	command -v wasm-opt >/dev/null || die "wasm-opt (binaryen) is not on PATH"
	wasm_opt_version=$(wasm-opt --version)
	# Upstream's release settings: optimise for size, keep the name section
	# (its Cargo.toml's wasm-opt = ['-Oz', '-g']), then strip the debug
	# information into the shipped module and keep the symbol map beside it
	# (its scripts/build.sh). The input's features are the ones rustc and
	# wasm-bindgen emit; none is added.
	features=(--enable-bulk-memory --enable-mutable-globals --enable-nontrapping-float-to-int
		--enable-sign-ext --enable-reference-types --enable-multivalue)
	wasm-opt "${features[@]}" -Oz -g "$wasm" -o "$staging/pkg/matrix_sdk_crypto_wasm_bg.debug.wasm"
	wasm-opt "${features[@]}" "$staging/pkg/matrix_sdk_crypto_wasm_bg.debug.wasm" \
		--symbolmap="$staging/pkg/matrix_sdk_crypto_wasm_bg.symbols" --strip-debug -o "$wasm"
fi

# Upstream ships its own loaders, not wasm-pack's; and a CommonJS copy of
# the glue (its scripts/build.sh, with only the CommonJS transform: its
# babel.config.cjs adds preset-env for the running Node, which this build
# leaves out).
rm "$staging/pkg/matrix_sdk_crypto_wasm.js" "$staging/pkg/.gitignore"
lock_sum=$(shasum -a 256 "$binding/package-lock.json" | cut -d' ' -f1)
if [ "$(cat "$binding/node_modules/.installed-lock" 2>/dev/null)" != "$lock_sum" ]; then
	(cd "$binding" && npm ci --ignore-scripts --no-audit --no-fund --loglevel=error)
	echo "$lock_sum" >"$binding/node_modules/.installed-lock"
fi
# Run from here: Babel reads a root config only from its working directory,
# and there is none here.
(cd "$binding" && node_modules/.bin/babel --no-babelrc --plugins @babel/plugin-transform-modules-commonjs \
	"$staging/pkg/matrix_sdk_crypto_wasm_bg.js" --out-file "$staging/pkg/matrix_sdk_crypto_wasm_bg.cjs")

# Upstream's loaders and licence, byte for byte from the pinned clone.
for f in index.mjs index.cjs index-wasm-esm.mjs node.mjs node.cjs index.d.ts LICENSE; do
	cp "$wasm_clone/$f" "$staging/$f"
done
cp "$binding/NOTICE" "$staging/NOTICE"
node "$binding/package-json.mjs" "$wasm_clone/package.json" >"$staging/package.json"

{
	echo "hybrid-crypto-wasm ($profile build)"
	echo "matrix-sdk-crypto-wasm $WASM_SHA, series $(series_hash wasm)"
	echo "matrix-rust-sdk $SDK_SHA, series $(series_hash sdk)"
	echo "binding crate $(cat "$binding/Cargo.toml" "$binding/Cargo.lock" "$binding"/src/*.rs | shasum -a 256 | cut -d' ' -f1)"
	echo "$(cd "$binding" && rustc --version)"
	wasm-pack --version
	echo "wasm-opt: $wasm_opt_version"
	echo "babel: $("$binding/node_modules/.bin/babel" --version)"
	echo
	(cd "$staging" && find . -type f ! -name BUILD-INFO ! -name '*.debug.wasm' ! -name '*.symbols' | LC_ALL=C sort |
		sed 's|^\./||' | while read -r f; do shasum -a 256 "$f"; done)
} >"$staging/BUILD-INFO"

rm -rf "$out"
mv "$staging" "$out"
wasm_out="$out/pkg/matrix_sdk_crypto_wasm_bg.wasm"
echo "• built $out: module $(wc -c <"$wasm_out" | tr -d ' ') bytes"
