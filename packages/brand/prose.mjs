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
 * The names as whole words: not part of an identifier or a path, and not the
 * upstream project this repository was forked from ("upstream Mike").
 * Longer names first, so one name that contains another wins.
 */
export function namesPattern(names) {
    const words = [...new Set(names)].sort((a, b) => b.length - a.length).map(escape);
    if (!words.length) return null;
    return new RegExp(`(?<!upstream(?:'s)? )(?<![\\w@/.\\\\-])(?:${words.join("|")})(?![\\w])`, "g");
}

/** Replaces the names in a stretch of prose, leaving URLs, link targets and HTML tags alone. */
function replaceInProse(text, pattern, to) {
    // Split off the spans that must not change; odd indexes are protected.
    const parts = text.split(/(\]\([^)]*\)|<[a-z][^>]*>|https?:\/\/[^\s`]+)/i);
    return parts.map((part, i) => (i % 2 ? part : part.replace(pattern, to))).join("");
}

/** Applies `replace` to the parts of `text` outside the given sorted, disjoint [start, end) ranges. */
function outside(text, ranges, replace) {
    let out = "";
    let at = 0;
    for (const [start, end] of ranges) {
        out += replace(text.slice(at, start)) + text.slice(start, end);
        at = end;
    }
    return out + replace(text.slice(at));
}

/** Inline code spans in a paragraph, even across lines (CommonMark: a backtick run closed by one as long). */
function codeSpans(paragraph) {
    const ranges = [];
    const opener = /(?<!`)(`+)(?!`)/g;
    let match;
    while ((match = opener.exec(paragraph))) {
        const closer = new RegExp(`(?<!\`)${match[1]}(?!\`)`, "g");
        closer.lastIndex = opener.lastIndex;
        const end = closer.exec(paragraph);
        if (!end) continue; // an unmatched run is a literal backtick
        ranges.push([match.index, closer.lastIndex]);
        opener.lastIndex = closer.lastIndex;
    }
    return ranges;
}

/**
 * Rewrites Markdown prose. Left alone: fenced code, quoted lines (owners'
 * words, citations), inline code spans including those that wrap across
 * lines (program output is quoted that way), URLs, link targets and tags.
 */
