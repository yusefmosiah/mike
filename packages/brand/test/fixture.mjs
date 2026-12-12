// A small repository-shaped tree for the brand scripts' tests: one file per
// generated surface, prose the rename must rewrite, and the files it must not.
import { mkdirSync, mkdtempSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";

export const BRAND = {
    name: "Acme",
    slug: "acme",
    formerNames: ["Bolt"],
    title: "a title",
    description: "A description.",
    website: "https://example.com",
    sourceUrl: "https://example.com/source",
    emailSenderName: "Acme",
    identifierStatus: "placeholder",
    urlScheme: "acme",
    mobile: { appId: "com.example.app" },
    desktop: { appId: "com.example.desktop", dataDirName: "Acme" },
};

const html = (title, body) => `<!doctype html>\n<html>\n  <head>\n    <title>${title}</title>\n  </head>\n  <body>${body}</body>\n</html>\n`;

export const FILES = {
    "packages/brand/brand.json": `${JSON.stringify(BRAND, null, 2)}\n`,
    "desktop/package.json": `{\n  "name": "x-desktop",\n  "productName": "Acme",\n  "version": "0.1.0"\n}\n`,
    "desktop/electron-builder.json": `{\n  "appId": "com.example.desktop",\n  "productName": "Acme"\n}\n`,
    "desktop/electron-builder.release.json": `{\n  "appId": "com.example.desktop",\n  "productName": "Acme"\n}\n`,
    "desktop/src/pages/connect.html": html("Acme", "<h1>Connect to your server</h1>"),
    "mobile/www/offline.html": html("Acme", "<h1>Can't reach the server</h1>"),
    "mobile/www/index.html": html("Acme", "<h1>Can't reach the server</h1>"),
    "mobile/capacitor.config.ts": `const config = {\n    appId: "com.example.app",\n    appName: "Acme",\n    webDir: "www",\n};\nexport default config;\n`,
    "word-addin/manifest.xml": [
        "<OfficeApp>",
        "  <ProviderName>Acme</ProviderName>",
        '  <DisplayName DefaultValue="Acme" />',
        '  <bt:String id="GroupLabel" DefaultValue="Acme" />',
        '  <bt:String id="TaskpaneButton.Label" DefaultValue="Acme" />',
        '  <bt:String id="TaskpaneButton.Tooltip" DefaultValue="Open the assistant pane" />',
        "</OfficeApp>",
        "",
    ].join("\n"),
    "word-addin/src/commands/commands.html": html("Acme", ""),
    "word-addin/src/taskpane/index.html": html("Acme", ""),
    "docker-compose.yml": `services:\n  auth:\n    environment:\n      GOTRUE_SMTP_ADMIN_EMAIL: admin@acme.local\n      GOTRUE_SMTP_SENDER_NAME: "Acme"\n`,
    // Class C: prose a rename rewrites, beside what it must leave.
    "README.md": [
        "# Acme",
        "",
        "Acme is a tool. Acme's docs live at https://acme.example/Acme and [the guide](docs/Acme.md).",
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
    "docs/guide.md": "How Acme works.\n",
    "frontend/src/app.ts": '// Acme renders this page.\n/**\n * Acme helper.\n */\nconst label = "Acme"; // Acme trailing comment stays\n',
    // Never rewritten.
    "frontend/src/app.test.ts": "// Acme in a test stays.\n",
    "docs/reports/review-2026-01-01.md": "Acme, as written on the day.\n",
    "docs/vpn-wireguard-research-2026-10-30.md": "The owner's Acme notes.\n",
    "goals/mission.md": "Acme mission record.\n",
    "infra/host.nix": '# Acme staging unit\ndescription = "Acme staging";\n',
    "CREDITS.md": "Forked from Acme.\n",
    "packages/pqolm/src/labels.rs": 'pub const LABEL: &str = "x.olm-hybrid.v1";\n',
};

/** Writes the fixture to a new temporary directory and returns its path. */
export function makeTree(files = FILES) {
    const root = mkdtempSync(path.join(tmpdir(), "brand-fixture-"));
    for (const [rel, text] of Object.entries(files)) {
        mkdirSync(path.dirname(path.join(root, rel)), { recursive: true });
        writeFileSync(path.join(root, rel), text);
    }
    return root;
}

/** Every file under root, as { rel: text }. */
export function snapshot(root, rel = "", out = {}) {
    for (const entry of readdirSync(path.join(root, rel), { withFileTypes: true })) {
        const child = rel ? `${rel}/${entry.name}` : entry.name;
        if (entry.isDirectory()) snapshot(root, child, out);
        else out[child] = readFileSync(path.join(root, child), "utf8");
    }
    return out;
}
