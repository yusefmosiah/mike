// A homeserver in memory, just enough of one for two machines of the built
// binding to set up hybrid sessions and talk in a room, and a client that
// drives a machine against it. Plain ES module with no Node imports: the
// Node suite (binding.test.mjs) and the browser page (browser.html) both use
// it. The wire shapes are the client-server API's (as in
// infra/matrix-local/proof.mjs): /keys/upload, /keys/query, /keys/claim,
// /sendToDevice, the signature and signing-key uploads, and a sync's
// to-device events, key counts and unused fallback key types.

/** The homeserver's whole state, as plain JSON (so a page can keep it across a reload). */
export function newHomeserverState() {
    return {
        devices: {}, // user -> device -> signed device keys
        oneTimeKeys: {}, // user -> device -> key id -> key
        fallbackKeys: {}, // user -> device -> algorithm -> { id, key, used }
        master: {},
        selfSigning: {},
        userSigning: {},
        inbox: {}, // user -> device -> [to-device event]
        claims: [], // "<claimer> <algorithm> one-time|fallback", in order
    };
}

const at = (object, ...keys) => keys.reduce((o, k) => (o[k] ??= {}), object);

function mergeSignatures(object, signatures) {
    for (const [user, sigs] of Object.entries(signatures ?? {})) Object.assign(at(object, "signatures", user), sigs);
}

export class Homeserver {
    constructor(state = newHomeserverState()) {
        this.state = state;
    }

    /** The answer to one of a machine's outgoing requests, as the server would give it. */
    handle(RequestType, user, device, request) {
        const s = this.state;
        const body = JSON.parse(request.body);
        switch (request.type) {
            case RequestType.KeysUpload: {
                if (body.device_keys) at(s.devices, user)[device] = body.device_keys;
                Object.assign(at(s.oneTimeKeys, user, device), body.one_time_keys ?? {});
                for (const [id, key] of Object.entries(body.fallback_keys ?? {})) {
                    at(s.fallbackKeys, user, device)[id.split(":")[0]] = { id, key, used: false };
                }
                return { one_time_key_counts: this.counts(user, device) };
            }
            case RequestType.KeysQuery: {
                const answer = { device_keys: {}, master_keys: {}, self_signing_keys: {}, user_signing_keys: {}, failures: {} };
                for (const u of Object.keys(body.device_keys)) {
                    answer.device_keys[u] = s.devices[u] ?? {};
                    if (s.master[u]) answer.master_keys[u] = s.master[u];
                    if (s.selfSigning[u]) answer.self_signing_keys[u] = s.selfSigning[u];
                    if (u === user && s.userSigning[u]) answer.user_signing_keys[u] = s.userSigning[u];
                }
                return answer;
            }
            case RequestType.KeysClaim: {
                const answer = { one_time_keys: {}, failures: {} };
                for (const [u, devices] of Object.entries(body.one_time_keys)) {
                    for (const [d, algorithm] of Object.entries(devices)) {
                        const pool = s.oneTimeKeys[u]?.[d] ?? {};
                        const id = Object.keys(pool).find((k) => k.startsWith(`${algorithm}:`));
                        if (id) {
                            at(answer.one_time_keys, u, d)[id] = pool[id];
                            delete pool[id];
                            s.claims.push(`${user} ${algorithm} one-time`);
                            continue;
                        }
                        const fallback = s.fallbackKeys[u]?.[d]?.[algorithm];
                        if (fallback) {
                            at(answer.one_time_keys, u, d)[fallback.id] = fallback.key;
                            fallback.used = true;
                            s.claims.push(`${user} ${algorithm} fallback`);
                        }
                    }
                }
                return answer;
            }
            case RequestType.ToDevice: {
                for (const [u, devices] of Object.entries(body.messages)) {
                    for (const [d, content] of Object.entries(devices)) {
                        const targets = d === "*" ? Object.keys(s.devices[u] ?? {}) : [d];
                        for (const t of targets) {
                            (at(s.inbox, u)[t] ??= []).push({ sender: user, type: request.event_type, content });
                        }
                    }
                }
                return {};
            }
            case RequestType.SignatureUpload: {
                for (const [u, objects] of Object.entries(body)) {
                    for (const [keyId, object] of Object.entries(objects)) {
                        if (s.devices[u]?.[keyId]) mergeSignatures(s.devices[u][keyId], object.signatures);
                        else if (s.master[u]) mergeSignatures(s.master[u], object.signatures);
                    }
                }
                return { failures: {} };
            }
            case RequestType.RoomMessage:
            case RequestType.KeysBackup:
                return {};
        }
        throw new Error(`the fake homeserver has no answer for request type ${request.type}`);
    }

    /** The one-time key counts by algorithm, as /keys/upload and /sync report them. */
    counts(user, device) {
        const counts = {};
        for (const id of Object.keys(this.state.oneTimeKeys[user]?.[device] ?? {})) {
            const algorithm = id.split(":")[0];
            counts[algorithm] = (counts[algorithm] ?? 0) + 1;
        }
        return counts;
    }

    /** The fallback key algorithms not handed out yet, as /sync reports them. */
    unusedFallbacks(user, device) {
        return Object.entries(this.state.fallbackKeys[user]?.[device] ?? {})
            .filter(([, f]) => !f.used)
            .map(([algorithm]) => algorithm);
    }

    /** Takes the device's to-device events, as one sync delivers them. */
    takeInbox(user, device) {
        const events = this.state.inbox[user]?.[device] ?? [];
        if (this.state.inbox[user]) this.state.inbox[user][device] = [];
        return events;
    }

