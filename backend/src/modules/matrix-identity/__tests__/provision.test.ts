import { describe, expect, it, vi } from "vitest";
import {
  adoptableAfterInterruptedAttempt,
  CLOCK_SKEW_MS,
  ensureAccount,
  type ProvisionDeps,
} from "../matrixIdentity.provision";
import { openReauthSecret } from "../matrixIdentity.secrets";
import type { MatrixAccountRow } from "../matrixIdentity.shared";
import { fakeHomeserver, memoryAccountStore, type FakeAccount } from "./fakes";

const SERVER = "home-a.test";
const SECRET = "x".repeat(40);
const OWNER = "11111111-1111-4111-8111-111111111111";
const OTHER = "22222222-2222-4222-8222-222222222222";
const LOCALPART = "pabcdefghijklmnopqrst";

function setup(options: { identityReset?: "allowed" | "off"; secret?: string | null } = {}) {
  let t = Date.parse("2026-12-11T10:00:00.000Z");
  const clock = () => new Date(t);
  const memory = memoryAccountStore([], clock);
  const hs = fakeHomeserver(SERVER, () => t);
  const log = vi.fn();
  const deps: ProvisionDeps = {
    store: memory.store,
    homeserver: hs.homeserver,
    serverName: SERVER,
    identityReset: options.identityReset ?? "allowed",
    reauthEncryptionSecret: options.secret === undefined ? SECRET : options.secret,
    leaseMs: 30_000,
    waitMs: 2_000,
    now: clock,
    sleep: () => new Promise((resolve) => setImmediate(resolve)),
    log,
  };
  return {
    deps,
    memory,
    hs,
    log,
    advance(ms: number) {
      t += ms;
    },
    now: () => t,
  };
}

const bindingOf = (row: MatrixAccountRow) => ({
  accountId: row.id,
  ownerUserId: row.owner_user_id ?? "",
  serverName: row.server_name,
  localpart: row.localpart,
});

describe("ensureAccount: the first call", () => {
  it("registers once, logs out the registration device, and records an active row", async () => {
    const { deps, memory, hs } = setup();
    const result = await ensureAccount(deps, OWNER);
    expect(result.ok).toBe(true);
    const [row] = memory.rows();
    expect(row).toMatchObject({ state: "active", owner_user_id: OWNER, server_name: SERVER, provisioning_lease_until: null });
    expect(row.localpart).toMatch(/^p[a-z2-7]{20}$/);
    expect(row.provisioned_at).not.toBeNull();
    expect(hs.count("registerUser")).toBe(1);
    expect(hs.count("logout")).toBe(1);
    const account = hs.accounts.get(`@${row.localpart}:${SERVER}`)!;
    expect(account.admin).toBe(false);
    expect(account.devices).toEqual([]);
    // The stored secret is exactly the password the account was registered with.
    expect(openReauthSecret(SECRET, row, bindingOf(row))).toBe(account.password);
    expect(account.password.length).toBeGreaterThanOrEqual(43);
  });

  it("re-uses the active account on the next call without touching the homeserver", async () => {
    const { deps, memory, hs } = setup();
    const first = await ensureAccount(deps, OWNER);
    const second = await ensureAccount(deps, OWNER);
    expect(second).toEqual(first);
    expect(memory.rows()).toHaveLength(1);
    expect(hs.calls.map((c) => c.op)).toEqual(["registerUser", "logout"]);
  });

  it("gives two people two different random localparts", async () => {
    const { deps, memory } = setup();
    await ensureAccount(deps, OWNER);
    await ensureAccount(deps, OTHER);
    const [a, b] = memory.rows();
    expect(a.localpart).not.toBe(b.localpart);
  });

  it("draws a new localpart when the random one is already recorded for someone else", async () => {
    const { deps, memory, hs } = setup();
    const draws = [LOCALPART, LOCALPART, "pzzzzzzzzzzzzzzzzzzzz"];
    deps.newLocalpart = () => draws.shift()!;
    await ensureAccount(deps, OWNER);
    const result = await ensureAccount(deps, OTHER);
    expect(result.ok && result.data.localpart).toBe("pzzzzzzzzzzzzzzzzzzzz");
    expect(memory.rows().map((r) => r.localpart)).toEqual([LOCALPART, "pzzzzzzzzzzzzzzzzzzzz"]);
    expect(hs.count("registerUser")).toBe(2);
  });
});

