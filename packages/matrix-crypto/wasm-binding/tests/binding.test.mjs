// The built binding, end to end from JavaScript: two hybrid machines on an
// in-memory homeserver (harness.mjs), the whole flow, and every refusal as a
// caller sees it: each one an error or an empty result, none a trap.
//
//   node --test tests/binding.test.mjs                  (the release build)
//   HYBRID_BINDING_PKG=<dir> node --test tests/...      (another build)
//
// The machines use the in-memory store here; IndexedDB is run in Chrome by
// browser.mjs. verify.sh runs both.
//
// Traps are run only in child processes (trap-child.mjs): a panic traps the
// WebAssembly instance, and in Node a trap inside a promise ends the
// process. Those tests show the checked calls refuse what used to trap, the
// module is marked stopped after a trap, and the raw encryptRoomEvent with
// no room key (open item 42) ends a Node process.
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { test, before } from "node:test";
import { fileURLToPath } from "node:url";
import { Client, Homeserver, keysOf, pair } from "./harness.mjs";

const pkg =
    process.env.HYBRID_BINDING_PKG ?? needPkg();
let b; // the binding module

before(async () => {
    b = await import(`${pkg}/node.mjs`);
    await b.initAsync();
});

const ALICE = { user: "@alice:a.test", device: "ALICEDEV" };
const BOB = { user: "@bob:b.test", device: "BOBDEV" };
const ROOM = "!room:a.test";

/** Two machines in a hybrid room: claimed, shared, and Bob holds the key. */
async function talking() {
    const hs = new Homeserver();
    const { A, B } = await pair(b, hs, ALICE, BOB);
    const shared = await A.share(ROOM, [BOB.user]);
    await B.sync([ALICE.user]);
    return { hs, A, B, shared };
}

/** Asserts a promise rejects with a checked encryption's typed error. */
async function rejectsNotShared(promise, message) {
    await assert.rejects(promise, (e) => {
        assert.equal(e.name, "RoomKeyNotSharedError", `expected RoomKeyNotSharedError, got ${e.name}: ${e.message}`);
        if (message) assert.match(e.message, message);
        return true;
    });
}

/** The module is alive: a call on a machine still answers. */
async function alive(client) {
    assert.equal(b.hybridModuleHealthy(), true);
    assert.equal((await client.m.identityKeys).ed25519.toBase64().length > 0, true);
    assert.ok(Array.isArray(await client.m.outgoingRequests()));
}

test("the hybrid room algorithm's name, and the binding value that stands for it", () => {
    assert.equal(b.hybridRoomAlgorithm(), "x.megolm.v1.aes-sha2.olm-mlkem768");
    assert.equal(b.hybridEncryptionAlgorithm(), b.EncryptionAlgorithm.MegolmV1AesSha2);
    // It is the default: no other value shares a room key in this build.
    assert.equal(new b.EncryptionSettings().algorithm, b.hybridEncryptionAlgorithm());
});

test("keys upload with the hybrid one-time and fallback keys, and health is a plain object", async () => {
    const hs = new Homeserver();
    const A = await Client.open(b, hs, ALICE.user, ALICE.device);
    const before = await b.hybridPrekeyHealth(A.m);
    assert.equal(Object.getPrototypeOf(before), Object.prototype, "a plain object, not a class");
    assert.deepEqual(keysOf(before), ["lastError", "needsRetirement", "rotationHeldBack", "waitingForUpload", "waitingReports"]);
    assert.equal(before.waitingForUpload, true, "a new account's keys wait for the first upload");
    await A.pump();
    const algorithms = new Set(Object.keys(hs.state.oneTimeKeys[ALICE.user][ALICE.device]).map((k) => k.split(":")[0]));
    assert.deepEqual([...algorithms].sort(), ["signed_curve25519", "x.mlkem768"]);
    assert.deepEqual(Object.keys(hs.state.fallbackKeys[ALICE.user][ALICE.device]).sort(), ["signed_curve25519", "x.mlkem768"]);
    const device = hs.state.devices[ALICE.user][ALICE.device];
    assert.deepEqual(device.algorithms, ["x.olm-mlkem768.v3", "x.megolm.v1.aes-sha2.olm-mlkem768"]);
    const after = await b.hybridPrekeyHealth(A.m);
    assert.deepEqual(after, { needsRetirement: false, waitingForUpload: false, waitingReports: 0, rotationHeldBack: null, lastError: null });
});

