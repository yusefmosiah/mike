// The brand's loader and validator: the one place that says what a valid
// packages/brand/brand.json is. The sync and rename scripts use it; the apps
// read the file directly (see README.md) and need only the fields they show.
import { readFileSync } from "node:fs";

/** Lowercase identifier: the slug and the URL scheme. */
export const SLUG = /^[a-z][a-z0-9-]*$/;
/** RFC 3986 scheme, lowercase. */
export const URL_SCHEME = /^[a-z][a-z0-9+.-]*$/;
/** Reverse-DNS identifier valid for both an iOS bundle id and an Android applicationId. */
export const APP_ID = /^[a-z][a-z0-9_]*(\.[a-z][a-z0-9_]*)+$/;

const text = (value) => typeof value === "string" && value.trim() !== "" && value === value.trim();
const displayName = (value) => text(value) && value.length <= 30 && !/[\u0000-\u001f<>&"]/.test(value);

/**
 * Every problem with a parsed brand.json, as messages naming the field; an
 * empty array when it is valid.
 */
export function brandProblems(brand) {
    if (typeof brand !== "object" || brand === null || Array.isArray(brand)) return ["brand.json must be a JSON object"];
    const problems = [];
    const need = (ok, field, rule) => {
        if (!ok) problems.push(`"${field}" ${rule}`);
    };
    need(displayName(brand.name), "name", "must be 1-30 characters, without leading or trailing spaces, quotes, <, > or &");
    need(typeof brand.slug === "string" && SLUG.test(brand.slug), "slug", `must match ${SLUG}`);
    for (const field of ["title", "description", "website", "sourceUrl"]) need(text(brand[field]), field, "must be a non-empty string without leading or trailing spaces");
    for (const field of ["website", "sourceUrl", "appUrl"]) {
        if (brand[field] === undefined && field === "appUrl") continue;
        need(text(brand[field]) && /^https:\/\/[^\s/]+/.test(brand[field]), field, "must be an https:// URL");
    }
    need(displayName(brand.emailSenderName), "emailSenderName", "must be 1-30 characters, without leading or trailing spaces, quotes, <, > or &");
    need(typeof brand.urlScheme === "string" && URL_SCHEME.test(brand.urlScheme), "urlScheme", `must match ${URL_SCHEME}`);
    need(Array.isArray(brand.formerNames) && brand.formerNames.every(displayName), "formerNames", "must be an array of display names");
    if (Array.isArray(brand.formerNames)) {
        need(!brand.formerNames.includes(brand.name), "formerNames", "must not list the current name");
        const sorted = [...new Set(brand.formerNames)].sort();
        need(JSON.stringify(sorted) === JSON.stringify(brand.formerNames), "formerNames", "must be sorted, without repeats");
    }
    need(["placeholder", "published"].includes(brand.identifierStatus), "identifierStatus", 'must be "placeholder" or "published"');
    need(typeof brand.mobile === "object" && brand.mobile !== null && APP_ID.test(brand.mobile.appId ?? ""), "mobile.appId", `must match ${APP_ID}`);
    need(typeof brand.desktop === "object" && brand.desktop !== null && APP_ID.test(brand.desktop.appId ?? ""), "desktop.appId", `must match ${APP_ID}`);
    need(typeof brand.desktop === "object" && brand.desktop !== null && displayName(brand.desktop.dataDirName), "desktop.dataDirName", "must be a folder name of 1-30 characters");
    return problems;
}

export class BrandError extends Error {}

/** Parses and validates brand.json text; throws a BrandError listing every problem. */
export function parseBrand(source, file = "brand.json") {
    let brand;
    try {
        brand = JSON.parse(source);
    } catch (error) {
        throw new BrandError(`${file} is not JSON: ${error.message}`);
    }
    const problems = brandProblems(brand);
    if (problems.length) throw new BrandError(`${file} is not a valid brand:\n  - ${problems.join("\n  - ")}`);
    return brand;
}

export function loadBrand(file) {
    return parseBrand(readFileSync(file, "utf8"), file);
}

/** brand.json's text for a brand: two-space JSON and a final newline. */
export function formatBrand(brand) {
    return `${JSON.stringify(brand, null, 2)}\n`;
}

/** Every name a leak guard must keep out of text: the current and the former ones. */
export function guardedNames(brand) {
    return [...new Set([brand.name, ...brand.formerNames])];
}
