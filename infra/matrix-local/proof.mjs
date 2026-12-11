#!/usr/bin/env node
// Federation proof for the local two-home harness. Run it through proof.sh
// (which sets the environment from lib.sh) against a stack that up.sh brought
// up. Node 22, no dependencies. Every assertion prints PASS or FAIL with its
// evidence; the exit status is non-zero if any failed. Safe to re-run: each
// run makes its own users and rooms under a fresh random tag.
//
// What it proves (see README.md): accounts only through the shared-secret
// admin API; federation over TLS from the throwaway CA; invite, accept and
// messages both ways in order; unknown key algorithms stored, counted, served
// and claimed over federation (one-time and fallback keys); delivery after
// home B restarts; a third server off the allowlist refused; the server-side
// constraints (no open registration, no URL previews, no public directory over
// federation, no presence); where each home stores event content; and then,
// in signin.mjs, sign-in by short-lived JWT and what the holder of the login
// signing key or the admin API can and cannot do to a person's identity.
import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import tls from "node:tls";
import { spawnSync } from "node:child_process";
import { signinProof } from "./signin.mjs";

const env = (name) => {
    const value = process.env[name];
    if (!value) {
        console.error(`${name} is not set: run proof.sh, not proof.mjs directly`);
        process.exit(2);
    }
    return value;
};
const STATE = env("HARNESS_STATE");
const DIR = env("HARNESS_DIR");
const PROJECT = env("MATRIX_LOCAL_PROJECT");
const HOME_B_KIND = env("MATRIX_LOCAL_HOME_B");
const A = { label: "home A", id: "home-a", name: "home-a.test", base: `http://127.0.0.1:${env("HOME_A_CLIENT_PORT")}`, fedPort: Number(env("HOME_A_FED_PORT")), state: path.join(STATE, "home-a"), service: "home-a", db: "db-a", kind: "synapse" };
const B = { label: "home B", id: "home-b", name: "home-b.test", base: `http://127.0.0.1:${env("HOME_B_CLIENT_PORT")}`, fedPort: Number(env("HOME_B_FED_PORT")), state: path.join(STATE, "home-b"), service: HOME_B_KIND === "tuwunel" ? "home-b-tuwunel" : "home-b", db: "db-b", kind: HOME_B_KIND };
const THIRD = "home-c.test"; // on neither home's federation allowlist
const TAG = crypto.randomBytes(4).toString("hex");
const OTK_ALG = "x.mlkem768";
const DEVICE_ALGS = ["x.olm-mlkem768.v3", "x.megolm.v1.aes-sha2.olm-mlkem768"];

// ---- reporting -------------------------------------------------------------
const results = [];
const findings = [];
const started = Date.now();
// Behaviour later packages must live with; repeated at the end of the run.
function finding(text) {
    findings.push(text);
    console.log(`FINDING  ${text}`);
}
function check(name, ok, evidence) {
    results.push({ name, ok: Boolean(ok) });
    const text = typeof evidence === "string" ? evidence : JSON.stringify(evidence);
    console.log(`${ok ? "PASS" : "FAIL"}  ${name}\n      ${text}`);
    return Boolean(ok);
}
function step(title) {
    console.log(`\n== ${title} (${((Date.now() - started) / 1000).toFixed(1)}s)`);
}
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const short = (value, max = 400) => {
    const text = typeof value === "string" ? value : JSON.stringify(value);
    return text.length > max ? `${text.slice(0, max)}…` : text;
};

// ---- HTTP ------------------------------------------------------------------
async function api(home, method, urlPath, token, body) {
    try {
        const response = await fetch(home.base + urlPath, {
            method,
            headers: { "content-type": "application/json", ...(token ? { authorization: `Bearer ${token}` } : {}) },
            body: body === undefined ? undefined : JSON.stringify(body),
            signal: AbortSignal.timeout(30_000),
        });
        const text = await response.text();
        let json;
        try { json = JSON.parse(text); } catch { json = { raw: text.slice(0, 300) }; }
        return { status: response.status, json };
    } catch (error) {
        return { status: 0, json: { error: String(error.cause?.code ?? error.message) } };
    }
}
async function must(home, method, urlPath, token, body) {
    const r = await api(home, method, urlPath, token, body);
    if (r.status < 200 || r.status >= 300) throw new Error(`${home.label} ${method} ${urlPath} -> ${r.status} ${short(r.json)}`);
    return r.json;
}
const enc = encodeURIComponent;

