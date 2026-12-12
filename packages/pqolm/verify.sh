#!/usr/bin/env bash
# The one entry point that checks packages/pqolm end to end. Run it from
# anywhere; it stops at the first failure and exits non-zero.
#
#   packages/pqolm/verify.sh          everything
#   npm run verify -- pqolm           the same, from the repository root
#
# Needs: rustup (the toolchain is pinned in rust-toolchain.toml and installed
# on first use), wasm-pack 0.14 or later, the wasm-bindgen CLI at exactly the
# version Cargo.lock pins (wasm-pack runs with --mode no-install, so it never
# downloads one), Go 1.26 or later, Node 22 or later.
# Nothing is installed into the repository; build output goes to the shared build folder (~/.cache/mike-cargo-target/pqolm unless MIKE_CARGO_TARGET_DIR says otherwise).
set -euo pipefail

cd "$(dirname "$0")"
root=$(pwd)
started=$SECONDS
step=0

# All of this repository's cargo build output goes to ONE folder shared by
# every checkout, worktree and agent on the machine (AGENTS.md, "Build
# output"); builds wait on cargo's lock when two run at once. Never point it
# inside a worktree or a scratch directory.
build_root=${MIKE_CARGO_TARGET_DIR:-$HOME/.cache/mike-cargo-target}
T="$build_root/pqolm"
mkdir -p "$T"
export CARGO_TARGET_DIR="$T"

run() {
	step=$((step + 1))
	# Labels go to stderr, so a step's stdout can be redirected to a file.
	printf '\n▶ [%s] %s\n' "$step" "$*" >&2
	"$@"
}

need() {
	command -v "$1" >/dev/null 2>&1 || {
		echo "✗ $1 is not on PATH ($2)" >&2
		exit 1
	}
}
need cargo "install rustup: https://rustup.rs"
need wasm-pack "cargo install wasm-pack --locked"
need go "https://go.dev/dl"
need node "Node 22 or later"
bindgen=$(awk '/^name = "wasm-bindgen"$/ { getline; gsub(/"/, "", $3); print $3 }' Cargo.lock)
need wasm-bindgen "cargo install wasm-bindgen-cli --version $bindgen --locked"
if [ "$(wasm-bindgen --version | cut -d' ' -f2)" != "$bindgen" ]; then
	echo "✗ wasm-bindgen $(wasm-bindgen --version | cut -d' ' -f2) is on PATH; Cargo.lock pins $bindgen: cargo install wasm-bindgen-cli --version $bindgen --locked" >&2
	exit 1
fi

echo "rust: $(rustc --version)  go: $(go version | cut -d' ' -f3)  node: $(node --version)  $(wasm-pack --version)"

# ---- Rust: format, lint (native and wasm32, with and without the known-answer
# entry points), tests (handshake positive and negative, NIST ACVP,
# Wycheproof, the committed vector files, the name-neutrality guard).
run cargo fmt --check
run cargo clippy --locked --all-targets --all-features -- -D warnings
run cargo clippy --locked --lib -- -D warnings
run cargo clippy --locked --lib --target wasm32-unknown-unknown -- -D warnings
run cargo clippy --locked --lib --target wasm32-unknown-unknown --features wasm -- -D warnings
run cargo clippy --locked --lib --target wasm32-unknown-unknown --features wasm,kat -- -D warnings
run cargo test --locked

# ---- The vector files: regenerated from their fixed inputs, byte for byte,
# and recomputed by the vector tool.
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
run cargo build --locked --features kat --bin vectors
vectors="$T/debug/vectors"
run "$vectors" gen 8 >"$tmp/rust.json"
run diff -u vectors/handshake/rust.json "$tmp/rust.json"
run "$vectors" gen-wrappers 8 >"$tmp/wrappers.json"
run diff -u vectors/handshake/wrappers.json "$tmp/wrappers.json"
run "$vectors" gen-negative >"$tmp/negative.json"
run diff -u vectors/handshake/negative.json "$tmp/negative.json"
run "$vectors" check vectors/handshake/rust.json
run "$vectors" check vectors/handshake/go.json
run "$vectors" check vectors/handshake/wrappers.json
run "$vectors" check-negative vectors/handshake/negative.json

# ---- WebAssembly: the shipped build and the known-answer build (both with
# the `wasm` feature, which compiles the wasm-bindgen exports), then the Node
# tests against both (handshake, section 10 refusals, the export list, NIST
# ACVP and Wycheproof inside the wasm build, the handshake vectors).
run wasm-pack build --mode no-install --target nodejs --no-pack --out-name pqolm --out-dir "$T/wasm/node" . -- --locked --features wasm
run wasm-pack build --mode no-install --target nodejs --no-pack --out-name pqolm --out-dir "$T/wasm/kat-node" . -- --locked --features wasm,kat
run wasm-pack build --mode no-install --target web --no-pack --out-name pqolm --out-dir "$T/wasm/web" . -- --locked --features wasm
run node --test wasm-tests/*.test.mjs
# Without the feature (how another crate links this one) the module carries
# none of those exports; with it, it does (the check's positive control).
run cargo build --locked --lib --target wasm32-unknown-unknown --target-dir "$T/exports"
run node wasm-tests/exports.mjs "$T"/exports/wasm32-unknown-unknown/debug/pqolm.wasm none
run cargo build --locked --lib --target wasm32-unknown-unknown --target-dir "$T/exports" --features wasm
run node wasm-tests/exports.mjs "$T"/exports/wasm32-unknown-unknown/debug/pqolm.wasm some

# ---- Go: a second implementation of the derivation, on the standard library.
cd "$root/gocross"
unformatted=$(gofmt -l .)
if [ -n "$unformatted" ]; then
	echo "✗ gofmt: $unformatted" >&2
	exit 1
fi
run go vet ./...
run go build -o "$tmp/pqolmcross" .
run "$tmp/pqolmcross" hs-check ../vectors/handshake/rust.json
run "$tmp/pqolmcross" hs-check ../vectors/handshake/go.json
run "$tmp/pqolmcross" hs-check ../vectors/handshake/wrappers.json
run "$tmp/pqolmcross" neg-check ../vectors/handshake/negative.json
run "$tmp/pqolmcross" kem ../vectors

echo
echo "✓ packages/pqolm: all $step checks passed in $((SECONDS - started))s"