test("two machines: cross-signing, the claim loop (two rounds), share, checked encrypt, decrypt, reply", async () => {
    const hs = new Homeserver();
    const { A, B } = await pair(b, hs, ALICE, BOB);
    // Each knows the other's identity and device, signed by its owner.
    const bobAtAlice = await A.m.getIdentity(A.userId(BOB.user));
    assert.ok(bobAtAlice, "Alice knows Bob's identity");
    assert.equal(bobAtAlice.identityNeedsUserApproval(), false);
    assert.equal((await A.m.getDevice(A.userId(BOB.user), new b.DeviceId(BOB.device))).isCrossSignedByOwner(), true);
    assert.equal((await A.m.crossSigningStatus()).hasMaster, true);

    // The room: settings under the hybrid algorithm, read back as set.
    const settings = new b.RoomSettings();
    settings.algorithm = b.hybridEncryptionAlgorithm();
    await A.m.setRoomSettings(new b.RoomId(ROOM), settings);
    assert.equal((await A.m.getRoomSettings(new b.RoomId(ROOM))).algorithm, b.hybridEncryptionAlgorithm());

    const { rounds, requests } = await A.share(ROOM, [BOB.user]);
    assert.equal(rounds, 2, "getMissingSessions until nothing: the signed_curve25519 claim, then the x.mlkem768 one");
    assert.deepEqual(hs.state.claims, [`${ALICE.user} signed_curve25519 one-time`, `${ALICE.user} x.mlkem768 one-time`]);
    assert.equal(requests, 1);
    const inbox = hs.state.inbox[BOB.user][BOB.device];
    assert.deepEqual(inbox.map((e) => `${e.type} ${e.content.algorithm}`), ["m.room.encrypted x.olm-mlkem768.v3"]);
    assert.ok(inbox[0].content["x.kem"], "the first message carries x.kem");

    const event = await A.encrypt(ROOM, "hello hybrid", "$1");
    assert.equal(event.content.algorithm, b.hybridRoomAlgorithm());

    await B.sync([ALICE.user]);
    assert.deepEqual(await B.decrypt(ROOM, event), { body: "hello hybrid", senderDevice: ALICE.device });

    // The reply: Bob shares on the hybrid session Alice's first message
    // opened (no claim of Alice's keys), encrypts; Alice reads.
    const reply = await B.share(ROOM, [ALICE.user]);
    assert.equal(reply.rounds, 0);
    assert.equal(hs.state.claims.length, 2, "nothing more was claimed");
    assert.deepEqual(hs.state.inbox[ALICE.user][ALICE.device].map((e) => e.content.algorithm), ["x.olm-mlkem768.v3"]);
    const answer = await B.encrypt(ROOM, "hello back", "$2");
    await A.sync([BOB.user]);
    assert.deepEqual(await A.decrypt(ROOM, answer), { body: "hello back", senderDevice: BOB.device });
});

/** decryptRoomEventChecked with no trust requirement. */
const decryptChecked = (client, event, room = ROOM) =>
    b.decryptRoomEventChecked(client.m, JSON.stringify(event), room, new b.DecryptionSettings(b.TrustRequirement.Untrusted));

test("decryptRoomEventChecked: the plaintext, the hybrid algorithm and upstream's shield state together", async () => {
    const { A, B } = await talking();
    const event = await A.encrypt(ROOM, "which algorithm", "$3");
    const r = await decryptChecked(B, event);
    assert.deepEqual(keysOf(r), [
        "algorithm", "decrypted", "messageIndex", "senderCurve25519Key", "sessionId", "shieldLax", "shieldStrict", "trust",
    ]);
    assert.equal(r.algorithm, b.hybridRoomAlgorithm());
    assert.equal(JSON.parse(r.decrypted.event).content.body, "which algorithm");
    assert.equal(r.decrypted.sender.toString(), ALICE.user);
    assert.equal(r.decrypted.senderDevice.toString(), ALICE.device);
    // Alice's device is signed by Alice, whose identity Bob pinned, not verified.
    assert.equal(r.trust, "unverified-identity");
    assert.deepEqual(r.shieldLax, { color: "none", code: null, message: null });
    assert.equal(r.shieldStrict.color, "red");
    assert.equal(r.shieldStrict.code, "UnverifiedIdentity");
    assert.equal(r.decrypted.shieldState(true).color, b.ShieldColor.Red, "the same as upstream's own shield");
    assert.equal(r.sessionId, event.content.session_id);
    assert.equal(r.messageIndex, 0);
    assert.equal(r.senderCurve25519Key, A.m.identityKeys.curve25519.toBase64());
    await alive(B);
});

