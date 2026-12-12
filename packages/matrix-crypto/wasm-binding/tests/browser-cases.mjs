// The browser test's other pages (browser.mjs loads each in a fresh page:
// browser.html?case=<name>), each on IndexedDB stores of its own. Every case
// sets window.done to { phase, passed } or { error }.
//
//   content       content that is JSON but not an object is refused, and
//                 checked encryptions after it work (it used to trap with
//                 the module's lock held: every later checked encryption
//                 then stayed pending, forever)
//   stranded      a trap inside a checked encryption, with the gate held:
//                 the wall clock jumps two hours between the check and
//                 upstream's own expiry assert (the residual the 60 s margin
//                 leaves: a laptop asleep at that moment). The trapped call
//                 stays pending, the module is marked stopped, and the
//                 checked encryption queued behind it rejects at once
//   future-trap   a trap inside an upstream promise (the raw
//                 encryptRoomEvent with no room key): that promise never
//                 settles, the rest of the module keeps running, the module
//                 is marked stopped and the crate's calls reject
//   store-failure a store write that fails once during a checked
//                 encryption: that session is not used again, and "share
//                 again" makes a new room key that works (the documented
//                 recovery)
import * as b from "/binding/index.mjs";
import { Homeserver, pair } from "/tests/harness.mjs";

const ALICE = { user: "@alice:a.test", device: "ALICEDEV" };
const BOB = { user: "@bob:b.test", device: "BOBDEV" };
const ROOM = "!room:a.test";

function check(ok, what) {
    if (!ok) throw new Error(`failed: ${what}`);
    return what;
}

/** How a promise ends within `ms`: "resolved", "rejected <name>: <message>", or "pending". */
function outcome(promise, ms = 3000) {
    return Promise.race([
        promise.then(
            () => "resolved",
            (e) => `rejected ${e?.name}: ${e?.message}`,
        ),
        new Promise((r) => setTimeout(() => r("pending"), ms)),
    ]);
}

/** Two machines on IndexedDB stores named after the case, talking in ROOM. */
async function talking(name, settings) {
    const hs = new Homeserver();
    const stores = {
        a: { name: `hybrid-binding-${name}-alice`, passphrase: "a" },
        b: { name: `hybrid-binding-${name}-bob`, passphrase: "b" },
    };
    const { A, B } = await pair(b, hs, ALICE, BOB, stores);
    await A.share(ROOM, [BOB.user], settings?.(A));
    await B.sync([ALICE.user]);
    return { hs, A, B };
}

