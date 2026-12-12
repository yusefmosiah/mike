// The generated surfaces: every file outside packages/brand that carries a
// value from brand.json but cannot read it at run time (packaging metadata,
// static pages, the Word add-in manifest, Compose). `npm run brand:sync`
// writes them; `npm run brand:check` fails when one is out of date.
//
// Each surface rewrites only the spans it owns, found by their shape (the
// <title> element, the "productName" key), never by the name they hold now,
// so a sync works whatever the previous name was and running it twice
// changes nothing. A span that is missing, or found more often than
// expected, is an error: the file changed shape and this list must follow.

export class SurfaceError extends Error {}

/** Replaces each match of `pattern` (global) with `replacement`, requiring exactly `count` matches. */
function replaceExactly(source, pattern, replacement, count, what) {
    const found = source.match(pattern)?.length ?? 0;
    if (found !== count) throw new SurfaceError(`expected ${count} ${what}, found ${found}`);
    return source.replace(pattern, replacement);
}

const escapeHtml = (value) => value.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");

const title = (count = 1) => (source, brand) =>
    replaceExactly(source, /<title>[^<]*<\/title>/g, `<title>${escapeHtml(brand.name)}</title>`, count, "<title> element");

/** Sets top-level keys of a JSON file, keeping its indentation, key order and final newline. */
const jsonKeys = (pick) => (source, brand) => {
    const value = JSON.parse(source);
    const indent = /^\{\n( +|\t)"/.exec(source)?.[1] ?? 2;
    for (const [key, next] of Object.entries(pick(brand))) {
        if (!(key in value)) throw new SurfaceError(`expected the key "${key}"`);
        value[key] = next;
    }
    return `${JSON.stringify(value, null, indent)}${source.endsWith("\n") ? "\n" : ""}`;
};

const GENERATED = "Written by packages/brand/scripts/sync.mjs from packages/brand/brand.json. Do not edit; run npm run brand:sync.";

export const SURFACES = [
    {
        path: "desktop/package.json",
        owns: "productName (the Mac app's name, and the default name of its menu)",
        apply: jsonKeys((brand) => ({ productName: brand.name })),
    },
    {
        path: "desktop/electron-builder.json",
        owns: "productName, appId (placeholder)",
        apply: jsonKeys((brand) => ({ appId: brand.desktop.appId, productName: brand.name })),
    },
    {
        path: "desktop/electron-builder.release.json",
        owns: "productName, appId (placeholder)",
        apply: jsonKeys((brand) => ({ appId: brand.desktop.appId, productName: brand.name })),
    },
    {
        path: "desktop/src/brand.json",
        owns: "the whole file: what the packaged Mac app reads at run time",
        create: true,
        apply: (_source, brand) =>
            `${JSON.stringify(
                { generated: GENERATED, name: brand.name, sourceUrl: brand.sourceUrl, dataDirName: brand.desktop.dataDirName },
                null,
                2,
            )}\n`,
    },
    { path: "desktop/src/pages/connect.html", owns: "<title>", apply: title() },
    { path: "mobile/www/offline.html", owns: "<title>", apply: title() },
    { path: "mobile/www/index.html", owns: "<title>", apply: title() },
    {
        path: "mobile/capacitor.config.ts",
        owns: "appId (placeholder), appName (the phone app's name)",
        apply: (source, brand) => {
            let next = replaceExactly(source, /^(\s*)appId: "[^"]*",$/gm, `$1appId: ${JSON.stringify(brand.mobile.appId)},`, 1, "appId line");
            next = replaceExactly(next, /^(\s*)appName: "[^"]*",$/gm, `$1appName: ${JSON.stringify(brand.name)},`, 1, "appName line");
            return next;
        },
    },
    {
        path: "word-addin/manifest.xml",
        owns: "ProviderName, DisplayName, the ribbon group label and button label",
        apply: (source, brand) => {
            const name = escapeHtml(brand.name);
            let next = replaceExactly(source, /<ProviderName>[^<]*<\/ProviderName>/g, `<ProviderName>${name}</ProviderName>`, 1, "<ProviderName>");
            next = replaceExactly(next, /<DisplayName DefaultValue="[^"]*" \/>/g, `<DisplayName DefaultValue="${name}" />`, 1, "<DisplayName>");
            for (const id of ["GroupLabel", "TaskpaneButton.Label"]) {
                const pattern = new RegExp(`<bt:String id="${id.replace(".", "\\.")}" DefaultValue="[^"]*" \\/>`, "g");
                next = replaceExactly(next, pattern, `<bt:String id="${id}" DefaultValue="${name}" />`, 1, `${id} string`);
            }
            return next;
        },
    },
    { path: "word-addin/src/commands/commands.html", owns: "<title>", apply: title() },
    { path: "word-addin/src/taskpane/index.html", owns: "<title>", apply: title() },
    {
        path: "docker-compose.yml",
        owns: "GOTRUE_SMTP_SENDER_NAME (the sign-in email's sender name)",
        apply: (source, brand) =>
            replaceExactly(source, /^(\s*)GOTRUE_SMTP_SENDER_NAME: .*$/gm, `$1GOTRUE_SMTP_SENDER_NAME: ${JSON.stringify(brand.emailSenderName)}`, 1, "GOTRUE_SMTP_SENDER_NAME line"),
    },
];