test("decryptRoomEventChecked refuses what did not decrypt and what is not hybrid", async () => {
    const { A, B } = await talking();
    const event = await A.encrypt(ROOM, "original", "$4");
    const decryptionError = (e) => {
        assert.equal(e.constructor?.name, "MegolmDecryptionError", `${e?.constructor?.name}: ${e?.description ?? e?.message}`);
        return true;
    };
    // Garbage ciphertext under a held room key: a decryption error, no label.
    const garbage = structuredClone(event);
    garbage.content.ciphertext = "AwgAEgAAAAAA";
    await assert.rejects(decryptChecked(B, garbage), decryptionError);
    // A room key not held.
    const unknown = structuredClone(event);
    unknown.content.session_id = "A".repeat(43);
    await assert.rejects(decryptChecked(B, unknown), decryptionError);
    // A stock-labelled copy: refused before any decryption.
    const stock = structuredClone(event);
    stock.content.algorithm = "m.megolm.v1.aes-sha2";
    await assert.rejects(decryptChecked(B, stock), (e) => e.name === "NotHybridError" && /not a hybrid room event/.test(e.message));
    // Not JSON, or not a room id: a TypeError.
    await assert.rejects(b.decryptRoomEventChecked(B.m, "not json", ROOM, new b.DecryptionSettings(b.TrustRequirement.Untrusted)), TypeError);
    await assert.rejects(decryptChecked(B, event, "not a room"), TypeError);
    await alive(B);
});

test("decryptRoomEventChecked refuses a spoofed sender, whatever the trust requirement", async () => {
    const { A, B } = await talking();
    const event = await A.encrypt(ROOM, "who sent this", "$5");
    const mismatch = (e) => {
        assert.equal(e.name, "SenderMismatchError", `${e?.name}: ${e?.message ?? e?.description}`);
        return true;
    };
    // Another user, and the reader's own id (upstream returns that one with no device).
    for (const sender of ["@mallory:evil.test", BOB.user]) {
        for (const trust of [b.TrustRequirement.Untrusted, b.TrustRequirement.CrossSignedOrLegacy, b.TrustRequirement.CrossSigned]) {
            const spoofed = { ...structuredClone(event), sender };
            const r = b.decryptRoomEventChecked(B.m, JSON.stringify(spoofed), ROOM, new b.DecryptionSettings(trust));
            if (trust === b.TrustRequirement.Untrusted) await assert.rejects(r, mismatch);
            // A stricter requirement may already fail in upstream's decryption.
            else await assert.rejects(r, (e) => e.name === "SenderMismatchError" || e.constructor?.name === "MegolmDecryptionError");
        }
    }
    // The real event still decrypts.
    assert.equal((await decryptChecked(B, event)).trust, "unverified-identity");
    await alive(B);
});

test("decryptRoomEventChecked's trust: verified after verifying under a new room key, identity-changed after a reset", async () => {
    const { hs, A, B } = await talking();
    const before = await A.encrypt(ROOM, "before verifying", "$v1");
    assert.equal((await decryptChecked(B, before)).trust, "unverified-identity");
    // Bob verifies Alice's identity (signs her master key with his user-signing key).
    const alice = await B.m.getIdentity(B.userId(ALICE.user));
    await B.send(await alice.verify());
    await B.m.updateTrackedUsers([B.userId(ALICE.user)]);
    await B.sync([ALICE.user]);
    await B.pump();
    assert.equal((await B.m.getIdentity(B.userId(ALICE.user))).isVerified(), true);
    // Upstream does not update a room key's trust once it has been used: the
    // same event, and a new one under the same room key, stay unverified.
    assert.equal((await decryptChecked(B, before)).trust, "unverified-identity");
    assert.equal((await decryptChecked(B, await A.encrypt(ROOM, "same key", "$v1b"))).trust, "unverified-identity");
    // A new room key, received after the verification: verified, no shield.
    await A.m.invalidateGroupSession(new b.RoomId(ROOM));
    await A.share(ROOM, [BOB.user]);
    await B.sync([]);
    const after = await A.encrypt(ROOM, "after verifying", "$v2");
    const verified = await decryptChecked(B, after);
    assert.equal(verified.trust, "verified");
    assert.deepEqual([verified.shieldStrict.color, verified.shieldLax.color], ["none", "none"]);
    // A third room key, received now but first used after the reset below.
    await A.m.invalidateGroupSession(new b.RoomId(ROOM));
    await A.share(ROOM, [BOB.user]);
    await B.sync([]);
    const third = await A.encrypt(ROOM, "under a key first used after the reset", "$v3");
    // Alice resets her cross-signing identity: the verified identity changed.
    const boot = await A.m.bootstrapCrossSigning(true);
    const keys = JSON.parse(boot.uploadSigningKeysRequest.body);
    Object.assign(hs.state, {
        master: { ...hs.state.master, [ALICE.user]: keys.master_key },
        selfSigning: { ...hs.state.selfSigning, [ALICE.user]: keys.self_signing_key },
        userSigning: { ...hs.state.userSigning, [ALICE.user]: keys.user_signing_key },
    });
    hs.handle(b.RequestType, ALICE.user, ALICE.device, boot.uploadSignaturesRequest);
    await B.sync([ALICE.user]);
    await B.pump();
    assert.equal((await B.m.getIdentity(B.userId(ALICE.user))).hasVerificationViolation(), true);
    // A room key already used keeps the trust it had ("verified"); one first
    // used now shows the change.
    assert.equal((await decryptChecked(B, after)).trust, "verified");
    const changed = await decryptChecked(B, third);
    assert.equal(changed.trust, "identity-changed");
    assert.equal(changed.shieldStrict.color, "red");
    assert.equal(changed.shieldLax.color, "red");
    await alive(B);
});

