// The export check: the built binding exports exactly what upstream's
// binding exports, plus exactly this crate's additions, at three levels:
// the JavaScript glue's exports, the TypeScript declarations, and the
// WebAssembly module's own export section. A name that is new or missing
// fails, and so does anything that would construct an inbound group session
// from JavaScript or carry the handshake crate's own test surface.
//
//   node export-check.mjs <upstream package dir> <our package dir>
//
// The upstream package is upstream's binding from the pinned clone with
// x-hybrid-olm off (build.sh --upstream, a debug build: the names do not
// depend on the profile); ours is build.sh's output.
import { readFileSync } from "node:fs";
import { join } from "node:path";

// This crate's additions (src/lib.rs). Change this list with the crate.
const ADDED_FUNCTIONS = [
    "encryptRoomEventChecked",
    "encryptStateEventChecked",
    "hybridEncryptionAlgorithm",
    "hybridPrekeyHealth",
    "hybridRetireAfterRestore",
    "hybridRoomAlgorithm",
    "hybridRoomEventAlgorithm",
];
// Declared for TypeScript only (no runtime value).
const ADDED_TYPES = ["HybridPrekeyHealth"];

const [upstreamDir, oursDir] = process.argv.slice(2);
if (!upstreamDir || !oursDir) {
    console.error("usage: node export-check.mjs <upstream package dir> <our package dir>");
    process.exit(2);
}

const read = (dir, file) => readFileSync(join(dir, "pkg", file), "utf8");
const sorted = (names) => [...new Set(names)].sort();

/** Names the wasm-bindgen glue module exports. */
function jsExports(dir) {
    const src = read(dir, "matrix_sdk_crypto_wasm_bg.js");
    const names = [...src.matchAll(/^export (?:async )?(?:function\*?|class|const|let|var) ([A-Za-z_$][\w$]*)/gm)].map(
        (m) => m[1],
    );
    for (const m of src.matchAll(/^export \{([^}]*)\}/gm)) {
        for (const part of m[1].split(",")) {
            const name = part.trim().split(/\s+as\s+/).pop();
            if (name) names.push(name);
        }
    }
    return sorted(names);
}

/** Names the generated TypeScript declarations export. */
function dtsExports(dir) {
    const src = read(dir, "matrix_sdk_crypto_wasm.d.ts");
    return sorted(
        [...src.matchAll(/^export (?:declare )?(?:function|class|enum|const enum|interface|type|const) ([A-Za-z_$][\w$]*)/gm)].map(
            (m) => m[1],
        ),
    );
}

/** The WebAssembly module's export section. */
function wasmExports(dir) {
    const bytes = readFileSync(join(dir, "pkg", "matrix_sdk_crypto_wasm_bg.wasm"));
    return sorted(WebAssembly.Module.exports(new WebAssembly.Module(bytes)).map((e) => e.name));
}

const failures = [];
function compare(level, upstream, ours, added) {
    const missing = upstream.filter((n) => !ours.includes(n));
    const extra = ours.filter((n) => !upstream.includes(n));
    const want = sorted(added);
    if (missing.length) failures.push(`${level}: missing upstream's ${missing.join(", ")}`);
    if (JSON.stringify(sorted(extra)) !== JSON.stringify(want)) {
        failures.push(`${level}: the additions are [${sorted(extra).join(", ")}], expected [${want.join(", ")}]`);
    }
    console.log(`${level}: upstream ${upstream.length}, ours ${ours.length}, added ${extra.length}${missing.length ? `, missing ${missing.length}` : ""}`);
    return { upstream, ours, extra };
}

// Internal names, not API: the glue's shims for what the module imports
// (`__wbg_*`, `__wbindgen_*`) and the module's own runtime and closure
// trampolines (`__wbindgen_*`, `__externref_*`, `wasm_bindgen_<hash>___*`).
// Their names carry hashes of the crate graph and differ between debug and
// release, so they cannot be compared across two builds; they are counted
// and listed. Every other name is compared exactly, at each level.
const internal = (n) => /^__wbg|^__wbindgen|^__externref|^__wbg_|^wasm_bindgen_[0-9a-f]+___/.test(n);
const api = (names) => names.filter((n) => !internal(n));
const jsUp = jsExports(upstreamDir);
const jsOurs = jsExports(oursDir);
const wasmUp = wasmExports(upstreamDir);
const wasmOurs = wasmExports(oursDir);
compare("JavaScript glue exports", api(jsUp), api(jsOurs), ADDED_FUNCTIONS);
compare("TypeScript declarations", dtsExports(upstreamDir), dtsExports(oursDir), [...ADDED_FUNCTIONS, ...ADDED_TYPES]);
compare("WebAssembly module exports", api(wasmUp), api(wasmOurs), ADDED_FUNCTIONS);
console.log(
    `internal names (not compared): glue shims upstream ${jsUp.length - api(jsUp).length}, ours ${jsOurs.length - api(jsOurs).length}; ` +
        `module runtime upstream ${wasmUp.length - api(wasmUp).length}, ours ${wasmOurs.length - api(wasmOurs).length}`,
);

// Belt and braces, on top of the exact comparison above.
const ourDts = read(oursDir, "matrix_sdk_crypto_wasm.d.ts");
const igs = ourDts.match(/export class InboundGroupSession \{[\s\S]*?\n\}/);
if (!igs) failures.push("InboundGroupSession is not declared");
else if (!/private constructor\(\);/.test(igs[0]) || /static \w+\(/.test(igs[0])) {
    failures.push("InboundGroupSession can be constructed from JavaScript (a public constructor or a static factory)");
}
const raw = wasmOurs;
const constructing = raw.filter((n) => /^inboundgroupsession_(new|from|import)/i.test(n));
if (constructing.length) failures.push(`WebAssembly exports construct an inbound group session: ${constructing.join(", ")}`);
// The handshake crate's own wasm-bindgen surface (packages/pqolm, feature
// `wasm`): its classes, its four name functions and its known-answer hooks.
const handshake = /^(pq|kat)|^(algorithm|kemKeyAlgorithm|roomAlgorithm|derivationLabel)$|_kat|^Pq/i;
const leaked = [...jsOurs, ...raw].filter((n) => handshake.test(n));
if (leaked.length) failures.push(`the handshake crate's own exports leaked in: ${sorted(leaked).join(", ")}`);

console.log(`additions: ${ADDED_FUNCTIONS.join(", ")} (and the type ${ADDED_TYPES.join(", ")})`);
if (failures.length) {
    for (const f of failures) console.error(`✗ ${f}`);
    process.exit(1);
}
console.log("✓ exports: upstream's binding, exactly, plus the listed additions; no inbound group session constructor, no handshake test surface");
