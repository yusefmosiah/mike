// The browser test's page logic (browser.html runs it; browser.mjs drives
// the page). Two machines of the built binding on IndexedDB stores with a
// store passphrase, the whole flow once, then, after a real reload of the
// page, both machines opened again from their stores: same identities, the
// old room key still held, the outbound session still usable, a new message
// both ways. The homeserver's state crosses the reload in sessionStorage.
import * as b from "/binding/index.mjs";
import { Client, Homeserver, pair } from "/tests/harness.mjs";

const ALICE = { user: "@alice:a.test", device: "ALICEDEV" };
const BOB = { user: "@bob:b.test", device: "BOBDEV" };
const ROOM = "!room:a.test";
const STORES = {
    a: { name: "hybrid-binding-test-alice", passphrase: "alice's store passphrase" },
    b: { name: "hybrid-binding-test-bob", passphrase: "bob's store passphrase" },
};
const KEY = "hybrid-binding-test";

function check(ok, what) {
    if (!ok) throw new Error(`failed: ${what}`);
    return what;
}

const identity = (c) => ({ ed25519: c.m.identityKeys.ed25519.toBase64(), curve25519: c.m.identityKeys.curve25519.toBase64() });

async function firstLoad() {
    const passed = [];
    const hs = new Homeserver();
    const { A, B } = await pair(b, hs, ALICE, BOB, STORES);
    passed.push(check((await indexedDB.databases()).some((d) => d.name?.startsWith(STORES.b.name)), "the machines opened IndexedDB stores"));
    const { rounds } = await A.share(ROOM, [BOB.user]);
    passed.push(check(rounds === 2, "the claim loop took two rounds"));
    const first = await A.encrypt(ROOM, "before the reload", "$1");
    passed.push(check(first.content.algorithm === b.hybridRoomAlgorithm(), "the room event is under the hybrid room algorithm"));
    await B.sync([ALICE.user]);
    const read = await B.decrypt(ROOM, first);
    passed.push(check(read.body === "before the reload" && read.senderDevice === ALICE.device, "Bob decrypted Alice's message"));
    const checked = await b.decryptRoomEventChecked(B.m, JSON.stringify(first), ROOM, new b.DecryptionSettings(b.TrustRequirement.Untrusted));
    passed.push(check(checked.algorithm === b.hybridRoomAlgorithm(), "it is reported as hybrid, with the decrypted event"));
    await B.share(ROOM, [ALICE.user]);
    const reply = await B.encrypt(ROOM, "a reply", "$2");
    await A.sync([BOB.user]);
    passed.push(check((await A.decrypt(ROOM, reply)).body === "a reply", "Alice decrypted Bob's reply"));
    // What each sync left to send (a key query, a topped-up one-time key).
    for (const c of [A, B]) await c.pump();
    const health = await b.hybridPrekeyHealth(B.m);
    passed.push(check(!health.waitingForUpload && !health.needsRetirement && health.lastError === null, "Bob's prekeys' health is clean"));
    sessionStorage.setItem(KEY, JSON.stringify({ hs: hs.state, first, health, ids: { a: identity(A), b: identity(B) } }));
    A.m.close();
    B.m.close();
    return { phase: "first load", passed };
}

async function afterReload(saved) {
    sessionStorage.removeItem(KEY);
    const passed = [];
    const hs = new Homeserver(saved.hs);
    const A = await Client.open(b, hs, ALICE.user, ALICE.device, STORES.a);
    const B = await Client.open(b, hs, BOB.user, BOB.device, STORES.b);
    passed.push(check(JSON.stringify(identity(A)) === JSON.stringify(saved.ids.a), "Alice's machine came back from its store with the same identity"));
    passed.push(check(JSON.stringify(identity(B)) === JSON.stringify(saved.ids.b), "Bob's machine came back from its store with the same identity"));
    const health = await b.hybridPrekeyHealth(B.m);
    passed.push(check(JSON.stringify(health) === JSON.stringify(saved.health), "Bob's prekeys' health came back as it was"));
    passed.push(check((await B.decrypt(ROOM, saved.first)).body === "before the reload", "Bob still decrypts the message from before the reload"));
    const next = await A.encrypt(ROOM, "after the reload", "$3");
    await B.sync([]);
    passed.push(check((await B.decrypt(ROOM, next)).body === "after the reload", "Alice's stored room key still encrypts, and Bob reads it"));
    const { rounds } = await B.share(ROOM, [ALICE.user]);
    passed.push(check(rounds === 0, "Bob's stored hybrid session to Alice needs no new claim"));
    const answer = await B.encrypt(ROOM, "answer after the reload", "$4");
    await A.sync([]);
    passed.push(check((await A.decrypt(ROOM, answer)).body === "answer after the reload", "Alice reads Bob's answer"));
    B.m.close();
    let refused = false;
    try {
        (await b.OlmMachine.initialize(new b.UserId(BOB.user), new b.DeviceId(BOB.device), STORES.b.name, "the wrong passphrase")).close();
    } catch {
        refused = true;
    }
    passed.push(check(refused, "the store does not open with the wrong passphrase"));
    A.m.close();
    return { phase: "after reload", passed };
}

window.done = (async () => {
    await b.initAsync();
    const saved = sessionStorage.getItem(KEY);
    return saved ? afterReload(JSON.parse(saved)) : firstLoad();
})().catch((e) => ({ error: `${e?.name ?? "Error"}: ${e?.message ?? e}\n${e?.stack ?? ""}` }));