const cases = {
    async content() {
        const passed = [];
        const { A, B } = await talking("content");
        for (const content of ["[]", "null", "5", "true", '"a string"']) {
            const room = await outcome(b.encryptRoomEventChecked(A.m, ROOM, "m.room.message", content));
            const state = await outcome(b.encryptStateEventChecked(A.m, ROOM, "m.room.topic", "", content));
            passed.push(check(room.startsWith("rejected TypeError") && state.startsWith("rejected TypeError"), `content ${content} is refused with a TypeError (${room})`));
        }
        // Non-string arguments: a TypeError, not a trap in wasm-bindgen's glue
        // (which the panic hook would not see).
        const settings = new b.DecryptionSettings(b.TrustRequirement.Untrusted);
        for (const v of [{}, 5, undefined, null, Symbol("s")]) {
            const results = await Promise.all([
                outcome(b.encryptRoomEventChecked(A.m, v, "m.room.message", "{}")),
                outcome(b.encryptRoomEventChecked(A.m, ROOM, v, "{}")),
                outcome(b.encryptRoomEventChecked(A.m, ROOM, "m.room.message", v)),
                outcome(b.encryptStateEventChecked(A.m, ROOM, "m.room.topic", v, "{}")),
                outcome(b.decryptRoomEventChecked(B.m, v, ROOM, settings)),
                outcome(b.hybridGetRoomEncryption(A.m, v)),
                outcome(b.hybridSetRoomEncryption(A.m, v)),
            ]);
            passed.push(check(results.every((r) => r.startsWith("rejected TypeError")), `a ${typeof v} argument is refused with a TypeError by each call (${results.find((r) => !r.startsWith("rejected TypeError")) ?? "all seven"})`));
        }
        passed.push(check(b.hybridModuleHealthy(), "the module is healthy after them"));
        const event = await A.encrypt(ROOM, "after the refusals", "$1");
        passed.push(check((await B.decrypt(ROOM, event)).body === "after the refusals", "a checked encryption after them resolves, and Bob reads it"));
        passed.push(check(b.hybridModuleHealthy(), "the module is healthy"));
        return { phase: "content that is not an object", passed };
    },

    async stranded() {
        const passed = [];
        // The shortest rotation period the crypto crate allows: one hour.
        const { A } = await talking("stranded", (A) => {
            const s = A.hybridSettings();
            s.rotationPeriod = 3_600_000_000n; // microseconds
            return s;
        });
        const realNow = Date.now;
        let calls = 0;
        // The check reads the clock twice (the session's own expiry test,
        // then the margin), then upstream's assert reads it: from the third
        // read on, the clock is two hours on.
        Date.now = () => realNow() + (calls++ < 2 ? 0 : 2 * 3600 * 1000);
        const first = b.encryptRoomEventChecked(A.m, ROOM, "m.room.message", '{"body":"one"}');
        const second = b.encryptRoomEventChecked(A.m, ROOM, "m.room.message", '{"body":"two"}');
        const firstEnd = outcome(first);
        const secondEnd = await outcome(second);
        Date.now = realNow;
        passed.push(check(!b.hybridModuleHealthy(), "the trap marked the module stopped"));
        passed.push(check((await firstEnd) === "pending", `the trapped encryption never settles (${await firstEnd})`));
        passed.push(check(secondEnd.startsWith("rejected ModuleStoppedError"), `the one queued behind it is woken and rejects (${secondEnd})`));
        const later = await outcome(b.encryptRoomEventChecked(A.m, ROOM, "m.room.message", "{}"), 500);
        passed.push(check(later.startsWith("rejected ModuleStoppedError"), `later calls reject at once (${later})`));
        return { phase: "a trap with the gate held", passed };
    },

    async "future-trap"() {
        const passed = [];
        const { A, B } = await talking("future-trap");
        const raw = await outcome(A.m.encryptRoomEvent(new b.RoomId("!none:a.test"), "m.room.message", "{}"), 2000);
        passed.push(check(raw === "pending", `the raw encryptRoomEvent with no room key never settles (${raw})`));
        passed.push(check(!b.hybridModuleHealthy(), "the module is marked stopped"));
        const checked = await outcome(b.encryptRoomEventChecked(A.m, ROOM, "m.room.message", "{}"), 500);
        passed.push(check(checked.startsWith("rejected ModuleStoppedError"), `the crate's calls reject at once (${checked})`));
        const other = await outcome(B.m.outgoingRequests());
        passed.push(check(other === "resolved", `the rest of the module keeps running: another machine answers (${other})`));
        return { phase: "a trap inside an upstream promise", passed };
    },

    async "store-failure"() {
        const passed = [];
        const { A, B } = await talking("store-failure");
        const sid = (e) => e.content.session_id;
        const m1 = await A.encrypt(ROOM, "m1", "$1");
        let failing = false;
        let failed = 0;
        const put = IDBObjectStore.prototype.put;
        IDBObjectStore.prototype.put = function (...args) {
            if (failing) {
                failed++;
                throw new DOMException("the store is full", "QuotaExceededError");
            }
            return put.apply(this, args);
        };
        failing = true;
        const m2 = await outcome(A.encrypt(ROOM, "m2", "$2"));
        failing = false;
        passed.push(check(m2.startsWith("rejected") && failed > 0, `the encryption whose store write failed rejects (${m2})`));
        const m3 = await outcome(A.encrypt(ROOM, "m3", "$3"));
        passed.push(check(/RoomKeyNotSharedError: .*share again/.test(m3), `its session is not used again (${m3})`));
        const { requests } = await A.share(ROOM, [BOB.user]);
        passed.push(check(requests === 1, `sharing again makes a new room key and shares it (${requests} request)`));
        const m4 = await A.encrypt(ROOM, "m4", "$4");
        passed.push(check(sid(m4) !== sid(m1), "the next encryption uses the new room key"));
        await B.sync([]);
        passed.push(check((await B.decrypt(ROOM, m4)).body === "m4", "Bob decrypts it"));
        IDBObjectStore.prototype.put = put;
        return { phase: "a store write that fails once", passed };
    },
};

const name = new URLSearchParams(location.search).get("case");
window.done = (async () => {
    await b.initAsync();
    if (!cases[name]) throw new Error(`unknown case ${name}`);
    return cases[name]();
})().catch((e) => ({ error: `${name}: ${e?.name ?? "Error"}: ${e?.message ?? e}\n${e?.stack ?? ""}` }));
