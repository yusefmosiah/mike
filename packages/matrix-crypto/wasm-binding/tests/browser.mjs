// The built binding in headless Chrome: serves the package and the page
// (browser.html, browser-flow.mjs, harness.mjs) on 127.0.0.1, starts Chrome
// with a fresh profile, loads the page, reloads it, and checks what the page
// reports each time. Driven over the DevTools protocol with Node's own
// WebSocket: no dependencies.
//
//   node tests/browser.mjs [package dir]     (default: the release build)
//
// Chrome: $CHROME, else Google Chrome or Chromium where they usually are.
// Exits non-zero on any failure.
import { spawn, spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { extname, join, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";

const tests = fileURLToPath(new URL(".", import.meta.url));
const pkg = process.argv[2] ?? fileURLToPath(new URL("../../target/binding-pkg/release", import.meta.url));
const TIMEOUT_MS = Number(process.env.HYBRID_BROWSER_TIMEOUT_MS ?? 600_000);

function findChrome() {
    if (process.env.CHROME) return process.env.CHROME;
    const mac = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
    if (existsSync(mac)) return mac;
    for (const name of ["google-chrome", "google-chrome-stable", "chromium", "chromium-browser"]) {
        const found = spawnSync("sh", ["-c", `command -v ${name}`], { encoding: "utf8" }).stdout.trim();
        if (found) return found;
    }
    throw new Error("Chrome not found: set CHROME");
}

const TYPES = { ".html": "text/html", ".mjs": "text/javascript", ".js": "text/javascript", ".wasm": "application/wasm", ".json": "application/json" };

/** /binding/* from the package, /tests/* from this directory; nothing else. */
function serve() {
    const roots = { binding: pkg, tests };
    const server = createServer((req, res) => {
        const [, root, ...rest] = new URL(req.url, "http://x").pathname.split("/");
        const base = roots[root];
        const file = base && resolve(base, ...rest);
        if (!file || !file.startsWith(resolve(base) + sep) || !existsSync(file)) {
            res.writeHead(404).end();
            return;
        }
        res.writeHead(200, { "content-type": TYPES[extname(file)] ?? "application/octet-stream", "cache-control": "no-store" });
        res.end(readFileSync(file));
    });
    return new Promise((resolve) => server.listen(0, "127.0.0.1", () => resolve(server)));
}

/** A DevTools protocol connection to the browser, with flat sessions. */
async function devtools(url) {
    const ws = new WebSocket(url);
    await new Promise((resolve, reject) => {
        ws.onopen = resolve;
        ws.onerror = () => reject(new Error("could not connect to Chrome's DevTools"));
    });
    let next = 0;
    const pending = new Map();
    const listeners = [];
    ws.onmessage = ({ data }) => {
        const msg = JSON.parse(data);
        if (msg.id !== undefined && pending.has(msg.id)) {
            const { resolve, reject } = pending.get(msg.id);
            pending.delete(msg.id);
            if (msg.error) reject(new Error(`${msg.error.message}`));
            else resolve(msg.result);
        } else {
            for (const l of listeners) l(msg);
        }
    };
    return {
        send(method, params = {}, sessionId) {
            const id = ++next;
            ws.send(JSON.stringify({ id, method, params, sessionId }));
            return new Promise((resolve, reject) => pending.set(id, { resolve, reject }));
        },
        on(listener) {
            listeners.push(listener);
        },
        close() {
            ws.close();
        },
    };
}

async function main() {
    const server = await serve();
    const origin = `http://127.0.0.1:${server.address().port}`;
    const profile = mkdtempSync(join(tmpdir(), "hybrid-binding-chrome-"));
    const chrome = spawn(
        findChrome(),
        ["--headless=new", "--remote-debugging-port=0", `--user-data-dir=${profile}`, "--no-first-run", "--no-default-browser-check", "--disable-gpu", "about:blank"],
        { stdio: ["ignore", "ignore", "pipe"] },
    );
    const timer = setTimeout(() => {
        console.error(`✗ the browser test did not finish within ${TIMEOUT_MS / 1000} s`);
        chrome.kill("SIGKILL");
        process.exit(1);
    }, TIMEOUT_MS);
    try {
        const wsUrl = await new Promise((resolve, reject) => {
            let err = "";
            chrome.stderr.on("data", (d) => {
                err += d;
                const m = err.match(/DevTools listening on (ws:\/\/\S+)/);
                if (m) resolve(m[1]);
            });
            chrome.on("exit", (code) => reject(new Error(`Chrome exited (${code}): ${err}`)));
        });
        const cdp = await devtools(wsUrl);
        const { targetId } = await cdp.send("Target.createTarget", { url: "about:blank" });
        const { sessionId } = await cdp.send("Target.attachToTarget", { targetId, flatten: true });
        const page = (method, params) => cdp.send(method, params, sessionId);
        let loaded = () => {};
        cdp.on((msg) => {
            if (msg.sessionId !== sessionId) return;
            if (msg.method === "Page.loadEventFired") loaded();
            if (msg.method === "Runtime.consoleAPICalled") {
                console.log(`  [page ${msg.params.type}] ${msg.params.args.map((a) => a.value ?? a.description).join(" ")}`);
            }
            if (msg.method === "Log.entryAdded") console.log(`  [page log ${msg.params.entry.level}] ${msg.params.entry.text} ${msg.params.entry.url ?? ""}`);
            if (msg.method === "Runtime.exceptionThrown") console.log(`  [page exception] ${msg.params.exceptionDetails.exception?.description ?? msg.params.exceptionDetails.text}`);
        });
        await page("Page.enable");
        await page("Runtime.enable");
        await page("Log.enable");

        const load = async (action) => {
            const done = new Promise((resolve) => (loaded = resolve));
            await action();
            await done;
            // The page's module sets window.done; wait for it, then its result.
            const { result } = await page("Runtime.evaluate", {
                expression: "new Promise((r) => { const t = setInterval(() => { if (window.done) { clearInterval(t); r(window.done); } }, 20); })",
                awaitPromise: true,
                returnByValue: true,
            });
            return result.value;
        };
        let failed = false;
        const report = (r) => {
            if (!r || r.error) {
                console.error(`✗ ${r?.error ?? "the page reported nothing"}`);
                failed = true;
                return;
            }
            console.log(`${r.phase}:`);
            for (const p of r.passed) console.log(`  ✓ ${p}`);
        };
        const t0 = Date.now();
        report(await load(() => page("Page.navigate", { url: `${origin}/tests/browser.html` })));
        if (!failed) report(await load(() => page("Page.reload", { ignoreCache: true })));
        cdp.close();
        if (failed) process.exitCode = 1;
        else console.log(`✓ the binding in headless Chrome: two machines on IndexedDB, the flow, and a reload from the stores (${((Date.now() - t0) / 1000).toFixed(1)} s)`);
    } finally {
        clearTimeout(timer);
        chrome.kill();
        server.close();
        await new Promise((r) => setTimeout(r, 200));
        rmSync(profile, { recursive: true, force: true });
    }
}

main().catch((e) => {
    console.error(`✗ ${e.stack ?? e}`);
    process.exit(1);
});
