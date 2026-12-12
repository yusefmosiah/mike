#!/usr/bin/env node
// npm run brand:sync     write every generated surface from packages/brand/brand.json
// npm run brand:check    exit 1 if a surface is out of date (CI); writes nothing
// Options: --root <dir> (default: the repository). See docs/renaming.md.
import path from "node:path";
import { fileURLToPath } from "node:url";

import { BrandError } from "../brand.mjs";
import { SURFACES } from "../surfaces.mjs";
import { syncSurfaces } from "../sync.mjs";

const args = process.argv.slice(2);
const check = args.includes("--check");
const rootAt = args.indexOf("--root");
const root = rootAt === -1 ? path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../../..") : path.resolve(args[rootAt + 1]);

let result;
try {
    result = syncSurfaces(root, { check });
} catch (error) {
    if (!(error instanceof BrandError)) throw error;
    console.error(error.message);
    process.exit(2);
}
const { changed, errors } = result;
for (const error of errors) console.error(`✗ ${error}`);
if (check) {
    for (const file of changed) console.error(`✗ ${file} is out of date with packages/brand/brand.json`);
    if (changed.length || errors.length) {
        console.error("Run `npm run brand:sync` and commit the result (docs/renaming.md).");
        process.exit(1);
    }
    console.log(`✓ brand: ${SURFACES.length} generated surfaces match packages/brand/brand.json`);
} else {
    for (const file of changed) console.log(`wrote ${file}`);
    if (errors.length) process.exit(1);
    console.log(changed.length ? `✓ brand: ${changed.length} of ${SURFACES.length} surfaces updated` : `✓ brand: all ${SURFACES.length} surfaces already up to date`);
}
