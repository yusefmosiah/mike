// Opt-in: the chat identity bridge against the real two-home harness
// (infra/matrix-local, Synapse 1.167 on both homes). Run it with
// `npm run test:matrix --prefix backend`, which brings the harness up with its
// own scripts, sets MATRIX_HARNESS_STATE and the ports, runs this file and
// always takes the harness down. Skipped in every other run.
//
// The routes, service, provisioning, token minting and homeserver client are
// the real ones; the account table is the in-memory store (the real table is
// covered by matrixIdentity.stack.test.ts) and sign-in is the test stub.
import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { afterAll, beforeAll, describe, expect, it, vi } from "vitest";
import request from "supertest";
import type { AccountStore } from "../../modules/matrix-identity/matrixIdentity.store";

const state = vi.hoisted(() => ({
  store: undefined as AccountStore | undefined,
  db: {} as unknown,
  notices: [] as string[],
  jobs: [] as Array<{ kind: string; payload: Record<string, unknown>; runAt?: string }>,
}));
vi.mock("../../lib/db", () => ({ createDb: () => state.db }));
// The reset's deadline job is recorded here; the test runs it itself.
vi.mock("../../lib/dbq/enqueue", () => ({
  enqueueDbJob: async (_db: unknown, input: { kind: string; payload: Record<string, unknown>; runAt?: string }) => {
    state.jobs.push(input);
    return { id: `job-${state.jobs.length}`, deduped: false };
  },
}));
vi.mock("../../modules/matrix-identity/matrixIdentity.store", async (importOriginal) => ({
  ...(await importOriginal<object>()),
  dbAccountStore: () => state.store,
}));
// The reset's email notice: no sender is wired in the repository yet; here one that records.
vi.mock("../../modules/matrix-identity/matrixIdentity.notice", async (importOriginal) => ({
  ...(await importOriginal<object>()),
  resetNoticeSender: () => ({
    configured: true,
    async send(notice: { userId: string }) {
      state.notices.push(notice.userId);
      return true;
    },
  }),
}));
// The recent-sign-in check reads a GoTrue token; sign-in here is the test stub.
vi.mock("../../middleware/recentSignIn", () => ({
  requireRecentSignIn: () => (_req: unknown, _res: unknown, next: () => void) => next(),
}));
vi.mock("../../middleware/auth", () => ({
  requireAuth: (
    req: { get(name: string): string | undefined },
    res: { locals: Record<string, unknown>; status(code: number): { json(body: unknown): void } },
    next: () => void,
  ) => {
    const user = req.get("x-test-user");
    if (!user) return void res.status(401).json({ detail: "Invalid or expired session" });
    res.locals.userId = user;
    res.locals.userEmail = `${user}@test.local`;
    next();
  },
  requireMfaIfEnrolled: (_req: unknown, _res: unknown, next: () => void) => next(),
}));

import { app } from "../../app";
import { memoryAccountStore } from "../../modules/matrix-identity/__tests__/fakes";
import { tablesDb } from "../../modules/matrix-identity/__tests__/bridge";
import { closeDueIdentityReset, closeMatrixAccountsForUser } from "../../modules/matrix-identity/matrixIdentity.service";
import type { Db } from "../../lib/db";
import { createHomeserverAdmin, registrationMac } from "../../modules/matrix-identity/matrixIdentity.homeserver";
import { openReauthSecret, sealReauthSecret } from "../../modules/matrix-identity/matrixIdentity.secrets";
import { newPersonLocalpart, type MatrixAccountRow } from "../../modules/matrix-identity/matrixIdentity.shared";
import { mintLoginToken } from "../../modules/matrix-identity/matrixIdentity.tokens";

const STATE = process.env.MATRIX_HARNESS_STATE ?? "";
const HOME_A = process.env.MATRIX_HARNESS_HOME_A_URL ?? "";
const HOME_B = process.env.MATRIX_HARNESS_HOME_B_URL ?? "";
const configured = Boolean(STATE && HOME_A && HOME_B);
const maybeDescribe = configured ? describe : describe.skip;
const SERVER = "home-a.test";
const ENCRYPTION_SECRET = crypto.randomBytes(32).toString("hex");