test("an unsigned device cannot get a room key to us: its share is refused", async () => {
    // "unsigned-device" is in the trust type because upstream has it; in this
    // build a device its owner has not signed shares nothing (the trust rule).
    const hs = new Homeserver();
    const { B } = await pair(b, hs, ALICE, BOB);
    const A2 = await Client.open(b, hs, ALICE.user, "ALICE2");
    await A2.pump();
    await A2.m.updateTrackedUsers([A2.userId(ALICE.user), A2.userId(BOB.user)]);
    await A2.pump();
    await assert.rejects(A2.share(ROOM, [BOB.user]));
    await rejectsNotShared(b.encryptRoomEventChecked(A2.m, ROOM, "m.room.message", "{}"));
    await B.sync([ALICE.user]);
    assert.equal(hs.takeInbox(BOB.user, BOB.device).length, 0, "nothing reached Bob");
    await alive(B);
});

test("a replayed event decrypts again, with the same room key and message index reported", async () => {
    const { A, B } = await talking();
    const first = await A.encrypt(ROOM, "once", "$r1");
    const replay = { ...structuredClone(first), event_id: "$r1-again", origin_server_ts: first.origin_server_ts + 60_000 };
    const a = await decryptChecked(B, first);
    const r = await decryptChecked(B, replay);
    assert.equal(JSON.parse(r.decrypted.event).content.body, "once", "neither upstream nor this call refuses a replay");
    assert.deepEqual([r.sessionId, r.messageIndex], [a.sessionId, a.messageIndex]);
    // The next message has the next index: (sessionId, messageIndex) names a message.
    const second = await decryptChecked(B, await A.encrypt(ROOM, "twice", "$r2"));
    assert.deepEqual([second.sessionId, second.messageIndex], [a.sessionId, a.messageIndex + 1]);
    await alive(B);
});

test("every addition refuses a non-string or oversized argument with a TypeError, and the module stays healthy", async () => {
    const { A, B } = await talking();
    const event = JSON.stringify(await A.encrypt(ROOM, "x", "$x"));
    const settings = () => new b.DecryptionSettings(b.TrustRequirement.Untrusted);
    const bad = [{}, 5, undefined, null, Symbol("s"), 5n, true];
    // Each string parameter of each addition, in turn.
    const calls = {
        hybridSetRoomEncryption: [(v) => b.hybridSetRoomEncryption(A.m, v)],
        hybridGetRoomEncryption: [(v) => b.hybridGetRoomEncryption(A.m, v)],
        encryptRoomEventChecked: [
            (v) => b.encryptRoomEventChecked(A.m, v, "m.room.message", "{}"),
            (v) => b.encryptRoomEventChecked(A.m, ROOM, v, "{}"),
            (v) => b.encryptRoomEventChecked(A.m, ROOM, "m.room.message", v),
        ],
        encryptStateEventChecked: [
            (v) => b.encryptStateEventChecked(A.m, v, "m.room.topic", "", "{}"),
            (v) => b.encryptStateEventChecked(A.m, ROOM, v, "", "{}"),
            (v) => b.encryptStateEventChecked(A.m, ROOM, "m.room.topic", v, "{}"),
            (v) => b.encryptStateEventChecked(A.m, ROOM, "m.room.topic", "", v),
        ],
        decryptRoomEventChecked: [
            (v) => b.decryptRoomEventChecked(B.m, v, ROOM, settings()),
            (v) => b.decryptRoomEventChecked(B.m, event, v, settings()),
        ],
    };
    for (const [name, positions] of Object.entries(calls)) {
        for (const [i, call] of positions.entries()) {
            for (const v of bad) {
                await assert.rejects(call(v), TypeError, `${name} argument ${i + 1}: ${String(v)}`);
            }
        }
    }
    // Options that are not objects.
    for (const v of [5, "x", Symbol("s"), true]) {
        await assert.rejects(b.hybridSetRoomEncryption(A.m, "!o:a.test", v), TypeError);
        await assert.rejects(b.hybridRetireAfterRestore(A.m, v), TypeError);
    }
    // Over the limits: refused before anything is copied into the module.
    const huge = `{"body":"${"x".repeat(1 << 20)}"}`;
    await assert.rejects(b.encryptRoomEventChecked(A.m, ROOM, "m.room.message", huge), /longer than/);
    await assert.rejects(b.decryptRoomEventChecked(B.m, huge, ROOM, settings()), /longer than/);
    await assert.rejects(b.encryptRoomEventChecked(A.m, `!${"r".repeat(300)}:a.test`, "m.room.message", "{}"), /longer than/);
    await assert.rejects(b.encryptStateEventChecked(A.m, ROOM, "m.room.topic", "k".repeat(65_537), "{}"), /longer than/);
    // A machine that is not one: wasm-bindgen's own check throws, no trap.
    for (const v of [{}, 5, undefined, null]) {
        for (const call of [() => b.hybridPrekeyHealth(v), () => b.encryptRoomEventChecked(v, ROOM, "t", "{}")]) {
            assert.throws(call, (e) => !(e instanceof WebAssembly.RuntimeError));
        }
    }
    // Healthy, and working.
    assert.equal(b.hybridModuleHealthy(), true);
    const ok = await A.encrypt(ROOM, "after the bad arguments", "$y");
    assert.equal((await B.decrypt(ROOM, ok)).body, "after the bad arguments");
    await alive(A);
});

