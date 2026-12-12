// Writes or checks the generated surfaces (surfaces.mjs) from brand.json.
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import path from "node:path";

import { loadBrand } from "./brand.mjs";
import { SURFACES, SurfaceError } from "./surfaces.mjs";

export const BRAND_PATH = "packages/brand/brand.json";

/**
 * Brings every surface under `root` in line with the brand (or, with
 * `check`, only reports which are not). Returns the paths that changed (or
 * would change) and the surfaces that could not be generated.
 */
export function syncSurfaces(root, { check = false, brand = loadBrand(path.join(root, BRAND_PATH)), surfaces = SURFACES } = {}) {
    const changed = [];
    const errors = [];
    for (const surface of surfaces) {
        const file = path.join(root, surface.path);
        const exists = existsSync(file);
        if (!exists && !surface.create) {
            errors.push(`${surface.path}: missing`);
            continue;
        }
        const source = exists ? readFileSync(file, "utf8") : "";
        let next;
        try {
            next = surface.apply(source, brand);
        } catch (error) {
            if (!(error instanceof SurfaceError)) throw error;
            errors.push(`${surface.path}: ${error.message} (packages/brand/surfaces.mjs must follow the file's new shape)`);
            continue;
        }
        if (next === source && exists) continue;
        changed.push(surface.path);
        if (!check) {
            mkdirSync(path.dirname(file), { recursive: true });
            writeFileSync(file, next);
        }
    }
    return { changed, errors };
}