describe("ensureAccount: concurrent first calls", () => {
  it("end with exactly one row and one registration", async () => {
    const { deps, memory, hs } = setup();
    const results = await Promise.all(Array.from({ length: 5 }, () => ensureAccount(deps, OWNER)));
    expect(memory.rows()).toHaveLength(1);
    expect(hs.count("registerUser")).toBe(1);
    expect(hs.accounts.size).toBe(1);
    const ids = new Set(results.filter((r) => r.ok).map((r) => (r.ok ? r.data.id : "")));
    expect(ids.size).toBe(1);
    // Every caller either got the account or was told to come back; none got a second one.
    for (const result of results) {
      if (!result.ok) expect(result.failure.kind).toBe("busy");
    }
    expect(results.filter((r) => r.ok).length).toBeGreaterThanOrEqual(1);
  });

  it("answers busy, without registering, while another attempt holds the lease", async () => {
    const { deps, hs } = setup();
    let release!: () => void;
    hs.onAfterRegister(() => new Promise<void>((resolve) => (release = resolve)));
    const first = ensureAccount(deps, OWNER);
    await vi.waitFor(() => expect(hs.count("registerUser")).toBe(1));
    const second = await ensureAccount({ ...deps, waitMs: 400 }, OWNER);
    expect(second).toEqual({ ok: false, failure: { kind: "busy" } });
    expect(hs.count("registerUser")).toBe(1);
    release();
    expect((await first).ok).toBe(true);
  });
});