test("encryptRoomEventChecked and encryptStateEventChecked reject with no share, and the module lives on", async () => {
    const hs = new Homeserver();
    const { A } = await pair(b, hs, ALICE, BOB);
    await rejectsNotShared(b.encryptRoomEventChecked(A.m, "!none:a.test", "m.room.message", "{}"), /share first/);
    await rejectsNotShared(b.encryptStateEventChecked(A.m, "!none:a.test", "m.room.topic", "", "{}"), /share first/);
    // Malformed input is an ordinary rejection (a TypeError), before anything runs.
    await assert.rejects(b.encryptRoomEventChecked(A.m, "not a room id", "m.room.message", "{}"), (e) => e instanceof TypeError && /invalid room id/.test(e.message));
    await alive(A);
});

test("a share whose requests were not sent yet is not used", async () => {
    const hs = new Homeserver();
    const { A } = await pair(b, hs, ALICE, BOB);
    await A.claimSessions([BOB.user]);
    const requests = await A.m.shareRoomKey(new b.RoomId(ROOM), [A.userId(BOB.user)], A.hybridSettings());
    assert.equal(requests.length, 1);
    await rejectsNotShared(b.encryptRoomEventChecked(A.m, ROOM, "m.room.message", "{}"), /send its requests/);
    for (const r of requests) await A.send(r);
    const content = JSON.parse(await b.encryptRoomEventChecked(A.m, ROOM, "m.room.message", "{}"));
    assert.equal(content.algorithm, b.hybridRoomAlgorithm());
});

test("a stock-algorithm share is refused, and encrypting after it rejects instead of trapping (item 42)", async () => {
    const hs = new Homeserver();
    const { A } = await pair(b, hs, ALICE, BOB);
    await A.claimSessions([BOB.user]);
    for (const algorithm of [b.EncryptionAlgorithm.Unknown, b.EncryptionAlgorithm.OlmV1Curve25519AesSha2]) {
        const settings = new b.EncryptionSettings();
        settings.algorithm = algorithm;
        await assert.rejects(A.m.shareRoomKey(new b.RoomId("!stock:a.test"), [A.userId(BOB.user)], settings));
    }
    // The failed share left no usable session: upstream's encryptRoomEvent
    // would panic here; the checked call rejects.
    await rejectsNotShared(b.encryptRoomEventChecked(A.m, "!stock:a.test", "m.room.message", "{}"));
    await rejectsNotShared(b.encryptStateEventChecked(A.m, "!stock:a.test", "m.room.name", "", "{}"));
    await alive(A);
});

test("a share before our identity is set up is refused, and encrypting after it rejects", async () => {
    // No cross-signing: our own identity is not verified, so no room key is
    // shared (the trust rule), and upstream's encryptRoomEvent would panic.
    const hs = new Homeserver();
    const A = await Client.open(b, hs, ALICE.user, ALICE.device);
    const B = await Client.open(b, hs, BOB.user, BOB.device);
    for (const c of [A, B]) await c.pump();
    await A.m.updateTrackedUsers([A.userId(BOB.user)]);
    await A.pump();
    await assert.rejects(A.share(ROOM, [BOB.user]), /CrossSigningNotSetup|not set up|cross-signing/i);
    await rejectsNotShared(b.encryptRoomEventChecked(A.m, ROOM, "m.room.message", "{}"));
    await alive(A);
});