    /** Puts an event in a device's inbox (for refusal tests). */
    deliver(user, device, event) {
        (at(this.state.inbox, user)[device] ??= []).push(event);
    }
}

/** One machine of the binding, driven against the homeserver. */
export class Client {
    constructor(binding, homeserver, user, device, machine) {
        this.b = binding;
        this.hs = homeserver;
        this.user = user;
        this.device = device;
        this.m = machine;
    }

    /** Opens a machine: in memory, or on an IndexedDB store with a passphrase. */
    static async open(binding, homeserver, user, device, store = {}) {
        const { OlmMachine, UserId, DeviceId } = binding;
        const machine = await OlmMachine.initialize(new UserId(user), new DeviceId(device), store.name, store.passphrase);
        return new Client(binding, homeserver, user, device, machine);
    }

    userId(user = this.user) {
        return new this.b.UserId(user);
    }

    /** Sends one request to the homeserver and hands the machine the answer. */
    async send(request) {
        const response = this.hs.handle(this.b.RequestType, this.user, this.device, request);
        if (request.id) await this.m.markRequestAsSent(request.id, request.type, JSON.stringify(response));
        return response;
    }

    /** Sends every outgoing request until there are none (bounded). */
    async pump() {
        for (let i = 0; i < 20; i++) {
            const requests = await this.m.outgoingRequests();
            if (!requests.length) return;
            for (const r of requests) await this.send(r);
        }
        throw new Error("outgoing requests did not settle");
    }

    /** Sets up cross-signing (our identity verified: we hold its keys) and signs this device. */
    async crossSign() {
        const { RequestType } = this.b;
        const b = await this.m.bootstrapCrossSigning(true);
        if (b.uploadKeysRequest) await this.send(b.uploadKeysRequest);
        const keys = JSON.parse(b.uploadSigningKeysRequest.body);
        this.hs.state.master[this.user] = keys.master_key;
        this.hs.state.selfSigning[this.user] = keys.self_signing_key;
        this.hs.state.userSigning[this.user] = keys.user_signing_key;
        this.hs.handle(RequestType, this.user, this.device, b.uploadSignaturesRequest);
    }

    /** One sync: the device's to-device events, key counts and unused fallback types. */
    async sync(changed = []) {
        const { DeviceLists } = this.b;
        const events = this.hs.takeInbox(this.user, this.device);
        const counts = new Map(Object.entries(this.hs.counts(this.user, this.device)));
        const unused = new Set(this.hs.unusedFallbacks(this.user, this.device));
        const lists = new DeviceLists(changed.map((u) => this.userId(u)), []);
        return this.m.receiveSyncChanges(JSON.stringify(events), lists, counts, unused);
    }

    /** `getMissingSessions` until it returns nothing (open item 21); the rounds it took. */
    async claimSessions(users) {
        let rounds = 0;
        for (;;) {
            const request = await this.m.getMissingSessions(users.map((u) => this.userId(u)));
            if (!request) return rounds;
            rounds += 1;
            if (rounds > 5) throw new Error("getMissingSessions did not settle");
            await this.send(request);
        }
    }

    /** Claims, shares the room key under the hybrid room algorithm and sends the share. */
    async share(roomId, users, settings = this.hybridSettings()) {
        const rounds = await this.claimSessions(users);
        const requests = await this.m.shareRoomKey(new this.b.RoomId(roomId), users.map((u) => this.userId(u)), settings);
        for (const r of requests) await this.send(r);
        return { rounds, requests: requests.length };
    }

    hybridSettings() {
        const settings = new this.b.EncryptionSettings();
        settings.algorithm = this.b.hybridEncryptionAlgorithm();
        return settings;
    }

    /** A room event as a sync would carry it, encrypted with the checked call. */
    async encrypt(roomId, body, eventId) {
        const content = await this.b.encryptRoomEventChecked(this.m, roomId, "m.room.message", JSON.stringify({ msgtype: "m.text", body }));
        return { type: "m.room.encrypted", event_id: eventId, sender: this.user, origin_server_ts: 1_800_000_000_000, room_id: roomId, content: JSON.parse(content) };
    }

    /**
     * Decrypts a room event with the checked call, which also reports the
     * algorithm (always the hybrid room algorithm, or it rejects); resolves
     * to the plaintext body and sender device.
     */
    async decrypt(roomId, event) {
        const { DecryptionSettings, TrustRequirement } = this.b;
        const r = await this.b.decryptRoomEventChecked(this.m, JSON.stringify(event), roomId, new DecryptionSettings(TrustRequirement.Untrusted));
        if (r.algorithm !== this.b.hybridRoomAlgorithm()) throw new Error(`decrypted under ${r.algorithm}`);
        return { body: JSON.parse(r.decrypted.event).content.body, senderDevice: r.decrypted.senderDevice?.toString() };
    }
}

/**
 * Two machines that can talk: keys and hybrid prekeys uploaded, cross-signing
 * set up and each device signed by its owner, and each machine knowing the
 * other's identity and device from a key query (the trust rule: our identity
 * verified, the other's pinned at first sight, devices signed by their owners).
 */
export async function pair(binding, homeserver, a, b, stores = {}) {
    const A = await Client.open(binding, homeserver, a.user, a.device, stores.a);
    const B = await Client.open(binding, homeserver, b.user, b.device, stores.b);
    for (const c of [A, B]) await c.pump();
    for (const c of [A, B]) await c.crossSign();
    for (const c of [A, B]) {
        await c.m.updateTrackedUsers([c.userId(a.user), c.userId(b.user)]);
        await c.pump();
    }
    return { A, B };
}

/** The keys of a plain object, sorted (for shape checks). */
export const keysOf = (o) => Object.keys(o).sort();