describe("ensureAccount: a crash between registering and recording", () => {
  it("adopts the account its own interrupted attempt created, deletes the stray device, drops the secret", async () => {
    const env = setup();
    const { deps, memory, hs } = env;
    hs.onAfterRegister(async () => {
      throw new Error("process died");
    });
    await expect(ensureAccount(deps, OWNER)).rejects.toThrow("process died");
    hs.onAfterRegister(null);
    const [stuck] = memory.rows();
    expect(stuck.state).toBe("provisioning");
    expect(hs.accounts.size).toBe(1);

    // While the dead attempt's lease runs, nobody registers again.
    expect(await ensureAccount({ ...deps, waitMs: 200 }, OWNER)).toEqual({ ok: false, failure: { kind: "busy" } });
    env.advance(31_000);

    const result = await ensureAccount(deps, OWNER);
    expect(result.ok).toBe(true);
    const [row] = memory.rows();
    expect(row.state).toBe("active");
    expect(row.localpart).toBe(stuck.localpart);
    expect(hs.accounts.size).toBe(1);
    const account = hs.accounts.get(`@${row.localpart}:${SERVER}`)!;
    expect(account.devices).toEqual([]);
    expect(hs.count("deleteDevices")).toBe(1);
    // Keys read before and after the deletion.
    expect(hs.count("queryKeys")).toBe(2);
    // An adopted account never keeps a stored password: the bridge cannot prove it is the account's.
    expect(row.reauth_secret_ciphertext).toBeNull();
    expect(row.reauth_secret_iv).toBeNull();
    expect(row.reauth_secret_tag).toBeNull();
    expect(env.log).toHaveBeenCalledWith(
      "recovered an interrupted provisioning attempt; the stored re-authentication password is dropped",
      { account_id: row.id, attempt: 2 },
    );
  });

  it("adopts after a crash that came after the logout (no device left)", async () => {
    const env = setup();
    env.memory.failNext("markActive");
    const first = await ensureAccount(env.deps, OWNER);
    expect(first.ok).toBe(false);
    env.advance(31_000);
    const second = await ensureAccount(env.deps, OWNER);
    expect(second.ok).toBe(true);
    expect(env.hs.accounts.size).toBe(1);
    expect(env.hs.count("registerUser")).toBe(2);
  });

  it("retries at once after a homeserver failure, with the same localpart and password", async () => {
    const { deps, memory, hs } = setup();
    hs.failNext("registerUser", { kind: "unreachable", reason: "timeout" });
    const first = await ensureAccount(deps, OWNER);
    expect(first).toEqual({ ok: false, failure: { kind: "homeserver", failure: { kind: "unreachable", reason: "timeout" } } });
    const [pending] = memory.rows();
    expect(pending).toMatchObject({ state: "provisioning", provisioning_lease_until: null });
    const second = await ensureAccount(deps, OWNER);
    expect(second.ok).toBe(true);
    const [row] = memory.rows();
    expect(row.localpart).toBe(pending.localpart);
    expect(row.reauth_secret_ciphertext).toBe(pending.reauth_secret_ciphertext);
  });

  it("removes the registration device through the admin API when the logout fails", async () => {
    const { deps, hs, memory } = setup();
    hs.failNext("logout", { kind: "server_error", status: 502 });
    expect((await ensureAccount(deps, OWNER)).ok).toBe(true);
    const [row] = memory.rows();
    expect(hs.accounts.get(`@${row.localpart}:${SERVER}`)!.devices).toEqual([]);
    expect(hs.count("deleteDevices")).toBe(1);
  });

  it("stays provisioning when neither the logout nor the deletion works, and cleans up next time", async () => {
    const { deps, hs, memory } = setup();
    hs.failNext("logout", { kind: "server_error", status: 502 });
    hs.failNext("deleteDevices", { kind: "unreachable", reason: "network" });
    const first = await ensureAccount(deps, OWNER);
    expect(first.ok).toBe(false);
    expect(memory.rows()[0].state).toBe("provisioning");
    expect((await ensureAccount(deps, OWNER)).ok).toBe(true);
    const [row] = memory.rows();
    expect(hs.accounts.get(`@${row.localpart}:${SERVER}`)!.devices).toEqual([]);
    expect(hs.accounts.size).toBe(1);
  });

  it("a stale lease holder that resumes after another attempt finished changes nothing", async () => {
    const env = setup();
    const { deps, memory, hs } = env;
    // Holder A registers, then stalls before logging out.
    let resumeA!: () => void;
    hs.onAfterRegister(() => new Promise<void>((resolve) => (resumeA = resolve)));
    const a = ensureAccount(deps, OWNER);
    await vi.waitFor(() => expect(hs.count("registerUser")).toBe(1));
    hs.onAfterRegister(null);

    // A's lease runs out; B takes the row over, adopts A's account and activates it.
    env.advance(31_000);
    const b = await ensureAccount(deps, OWNER);
    expect(b.ok).toBe(true);
    expect(b.ok && b.data.provisioning_attempts).toBe(2);

    // A resumes: its logout finds its token already revoked (B deleted the
    // device), the admin deletion is a no-op, and its stale "mark active" is refused.
    const markActive = vi.spyOn(memory.store, "markActive");
    resumeA();
    const resultA = await a;
    expect(markActive).toHaveBeenCalledWith(expect.any(String), 1, expect.any(Boolean), expect.any(Date));
    expect(await markActive.mock.results[0].value).toEqual({ ok: true, data: null });

    expect(resultA).toEqual(b);
    expect(memory.rows()).toHaveLength(1);
    expect(memory.rows()[0]).toMatchObject({ state: "active", provisioning_attempts: 2 });
    expect(hs.count("registerUser")).toBe(2);
    expect(hs.accounts.size).toBe(1);
    expect([...hs.accounts.values()][0].devices).toEqual([]);
  });

  it("refuses an answer for a user id other than the one it registered", async () => {
    const { deps, hs, memory } = setup();
    const register = hs.homeserver.registerUser;
    hs.homeserver.registerUser = async (args) => {
      const result = await register(args);
      return result.ok ? { ok: true, data: { ...result.data, userId: "@someoneelse:home-a.test" } } : result;
    };
    const result = await ensureAccount(deps, OWNER);
    expect(result).toEqual({ ok: false, failure: { kind: "homeserver", failure: { kind: "invalid_response" } } });
    expect(memory.rows()[0].state).toBe("provisioning");
  });
});