test("room settings through upstream's calls: what they accept and report", async () => {
    const hs = new Homeserver();
    const { A, B } = await pair(b, hs, ALICE, BOB);
    const id = (r) => new b.RoomId(r);
    const olm = new b.RoomSettings();
    olm.algorithm = b.EncryptionAlgorithm.OlmV1Curve25519AesSha2;
    await assert.rejects(A.m.setRoomSettings(id("!olm:a.test"), olm));
    // A hybrid room set through upstream's call reads back as Megolm v1 (the
    // binding's enum has no member for it); ours names it.
    const hybrid = new b.RoomSettings();
    hybrid.algorithm = b.hybridEncryptionAlgorithm();
    await A.m.setRoomSettings(id(ROOM), hybrid);
    assert.equal((await A.m.getRoomSettings(id(ROOM))).algorithm, b.EncryptionAlgorithm.MegolmV1AesSha2);
    assert.equal((await b.hybridGetRoomEncryption(A.m, ROOM)).algorithm, b.hybridRoomAlgorithm());
    // Stock Megolm on a new room: upstream accepts it, and refuses a later
    // change to hybrid as a downgrade.
    const stock = new b.RoomSettings();
    stock.algorithm = b.EncryptionAlgorithm.Unknown;
    await A.m.setRoomSettings(id("!stock:a.test"), stock);
    assert.equal((await b.hybridGetRoomEncryption(A.m, "!stock:a.test")).algorithm, "m.megolm.v1.aes-sha2");
    await assert.rejects(b.hybridSetRoomEncryption(A.m, "!stock:a.test", {}), /downgrade/i);
    // shareRoomKey does not read stored settings: a hybrid share in that
    // "stock" room succeeds...
    await A.share("!stock:a.test", [BOB.user]);
    // ...but the checked encryption refuses to send into it.
    await assert.rejects(
        b.encryptRoomEventChecked(A.m, "!stock:a.test", "m.room.message", "{}"),
        (e) => e.name === "NotHybridError" && /another algorithm/.test(e.message),
    );
    await assert.rejects(
        b.encryptStateEventChecked(A.m, "!stock:a.test", "m.room.topic", "", "{}"),
        (e) => e.name === "NotHybridError",
    );
    await alive(A);
    void B;
});

test("hybridSetRoomEncryption writes only the hybrid algorithm, once; hybridGetRoomEncryption reads it truthfully", async () => {
    const hs = new Homeserver();
    const { A, B } = await pair(b, hs, ALICE, BOB);
    assert.equal(await b.hybridGetRoomEncryption(A.m, ROOM), undefined, "nothing stored yet");
    const options = { onlyAllowTrustedDevices: false, sessionRotationPeriodMs: 604_800_000, sessionRotationPeriodMessages: 100 };
    await b.hybridSetRoomEncryption(A.m, ROOM, options);
    assert.deepEqual(await b.hybridGetRoomEncryption(A.m, ROOM), {
        algorithm: b.hybridRoomAlgorithm(),
        onlyAllowTrustedDevices: false,
        encryptStateEvents: false,
        sessionRotationPeriodMs: 604_800_000,
        sessionRotationPeriodMessages: 100,
    });
    // The same settings again: accepted (nothing changes).
    await b.hybridSetRoomEncryption(A.m, ROOM, options);
    // Any change is refused by upstream's rule, even a tighter one.
    await assert.rejects(b.hybridSetRoomEncryption(A.m, ROOM, { ...options, onlyAllowTrustedDevices: true }), /downgrade/i);
    await assert.rejects(b.hybridSetRoomEncryption(A.m, ROOM, { ...options, sessionRotationPeriodMessages: 10 }), /downgrade/i);
    // Upstream's call cannot change it to stock either.
    const stock = new b.RoomSettings();
    stock.algorithm = b.EncryptionAlgorithm.Unknown;
    await assert.rejects(A.m.setRoomSettings(new b.RoomId(ROOM), stock), /downgrade/i);
    // Defaults, and malformed options.
    await b.hybridSetRoomEncryption(A.m, "!defaults:a.test");
    assert.deepEqual(await b.hybridGetRoomEncryption(A.m, "!defaults:a.test"), {
        algorithm: b.hybridRoomAlgorithm(),
        onlyAllowTrustedDevices: false,
        encryptStateEvents: false,
        sessionRotationPeriodMs: null,
        sessionRotationPeriodMessages: null,
    });
    for (const bad of [{ sessionRotationPeriodMs: -1 }, { sessionRotationPeriodMs: NaN }, { sessionRotationPeriodMessages: 1.5 }, { onlyAllowTrustedDevices: "yes" }, "x"]) {
        await assert.rejects(b.hybridSetRoomEncryption(A.m, "!bad:a.test", bad), TypeError);
    }
    assert.equal(await b.hybridGetRoomEncryption(A.m, "!bad:a.test"), undefined, "nothing was written");
    // The hybrid room works: share, checked encrypt, decrypt.
    await A.share(ROOM, [BOB.user]);
    const event = await A.encrypt(ROOM, "in a set room", "$s");
    await B.sync([ALICE.user]);
    assert.equal((await B.decrypt(ROOM, event)).body, "in a set room");
});

