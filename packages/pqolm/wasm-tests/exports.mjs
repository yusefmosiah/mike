// Lists this crate's wasm-bindgen exports in a built .wasm file and checks
// their presence: `node exports.mjs <file.wasm> none` fails if any is there
// (a build without the `wasm` feature, or another crate's binding that links
// this one); `... some` fails if none is (this package's own build: the
// check's positive control). Not a *.test.mjs: it takes arguments.
import { readFileSync } from "node:fs";

const [file, want] = process.argv.slice(2);
if (!file || !["none", "some"].includes(want)) {
	console.error("usage: node exports.mjs <file.wasm> none|some");
	process.exit(2);
}
// The names src/web.rs exports, as wasm-bindgen spells them in the module:
// the classes' methods and destructors, the free functions, and the
// known-answer entry points.
// A free function is exported under its own name (with wasm-bindgen's hash
// suffix) and described as `__wbindgen_describe_<name>`; a class's items
// carry the class name. Other crates' items merely ending in "algorithm"
// (a class's `algorithm` getter) do not match.
const ours =
	/^(__wbindgen_describe_|__wbg_)?(algorithm|kem_key_algorithm|room_algorithm|derivation_label|kat_[a-z_]+)(_[0-9a-f]{16})?$|(^|_)(pqaccount|pqsession|pqpendinginbound)_/;
const module = new WebAssembly.Module(readFileSync(file));
const all = WebAssembly.Module.exports(module).map((e) => e.name);
const found = all.filter((name) => ours.test(name));
console.log(`${file}: ${all.length} exports, ${found.length} of this crate's`);
if (want === "none" && found.length > 0) {
	console.error(`✗ this crate's exports are present:\n  ${found.slice(0, 20).join("\n  ")}`);
	process.exit(1);
}
if (want === "some" && found.length === 0) {
	console.error("✗ none of this crate's exports are present");
	process.exit(1);
}
