// The public pages make no claim the code does not back
// (docs/public-pages.md). Two rules are cheap to check mechanically:
// no "quantum" wording anywhere a visitor can read it (a mission invariant
// until an independent audit), and no call to the signed-in API.

import { readdirSync, readFileSync, statSync } from "node:fs";
import { join, resolve } from "node:path";
import { describe, expect, it } from "vitest";

const APP = resolve(__dirname, "../app");
const ROOTS = [
    join(APP, "(public)"),
    join(APP, "components/public"),
    join(APP, "page.tsx"),
    join(APP, "lib/publicSite.ts"),
];

function files(path: string, out: string[] = []): string[] {
    if (statSync(path).isFile()) {
        if (/\.tsx?$/.test(path) && !/\.test\.tsx?$/.test(path)) out.push(path);
        return out;
    }
    for (const entry of readdirSync(path)) files(join(path, entry), out);
    return out;
}

const SOURCES = ROOTS.flatMap((root) => files(root)).map((path) => ({
    path,
    text: readFileSync(path, "utf8"),
}));

describe("the public pages' source", () => {
    it("covers the pages", () => {
        expect(SOURCES.length).toBeGreaterThanOrEqual(8);
    });

    it("never says quantum", () => {
        const hits = SOURCES.filter(({ text }) => /quantum/i.test(text)).map(({ path }) => path);
        expect(hits).toEqual([]);
    });

    it("never calls the signed-in API or reads the session", () => {
        const forbidden = /mikeApi|authenticatedFetch|AuthContext|authApi|fetch\(/;
        const hits = SOURCES.filter(({ text }) => forbidden.test(text)).map(({ path }) => path);
        expect(hits).toEqual([]);
    });
});