// ---- accounts --------------------------------------------------------------
// The password set here can only re-authenticate (password_config
// only_for_reauth on Synapse; password login off on Tuwunel), never sign in.
async function register(home, localpart, { admin = false } = {}) {
    const secret = fs.readFileSync(path.join(home.state, "registration_shared_secret"), "utf8").trim();
    const { nonce } = await must(home, "GET", "/_synapse/admin/v1/register");
    const password = crypto.randomBytes(16).toString("hex");
    const mac = crypto.createHmac("sha1", secret).update(`${nonce}\0${localpart}\0${password}\0${admin ? "admin" : "notadmin"}`).digest("hex");
    const r = await must(home, "POST", "/_synapse/admin/v1/register", undefined, { nonce, username: localpart, password, admin, mac });
    return { home, userId: r.user_id, token: r.access_token, deviceId: r.device_id, password, since: undefined, invites: new Set(), joined: new Set(), timeline: new Map(), sync: {} };
}

// ---- sync ------------------------------------------------------------------
async function syncOnce(user, timeoutMs = 2000) {
    const query = `timeout=${timeoutMs}${user.since ? `&since=${enc(user.since)}` : ""}`;
    const r = await api(user.home, "GET", `/_matrix/client/v3/sync?${query}`, user.token);
    if (r.status !== 200) return r;
    const s = r.json;
    user.since = s.next_batch;
    user.sync = s;
    for (const roomId of Object.keys(s.rooms?.invite ?? {})) user.invites.add(roomId);
    for (const [roomId, room] of Object.entries(s.rooms?.join ?? {})) {
        user.joined.add(roomId);
        user.invites.delete(roomId);
        const list = user.timeline.get(roomId) ?? [];
        for (const event of room.timeline?.events ?? []) if (!list.some((e) => e.event_id === event.event_id)) list.push(event);
        user.timeline.set(roomId, list);
    }
    return r;
}
async function syncUntil(user, predicate, timeoutMs = 30_000) {
    const deadline = Date.now() + timeoutMs;
    for (;;) {
        await syncOnce(user);
        if (predicate(user)) return true;
        if (Date.now() > deadline) return false;
    }
}
const bodies = (user, roomId) => (user.timeline.get(roomId) ?? []).filter((e) => e.type === "m.room.message").map((e) => e.content?.body);

// ---- canonical JSON and ed25519 signatures ---------------------------------
function canonical(value) {
    if (Array.isArray(value)) return `[${value.map(canonical).join(",")}]`;
    if (value && typeof value === "object") {
        return `{${Object.keys(value).sort().map((k) => `${JSON.stringify(k)}:${canonical(value[k])}`).join(",")}}`;
    }
    return JSON.stringify(value);
}
const unpadded = (buf) => Buffer.from(buf).toString("base64").replace(/=+$/, "");
function signedJson(object, userId, keyId, privateKey) {
    const { signatures, unsigned, ...rest } = object;
    const signature = unpadded(crypto.sign(null, Buffer.from(canonical(rest)), privateKey));
    return { ...object, signatures: { [userId]: { [`ed25519:${keyId}`]: signature } } };
}
function verifySigned(object, userId, keyId, publicKeyB64) {
    const { signatures, unsigned, ...rest } = object;
    const sig = signatures?.[userId]?.[`ed25519:${keyId}`];
    if (!sig) return false;
    const key = crypto.createPublicKey({ key: { kty: "OKP", crv: "Ed25519", x: Buffer.from(publicKeyB64, "base64").toString("base64url") }, format: "jwk" });
    return crypto.verify(null, Buffer.from(canonical(rest)), key, Buffer.from(sig, "base64"));
}

