// Guards on the repository itself: the brand is valid, every generated
// surface is in date, names appear in static surfaces only where the sync
// writes them, and the protocol code names no product (class F).
import assert from "node:assert/strict";
import { existsSync, readdirSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { test } from "node:test";

import { guardedNames, loadBrand } from "../brand.mjs";
import { PROTOCOL_PATHS } from "../rename.mjs";
import { SURFACES } from "../surfaces.mjs";
import { BRAND_PATH, syncSurfaces } from "../sync.mjs";

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../../..");
const brand = loadBrand(path.join(ROOT, BRAND_PATH));
const escape = (text) => text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");

test("brand.json is valid", () => {
    assert.ok(brand.name);
});

test("every generated surface matches brand.json (npm run brand:check)", () => {
    assert.deepEqual(syncSurfaces(ROOT, { check: true, brand }), { changed: [], errors: [] });
});

test("the generated surfaces name the product only where the sync writes it", () => {
    // Generate each surface for a brand whose names are a marker: any guarded
    // name left over is text the sync does not own, so a rename would miss it.
    const marker = "⁣";
    const blank = { ...brand, name: marker, emailSenderName: marker, desktop: { ...brand.desktop, dataDirName: marker } };
    const names = new RegExp(`\\b(?:${guardedNames(brand).map(escape).join("|")})\\b`);
    const hits = [];
    for (const surface of SURFACES) {
        const file = path.join(ROOT, surface.path);
        const text = surface.apply(existsSync(file) ? readFileSync(file, "utf8") : "", blank);
        for (const [i, line] of text.split("\n").entries()) if (names.test(line)) hits.push(`${surface.path}:${i + 1}: ${line.trim()}`);
    }
    assert.deepEqual(hits, [], "Word this text without the name, or make the sync own it (packages/brand/surfaces.mjs).");
});

function files(dir, out = []) {
    if (!existsSync(dir)) return out;
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
        if (["node_modules", "target", "pkg", "dist", "__tests__"].includes(entry.name)) continue;
        const child = path.join(dir, entry.name);
        if (entry.isDirectory()) files(child, out);
        else if (/\.(?:rs|ts|mjs|js|toml|sh|html|json)$/.test(entry.name)) out.push(child);
    }
    return out;
}

test("the protocol code names no product, current or former (class F)", () => {
    const words = [...new Set([...guardedNames(brand), brand.slug, brand.urlScheme].map((name) => name.toLowerCase()))];
    const pattern = new RegExp(`(?<![a-z0-9])(?:${words.map(escape).join("|")})(?![a-z0-9])`, "i");
    const hits = [];
    for (const dir of PROTOCOL_PATHS) {
        for (const file of files(path.join(ROOT, dir))) {
            // The npm scope of the shared declarations (`@mike/contracts`) is
            // a package name, not a label (docs/renaming.md, class D).
            const text = readFileSync(file, "utf8").replace(/@[\w-]+\/[\w-]+/g, "");
            for (const [i, line] of text.split("\n").entries()) if (pattern.test(line)) hits.push(`${path.relative(ROOT, file)}:${i + 1}: ${line.trim()}`);
        }
    }
    assert.deepEqual(hits, []);
});