/** Runs one trap-child.mjs case in its own Node process. */
function child(which) {
    const script = fileURLToPath(new URL("./trap-child.mjs", import.meta.url));
    return spawnSync(process.execPath, [script, which, pkg], { encoding: "utf8", timeout: 300_000 });
}

test("content that is JSON but not an object is refused before the lock, and the next encryption works (child process)", () => {
    const r = child("content");
    assert.equal(r.status, 0, r.stderr);
    assert.match(r.stdout, /^ok content$/m);
});

test("after a trap the module is marked stopped and every addition fails with ModuleStoppedError (child process)", () => {
    const r = child("stopped");
    assert.equal(r.status, 0, r.stderr);
    assert.match(r.stdout, /^ok stopped$/m);
    assert.match(r.stderr, /panicked at/, "upstream's console hook still runs, after ours");
});

test("the raw encryptRoomEvent with no room key panics, and in Node the trap ends the process (child process)", () => {
    const r = child("future-trap");
    assert.notEqual(r.status, 0);
    assert.doesNotMatch(r.stdout, /still running/);
    assert.match(r.stderr, /Session wasn't created nor shared/);
    assert.match(r.stderr, /RuntimeError: unreachable/);
});

test("concurrent checked encryptions at a session's message limit reject the one past it", async () => {
    // Without the binding's one-at-a-time lock all three would pass the check
    // at count 0, and the third would reach upstream's "Session expired" panic.
    const hs = new Homeserver();
    const { A, B } = await pair(b, hs, ALICE, BOB);
    const settings = A.hybridSettings();
    settings.rotationPeriodMessages = 2n;
    await A.share(ROOM, [BOB.user], settings);
    const results = await Promise.allSettled([1, 2, 3].map((i) => A.encrypt(ROOM, `m${i}`, `$c${i}`)));
    assert.deepEqual(results.map((r) => r.status), ["fulfilled", "fulfilled", "rejected"]);
    assert.equal(results[2].reason.name, "RoomKeyNotSharedError");
    assert.match(results[2].reason.message, /replaced: share again/);
    // Sharing again rotates the session, and the room works.
    await A.share(ROOM, [BOB.user], settings);
    const event = await A.encrypt(ROOM, "after rotation", "$c4");
    await B.sync([ALICE.user]);
    assert.equal((await B.decrypt(ROOM, event)).body, "after rotation");
});

test("an invalidated room key is not used until the room key is shared again", async () => {
    const { A } = await talking();
    assert.equal(await A.m.invalidateGroupSession(new b.RoomId(ROOM)), true);
    await rejectsNotShared(b.encryptRoomEventChecked(A.m, ROOM, "m.room.message", "{}"), /share again/);
    await A.share(ROOM, [BOB.user]);
    assert.ok(await b.encryptRoomEventChecked(A.m, ROOM, "m.room.message", "{}"));
});

test("room keys are not exported: the export is empty and its predicate is never called", async () => {
    const { A, B } = await talking();
    const event = await A.encrypt(ROOM, "x", "$e");
    await B.decrypt(ROOM, event);
    // A throwing predicate would trap the module if it were called
    // (upstream `expect`s its result); it is not, since nothing is exported.
    const exported = await B.m.exportRoomKeys(() => {
        throw new Error("called");
    });
    assert.equal(exported, "[]");
    await alive(B);
});

test("room key imports import nothing", async () => {
    const hs = new Homeserver();
    const A = await Client.open(b, hs, ALICE.user, ALICE.device);
    const never = () => {
        throw new Error("called");
    };
    const imported = await A.m.importExportedRoomKeys("[]", never);
    assert.equal(imported.importedCount, 0);
    const backedUp = await A.m.importBackedUpRoomKeys(new Map(), never, "1");
    assert.equal(backedUp.importedCount, 0);
    assert.deepEqual(JSON.parse(await A.m.importRoomKeys("[]", never)), { imported_count: 0, total_count: 0, keys: {} });
    await alive(A);
});

test("key backup is never enabled", async () => {
    const hs = new Homeserver();
    const A = await Client.open(b, hs, ALICE.user, ALICE.device);
    const key = b.BackupDecryptionKey.createRandomKey();
    await A.m.enableBackupV1(key.megolmV1PublicKey.publicKeyBase64, "1");
    assert.equal(await A.m.isBackupEnabled(), false);
    assert.equal(await A.m.backupRoomKeys(), undefined);
    await A.m.saveBackupDecryptionKey(key, "1");
    assert.equal((await A.m.getBackupKeys()).decryptionKeyBase64, undefined, "the backup key is not kept");
    await alive(A);
});

test("secrets bundles are refused both ways", async () => {
    const hs = new Homeserver();
    const { A } = await pair(b, hs, ALICE, BOB);
    await assert.rejects(A.m.exportSecretsBundle(), /secrets bundle/);
    const bundle = b.SecretsBundle.from_json({
        cross_signing: { master_key: "a".repeat(43), self_signing_key: "b".repeat(43), user_signing_key: "c".repeat(43) },
    });
    await assert.rejects(A.m.importSecretsBundle(bundle), /secrets bundle/);
    await alive(A);
});

test("dehydrated devices are refused", async () => {
    const hs = new Homeserver();
    const A = await Client.open(b, hs, ALICE.user, ALICE.device);
    const devices = A.m.dehydratedDevices();
    await assert.rejects(devices.create());
    const key = b.DehydratedDeviceKey.createRandomKey();
    await assert.rejects(devices.rehydrate(key, new b.DeviceId("DEHYDRATED"), JSON.stringify({ algorithm: "x", device_pickle: "x" })));
    await alive(A);
});

/**
 * A well-formed classical Olm pre-key message (version 3, protobuf fields,
 * an inner message with its 8-byte MAC): it parses, so what refuses it is
 * the hybrid build's rule, not the parser. Its keys are arbitrary.
 */
function classicalPreKeyBody() {
    const fill = (n, v) => new Uint8Array(n).fill(v);
    const field = (tag, bytes) => [tag, bytes.length, ...bytes];
    const inner = [3, ...field(0x0a, fill(32, 7)), 0x10, 0, ...field(0x22, fill(16, 9)), ...fill(8, 1)];
    const message = [3, ...field(0x0a, fill(32, 1)), ...field(0x12, fill(32, 2)), ...field(0x1a, fill(32, 3)), ...field(0x22, inner)];
    return Buffer.from(message).toString("base64").replace(/=+$/, "");
}

test("a classical Olm to-device event comes out undecryptable", async () => {
    const hs = new Homeserver();
    const { A, B } = await pair(b, hs, ALICE, BOB);
    const content = (type, body) => ({
        algorithm: "m.olm.v1.curve25519-aes-sha2",
        sender_key: A.m.identityKeys.curve25519.toBase64(),
        ciphertext: { [B.m.identityKeys.curve25519.toBase64()]: { type, body } },
    });
    hs.deliver(BOB.user, BOB.device, { sender: ALICE.user, type: "m.room.encrypted", content: content(0, classicalPreKeyBody()) });
    const processed = await B.sync([]);
    assert.deepEqual(processed.map((e) => e.type), [b.ProcessedToDeviceEventType.UnableToDecrypt]);
    // A hybrid session still works between them afterwards.
    await A.share(ROOM, [BOB.user]);
    const event = await A.encrypt(ROOM, "still hybrid", "$h");
    await B.sync([ALICE.user]);
    assert.equal((await B.decrypt(ROOM, event)).body, "still hybrid");
});

test("retire after restore: refused unless health asks or it is forced, refused while keys wait, and health follows", async () => {
    const hs = new Homeserver();
    const A = await Client.open(b, hs, ALICE.user, ALICE.device);
    // Refused while the first upload is still waiting, even forced.
    await assert.rejects(b.hybridRetireAfterRestore(A.m, { force: true }));
    await A.pump();
    // Health does not report needsRetirement: refused, so nothing in flight is lost.
    assert.equal((await b.hybridPrekeyHealth(A.m)).needsRetirement, false);
    const notNeeded = (e) => e.name === "RetirementNotNeededError" && /force: true/.test(e.message);
    await assert.rejects(b.hybridRetireAfterRestore(A.m), notNeeded);
    await assert.rejects(b.hybridRetireAfterRestore(A.m, {}), notNeeded);
    await assert.rejects(b.hybridRetireAfterRestore(A.m, { force: false }), notNeeded);
    await assert.rejects(b.hybridRetireAfterRestore(A.m, { force: "yes" }), TypeError);
    assert.equal((await b.hybridPrekeyHealth(A.m)).waitingForUpload, false, "nothing was retired");
    // A known restore: forced.
    await b.hybridRetireAfterRestore(A.m, { force: true });
    // The new pair waits for upload; once sent, nothing is waiting.
    assert.equal((await b.hybridPrekeyHealth(A.m)).waitingForUpload, true);
    const before = hs.state.fallbackKeys[ALICE.user][ALICE.device]["x.mlkem768"].id;
    await A.pump();
    assert.notEqual(hs.state.fallbackKeys[ALICE.user][ALICE.device]["x.mlkem768"].id, before, "a new reusable prekey was uploaded");
    assert.equal((await b.hybridPrekeyHealth(A.m)).waitingForUpload, false);
});

// The built package lives in the machine's one shared build folder, which
// verify.sh and build.sh know (lib.sh); they pass it here.
function needPkg() {
    throw new Error("set HYBRID_BINDING_PKG to the built package (verify.sh does; build.sh prints the path)");
}