describe("ensureAccount: an account the bridge did not create", () => {
  const seedForeign = (env: ReturnType<typeof setup>, patch: Partial<FakeAccount>) => {
    env.deps.newLocalpart = () => LOCALPART;
    env.hs.accounts.set(`@${LOCALPART}:${SERVER}`, {
      password: "not ours",
      admin: false,
      creationTimeMs: env.now() - 60_000,
      devices: ["JWTDEVICE"],
      ...patch,
    });
  };

  it("refuses and alerts when the account existed before the row (for example made by token login)", async () => {
    const env = setup();
    seedForeign(env, {});
    const result = await ensureAccount(env.deps, OWNER);
    expect(result).toEqual({ ok: false, failure: { kind: "conflict" } });
    const [row] = env.memory.rows();
    expect(row.state).toBe("conflict");
    expect(row.conflict_detected_at).not.toBeNull();
    // Never adopted: its devices are untouched.
    expect(env.hs.accounts.get(`@${LOCALPART}:${SERVER}`)!.devices).toEqual(["JWTDEVICE"]);
    expect(env.hs.count("deleteDevices")).toBe(0);
    const alert = env.log.mock.calls.find(([message]) => String(message).startsWith("ALERT"));
    expect(alert?.[1]).toEqual({ account_id: row.id, attempt: 1, owner_user_id: OWNER });

    // Later calls stay refused and do not go back to the homeserver.
    const callsBefore = env.hs.calls.length;
    expect(await ensureAccount(env.deps, OWNER)).toEqual({ ok: false, failure: { kind: "conflict" } });
    expect(env.hs.calls.length).toBe(callsBefore);
  });

  it("refuses a server admin account even when it is new", async () => {
    const env = setup();
    seedForeign(env, { admin: true, creationTimeMs: env.now() + 1_000 });
    expect(await ensureAccount(env.deps, OWNER)).toEqual({ ok: false, failure: { kind: "conflict" } });
  });

  it("refuses a suspended account", async () => {
    const env = setup();
    seedForeign(env, { suspended: true, creationTimeMs: env.now() + 1_000 });
    expect(await ensureAccount(env.deps, OWNER)).toEqual({ ok: false, failure: { kind: "conflict" } });
  });

  it("refuses an account someone has already signed in to (more than the registration device)", async () => {
    const env = setup();
    seedForeign(env, { creationTimeMs: env.now() + 1_000, devices: ["REG", "JWTDEVICE"] });
    expect(await ensureAccount(env.deps, OWNER)).toEqual({ ok: false, failure: { kind: "conflict" } });
    expect(env.hs.accounts.get(`@${LOCALPART}:${SERVER}`)!.devices).toEqual(["REG", "JWTDEVICE"]);
  });
});

