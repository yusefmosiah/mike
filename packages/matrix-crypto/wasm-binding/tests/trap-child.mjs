// Run by binding.test.mjs in a child process, one case per process: a trap
// can end the process that runs it (in Node, a trap inside a promise's
// future is an uncaught exception), so none of these runs in the test
// runner's own. Prints "ok <case>" and exits 0 when every check held; any
// failure throws (exit 1).
//
//   node tests/trap-child.mjs <case> <package dir>
//
// Cases:
//   content      every JSON value that is not an object is refused by both
//                checked encryptions with a TypeError before anything runs,
//                and a checked encryption after them works (each one used to
//                trap upstream's encrypt and leave the module's lock held)
//   stopped      a deliberately triggered panic in a synchronous upstream
//                export (getUserDevices with a NaN timeout): it throws
//                RuntimeError, the module is marked stopped, and every
//                export of the crate then fails with ModuleStoppedError
//   future-trap  a panic inside an upstream promise (the raw
//                encryptRoomEvent with no room key): in Node this ends the
//                process (the parent checks the exit status and the panic
//                message); nothing after it runs
import assert from "node:assert/strict";
import { Homeserver, pair } from "./harness.mjs";

const [which, pkg] = process.argv.slice(2);
const b = await import(`${pkg}/node.mjs`);
await b.initAsync();

const ALICE = { user: "@alice:a.test", device: "ALICEDEV" };
const BOB = { user: "@bob:b.test", device: "BOBDEV" };
const ROOM = "!room:a.test";

const hs = new Homeserver();
const { A, B } = await pair(b, hs, ALICE, BOB);
await A.share(ROOM, [BOB.user]);
await B.sync([ALICE.user]);

const stoppedError = (e) => {
    assert.equal(e.name, "ModuleStoppedError", `${e.name}: ${e.message}`);
    assert.match(e.message, /reload/);
    return true;
};

if (which === "content") {
    for (const content of ["[]", "null", "5", "true", '"a string"', "not json", ""]) {
        for (const call of [
            () => b.encryptRoomEventChecked(A.m, ROOM, "m.room.message", content),
            () => b.encryptStateEventChecked(A.m, ROOM, "m.room.topic", "", content),
        ]) {
            await assert.rejects(call(), (e) => {
                assert.ok(e instanceof TypeError, `${content}: ${e?.name}: ${e?.message}`);
                assert.match(e.message, /must be a JSON object/);
                return true;
            });
        }
    }
    assert.equal(b.hybridModuleHealthy(), true);
    // The lock was never taken: a checked encryption still resolves, and Bob reads it.
    const event = await A.encrypt(ROOM, "after the refusals", "$1");
    assert.equal((await B.decrypt(ROOM, event)).body, "after the refusals");
    const state = JSON.parse(await b.encryptStateEventChecked(A.m, ROOM, "m.room.topic", "", JSON.stringify({ topic: "t" })));
    assert.equal(state.algorithm, b.hybridRoomAlgorithm());
    console.log("ok content");
} else if (which === "stopped") {
    assert.equal(b.hybridModuleHealthy(), true);
    // A synchronous trap: Duration::from_secs_f64(NaN) panics in the call itself.
    assert.throws(() => B.m.getUserDevices(new b.UserId(ALICE.user), NaN), (e) => e instanceof WebAssembly.RuntimeError);
    assert.equal(b.hybridModuleHealthy(), false, "the panic hook marked the module stopped");
    // Every export of the crate now fails at once, and says why.
    await assert.rejects(b.encryptRoomEventChecked(A.m, ROOM, "m.room.message", "{}"), stoppedError);
    await assert.rejects(b.encryptStateEventChecked(A.m, ROOM, "m.room.topic", "", "{}"), stoppedError);
    await assert.rejects(b.hybridPrekeyHealth(A.m), stoppedError);
    await assert.rejects(b.hybridRetireAfterRestore(A.m, { force: true }), stoppedError);
    await assert.rejects(b.hybridGetRoomEncryption(A.m, ROOM), stoppedError);
    await assert.rejects(b.hybridSetRoomEncryption(A.m, "!other:a.test"), stoppedError);
    const settings = new b.DecryptionSettings(b.TrustRequirement.Untrusted);
    await assert.rejects(b.decryptRoomEventChecked(A.m, "{}", ROOM, settings), stoppedError);
    assert.throws(() => b.hybridRoomAlgorithm(), stoppedError);
    assert.throws(() => b.hybridEncryptionAlgorithm(), stoppedError);
    // What the trap left behind: Bob's machine stays borrowed (no destructor
    // ran), so even closing it throws; Alice's, untouched, still answers.
    assert.throws(() => B.m.close());
    assert.ok(Array.isArray(await A.m.outgoingRequests()));
    console.log("ok stopped");
} else if (which === "future-trap") {
    console.log("calling the raw encryptRoomEvent with no room key");
    // Not awaited to completion: the trap ends the process first.
    await A.m.encryptRoomEvent(new b.RoomId("!none:a.test"), "m.room.message", "{}");
    console.log("still running (unexpected)");
} else {
    throw new Error(`unknown case ${which}`);
}