export function rewriteMarkdown(source, names, to) {
    const pattern = namesPattern(names.filter((name) => name !== to));
    if (!pattern) return source;
    const lines = source.split("\n");
    const out = [];
    let fence = null;
    let paragraph = [];
    const flush = () => {
        if (!paragraph.length) return;
        const text = paragraph.join("\n");
        out.push(outside(text, codeSpans(text), (part) => replaceInProse(part, pattern, to)));
        paragraph = [];
    };
    for (const line of lines) {
        const opening = /^\s*(```+|~~~+)/.exec(line);
        if (fence) {
            if (opening && opening[1][0] === fence[0] && opening[1].length >= fence.length) fence = null;
            out.push(line);
        } else if (opening) {
            flush();
            fence = opening[1];
            out.push(line);
        } else if (/^\s*>/.test(line) || line.trim() === "") {
            flush();
            out.push(line);
        } else {
            paragraph.push(line);
        }
    }
    flush();
    return out.join("\n");
}

const REGEX_BEFORE = /[(,=:[!&|?{};+\-*%<>~^]$|(?:^|[^\w$])(?:return|typeof|case|do|else|in|of|new|delete|void|throw|yield|await)$/;

/**
 * The comments in a JavaScript, TypeScript, Swift, Kotlin or Java source, as
 * [start, end) ranges, from a conservative tokenizer: strings ('', "", """,
 * template literals with ${} nesting) and regular-expression literals are
 * skipped, so a line that looks like a comment inside one is not a comment.
 */
export function commentRanges(source) {
    const ranges = [];
    const templates = []; // brace depth at each open ${ in a template literal
    let depth = 0;
    let i = 0;
    const n = source.length;
    const skipString = (quote) => {
        i += 1;
        while (i < n && source[i] !== quote) {
            if (source[i] === "\\") i += 1;
            else if (source[i] === "\n") return; // unterminated: stop at the line's end
            i += 1;
        }
        i += 1;
    };
    // Reads template text from i (just after ` or a closing }) to the closing ` or a ${.
    const skipTemplate = () => {
        while (i < n) {
            if (source[i] === "\\") i += 2;
            else if (source[i] === "`") {
                i += 1;
                return;
            } else if (source[i] === "$" && source[i + 1] === "{") {
                templates.push(depth);
                depth += 1;
                i += 2;
                return;
            } else i += 1;
        }
    };
    while (i < n) {
        const c = source[i];
        const next = source[i + 1];
        if (c === "/" && next === "/") {
            const end = source.indexOf("\n", i);
            ranges.push([i, end === -1 ? n : end]);
            i = end === -1 ? n : end;
            continue;
        }
        if (c === "/" && next === "*") {
            const end = source.indexOf("*/", i + 2);
            ranges.push([i, end === -1 ? n : end + 2]);
            i = end === -1 ? n : end + 2;
            continue;
        }
        if (c === '"' && next === '"' && source[i + 2] === '"') {
            const end = source.indexOf('"""', i + 3);
            i = end === -1 ? n : end + 3;
            continue;
        }
        if (c === '"' || c === "'") {
            skipString(c);
            continue;
        }
        if (c === "`") {
            i += 1;
            skipTemplate();
            continue;
        }
        if (c === "/" && REGEX_BEFORE.test(source.slice(Math.max(0, i - 12), i).trimEnd() || "(")) {
            // A regular-expression literal: to the closing / outside a class.
            let j = i + 1;
            let inClass = false;
            while (j < n && source[j] !== "\n") {
                if (source[j] === "\\") j += 1;
                else if (source[j] === "[") inClass = true;
                else if (source[j] === "]") inClass = false;
                else if (source[j] === "/" && !inClass) break;
                j += 1;
            }
            i = j + 1;
            continue;
        }
        if (c === "{") depth += 1;
        if (c === "}") {
            depth -= 1;
            if (templates.length && templates[templates.length - 1] === depth) {
                templates.pop();
                i += 1;
                skipTemplate();
                continue;
            }
        }
        i += 1;
    }
    return ranges;
}

/**
 * Rewrites the names in comments that begin a line (after indentation), in
 * a source file. Strings, template literals and regular expressions never
 * change, nor do comments after code on the same line.
 */
export function rewriteComments(source, names, to) {
    const pattern = namesPattern(names.filter((name) => name !== to));
    if (!pattern) return source;
    const ranges = commentRanges(source).filter(([start]) => /^[ \t]*$/.test(source.slice(source.lastIndexOf("\n", start - 1) + 1, start)));
    let out = "";
    let at = 0;
    for (const [start, end] of ranges) {
        out += source.slice(at, start) + outside(source.slice(start, end), codeSpans(source.slice(start, end)), (part) => replaceInProse(part, pattern, to));
        at = end;
    }
    return out + source.slice(at);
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

/**
 * The rewrites that bring the allow-listed prose to `to`: every one of
 * `names` (the former names, and the old name during a rename) becomes `to`.
 * Returns [{ rel, before, after, count }].
 */
export function planProse(root, names, to) {
    const pattern = namesPattern(names.filter((name) => name !== to));
    if (!pattern) return [];
    const plan = [];
    for (const { rel, rewrite } of proseFiles(root)) {
        const before = readFileSync(path.join(root, rel), "utf8");
        pattern.lastIndex = 0;
        if (!pattern.test(before)) continue;
        const after = rewrite(before, names, to);
        if (after === before) continue;
        const count = (before.match(pattern) ?? []).length - (after.match(pattern) ?? []).length;
        plan.push({ rel, before, after, count });
    }
    return plan;
}