describe("ensureAccount: a token-login account created after the row", () => {
  // The row is recorded and the first registration fails; before the retry,
  // someone who read the localpart and holds the login signing key signs in
  // by token, which creates the account (one device, no password).
  async function intrude(patch: Partial<FakeAccount>) {
    const env = setup();
    env.deps.newLocalpart = () => LOCALPART;
    env.hs.failNext("registerUser", { kind: "unreachable", reason: "network" });
    expect((await ensureAccount(env.deps, OWNER)).ok).toBe(false);
    env.advance(1_000);
    env.hs.accounts.set(`@${LOCALPART}:${SERVER}`, {
      password: "",
      admin: false,
      creationTimeMs: env.now(),
      devices: ["JWTDEVICE"],
      ...patch,
    });
    return { env, result: await ensureAccount(env.deps, OWNER) };
  }

  it.each([
    ["device keys", { deviceKeys: ["JWTDEVICE"] }],
    ["a cross-signing identity", { crossSigning: true }],
    ["both", { deviceKeys: ["JWTDEVICE"], crossSigning: true }],
  ])("is refused when it has published %s, and is left as it is", async (_name, patch) => {
    const { env, result } = await intrude(patch);
    expect(result).toEqual({ ok: false, failure: { kind: "conflict" } });
    expect(env.memory.rows()[0].state).toBe("conflict");
    // Seen before any deletion: the intruder's device (and so its keys) is untouched.
    expect(env.hs.count("deleteDevices")).toBe(0);
    expect(env.hs.accounts.get(`@${LOCALPART}:${SERVER}`)!.devices).toEqual(["JWTDEVICE"]);
    expect(env.log.mock.calls.some(([message]) => String(message).startsWith("ALERT"))).toBe(true);
  });

  it("is refused when keys appear between the device check and the deletion", async () => {
    const env = setup();
    env.deps.newLocalpart = () => LOCALPART;
    env.hs.failNext("registerUser", { kind: "unreachable", reason: "network" });
    await ensureAccount(env.deps, OWNER);
    env.hs.accounts.set(`@${LOCALPART}:${SERVER}`, {
      password: "",
      admin: false,
      creationTimeMs: env.now() + 1_000,
      devices: ["JWTDEVICE"],
    });
    const deleteDevices = env.hs.homeserver.deleteDevices;
    env.hs.homeserver.deleteDevices = async (userId, deviceIds) => {
      // The intruder publishes a cross-signing identity just before the deletion lands.
      env.hs.accounts.get(userId)!.crossSigning = true;
      return deleteDevices(userId, deviceIds);
    };
    expect(await ensureAccount(env.deps, OWNER)).toEqual({ ok: false, failure: { kind: "conflict" } });
  });

  it("without any keys is adopted (residual risk): the intruder's device goes and no password is kept", async () => {
    const { env, result } = await intrude({});
    expect(result.ok).toBe(true);
    const [row] = env.memory.rows();
    expect(row.state).toBe("active");
    expect(row.reauth_secret_ciphertext).toBeNull();
    expect(env.hs.accounts.get(`@${LOCALPART}:${SERVER}`)!.devices).toEqual([]);
  });

  it("answers a homeserver failure, not an adoption, when the keys cannot be read", async () => {
    const env = setup();
    env.deps.newLocalpart = () => LOCALPART;
    env.hs.failNext("registerUser", { kind: "unreachable", reason: "network" });
    await ensureAccount(env.deps, OWNER);
    env.hs.accounts.set(`@${LOCALPART}:${SERVER}`, {
      password: "",
      admin: false,
      creationTimeMs: env.now() + 1_000,
      devices: ["JWTDEVICE"],
    });
    env.hs.failNext("queryKeys", { kind: "server_error", status: 502 });
    const result = await ensureAccount(env.deps, OWNER);
    expect(result).toEqual({ ok: false, failure: { kind: "homeserver", failure: { kind: "server_error", status: 502 } } });
    expect(env.memory.rows()[0].state).toBe("provisioning");
    expect(env.hs.count("deleteDevices")).toBe(0);
  });
});

