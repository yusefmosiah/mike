import assert from "node:assert/strict";
import { readFileSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";
import { after, test } from "node:test";

import { brandProblems, BrandError, guardedNames, parseBrand } from "../brand.mjs";
import { rewriteComments, rewriteMarkdown } from "../prose.mjs";
import { rename, RenameError, renamedBrand } from "../rename.mjs";
import { syncSurfaces } from "../sync.mjs";
import { BRAND, FILES, makeTree, snapshot } from "./fixture.mjs";

const trees = [];
const tree = () => {
    const root = makeTree();
    trees.push(root);
    syncSurfaces(root); // writes desktop/src/brand.json, the one surface the fixture lacks
    return root;
};
after(() => {
    for (const root of trees) rmSync(root, { recursive: true, force: true });
});
const read = (root, rel) => readFileSync(path.join(root, rel), "utf8");

test("a valid brand has no problems; each invalid field is named", () => {
    assert.deepEqual(brandProblems(BRAND), []);
    const bad = { ...BRAND, name: " Acme", slug: "Acme", urlScheme: "a b", formerNames: ["Bolt", "Bolt"], mobile: { appId: "app" }, identifierStatus: "final" };
    const problems = brandProblems(bad).join("\n");
    for (const field of ['"name"', '"slug"', '"urlScheme"', '"formerNames"', '"mobile.appId"', '"identifierStatus"']) assert.match(problems, new RegExp(field.replace(".", "\\.")));
    assert.throws(() => parseBrand("{"), BrandError);
    assert.throws(() => parseBrand(JSON.stringify({ ...BRAND, slug: "" })), /"slug" must match/);
});

test("guarded names are the current and former names", () => {
    assert.deepEqual(guardedNames(BRAND), ["Acme", "Bolt"]);
});

test("a rename records the old name and drops the new one from formerNames, sorted", () => {
    const next = renamedBrand(BRAND, { name: "Bolt", slug: "bolt" });
    assert.equal(next.name, "Bolt");
    assert.deepEqual(next.formerNames, ["Acme"]);
    assert.equal(next.emailSenderName, "Bolt", "the sender follows the name when it was the name");
    assert.equal(next.urlScheme, "acme", "the scheme changes only when asked");
    const custom = renamedBrand({ ...BRAND, emailSenderName: "Acme Sign-in" }, { name: "Bolt", slug: "bolt" });
    assert.equal(custom.emailSenderName, "Acme Sign-in");
});

test("sync is idempotent, and check fails after a generated surface is edited", () => {
    const root = tree();
    const before = snapshot(root);
    assert.deepEqual(syncSurfaces(root), { changed: [], errors: [] });
    assert.deepEqual(snapshot(root), before);
    assert.deepEqual(syncSurfaces(root, { check: true }), { changed: [], errors: [] });
    writeFileSync(path.join(root, "mobile/www/offline.html"), read(root, "mobile/www/offline.html").replace("<title>Acme</title>", "<title>Edited</title>"));
    const edited = snapshot(root);
    assert.deepEqual(syncSurfaces(root, { check: true }).changed, ["mobile/www/offline.html"]);
    assert.deepEqual(snapshot(root), edited, "check writes nothing");
});

test("sync reports a surface whose shape changed instead of guessing", () => {
    const root = tree();
    writeFileSync(path.join(root, "docker-compose.yml"), "services: {}\n");
    const { errors } = syncSurfaces(root, { check: true });
    assert.equal(errors.length, 1);
    assert.match(errors[0], /docker-compose\.yml: expected 1 GOTRUE_SMTP_SENDER_NAME line, found 0/);
});

test("a rename updates the brand, the surfaces and class-C prose, and nothing else", () => {
    const root = tree();
    const before = snapshot(root);
    const result = rename(root, { name: "Bolt", slug: "bolt", urlScheme: "bolt" });
    const now = snapshot(root);
    const changed = Object.keys(now).filter((rel) => now[rel] !== before[rel]).sort();
    assert.deepEqual(changed, [
        "README.md",
        "desktop/electron-builder.json",
        "desktop/electron-builder.release.json",
        "desktop/package.json",
        "desktop/src/brand.json",
        "desktop/src/pages/connect.html",
        "docker-compose.yml",
        "docs/guide.md",
        "frontend/src/app.ts",
        "mobile/capacitor.config.ts",
        "mobile/www/index.html",
        "mobile/www/offline.html",
        "packages/brand/brand.json",
        "word-addin/manifest.xml",
        "word-addin/src/commands/commands.html",
        "word-addin/src/taskpane/index.html",
    ]);
    assert.deepEqual(result.prose.map(({ rel }) => rel).sort(), ["README.md", "docs/guide.md", "frontend/src/app.ts"]);

    const brand = JSON.parse(read(root, "packages/brand/brand.json"));
    assert.equal(brand.name, "Bolt");
    assert.equal(brand.urlScheme, "bolt");
    assert.deepEqual(brand.formerNames, ["Acme"]);
    assert.equal(brand.mobile.appId, "com.example.app", "identifiers are never renamed");
    assert.equal(brand.desktop.dataDirName, "Acme", "the data folder keeps its name");

    assert.equal(
        read(root, "README.md"),
        [
            "# Bolt",
            "",
            "Bolt is a tool. Bolt's docs live at https://acme.example/Acme and [the guide](docs/Acme.md).",
            "Run `Acme --help` or set `ACME_URL`; the AcmeApi class and acme-cli stay.",
            "",
            "> Owner: call it Acme.",
            "",
            "```sh",
            "Acme start",
            "```",
            "",
            "This fork differs from upstream Acme in two ways.",
            "",
        ].join("\n"),
    );
    assert.equal(read(root, "frontend/src/app.ts"), '// Bolt renders this page.\n/**\n * Bolt helper.\n */\nconst label = "Acme"; // Acme trailing comment stays\n');
    assert.match(read(root, "mobile/capacitor.config.ts"), /appName: "Bolt",\n/);
    assert.match(read(root, "word-addin/manifest.xml"), /<DisplayName DefaultValue="Bolt" \/>/);
    assert.match(read(root, "docker-compose.yml"), /GOTRUE_SMTP_SENDER_NAME: "Bolt"/);
    assert.deepEqual(JSON.parse(read(root, "desktop/src/brand.json")).name, "Bolt");
});

test("a rename there and back is byte-identical", () => {
    const root = tree();
    const before = snapshot(root);
    rename(root, { name: "Bolt", slug: "bolt", urlScheme: "bolt" });
    assert.notDeepEqual(snapshot(root), before);
    rename(root, { name: "Acme", slug: "acme", urlScheme: "acme" });
    assert.deepEqual(snapshot(root), before);
});

test("a rename run twice changes nothing the second time", () => {
    const root = tree();
    rename(root, { name: "Bolt", slug: "bolt" });
    const once = snapshot(root);
    const again = rename(root, { name: "Bolt", slug: "bolt" });
    assert.equal(again.brandChanged, false);
    assert.deepEqual(again.surfaces, []);
    assert.deepEqual(again.prose, []);
    assert.deepEqual(snapshot(root), once);
});

test("a dry run writes nothing and reports the plan", () => {
    const root = tree();
    const before = snapshot(root);
    const plan = rename(root, { name: "Bolt", slug: "bolt" }, { dryRun: true });
    assert.deepEqual(snapshot(root), before);
    assert.equal(plan.brandChanged, true);
    assert.ok(plan.surfaces.includes("word-addin/manifest.xml"));
    assert.deepEqual(plan.prose.map(({ rel }) => rel).sort(), ["README.md", "docs/guide.md", "frontend/src/app.ts"]);
});

test("an invalid slug, scheme or name is refused and nothing changes", () => {
    const root = tree();
    const before = snapshot(root);
    assert.throws(() => rename(root, { name: "Bolt", slug: "Bolt Co" }), /"slug" must match/);
    assert.throws(() => rename(root, { name: "Bolt", slug: "bolt", urlScheme: "bolt://" }), /"urlScheme" must match/);
    assert.throws(() => rename(root, { name: "<Bolt>", slug: "bolt" }), /"name" must be/);
    assert.deepEqual(snapshot(root), before);
});

test("a name the protocol code already carries is refused (class F)", () => {
    const root = makeTree({ ...FILES, "packages/pqolm/src/labels.rs": 'pub const LABEL: &str = "x.bolt-olm.v1";\n' });
    trees.push(root);
    syncSurfaces(root);
    const before = snapshot(root);
    assert.throws(() => rename(root, { name: "Bolt", slug: "bolt" }), (error) => error instanceof RenameError && /protocol code must never carry/.test(error.message));
    assert.deepEqual(snapshot(root), before);
});

test("a published URL scheme is not changed by a rename", () => {
    const root = makeTree({ ...FILES, "packages/brand/brand.json": `${JSON.stringify({ ...BRAND, identifierStatus: "published" }, null, 2)}\n` });
    trees.push(root);
    syncSurfaces(root);
    assert.throws(() => rename(root, { name: "Bolt", slug: "bolt", urlScheme: "bolt" }), /URL scheme is published/);
    rename(root, { name: "Bolt", slug: "bolt" });
    assert.equal(JSON.parse(read(root, "packages/brand/brand.json")).urlScheme, "acme");
});

test("prose rewriting leaves identifiers, paths, code and quotes alone", () => {
    const cases = [
        ["Acme's app", "Bolt's app"],
        ["AcmeIcon and acme and ACME_X", "AcmeIcon and acme and ACME_X"],
        ["@acme/contracts and x/Acme and .Acme", "@acme/contracts and x/Acme and .Acme"],
        ["Acme.app is built", "Bolt.app is built"],
        ["Acme-specific", "Bolt-specific"],
        ["upstream's Acme stays", "upstream's Acme stays"],
        ['<img alt="Acme"> Acme', '<img alt="Acme"> Bolt'],
    ];
    for (const [input, expected] of cases) assert.equal(rewriteMarkdown(input, "Acme", "Bolt"), expected, input);
    assert.equal(rewriteMarkdown("~~~\nAcme\n~~~\nAcme", "Acme", "Bolt"), "~~~\nAcme\n~~~\nBolt");
    assert.equal(rewriteComments('  // Acme\n  call("Acme");\n  * Acme\n', "Acme", "Bolt"), '  // Bolt\n  call("Acme");\n  * Bolt\n');
});