type Json = Record<string, any>;
async function api(base: string, method: string, route: string, token?: string, body?: unknown): Promise<{ status: number; json: Json }> {
  const response = await fetch(`${base}${route}`, {
    method,
    headers: { "content-type": "application/json", ...(token ? { authorization: `Bearer ${token}` } : {}) },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  return { status: response.status, json: (await response.json().catch(() => ({}))) as Json };
}

function canonical(value: unknown): string {
  if (Array.isArray(value)) return `[${value.map(canonical).join(",")}]`;
  if (value && typeof value === "object") {
    return `{${Object.keys(value)
      .sort()
      .map((k) => `${JSON.stringify(k)}:${canonical((value as Json)[k])}`)
      .join(",")}}`;
  }
  return JSON.stringify(value);
}
const unpadded = (buf: Buffer) => buf.toString("base64").replace(/=+$/, "");
function signed(object: Json, userId: string, keyId: string, key: crypto.KeyObject): Json {
  const { signatures: _s, unsigned: _u, ...rest } = object;
  return { ...object, signatures: { [userId]: { [`ed25519:${keyId}`]: unpadded(crypto.sign(null, Buffer.from(canonical(rest)), key)) } } };
}
const edPair = () => {
  const pair = crypto.generateKeyPairSync("ed25519");
  return { pub: unpadded(Buffer.from(pair.publicKey.export({ format: "jwk" }).x!, "base64url")), priv: pair.privateKey };
};

function deviceKeysFor(userId: string, deviceId: string): Json {
  const ed = edPair();
  const curve = unpadded(Buffer.from(crypto.generateKeyPairSync("x25519").publicKey.export({ format: "jwk" }).x!, "base64url"));
  return {
    ed,
    body: signed(
      {
        user_id: userId,
        device_id: deviceId,
        algorithms: ["x.olm-mlkem768.v3", "x.megolm.v1.aes-sha2.olm-mlkem768"],
        keys: { [`ed25519:${deviceId}`]: ed.pub, [`curve25519:${deviceId}`]: curve },
      },
      userId,
      deviceId,
      ed.priv,
    ),
  };
}

function crossSigningFor(userId: string): Json {
  const m = edPair();
  const sub = (usage: string) => {
    const k = edPair();
    return signed({ user_id: userId, usage: [usage], keys: { [`ed25519:${k.pub}`]: k.pub } }, userId, m.pub, m.priv);
  };
  return {
    master_key: { user_id: userId, usage: ["master"], keys: { [`ed25519:${m.pub}`]: m.pub } },
    self_signing_key: sub("self_signing"),
    user_signing_key: sub("user_signing"),
  };
}

maybeDescribe("chat identity bridge against the local harness", () => {
  let memory: ReturnType<typeof memoryAccountStore>;
  let adminToken = "";
  const sharedSecret = () => fs.readFileSync(path.join(STATE, "home-a", "registration_shared_secret"), "utf8").trim();
  const signingKey = () => crypto.createPrivateKey(fs.readFileSync(path.join(STATE, "login-jwt", "home-a.key")));

  beforeAll(async () => {
    // A dedicated admin service account for the bridge's admin calls (test
    // setup: an operator creates this once). Its token is the admin token.
    const nonce = (await api(HOME_A, "GET", "/_synapse/admin/v1/register")).json.nonce as string;
    const username = `bridgeadmin${crypto.randomBytes(4).toString("hex")}`;
    const password = crypto.randomBytes(16).toString("hex");
    const mac = registrationMac({ sharedSecret: sharedSecret(), nonce, username, password, admin: true });
    const created = await api(HOME_A, "POST", "/_synapse/admin/v1/register", undefined, { nonce, username, password, admin: true, mac });
    expect(created.status).toBe(200);
    adminToken = created.json.access_token;

    vi.stubEnv("MATRIX_IDENTITY_ENABLED", "true");
    vi.stubEnv("MATRIX_SERVER_NAME", SERVER);
    vi.stubEnv("MATRIX_HOMESERVER_URL", HOME_A);
    vi.stubEnv("MATRIX_HOMESERVER_PUBLIC_URL", HOME_A);
    vi.stubEnv("MATRIX_REGISTRATION_SHARED_SECRET", sharedSecret());
    vi.stubEnv("MATRIX_ADMIN_ACCESS_TOKEN", adminToken);
    vi.stubEnv("MATRIX_LOGIN_JWT_PRIVATE_KEY", fs.readFileSync(path.join(STATE, "login-jwt", "home-a.key"), "utf8"));
    // The harness home's configured issuer (gen-secrets.sh).
    vi.stubEnv("MATRIX_LOGIN_JWT_ISSUER", "matrix-local/home-a");
    vi.stubEnv("MATRIX_REAUTH_ENCRYPTION_SECRET", ENCRYPTION_SECRET);
    memory = memoryAccountStore();
    state.store = memory.store;
    state.db = tablesDb({}).db;
  });

  afterAll(() => {
    vi.unstubAllEnvs();
  });

  const session = (user: string) => request(app).post("/matrix/session").set("x-test-user", user);
  const jwtLogin = (base: string, token: string, extra: Json = {}) =>
    api(base, "POST", "/_matrix/client/v3/login", undefined, { type: "org.matrix.login.jwt", token, ...extra });
  const rowOf = (user: string) => memory.rows().find((r) => r.owner_user_id === user)!;

  const person = `person-${crypto.randomUUID()}`;
  let userId = "";
  let device = { id: "", token: "" };

  it("provisions on the first call, and the token signs in to real Synapse as a device that uploads keys", async () => {
    const res = await session(person);
    expect(res.status).toBe(200);
    userId = res.body.user_id;
    expect(userId).toMatch(/^@p[a-z2-7]{20}:home-a\.test$/);

    // The registration device was logged out: the account starts with none.
    const before = await api(HOME_A, "GET", `/_synapse/admin/v2/users/${encodeURIComponent(userId)}/devices`, adminToken);
    expect(before.json.devices).toEqual([]);
    const user = await api(HOME_A, "GET", `/_synapse/admin/v2/users/${encodeURIComponent(userId)}`, adminToken);
    expect(user.json.admin).toBe(false);

    const login = await jwtLogin(res.body.homeserver_base_url, res.body.login_token, { initial_device_display_name: "Web browser" });
    expect(login.status).toBe(200);
    expect(login.json.user_id).toBe(userId);
    device = { id: login.json.device_id, token: login.json.access_token };

    const { ed, body: deviceKeys } = deviceKeysFor(userId, device.id);
    const upload = await api(HOME_A, "POST", "/_matrix/client/v3/keys/upload", device.token, { device_keys: deviceKeys });
    expect(upload.status).toBe(200);
    const query = await api(HOME_A, "POST", "/_matrix/client/v3/keys/query", device.token, { device_keys: { [userId]: [] } });
    expect(query.json.device_keys[userId][device.id].keys[`ed25519:${device.id}`]).toBe(ed.pub);
    const devices = await api(HOME_A, "GET", "/_matrix/client/v3/devices", device.token);
    expect(devices.json.devices.map((d: Json) => d.device_id)).toEqual([device.id]);
  });

  it("re-uses the account on the second call: same user, no new registration, a new device", async () => {
    const before = memory.rows();
    const res = await session(person);
    expect(res.status).toBe(200);
    expect(res.body.user_id).toBe(userId);
    expect(memory.rows()).toEqual(before);
    const login = await jwtLogin(HOME_A, res.body.login_token);
    expect(login.status).toBe(200);
    expect(login.json.user_id).toBe(userId);
    expect(login.json.device_id).not.toBe(device.id);
  });

  it("mints tokens home B refuses", async () => {
    const res = await session(person);
    const refused = await jwtLogin(HOME_B, res.body.login_token);
    expect(refused.status).toBe(403);
    expect(refused.json.access_token).toBeUndefined();
  });

  it("stores the account's real re-authentication password: it authorises an identity replacement", async () => {
    const row = rowOf(person);
    const password = openReauthSecret(ENCRYPTION_SECRET, row, {
      accountId: row.id,
      ownerUserId: row.owner_user_id ?? "",
      serverName: row.server_name,
      localpart: row.localpart,
    });
    expect(password).toEqual(expect.any(String));
    const crossSigning = () => crossSigningFor(userId);
    const first = await api(HOME_A, "POST", "/_matrix/client/v3/keys/device_signing/upload", device.token, crossSigning());
    expect(first.status).toBe(200);
    const replacement = crossSigning();
    const challenge = await api(HOME_A, "POST", "/_matrix/client/v3/keys/device_signing/upload", device.token, replacement);
    expect(challenge.status).toBe(401);
    const auth = { type: "m.login.password", identifier: { type: "m.id.user", user: userId }, password, session: challenge.json.session };
    const replaced = await api(HOME_A, "POST", "/_matrix/client/v3/keys/device_signing/upload", device.token, { ...replacement, auth });
    expect(replaced.status).toBe(200);
  });

  // Seed a provisioning row as if a request had inserted it and died.
  function seedProvisioning(owner: string, localpart: string, password: string, createdAt: Date): MatrixAccountRow {
    const id = crypto.randomUUID();
    const sealed = sealReauthSecret(ENCRYPTION_SECRET, password, { accountId: id, ownerUserId: owner, serverName: SERVER, localpart });
    const row: MatrixAccountRow = {
      id,
      kind: "person",
      owner_user_id: owner,
      server_name: SERVER,
      localpart,
      state: "provisioning",
      ...sealed,
      provisioning_attempts: 1,
      provisioning_lease_until: new Date(Date.now() - 1_000).toISOString(),
      created_at: createdAt.toISOString(),
      updated_at: createdAt.toISOString(),
      provisioned_at: null,
      conflict_detected_at: null,
      deactivation_requested_at: null,
      deactivated_at: null,
      identity_reset_times: [],
      identity_reset_session_ciphertext: null,
      identity_reset_session_iv: null,
      identity_reset_session_tag: null,
      identity_reset_session_close_after: null,
    };
    const seeded = memoryAccountStore([...memory.rows(), row]);
    memory = seeded;
    state.store = seeded.store;
    return row;
  }

  it("recovers a crash between registering and recording, adopting the account it made and removing the stray device", async () => {
    const owner = `crashed-${crypto.randomUUID()}`;
    const localpart = newPersonLocalpart();
    const password = crypto.randomBytes(32).toString("base64url");
    seedProvisioning(owner, localpart, password, new Date(Date.now() - 2_000));
    // The earlier attempt's registration reached the homeserver; its device was never logged out.
    const homeserver = createHomeserverAdmin({ baseUrl: HOME_A, registrationSharedSecret: sharedSecret(), adminAccessToken: adminToken, timeoutMs: 10_000 });
    const registered = await homeserver.registerUser({ localpart, password });
    expect(registered.ok).toBe(true);
    const res = await session(owner);
    expect(res.status).toBe(200);
    expect(res.body.user_id).toBe(`@${localpart}:${SERVER}`);
    expect(rowOf(owner).state).toBe("active");
    // Adoption never keeps the stored password (it cannot be proven to be the account's).
    expect(rowOf(owner).reauth_secret_ciphertext).toBeNull();
    const devices = await api(HOME_A, "GET", `/_synapse/admin/v2/users/${encodeURIComponent(res.body.user_id)}/devices`, adminToken);
    expect(devices.json.devices).toEqual([]);
    expect((await jwtLogin(HOME_A, res.body.login_token)).status).toBe(200);
  });

  // The attack: the row is recorded (its localpart readable in the database)
  // and its registration has not happened yet or was interrupted; someone
  // holding the login signing key signs in by token at that localpart, which
  // makes Synapse create the account (one device, no password).
  async function tokenLoginAfterRow(label: string) {
    const owner = `${label}-${crypto.randomUUID()}`;
    const localpart = newPersonLocalpart();
    seedProvisioning(owner, localpart, crypto.randomBytes(32).toString("base64url"), new Date(Date.now() - 2_000));
    const forged = mintLoginToken({ localpart, serverName: SERVER, issuer: "matrix-local/home-a", signingKey: signingKey() });
    const login = await jwtLogin(HOME_A, forged.token);
    expect(login.status).toBe(200);
    return { owner, userId: login.json.user_id as string, intruder: { id: login.json.device_id as string, token: login.json.access_token as string } };
  }
  const devicesOf = async (id: string) =>
    (await api(HOME_A, "GET", `/_synapse/admin/v2/users/${encodeURIComponent(id)}/devices`, adminToken)).json.devices.map(
      (d: Json) => d.device_id,
    );

  it("refuses a token-login account made after the row that uploaded device keys, and leaves it alone", async () => {
    const { owner, userId: id, intruder } = await tokenLoginAfterRow("keys-after-row");
    expect((await api(HOME_A, "POST", "/_matrix/client/v3/keys/upload", intruder.token, { device_keys: deviceKeysFor(id, intruder.id).body })).status).toBe(200);
    const res = await session(owner);
    expect(res.status).toBe(409);
    expect(res.body.code).toBe("chat_identity_blocked");
    expect(res.body.login_token).toBeUndefined();
    expect(rowOf(owner).state).toBe("conflict");
    expect(await devicesOf(id)).toEqual([intruder.id]);
  });

  it("refuses a token-login account made after the row that published only a cross-signing identity", async () => {
    const { owner, userId: id, intruder } = await tokenLoginAfterRow("xsign-after-row");
    // No device keys: only the cross-signing identity tells this account apart.
    expect((await api(HOME_A, "POST", "/_matrix/client/v3/keys/device_signing/upload", intruder.token, crossSigningFor(id))).status).toBe(200);
    const res = await session(owner);
    expect(res.status).toBe(409);
    expect(rowOf(owner).state).toBe("conflict");
    expect(await devicesOf(id)).toEqual([intruder.id]);
  });

  it("adopts a key-less token-login account made after the row (the documented residual risk), revoking the intruder", async () => {
    const { owner, userId: id, intruder } = await tokenLoginAfterRow("bare-after-row");
    const res = await session(owner);
    expect(res.status).toBe(200);
    expect(res.body.user_id).toBe(id);
    expect(rowOf(owner).state).toBe("active");
    expect(rowOf(owner).reauth_secret_ciphertext).toBeNull();
    // The intruder's device and its token are gone.
    expect(await devicesOf(id)).toEqual([]);
    expect((await api(HOME_A, "GET", "/_matrix/client/v3/account/whoami", intruder.token)).status).toBe(401);
  });

  it("refuses an account at its localpart that token login created before the row, and mints nothing", async () => {
    const owner = `collision-${crypto.randomUUID()}`;
    const localpart = newPersonLocalpart();
    // Synapse creates an account for any unknown subject at token login.
    const early = mintLoginToken({ localpart, serverName: SERVER, issuer: "matrix-local/home-a", signingKey: signingKey() });
    expect((await jwtLogin(HOME_A, early.token)).status).toBe(200);
    seedProvisioning(owner, localpart, crypto.randomBytes(32).toString("base64url"), new Date(Date.now() + 60_000));
    const res = await session(owner);
    expect(res.status).toBe(409);
    expect(res.body.code).toBe("chat_identity_blocked");
    expect(res.body.login_token).toBeUndefined();
    expect(rowOf(owner).state).toBe("conflict");
  });

  it("refuses a server admin account at its localpart even when it is newer than the row", async () => {
    const owner = `admin-collision-${crypto.randomUUID()}`;
    const localpart = newPersonLocalpart();
    seedProvisioning(owner, localpart, "unused", new Date(Date.now() - 60_000));
    const nonce = (await api(HOME_A, "GET", "/_synapse/admin/v1/register")).json.nonce as string;
    const password = "admin-password";
    const mac = registrationMac({ sharedSecret: sharedSecret(), nonce, username: localpart, password, admin: true });
    expect((await api(HOME_A, "POST", "/_synapse/admin/v1/register", undefined, { nonce, username: localpart, password, admin: true, mac })).status).toBe(200);
    const res = await session(owner);
    expect(res.status).toBe(409);
    expect(rowOf(owner).state).toBe("conflict");
  });

  // ── WP4: devices, identity reset, account deletion ─────────────────────

  async function personOnChat(label: string) {
    const owner = `${label}-${crypto.randomUUID()}`;
    const res = await session(owner);
    expect(res.status).toBe(200);
    const login = await jwtLogin(HOME_A, res.body.login_token, { initial_device_display_name: `${label} browser` });
    expect(login.status).toBe(200);
    return { owner, userId: res.body.user_id as string, device: { id: login.json.device_id as string, token: login.json.access_token as string } };
  }
  const as = (owner: string) => ({
    get: (route: string) => request(app).get(route).set("x-test-user", owner),
    post: (route: string, body?: unknown) => request(app).post(route).set("x-test-user", owner).send(body as object),
    del: (route: string) => request(app).delete(route).set("x-test-user", owner),
  });
  const whoami = async (token: string) => (await api(HOME_A, "GET", "/_matrix/client/v3/account/whoami", token)).status;

  it("lists exactly the devices the homeserver has for the caller", async () => {
    const { owner, userId, device } = await personOnChat("devices");
    const second = await jwtLogin(HOME_A, (await session(owner)).body.login_token);
    const listed = await as(owner).get("/matrix/devices");
    expect(listed.status).toBe(200);
    const fromBridge = (listed.body.devices as Json[]).map((d) => d.device_id).sort();
    expect(fromBridge).toEqual((await devicesOf(userId)).sort());
    expect(fromBridge).toEqual([device.id, second.json.device_id].sort());
    expect((listed.body.devices as Json[]).find((d) => d.device_id === device.id)!.display_name).toBe("devices browser");
  });

  it("removing one device revokes its token and leaves the others", async () => {
    const { owner, userId, device } = await personOnChat("remove-one");
    const other = await jwtLogin(HOME_A, (await session(owner)).body.login_token);
    expect((await as(owner).del(`/matrix/devices/${encodeURIComponent(device.id)}`)).status).toBe(204);
    expect(await whoami(device.token)).toBe(401);
    expect(await whoami(other.json.access_token)).toBe(200);
    expect(await devicesOf(userId)).toEqual([other.json.device_id]);
  });

  it("sign out of chat everywhere removes every token-login device and revokes its token", async () => {
    const { owner, userId, device } = await personOnChat("remove-all");
    const other = await jwtLogin(HOME_A, (await session(owner)).body.login_token, { refresh_token: true });
    expect(other.json.refresh_token).toEqual(expect.any(String));
    const res = await as(owner).post("/matrix/devices/remove-all");
    expect(res.status).toBe(200);
    expect(res.body).toEqual({ removed: 2 });
    expect(await whoami(device.token)).toBe(401);
    expect(await whoami(other.json.access_token)).toBe(401);
    expect(await devicesOf(userId)).toEqual([]);
    // The device's refresh token went with it.
    const refreshed = await api(HOME_A, "POST", "/_matrix/client/v3/refresh", undefined, { refresh_token: other.json.refresh_token });
    expect(refreshed.status).toBe(401);
    expect(refreshed.json.access_token).toBeUndefined();
  });

  it("identity reset: the client replaces its master key ONLY with the bridge completing the password stage", async () => {
    const { owner, userId, device } = await personOnChat("reset");
    expect((await api(HOME_A, "POST", "/_matrix/client/v3/keys/device_signing/upload", device.token, crossSigningFor(userId))).status).toBe(200);
    // Every device lost: a new browser signs in.
    expect((await as(owner).post("/matrix/devices/remove-all")).status).toBe(200);
    const fresh = await jwtLogin(HOME_A, (await session(owner)).body.login_token);
    const token = fresh.json.access_token as string;
    const replacement = crossSigningFor(userId);
    const upload = (body: Json) => api(HOME_A, "POST", "/_matrix/client/v3/keys/device_signing/upload", token, body);
    const challenge = await upload(replacement);
    expect(challenge.status).toBe(401);
    const sessionId = challenge.json.session as string;
    // Without the bridge the session does not authorise anything.
    expect((await upload({ ...replacement, auth: { session: sessionId } })).status).toBe(401);
    // The bridge completes the stage server-to-server; the browser never sees the password.
    const authorised = await as(owner).post("/matrix/identity-reset", { session: sessionId });
    expect(authorised.status).toBe(200);
    expect(authorised.body).toEqual({ status: "authorized" });
    expect(JSON.stringify(authorised.body)).not.toMatch(/password/i);
    expect(state.notices).toContain(owner);
    const done = await upload({ ...replacement, auth: { session: sessionId } });
    expect(done.status).toBe(200);
    const query = await api(HOME_A, "POST", "/_matrix/client/v3/keys/query", token, { device_keys: { [userId]: [] } });
    expect(query.json.master_keys[userId].keys).toEqual(replacement.master_key.keys);
  });

  /** A person whose every device is lost, signed in again on a new browser, with a published identity. */
  async function resetReady(label: string) {
    const { owner, userId, device } = await personOnChat(label);
    expect((await api(HOME_A, "POST", "/_matrix/client/v3/keys/device_signing/upload", device.token, crossSigningFor(userId))).status).toBe(200);
    expect((await as(owner).post("/matrix/devices/remove-all")).status).toBe(200);
    const fresh = await jwtLogin(HOME_A, (await session(owner)).body.login_token);
    const token = fresh.json.access_token as string;
    const upload = (body: Json, as: string = token) => api(HOME_A, "POST", "/_matrix/client/v3/keys/device_signing/upload", as, body);
    const masterKeys = async () =>
      (await api(HOME_A, "POST", "/_matrix/client/v3/keys/query", token, { device_keys: { [userId]: [] } })).json.master_keys[userId].keys;
    const challenge = async () => {
      const opened = await upload(crossSigningFor(userId));
      expect(opened.status).toBe(401);
      return opened.json.session as string;
    };
    return { owner, userId, token, upload, masterKeys, challenge };
  }

  it("identity reset: once finished, the session is closed for the person, with any keys, and for everyone else; a new reset still works", async () => {
    const p = await resetReady("reset-close");
    const s1 = await p.challenge();
    expect((await as(p.owner).post("/matrix/identity-reset", { session: s1 })).status).toBe(200);
    const first = crossSigningFor(p.userId);
    expect((await p.upload({ ...first, auth: { session: s1 } })).status).toBe(200);
    // The window that remains until the session is closed: Synapse accepts the
    // completed session again, with other keys (the reviewers' probe P2).
    const again = crossSigningFor(p.userId);
    expect((await p.upload({ ...again, auth: { session: s1 } })).status).toBe(200);
    expect(await p.masterKeys()).toEqual(again.master_key.keys);

    const finished = await as(p.owner).post("/matrix/identity-reset/finish", { session: s1 });
    expect(finished.status).toBe(200);
    expect(finished.body).toEqual({ status: "closed" });

    // Closed: the person's retry is refused, with any keys, from any device.
    const later = crossSigningFor(p.userId);
    const refused = await p.upload({ ...later, auth: { session: s1 } });
    expect(refused.status).not.toBe(200);
    const otherDevice = await jwtLogin(HOME_A, (await session(p.owner)).body.login_token);
    expect((await p.upload({ ...later, auth: { session: s1 } }, otherDevice.json.access_token)).status).not.toBe(200);
    expect(await p.masterKeys()).toEqual(again.master_key.keys);
    // And anyone else replacing an identity they already have (a first upload needs no auth at all).
    const bob = await personOnChat("reset-close-other");
    const bobUpload = (body: Json) => api(HOME_A, "POST", "/_matrix/client/v3/keys/device_signing/upload", bob.device.token, body);
    expect((await bobUpload(crossSigningFor(bob.userId))).status).toBe(200);
    expect((await bobUpload({ ...crossSigningFor(bob.userId), auth: { session: s1 } })).status).not.toBe(200);

    // The sink is an ordinary account owned by no one, with no device.
    const sinks = memory.rows().filter((r) => r.kind === "reset_sink");
    expect(sinks).toHaveLength(1);
    expect(sinks[0].owner_user_id).toBeNull();
    expect(await devicesOf(`@${sinks[0].localpart}:${SERVER}`)).toEqual([]);

    // A new reset works as before.
    const s2 = await p.challenge();
    expect((await as(p.owner).post("/matrix/identity-reset", { session: s2 })).status).toBe(200);
    const next = crossSigningFor(p.userId);
    expect((await p.upload({ ...next, auth: { session: s2 } })).status).toBe(200);
    expect(await p.masterKeys()).toEqual(next.master_key.keys);
    expect((await as(p.owner).post("/matrix/identity-reset/finish", { session: s2 })).status).toBe(200);
  });

  it("identity reset: the deadline job closes a session the client never reported finished", async () => {
    const p = await resetReady("reset-deadline");
    const s1 = await p.challenge();
    expect((await as(p.owner).post("/matrix/identity-reset", { session: s1 })).status).toBe(200);
    const row = rowOf(p.owner);
    expect(state.jobs.at(-1)).toMatchObject({ kind: "matrix.identity_reset.close", payload: { matrix_account_id: row.id } });
    const unchanged = await p.masterKeys();
    // Two minutes later, the job runs.
    const at = Date.now() + 3 * 60 * 1000;
    await closeDueIdentityReset(state.db as Db, { id: "job-1", payload: { matrix_account_id: row.id } }, { store: memory.store, now: () => new Date(at), log: () => undefined });
    expect(rowOf(p.owner).identity_reset_session_ciphertext).toBeNull();
    const refused = await p.upload({ ...crossSigningFor(p.userId), auth: { session: s1 } });
    expect(refused.status).not.toBe(200);
    expect(await p.masterKeys()).toEqual(unchanged);
  });

  it("identity reset never completes a session the client opened on another route", async () => {
    const { owner, device } = await personOnChat("reset-other-route");
    const deactivate = await api(HOME_A, "POST", "/_matrix/client/v3/account/deactivate", device.token, {});
    expect(deactivate.status).toBe(401);
    const res = await as(owner).post("/matrix/identity-reset", { session: deactivate.json.session });
    expect(res.status).toBe(400);
    expect(res.body.code).toBe("identity_reset_session_invalid");
    // The deactivation session is still not authorised: the account stays.
    expect((await api(HOME_A, "POST", "/_matrix/client/v3/account/deactivate", device.token, { auth: { session: deactivate.json.session } })).status).toBe(401);
    expect(await whoami(device.token)).toBe(200);
  });

  it("identity reset is unavailable, typed, for an account that kept no password", async () => {
    // Crash recovery drops the stored password (above); such an account cannot be reset.
    const owner = `nopass-${crypto.randomUUID()}`;
    await session(owner);
    const row = rowOf(owner);
    const stripped = memoryAccountStore(
      memory.rows().map((r) => (r.id === row.id ? { ...r, reauth_secret_ciphertext: null, reauth_secret_iv: null, reauth_secret_tag: null } : r)),
    );
    memory = stripped;
    state.store = stripped.store;
    const res = await as(owner).post("/matrix/identity-reset", { session: "anything" });
    expect(res.status).toBe(409);
    expect(res.body.code).toBe("identity_reset_unavailable");
  });

  it("account deletion's step erases the account: tokens die, token login fails, the localpart is never registered again", async () => {
    const { owner, userId, device } = await personOnChat("deleted");
    const localpart = userId.slice(1).split(":")[0];
    const closed = await closeMatrixAccountsForUser({} as Db, owner);
    expect(closed).toEqual({ ok: true, data: { closed: 1, alreadyClosed: 0 } });
    expect(rowOf(owner).state).toBe("deactivated");
    expect(rowOf(owner).reauth_secret_ciphertext).toBeNull();
    const user = await api(HOME_A, "GET", `/_synapse/admin/v2/users/${encodeURIComponent(userId)}`, adminToken);
    expect(user.json.deactivated).toBe(true);
    expect(user.json.erased).toBe(true);
    expect(await devicesOf(userId)).toEqual([]);
    expect(await whoami(device.token)).toBe(401);
    // A token for the localpart, as the signing key would mint, is refused.
    const forged = mintLoginToken({ localpart, serverName: SERVER, issuer: "matrix-local/home-a", signingKey: signingKey() });
    const login = await jwtLogin(HOME_A, forged.token);
    expect(login.status).toBe(403);
    expect(login.json.errcode).toBe("M_USER_DEACTIVATED");
    // The bridge mints nothing more for the person and registers nothing.
    const again = await session(owner);
    expect(again.status).toBe(403);
    expect(again.body.code).toBe("chat_account_closed");
    expect(again.body.login_token).toBeUndefined();
    // Nor can the localpart be registered again on the homeserver.
    const homeserver = createHomeserverAdmin({ baseUrl: HOME_A, registrationSharedSecret: sharedSecret(), adminAccessToken: adminToken, timeoutMs: 10_000 });
    expect(await homeserver.registerUser({ localpart, password: "x".repeat(32) })).toEqual({ ok: false, failure: { kind: "user_in_use" } });
    // Closing again changes nothing.
    expect(await closeMatrixAccountsForUser({} as Db, owner)).toEqual({ ok: true, data: { closed: 0, alreadyClosed: 1 } });
  });
});