// ---- Docker helpers --------------------------------------------------------
function compose(...args) {
    return spawnSync("docker", ["compose", "-p", PROJECT, "-f", path.join(DIR, "compose.yml"), ...args], { encoding: "utf8", env: process.env });
}
function psql(home, sql) {
    const r = compose("exec", "-T", home.db, "psql", "-U", "synapse", "-d", "synapse", "-tA", "-F", "\t", "-c", sql);
    if (r.status !== 0) throw new Error(`psql on ${home.db} failed: ${r.stderr}`);
    return r.stdout.trim().split("\n").filter(Boolean).map((line) => line.split("\t"));
}
// The home's own log lines since an ISO timestamp, without colour codes.
function logsSince(home, since) {
    const r = compose("logs", "--no-log-prefix", "--no-color", "--since", since, home.service);
    return (r.stdout ?? "").replace(/\x1b\[[0-9;]*m/g, "").split("\n");
}
// How each implementation words and logs an allowlist refusal.
const REFUSAL = {
    synapse: {
        invite: (server) => new RegExp(`Federation denied with ${server.replaceAll(".", "\\.")}`),
        joinLog: (server) => new RegExp(`Not attempting to make_join from ${server.replaceAll(".", "\\.")} because the homeserver is not on our federation whitelist`),
    },
    tuwunel: {
        invite: (server) => new RegExp(`Federation with ${server.replaceAll(".", "\\.")} is not allowed`),
        joinLog: (server) => new RegExp(`banned room server name: \\S*:${server.replaceAll(".", "\\.")}`),
    },
};
function tlsProbe(home, options) {
    return new Promise((resolve) => {
        const socket = tls.connect({ host: "127.0.0.1", port: home.fedPort, servername: home.name, rejectUnauthorized: false, ...options }, () => {
            const cert = socket.getPeerCertificate();
            resolve({ authorized: socket.authorized, error: socket.authorizationError ?? null, subject: cert.subject?.CN, issuer: cert.issuer?.CN, san: cert.subjectaltname });
            socket.end();
        });
        socket.on("error", (error) => resolve({ authorized: false, error: String(error.code ?? error.message) }));
    });
}

// ---- the proof -------------------------------------------------------------
async function main() {
    console.log(`matrix-local proof, run tag ${TAG}; home A synapse, home B ${HOME_B_KIND}`);
    const ca = fs.readFileSync(path.join(STATE, "ca", "ca.crt"));

    step("TLS on the federation listeners");
    for (const home of [A, B]) {
        const trusted = await tlsProbe(home, { ca });
        check(`${home.label}: federation listener presents a ${home.name} certificate from the harness CA`,
            trusted.authorized && trusted.subject === home.name, trusted);
        const system = await tlsProbe(home, {});
        check(`${home.label}: the same certificate is untrusted by the system CA store`, !system.authorized, system);
    }

    step("Accounts: open registration is off; the harness registers through the shared-secret admin API");
    for (const home of [A, B]) {
        const r = await api(home, "POST", "/_matrix/client/v3/register", undefined, { username: `open${TAG}`, password: crypto.randomBytes(12).toString("hex"), auth: { type: "m.login.dummy" } });
        check(`${home.label}: open registration refused`, r.status === 403, `${r.status} ${short(r.json)}`);
    }
    const alice = await register(A, `alice${TAG}`);
    const bob = await register(B, `bob${TAG}`);
    check("one user registered on each home", alice.userId.endsWith(":home-a.test") && bob.userId.endsWith(":home-b.test"),
        `${alice.userId} device ${alice.deviceId}; ${bob.userId} device ${bob.deviceId}`);
    await syncOnce(alice, 0);
    await syncOnce(bob, 0);

    step("Invite over federation, and nothing before acceptance");
    const room = await must(A, "POST", "/_matrix/client/v3/createRoom", alice.token, { preset: "private_chat", invite: [bob.userId], name: `harness ${TAG}` });
    const roomId = room.room_id;
    const invited = await syncUntil(bob, (u) => u.invites.has(roomId), 30_000);
    check("B receives the invite over federation", invited, `room ${roomId} in B's rooms.invite: ${invited}`);
    const bobMember = await api(A, "GET", `/_matrix/client/v3/rooms/${enc(roomId)}/state/m.room.member/${enc(bob.userId)}`, alice.token);
    check("B is invited, not joined, before accepting", bobMember.json.membership === "invite" && !bob.joined.has(roomId),
        `A's member state for B: ${bobMember.json.membership}; B's rooms.join has the room: ${bob.joined.has(roomId)}`);
    const early = await api(B, "PUT", `/_matrix/client/v3/rooms/${enc(roomId)}/send/m.room.message/early${TAG}`, bob.token, { msgtype: "m.text", body: `early ${TAG} before accepting` });
    check("B cannot send before accepting", early.status >= 400 && !early.json.event_id, `${early.status} ${short(early.json)}`);
    if (early.status !== 403) console.log(`NOTE  ${B.kind} refuses the send with ${early.status}, not 403; the assertion that it never reached home A runs after the join.`);
    const join = await api(B, "POST", `/_matrix/client/v3/join/${enc(roomId)}`, bob.token, {});
    check("B accepts the invite (joins over federation)", join.status === 200, `${join.status} ${short(join.json)}`);
    const joinedSeen = await syncUntil(alice, () => true, 0).then(async () => {
        for (let i = 0; i < 30; i++) {
            const m = await api(A, "GET", `/_matrix/client/v3/rooms/${enc(roomId)}/state/m.room.member/${enc(bob.userId)}`, alice.token);
            if (m.json.membership === "join") return true;
            await sleep(500);
        }
        return false;
    });
    check("A sees B joined", joinedSeen, `membership on home A: ${joinedSeen ? "join" : "not join"}`);
    await syncOnce(alice, 0);
    const leaked = bodies(alice, roomId).filter((b) => b?.startsWith(`early ${TAG}`));
    check("nothing B tried to send before accepting reached home A", leaked.length === 0, `A's timeline: ${short(bodies(alice, roomId))}`);

    step("Messages both ways, received through /sync in order");
    const sent = [];
    const send = async (user, label) => {
        const body = `${label} ${TAG} plaintext harness message`;
        await must(user.home, "PUT", `/_matrix/client/v3/rooms/${enc(roomId)}/send/m.room.message/${label}${TAG}`, user.token, { msgtype: "m.text", body });
        sent.push(body);
        return body;
    };
    const a1 = await send(alice, "a1");
    const gotA1 = await syncUntil(bob, (u) => bodies(u, roomId).includes(a1));
    check("B receives A's message over federation", gotA1, `B's timeline: ${short(bodies(bob, roomId))}`);
    const b1 = await send(bob, "b1");
    const gotB1 = await syncUntil(alice, (u) => bodies(u, roomId).includes(b1));
    check("A receives B's message over federation", gotB1, `A's timeline: ${short(bodies(alice, roomId))}`);
    await syncUntil(bob, (u) => bodies(u, roomId).includes(b1));
    for (const user of [alice, bob]) {
        const order = bodies(user, roomId).filter((b) => b === a1 || b === b1);
        check(`${user.home.label}: messages in send order`, order.join("|") === [a1, b1].join("|"), order);
    }

    step("Unknown key algorithms: stored, counted, served and claimed over federation");
    const deviceKey = crypto.generateKeyPairSync("ed25519");
    const edPub = unpadded(Buffer.from(deviceKey.publicKey.export({ format: "jwk" }).x, "base64url"));
    const curvePub = unpadded(Buffer.from(crypto.generateKeyPairSync("x25519").publicKey.export({ format: "jwk" }).x, "base64url"));
    const deviceKeys = signedJson({
        user_id: bob.userId,
        device_id: bob.deviceId,
        algorithms: DEVICE_ALGS,
        keys: { [`ed25519:${bob.deviceId}`]: edPub, [`curve25519:${bob.deviceId}`]: curvePub },
    }, bob.userId, bob.deviceId, deviceKey.privateKey);
    // A dummy, signed-key-shaped value: 1184 bytes, the size of an ML-KEM-768
    // encapsulation key. The servers must not care what is inside.
    const dummyKey = (fallback) => signedJson({ key: unpadded(crypto.randomBytes(1184)), ...(fallback ? { fallback: true } : {}) }, bob.userId, bob.deviceId, deviceKey.privateKey);
    const otks = { [`${OTK_ALG}:AAAAAQ`]: dummyKey(false), [`${OTK_ALG}:AAAAAg`]: dummyKey(false) };
    const fallbackId = `${OTK_ALG}:AAAAAw`;
    const fallbackKeys = { [fallbackId]: dummyKey(true) };
    const upload = await api(B, "POST", "/_matrix/client/v3/keys/upload", bob.token, { device_keys: deviceKeys, one_time_keys: otks, fallback_keys: fallbackKeys });
    check(`B uploads two ${OTK_ALG} one-time keys and the server counts them`, upload.status === 200 && upload.json.one_time_key_counts?.[OTK_ALG] === 2,
        `${upload.status} one_time_key_counts=${short(upload.json.one_time_key_counts ?? upload.json)}`);
    await syncUntil(bob, (u) => (u.sync.device_unused_fallback_key_types ?? []).includes(OTK_ALG), 10_000);
    check(`B's /sync counts the ${OTK_ALG} keys and lists the ${OTK_ALG} fallback key as unused`,
        bob.sync.device_one_time_keys_count?.[OTK_ALG] === 2 && (bob.sync.device_unused_fallback_key_types ?? []).includes(OTK_ALG),
        `device_one_time_keys_count=${short(bob.sync.device_one_time_keys_count)} device_unused_fallback_key_types=${short(bob.sync.device_unused_fallback_key_types)}`);

    const query = await api(A, "POST", "/_matrix/client/v3/keys/query", alice.token, { device_keys: { [bob.userId]: [] }, timeout: 10_000 });
    const served = query.json.device_keys?.[bob.userId]?.[bob.deviceId];
    const { unsigned: _u, ...servedSigned } = served ?? {};
    check("A's /keys/query returns B's device over federation with the custom algorithm list, signature intact",
        served && canonical(served.algorithms) === canonical(DEVICE_ALGS) && verifySigned(servedSigned, bob.userId, bob.deviceId, edPub) && canonical(servedSigned) === canonical(deviceKeys),
        `algorithms=${short(served?.algorithms)} failures=${short(query.json.failures)} byte-identical=${canonical(servedSigned) === canonical(deviceKeys)}`);
    if (Object.keys(query.json.failures ?? {}).length > 0) {
        console.log(`NOTE  /keys/query also reported failures=${short(query.json.failures)}. Synapse 1.167 records this when its device-list resync for B (triggered by B's key upload) finishes while the query runs: the resync returns the cached device map, the query handler reads its "devices" key, and the KeyError lands in failures. The handler then queries B directly, which is why the device above is complete. Upstream bug, not a refusal of the custom algorithms.`);
    }

    const claimed = [];
    for (let i = 1; i <= 3; i++) {
        const claim = await api(A, "POST", "/_matrix/client/v3/keys/claim", alice.token, { one_time_keys: { [bob.userId]: { [bob.deviceId]: OTK_ALG } }, timeout: 10_000 });
        const entries = Object.entries(claim.json.one_time_keys?.[bob.userId]?.[bob.deviceId] ?? {});
        const [keyId, value] = entries[0] ?? [];
        const original = otks[keyId] ?? fallbackKeys[keyId];
        const valid = Boolean(value && original && canonical(value) === canonical(original) && verifySigned(value, bob.userId, bob.deviceId, edPub));
        claimed.push(keyId);
        if (i <= 2) {
            check(`A claims ${OTK_ALG} one-time key ${i}/2 from B over federation`, entries.length === 1 && keyId in otks && valid,
                `${claim.status} key id ${keyId}; identical to the upload and signature valid: ${valid}; failures=${short(claim.json.failures)}`);
        } else {
            check(`with the one-time keys used up, A's claim returns B's ${OTK_ALG} fallback key`, keyId === fallbackId && value?.fallback === true && valid,
                `${claim.status} key id ${keyId}; fallback=${value?.fallback}; identical and valid: ${valid}`);
        }
    }
    check("no one-time key was handed out twice", new Set(claimed).size === claimed.length, claimed);
    const counts = await api(B, "POST", "/_matrix/client/v3/keys/upload", bob.token, {});
    check(`B's ${OTK_ALG} one-time key count is back to zero`, (counts.json.one_time_key_counts?.[OTK_ALG] ?? 0) === 0, `one_time_key_counts=${short(counts.json.one_time_key_counts)}`);
    await syncUntil(bob, (u) => !(u.sync.device_unused_fallback_key_types ?? [OTK_ALG]).includes(OTK_ALG), 10_000);
    check(`B's /sync no longer lists the claimed ${OTK_ALG} fallback key as unused`, !(bob.sync.device_unused_fallback_key_types ?? [OTK_ALG]).includes(OTK_ALG),
        `device_unused_fallback_key_types=${short(bob.sync.device_unused_fallback_key_types)}`);

    step("Home B goes down; A keeps sending; B catches up in order after it restarts");
    const stop = compose("stop", "--timeout", "10", B.service);
    const down = await api(B, "GET", "/health");
    check("home B is stopped", stop.status === 0 && down.status === 0, `docker compose stop exit ${stop.status}; B's client API: ${short(down.json)}`);
    const a2 = await send(alice, "a2");
    const a3 = await send(alice, "a3");
    const a4 = await send(alice, "a4");
    const offline = [a2, a3, a4];
    await sleep(1000); // let A attempt delivery to the stopped home and back off
    const restartedAt = Date.now();
    const start = compose("up", "--detach", "--wait", "--wait-timeout", "120", B.service);
    check("home B restarts healthy", start.status === 0, `docker compose up --wait exit ${start.status} after ${((Date.now() - restartedAt) / 1000).toFixed(1)}s`);
    const healthyAt = Date.now();
    const caughtUp = await syncUntil(bob, (u) => offline.every((b) => bodies(u, roomId).includes(b)), 120_000);
    const bobOrder = bodies(bob, roomId).filter((b) => sent.includes(b));
    check("B receives the messages sent while it was down", caughtUp,
        `${((Date.now() - healthyAt) / 1000).toFixed(1)}s after B was healthy; B's timeline: ${short(bobOrder)}`);
    const history = await api(B, "GET", `/_matrix/client/v3/rooms/${enc(roomId)}/messages?dir=b&limit=50`, bob.token);
    const historyOrder = (history.json.chunk ?? []).filter((e) => e.type === "m.room.message").map((e) => e.content.body).reverse();
    check("B's /sync and /messages both show all messages in send order",
        bobOrder.join("|") === sent.join("|") && historyOrder.join("|") === sent.join("|"),
        `sent=${short(sent.map((b) => b.split(" ")[0]))} sync=${short(bobOrder.map((b) => b.split(" ")[0]))} messages=${short(historyOrder.map((b) => b.split(" ")[0]))}`);

    step(`A third server (${THIRD}) is not on either allowlist`);
    for (const [home, user] of [[A, alice], [B, bob]]) {
        const words = REFUSAL[home.kind];
        const invite = await api(home, "POST", `/_matrix/client/v3/rooms/${enc(roomId)}/invite`, user.token, { user_id: `@carol${TAG}:${THIRD}` });
        check(`${home.label}: inviting @carol:${THIRD} is refused by the allowlist`, invite.status === 403 && words.invite(THIRD).test(invite.json.error ?? ""),
            `${invite.status} ${short(invite.json)}`);
        // A refused join can reach the client as a 502 (Synapse) or as a
        // "banned room" (Tuwunel), which alone cannot tell "refused" from
        // "unreachable"; the home's log says which.
        const since = new Date(Date.now() - 1000).toISOString();
        const remoteRoom = `!lobby${TAG}:${THIRD}`;
        const joinThird = await api(home, "POST", `/_matrix/client/v3/join/${enc(remoteRoom)}?server_name=${THIRD}`, user.token, {});
        const reason = logsSince(home, since).find((line) => words.joinLog(THIRD).test(line));
        check(`${home.label}: joining a room through ${THIRD} is refused by the allowlist`, joinThird.status >= 400 && Boolean(reason),
            `${joinThird.status} ${short(joinThird.json)}; ${home.service} log: ${reason ? short(reason.replace(/^\S+\s+/, ""), 300) : "no allowlist refusal logged"}`);
    }

    step("Server-side constraints");
    for (const [home, user, other] of [[B, bob, A], [A, alice, B]]) {
        const since = new Date(Date.now() - 1000).toISOString();
        const remote = await api(home, "GET", `/_matrix/client/v3/publicRooms?server=${other.name}&limit=100`, user.token);
        // Tuwunel reports the other home's 403 to its client as a 502; the
        // refusing Synapse's log shows the 403 it sent.
        const refusal = other.kind === "synapse" ? logsSince(other, since).find((line) => line.includes("/_matrix/federation/v1/publicRooms") && line.includes("403")) : undefined;
        check(`${other.label}'s public room directory is not served over federation (asked from ${home.label})`,
            remote.status >= 400 && !remote.json.chunk && (remote.status === 403 || Boolean(refusal)),
            `${remote.status} ${short(remote.json)}${refusal ? `; ${other.service} log: ${short(refusal.replace(/^\S+ \S+ /, ""), 300)}` : ""}`);
    }
    for (const [home, user] of [[A, alice], [B, bob]]) {
        const preview = await api(home, "GET", `/_matrix/client/v1/media/preview_url?url=${enc("https://example.org/")}`, user.token);
        check(`${home.label}: URL previews are off`, preview.status !== 200, `${preview.status} ${short(preview.json)}`);
    }
    await api(A, "PUT", `/_matrix/client/v3/presence/${enc(alice.userId)}/status`, alice.token, { presence: "online", status_msg: "here" });
    const presence = await api(B, "GET", `/_matrix/client/v3/presence/${enc(alice.userId)}/status`, bob.token);
    const presenceEvents = [alice, bob].flatMap((u) => u.sync.presence?.events ?? []);
    check("presence is off: A's 'online' never reaches B", presence.json.presence !== "online" && presenceEvents.length === 0,
        `B asks for A's presence: ${presence.status} ${short(presence.json)}; presence events in /sync: ${presenceEvents.length}`);
    const backup = await api(A, "POST", "/_matrix/client/v3/room_keys/version", alice.token, { algorithm: "m.megolm_backup.v1.curve25519-aes-sha2", auth_data: { public_key: unpadded(crypto.randomBytes(32)) } });
    console.log(`NOTE  server-side key backup cannot be switched off on a stock homeserver: creating a backup version returned ${backup.status} ${short(backup.json)}; clients must refuse key backup themselves (README).`);

    step("Where each home stores event content");
    if (!/^![A-Za-z0-9._~+/=-]+(:[a-z0-9.-]+)?$/.test(roomId)) throw new Error(`unexpected room id ${roomId}`);
    for (const home of [A, B]) {
        if (home.kind !== "synapse") {
            console.log(`SKIP  ${home.label} runs ${home.kind}; its RocksDB store has no SQL inspection hook (see README)`);
            continue;
        }
        const rows = psql(home, `select e.stream_ordering, e.sender, j.json::jsonb #>> '{content,body}' from events e join event_json j using (event_id) where e.room_id = '${roomId}' and e.type = 'm.room.message' order by e.stream_ordering`);
        for (const [ordering, sender, body] of rows) console.log(`      ${home.db} events/event_json #${ordering} ${sender}: ${body}`);
        const stored = rows.map((r) => r[2]);
        check(`${home.label}: the inspection query finds the plaintext test messages in ${home.db} (event_json.json)`,
            sent.every((b) => stored.includes(b)), `${stored.length} m.room.message rows; all ${sent.length} sent bodies present in plaintext: ${sent.every((b) => stored.includes(b))}`);
    }

    await signinProof({ A, B, STATE, TAG, check, step, finding, api, must, short, enc, sleep, register, signedJson, unpadded, psql });
}

try {
    await main();
} catch (error) {
    check("proof ran to completion", false, error.stack ?? String(error));
}
const failed = results.filter((r) => !r.ok);
console.log(`\n${failed.length === 0 ? "PASS" : "FAIL"}: ${results.length - failed.length}/${results.length} assertions passed in ${((Date.now() - started) / 1000).toFixed(1)}s`);
for (const r of failed) console.log(`  failed: ${r.name}`);
if (findings.length > 0) {
    console.log(`\n${findings.length} findings (behaviour recorded, not failures):`);
    for (const text of findings) console.log(`  - ${text}`);
}
process.exit(failed.length === 0 ? 0 : 1);
