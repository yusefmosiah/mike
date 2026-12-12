// Class C of docs/renaming.md: prose that names the product. A rename
// rewrites the old display name to the new one in an explicit, reviewed set
// of files, and only in their prose: Markdown text outside code, quotes and
// links, and whole-line comments in source files. It never does a blind
// repository-wide replace: identifiers (MIKE_*, mikeApi, @mike/*), strings
// (the leak guard keeps the name out of them), records, quotes and protocol
// code are left as they are.
import { execFileSync } from "node:child_process";
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import path from "node:path";

/** Markdown files whose prose a rename rewrites. Directories are not recursive. */
export const PROSE_MARKDOWN = [
    "README.md",
    "CONTRIBUTING.md",
    "SECURITY.md",
    "AGENTS.md",
    "docs/",
    "mobile/README.md",
    "desktop/README.md",
    "word-addin/README.md",
    "e2e/README.md",
    "backend/README.md",
    "frontend/README.md",
    "packages/contracts/README.md",
    "packages/pdf-text-order/README.md",
];

/** Source trees whose whole-line comments a rename rewrites (recursive). */
export const PROSE_COMMENTS = [
    "frontend/src",
    "backend/src",
    "word-addin/src",
    "desktop/src",
    "mobile/scripts",
    "mobile/plugins",
    "scripts",
];
const COMMENT_EXTENSIONS = /\.(?:[cm]?[jt]sx?|swift|kt|java)$/;

/**
 * Never rewritten, whatever the lists above say: dated records and mission
 * files keep the name they were written with, the runbook and checklist talk
 * about names, the owner's untracked research stays theirs, tests and
 * fixtures assert on the names, and the protocol packages never name the
 * product at all (class F).
 */
export const PROSE_EXCLUDED = [
    /^goals\//,
    /^docs\/reports\//,
    /^docs\/test-evidence\//,
    /^docs\/incidents\//,
    /^reports\//,
    /^research_notes\//,
    /^docs\/vpn-wireguard-research-2026-10-30\.md$/,
    /^docs\/renaming\.md$/,
    /^docs\/app-store-readiness\.md$/,
    /^docs\/upstream-watch\.md$/,
    /^CREDITS\.md$/,
    /^packages\/(?:brand|pqolm|matrix-crypto)\//,
    /^infra\//,
    /\d{4}-\d{2}-\d{2}/, // a dated file is a record
    /(?:^|\/)(?:node_modules|dist|build|\.next|ios|android|vendor|generated|__fixtures__|fixtures)\//,
    /(?:^|\/)__tests__\//,
    /\.(?:test|spec|e2e)\.[cm]?[jt]sx?$/,
];

export const isExcluded = (rel) => PROSE_EXCLUDED.some((pattern) => pattern.test(rel));

const escape = (text) => text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");

/**
 * The display name as a word: not part of an identifier or a path, and not
 * the upstream project this repository was forked from ("upstream Mike").
 */
function namePattern(name) {
    return new RegExp(`(?<!upstream(?:'s)? )(?<![\\w@/.\\\\-])${escape(name)}(?![\\w])`, "g");
}

/** Rewrites one line of prose, leaving code spans, URLs and link targets alone. */
export function rewriteProseLine(line, from, to) {
    const pattern = namePattern(from);
    // Split off the spans that must not change; odd indexes are protected.
    const parts = line.split(/(`[^`]*`|\]\([^)]*\)|<[a-z][^>]*>|https?:\/\/\S+)/i);
    return parts.map((part, i) => (i % 2 ? part : part.replace(pattern, to))).join("");
}

/** Rewrites Markdown prose: not fenced code, not quoted lines (owners' words, citations). */
export function rewriteMarkdown(source, from, to) {
    let fence = null;
    return source
        .split("\n")
        .map((line) => {
            const opening = /^\s*(```+|~~~+)/.exec(line);
            if (fence) {
                if (opening && opening[1][0] === fence[0] && opening[1].length >= fence.length) fence = null;
                return line;
            }
            if (opening) {
                fence = opening[1];
                return line;
            }
            if (/^\s*>/.test(line)) return line;
            return rewriteProseLine(line, from, to);
        })
        .join("\n");
}

/** Rewrites whole-line comments (`//`, `/*`, ` *`) in a source file. */
export function rewriteComments(source, from, to) {
    return source
        .split("\n")
        .map((line) => (/^\s*(?:\/\/|\/\*|\*(?!\/)|\*$)/.test(line) ? rewriteProseLine(line, from, to) : line))
        .join("\n");
}

function walk(root, rel, recursive, out) {
    const dir = path.join(root, rel);
    if (!existsSync(dir)) return;
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
        const child = rel ? `${rel}/${entry.name}` : entry.name;
        if (entry.isDirectory()) {
            if (recursive && !isExcluded(`${child}/`)) walk(root, child, recursive, out);
        } else if (entry.isFile()) out.push(child);
    }
}

/** Tracked files under root when it is a git checkout (untracked files are never touched); null otherwise. */
function trackedFiles(root) {
    if (!existsSync(path.join(root, ".git"))) return null;
    try {
        return new Set(execFileSync("git", ["ls-files", "-z"], { cwd: root, encoding: "utf8", maxBuffer: 64 * 1024 * 1024 }).split("\0").filter(Boolean));
    } catch {
        return null;
    }
}

/** Every file a rename may rewrite, with the rewriter for it. */
export function proseFiles(root) {
    const files = [];
    for (const entry of PROSE_MARKDOWN) {
        if (entry.endsWith("/")) {
            const found = [];
            walk(root, entry.slice(0, -1), false, found);
            for (const rel of found) if (rel.endsWith(".md")) files.push({ rel, rewrite: rewriteMarkdown });
        } else if (existsSync(path.join(root, entry)) && statSync(path.join(root, entry)).isFile()) {
            files.push({ rel: entry, rewrite: rewriteMarkdown });
        }
    }
    for (const dir of PROSE_COMMENTS) {
        const found = [];
        walk(root, dir, true, found);
        for (const rel of found) if (COMMENT_EXTENSIONS.test(rel) && !rel.endsWith(".d.ts")) files.push({ rel, rewrite: rewriteComments });
    }
    const tracked = trackedFiles(root);
    return files.filter(({ rel }) => !isExcluded(rel) && (tracked === null || tracked.has(rel)));
}

/** The rewrites a rename from `from` to `to` makes: [{ rel, before, after, count }]. */
export function planProse(root, from, to) {
    if (from === to) return [];
    const plan = [];
    const pattern = namePattern(from);
    for (const { rel, rewrite } of proseFiles(root)) {
        const before = readFileSync(path.join(root, rel), "utf8");
        if (!pattern.test(before)) continue;
        pattern.lastIndex = 0;
        const after = rewrite(before, from, to);
        if (after === before) continue;
        const count = (before.match(pattern) ?? []).length - (after.match(pattern) ?? []).length;
        plan.push({ rel, before, after, count });
    }
    return plan;
}
