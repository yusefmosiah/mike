// The export check: the built binding exports exactly what upstream's
// binding exports, plus exactly this crate's additions. Compared at four
// levels:
//
// - the TypeScript declarations: every exported name with its kind
//   (function, class, enum, interface, type), and the member list of every
//   class, enum and interface, line by line, so that a member added to an
//   existing class fails even when it adds no new module export;
// - the JavaScript glue's exports (the ES module) and the CommonJS copy's
//   (which must export the same names as the ES module);
// - the WebAssembly module's own export section.
//
// A name, kind or member that is new or missing fails, and so does anything
// that would construct an inbound group session from JavaScript (beyond the
// libolm migration path upstream already has, listed below) or carry the
// handshake crate's own wasm-bindgen surface.
//
//   node export-check.mjs <upstream package dir> <our package dir>
//
// The upstream package is upstream's binding from the pinned clone with
// x-hybrid-olm off (build.sh --upstream, in the same profile as ours, since
// the closure trampolines depend on dead-code elimination); ours is
// build.sh's output.
import { existsSync, readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { join, resolve } from "node:path";

// This crate's additions (src/lib.rs), pinned whole: each function's
// signature, each interface's members (names and types) and each type
// alias, exactly as the generated declarations give them (whitespace
// collapsed). A change to any of them fails until it is made here too,
// deliberately. Change these with the crate.
const PINNED = {
    function: {
        "decryptRoomEventChecked": "export function decryptRoomEventChecked(machine: OlmMachine, event: string, room_id: string, decryption_settings: DecryptionSettings): Promise<HybridDecryptedRoomEvent>;",
        "encryptRoomEventChecked": "export function encryptRoomEventChecked(machine: OlmMachine, room_id: string, event_type: string, content: string): Promise<string>;",
        "encryptStateEventChecked": "export function encryptStateEventChecked(machine: OlmMachine, room_id: string, event_type: string, state_key: string, content: string): Promise<string>;",
        "hybridEncryptionAlgorithm": "export function hybridEncryptionAlgorithm(): EncryptionAlgorithm;",
        "hybridGetRoomEncryption": "export function hybridGetRoomEncryption(machine: OlmMachine, room_id: string): Promise<HybridRoomEncryption | undefined>;",
        "hybridModuleHealthy": "export function hybridModuleHealthy(): boolean;",
        "hybridPrekeyHealth": "export function hybridPrekeyHealth(machine: OlmMachine): Promise<HybridPrekeyHealth>;",
        "hybridRetireAfterRestore": "export function hybridRetireAfterRestore(machine: OlmMachine, options: HybridRetireOptions | undefined): Promise<void>;",
        "hybridRoomAlgorithm": "export function hybridRoomAlgorithm(): string;",
        "hybridSetRoomEncryption": "export function hybridSetRoomEncryption(machine: OlmMachine, room_id: string, options: HybridRoomEncryptionOptions | undefined): Promise<void>;"
    },
    interface: {
        "HybridDecryptedRoomEvent": [
            "decrypted: DecryptedRoomEvent;",
            "algorithm: string;",
            "trust: HybridSenderTrust;",
            "shieldStrict: HybridShield;",
            "shieldLax: HybridShield;",
            "sessionId: string;",
            "messageIndex: number;",
            "senderCurve25519Key: string;"
        ],
        "HybridPrekeyHealth": [
            "needsRetirement: boolean;",
            "waitingForUpload: boolean;",
            "waitingReports: number;",
            "rotationHeldBack: string | null;",
            "lastError: string | null;"
        ],
        "HybridRetireOptions": [
            "force?: boolean;"
        ],
        "HybridRoomEncryption": [
            "algorithm: string;",
            "onlyAllowTrustedDevices: boolean;",
            "encryptStateEvents: boolean;",
            "sessionRotationPeriodMs: number | null;",
            "sessionRotationPeriodMessages: number | null;"
        ],
        "HybridRoomEncryptionOptions": [
            "onlyAllowTrustedDevices?: boolean;",
            "encryptStateEvents?: boolean;",
            "sessionRotationPeriodMs?: number;",
            "sessionRotationPeriodMessages?: number;"
        ],
        "HybridShield": [
            "color: \"red\" | \"grey\" | \"none\";",
            "code: string | null;",
            "message: string | null;"
        ]
    },
    type: {
        "HybridSenderTrust": "export type HybridSenderTrust = | \"verified\" | \"unverified-identity\" | \"identity-changed\" | \"unsigned-device\" | \"unknown-device\" | \"insecure-source\";"
    },
};

// The additions' names by kind, from the pinned declarations.
const ADDED = {
    function: Object.keys(PINNED.function),
    // Declared for TypeScript only (no runtime value).
    interface: Object.keys(PINNED.interface),
    type: Object.keys(PINNED.type),
    class: [],
    enum: [],
    // In the module's export section only, not in the glue: the private
    // start function that chains the panic hook (wasm-bindgen calls it from
    // the module's start; the glue does not export it).
    wasmOnly: ["install_panic_hook"],
};

// Inherited from upstream and inert here, so allowed although they bring
// keys in from outside: `Migration.migrateMegolmSessions` stores a libolm
// `PickledInboundGroupSession` (upstream's libolm migration). Such a room key
// is recorded as Megolm v1, which the hybrid-only core refuses to decrypt
// with and `decryptRoomEventChecked` rejects; the driver (S3.7d) must not
// expose `Migration` at all (README, "What the binding must not expose").
const INHERITED_KEY_PATHS = ["Migration", "PickledInboundGroupSession"];

const [upstreamDir, oursDir] = process.argv.slice(2);
if (!upstreamDir || !oursDir) {
    console.error("usage: node export-check.mjs <upstream package dir> <our package dir>");
    process.exit(2);
}

const read = (dir, file) => readFileSync(join(dir, "pkg", file), "utf8");
const sorted = (names) => [...new Set(names)].sort();
const failures = [];

/** Names an ES module of wasm-bindgen glue exports. */
function esExports(src) {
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

/**
 * Names Babel's CommonJS output exports, by loading it: the glue only
 * defines functions and classes until a module is handed to it
 * (`__wbg_set_wasm`), so requiring it runs nothing of the binding.
 */
function cjsExports(file) {
    return sorted(Object.keys(createRequire(import.meta.url)(resolve(file))));
}

/**
 * The TypeScript declarations: `kind name` for each export, and for each
 * class, enum and interface its member lines (doc comments dropped, one
 * declaration per line as wasm-bindgen writes them).
 */
function declarations(dir) {
    const src = read(dir, "matrix_sdk_crypto_wasm.d.ts");
    const kinds = new Map();
    const members = new Map();
    // The whole declaration of each function and type alias, whitespace
    // collapsed (for pinning this crate's own).
    const texts = new Map();
    const re = /^export (?:declare )?(function|class|enum|const enum|interface|type|const) ([A-Za-z_$][\w$]*)/gm;
    for (const m of src.matchAll(re)) {
        const kind = m[1] === "const enum" ? "enum" : m[1];
        kinds.set(m[2], kind);
        if (kind === "function" || kind === "type") {
            texts.set(m[2], src.slice(m.index, src.indexOf(";", m.index) + 1).replace(/\s+/g, " "));
        }
        if (!["class", "enum", "interface"].includes(kind)) continue;
        const open = src.indexOf("{", m.index);
        let depth = 0;
        let end = open;
        for (; end < src.length; end++) {
            if (src[end] === "{") depth++;
            else if (src[end] === "}" && --depth === 0) break;
        }
        const body = src
            .slice(open + 1, end)
            .replace(/\/\*[\s\S]*?\*\//g, "")
            .split("\n")
            .map((l) => l.trim())
            .filter((l) => l && !l.startsWith("//"));
        members.set(m[2], body);
    }
    return { kinds, members, texts };
}

/** The WebAssembly module's export section. */
function wasmExports(dir) {
    const bytes = readFileSync(join(dir, "pkg", "matrix_sdk_crypto_wasm_bg.wasm"));
    return sorted(WebAssembly.Module.exports(new WebAssembly.Module(bytes)).map((e) => e.name));
}

// wasm-bindgen's own plumbing, the only names not compared: `__wbg_*` (the
// glue's shims for what the module imports, the glue's `__wbg_set_wasm`,
// and the module's `__wbg_<class>_free` destructors) and `__wbindgen_*` (its
// allocator, externref table, exception store and start). wasm-bindgen
// generates them for whatever API it plumbs, and they are no API a caller
// is meant to reach: every class, function or member they could serve is a
// declared export, compared exactly above. Several carry hashes of the crate
// graph that differ between two builds. Everything else is compared, with
// the crate hashes in names replaced: the externref helpers and abort
// handlers exactly, and the closure trampolines
// (`wasm_bindgen_<hash>___convert__closures_____invoke_*`, which call a
// Rust closure handed to JavaScript, one per closure signature) as a class
// of their own: ours may have no trampoline upstream lacks (a new closure
// signature crossing to JavaScript fails), while one of upstream's may be
// missing (listed): wasm-bindgen may emit two numbered trampolines for one
// closure signature where ours emits one (at this revision upstream has two
// for the `FnMut()` cast, ours one). Nothing is lost: the glue only calls
// trampolines its own module has. Both builds must be the same profile (build.sh --upstream builds
// upstream's in the profile ours is), as dead-code elimination differs.
const plumbing = (n) => /^__wbg|^__wbindgen/.test(n);
const trampoline = (n) => /^wasm_bindgen_<hash>___convert__closures_/.test(n);
const unhash = (n) => n.replace(/_[0-9a-f]{16}(?=_)/g, "_<hash>");

const expected = (kinds) => sorted(kinds.flatMap((k) => ADDED[k]));
function compare(level, upstream, ours, added) {
    const missing = upstream.filter((n) => !ours.includes(n));
    const extra = ours.filter((n) => !upstream.includes(n));
    if (missing.length) failures.push(`${level}: missing upstream's ${missing.join(", ")}`);
    if (JSON.stringify(sorted(extra)) !== JSON.stringify(sorted(added))) {
        failures.push(`${level}: the additions are [${sorted(extra).join(", ")}], expected [${sorted(added).join(", ")}]`);
    }
    console.log(`${level}: upstream ${upstream.length}, ours ${ours.length}, added ${extra.length}${missing.length ? `, missing ${missing.length}` : ""}`);
}

// 1. Declarations: names with their kinds, then the members.
const up = declarations(upstreamDir);
const ours = declarations(oursDir);
compare(
    "TypeScript declarations (kind and name)",
    [...up.kinds].map(([n, k]) => `${k} ${n}`),
    [...ours.kinds].map(([n, k]) => `${k} ${n}`),
    Object.entries(ADDED)
        .filter(([k]) => k !== "wasmOnly")
        .flatMap(([k, names]) => names.map((n) => `${k} ${n}`)),
);
let memberCount = 0;
for (const [name, lines] of up.members) {
    const mine = ours.members.get(name);
    if (!mine) continue; // reported as missing above
    memberCount += lines.length;
    const gone = lines.filter((l) => !mine.includes(l));
    const added = mine.filter((l) => !lines.includes(l));
    if (gone.length || added.length) {
        failures.push(
            `${up.kinds.get(name)} ${name}'s members differ: ${added.map((l) => `+ ${l}`).concat(gone.map((l) => `- ${l}`)).join("; ")}`,
        );
    }
}
console.log(`members of upstream's ${up.members.size} classes, enums and interfaces: ${memberCount} lines, compared one by one`);

// 1b. Our own declarations, against the pinned ones.
let pinnedCount = 0;
for (const [kind, entries] of Object.entries(PINNED)) {
    for (const [name, want] of Object.entries(entries)) {
        pinnedCount++;
        const got = kind === "interface" ? ours.members.get(name) : ours.texts.get(name);
        if (JSON.stringify(got) !== JSON.stringify(want)) {
            failures.push(`${kind} ${name} differs from its pinned declaration: got ${JSON.stringify(got)}, pinned ${JSON.stringify(want)}`);
        }
    }
}
console.log(`this crate's declarations: ${pinnedCount} (functions, interfaces and a type), each the same as pinned`);

// 2. The glue: ES module against upstream's, CommonJS copy against ours.
const jsUp = esExports(read(upstreamDir, "matrix_sdk_crypto_wasm_bg.js"));
const jsOurs = esExports(read(oursDir, "matrix_sdk_crypto_wasm_bg.js"));
const api = (names) => names.filter((n) => !plumbing(n));
compare("JavaScript glue exports (ES module)", api(jsUp), api(jsOurs), expected(["function", "class", "enum"]));
const cjsFile = join(oursDir, "pkg", "matrix_sdk_crypto_wasm_bg.cjs");
if (existsSync(cjsFile)) {
    const cjs = cjsExports(cjsFile);
    if (JSON.stringify(cjs) !== JSON.stringify(jsOurs)) {
        const only = (a, b) => a.filter((n) => !b.includes(n));
        failures.push(`the CommonJS glue's exports differ from the ES module's: only CommonJS [${only(cjs, jsOurs).join(", ")}], only ES [${only(jsOurs, cjs).join(", ")}]`);
    }
    console.log(`JavaScript glue exports (CommonJS): ${cjs.length}, the same names as the ES module's`);
} else {
    failures.push(`no CommonJS glue at ${cjsFile}`);
}

// 3. The module itself. Additions appear under their JavaScript names.
const wasmUp = wasmExports(upstreamDir);
const wasmOurs = wasmExports(oursDir);
const wasmApiUp = api(wasmUp).map(unhash);
const wasmApiOurs = api(wasmOurs).map(unhash);
compare(
    "WebAssembly module exports (outside the closure trampolines)",
    wasmApiUp.filter((n) => !trampoline(n)),
    wasmApiOurs.filter((n) => !trampoline(n)),
    expected(["function", "wasmOnly"]),
);
const trampUp = wasmApiUp.filter(trampoline);
const trampOurs = wasmApiOurs.filter(trampoline);
const newTramps = trampOurs.filter((n) => !trampUp.includes(n));
const goneTramps = trampUp.filter((n) => !trampOurs.includes(n));
if (newTramps.length) failures.push(`closure trampolines upstream's build does not have: ${newTramps.join(", ")}`);
console.log(
    `closure trampolines: upstream ${trampUp.length}, ours ${trampOurs.length}, new ${newTramps.length}` +
        (goneTramps.length ? `; upstream's not in ours (the glue calls only its own module's): ${goneTramps.join(", ")}` : ""),
);
console.log(
    `wasm-bindgen plumbing (__wbg*, __wbindgen*; not compared): glue upstream ${jsUp.length - api(jsUp).length}, ours ${jsOurs.length - api(jsOurs).length}; ` +
        `module upstream ${wasmUp.length - api(wasmUp).length}, ours ${wasmOurs.length - api(wasmOurs).length}`,
);

// 4. Belt and braces, on top of the exact comparison above.
// The `InboundGroupSession` class: no public constructor, no static factory.
const igs = ours.members.get("InboundGroupSession");
if (!igs) failures.push("InboundGroupSession is not declared");
else if (!igs.includes("private constructor();") || igs.some((l) => /^static /.test(l))) {
    failures.push("InboundGroupSession can be constructed from JavaScript (a public constructor or a static factory)");
}
const constructing = wasmOurs.filter((n) => /^inboundgroupsession_(new|from|import)/i.test(n));
if (constructing.length) failures.push(`WebAssembly exports construct an inbound group session: ${constructing.join(", ")}`);
for (const name of INHERITED_KEY_PATHS) {
    if (!up.kinds.has(name)) failures.push(`${name} is listed as inherited from upstream but upstream does not declare it: update the list`);
}
// The handshake crate's own wasm-bindgen surface (packages/pqolm, feature
// `wasm`, src/web.rs): its classes (Pq*), its four name functions (snake
// case there: algorithm, kem_key_algorithm, room_algorithm,
// derivation_label) and its known-answer hooks (kat_*), in either case.
const handshake = /^(pq|kat_)|_kat_|^(algorithm|kem_?key_?algorithm|room_?algorithm|derivation_?label)$/i;
const leaked = [...jsOurs, ...wasmOurs, ...ours.kinds.keys()].filter((n) => handshake.test(n));
if (leaked.length) failures.push(`the handshake crate's own exports leaked in: ${sorted(leaked).join(", ")}`);

console.log(
    `additions: functions ${ADDED.function.join(", ")}; interfaces ${ADDED.interface.join(", ")}; types ${ADDED.type.join(", ")}; ` +
        `module only ${ADDED.wasmOnly.join(", ")}` +
        `; inherited key paths allowed (inert, not for the driver): ${INHERITED_KEY_PATHS.join(", ")}`,
);
if (failures.length) {
    for (const f of failures) console.error(`✗ ${f}`);
    process.exit(1);
}
console.log(
    "✓ exports: upstream's binding, exactly (names, kinds and members), plus the listed additions; " +
        "the InboundGroupSession class has no constructor or factory; no handshake surface",
);