describe("ensureAccount: the re-authentication secret", () => {
  it("in no-reset mode is used for registration and never stored", async () => {
    const { deps, memory, hs } = setup({ identityReset: "off", secret: null });
    expect((await ensureAccount(deps, OWNER)).ok).toBe(true);
    const [row] = memory.rows();
    expect(row.reauth_secret_ciphertext).toBeNull();
    expect(row.reauth_secret_iv).toBeNull();
    expect(row.reauth_secret_tag).toBeNull();
    expect(hs.accounts.get(`@${row.localpart}:${SERVER}`)!.password).toHaveLength(43);
  });

  it("does not register when the stored secret no longer decrypts", async () => {
    const env = setup();
    env.hs.failNext("registerUser", { kind: "unreachable", reason: "network" });
    await ensureAccount(env.deps, OWNER);
    const result = await ensureAccount({ ...env.deps, reauthEncryptionSecret: "y".repeat(40) }, OWNER);
    expect(result.ok).toBe(false);
    expect(!result.ok && result.failure.kind).toBe("error");
    expect(env.hs.count("registerUser")).toBe(1);
    expect(env.memory.rows()[0].state).toBe("provisioning");
  });

  it("drops a secret it cannot vouch for when it adopts an account an earlier no-reset attempt made", async () => {
    const env = setup({ identityReset: "off", secret: null });
    env.hs.onAfterRegister(async () => {
      throw new Error("process died");
    });
    await expect(ensureAccount(env.deps, OWNER)).rejects.toThrow();
    env.hs.onAfterRegister(null);
    env.advance(31_000);
    // The operator switched the reset default on in between.
    const result = await ensureAccount({ ...env.deps, identityReset: "allowed", reauthEncryptionSecret: SECRET }, OWNER);
    expect(result.ok).toBe(true);
    expect(env.memory.rows()[0].reauth_secret_ciphertext).toBeNull();
  });
});

describe("ensureAccount: other states and failures", () => {
  it("answers closed for a deactivated account and calls nothing", async () => {
    const env = setup();
    await ensureAccount(env.deps, OWNER);
    const [row] = env.memory.rows();
    const closed = memoryAccountStore([{ ...row, state: "deactivated" }]);
    const result = await ensureAccount({ ...env.deps, store: closed.store }, OWNER);
    expect(result).toEqual({ ok: false, failure: { kind: "closed" } });
    expect(env.hs.count("registerUser")).toBe(1);
  });

  it("passes a database failure on as an internal error", async () => {
    const { deps, memory } = setup();
    memory.failNext("findPerson");
    const result = await ensureAccount(deps, OWNER);
    expect(!result.ok && result.failure.kind).toBe("error");
  });
});

describe("adoptableAfterInterruptedAttempt", () => {
  const row = { created_at: "2026-12-11T10:00:00.000Z" };
  const user = {
    admin: false,
    deactivated: false,
    erased: false,
    locked: false,
    suspended: false,
    shadowBanned: false,
    isGuest: false,
    appserviceId: null,
    userType: null,
    creationTimeMs: Date.parse(row.created_at) + 10,
  };
  it("accepts a plain account created after the row, within the clock skew", () => {
    expect(adoptableAfterInterruptedAttempt(user, row)).toBe(true);
    expect(adoptableAfterInterruptedAttempt({ ...user, creationTimeMs: Date.parse(row.created_at) - CLOCK_SKEW_MS }, row)).toBe(true);
  });
  it.each([
    ["created well before the row", { creationTimeMs: Date.parse(row.created_at) - CLOCK_SKEW_MS - 1 }],
    ["no creation time", { creationTimeMs: null }],
    ["an admin", { admin: true }],
    ["deactivated", { deactivated: true }],
    ["erased", { erased: true }],
    ["locked", { locked: true }],
    ["suspended", { suspended: true }],
    ["shadow-banned", { shadowBanned: true }],
    ["a guest", { isGuest: true }],
    ["an application service's user", { appserviceId: "bridge" }],
    ["a typed user", { userType: "bot" }],
  ])("refuses an account that is %s", (_name, patch) => {
    expect(adoptableAfterInterruptedAttempt({ ...user, ...patch }, row)).toBe(false);
  });
  it("refuses a row with an unreadable creation time", () => {
    expect(adoptableAfterInterruptedAttempt(user, { created_at: "not a date" })).toBe(false);
  });
});
